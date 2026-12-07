//! "Virtual" files on the clipboard: files that don't exist on this machine
//! as paths, offered as a list of names ("FileGroupDescriptorW") and their
//! contents one by one ("FileContents"). Files copied in a remote desktop
//! session come this way, as do Outlook attachments, files in zips opened
//! in Explorer and files on phones.
//!
//! The same data comes from drops of such files onto our window
//! (`virtual_drop.rs`).
//!
//! A data object is tied to the thread that got it: [`VirtualFiles`] is
//! opened, read and dropped on one (worker) thread.

use std::io::{self, Read};
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use windows::core::Interface;
use windows::Win32::Foundation::{E_ABORT, HGLOBAL, RPC_E_CHANGED_MODE, S_OK};
use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_DIRECTORY;
use windows::Win32::System::Com::StructuredStorage::CoGetInterfaceAndReleaseStream;
use windows::Win32::System::Com::{
    IDataObject, IStream, DVASPECT_CONTENT, FORMATETC, STGMEDIUM, STREAM_SEEK_SET, TYMED_HGLOBAL, TYMED_ISTREAM,
};
use windows::Win32::System::DataExchange::{IsClipboardFormatAvailable, RegisterClipboardFormatW};
use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
use windows::Win32::System::Ole::{
    OleGetClipboard, OleInitialize, OleUninitialize, ReleaseStgMedium, DROPEFFECT_COPY, DROPEFFECT_NONE,
};
use windows::Win32::UI::Shell::{
    IDataObjectAsyncCapability, CFSTR_FILECONTENTS, CFSTR_FILEDESCRIPTORW, FD_ATTRIBUTES, FD_FILESIZE,
    FD_WRITESTIME, FILEDESCRIPTORW,
};

use crate::virtual_drop::{self, Pending};

/// One item of [`VirtualFiles`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VirtualItem {
    /// Relative path as the source gave it (`dir\sub\file.txt`); not
    /// checked: see `rc_core`'s use for that.
    pub name: String,
    pub is_dir: bool,
    /// `None` when the source doesn't say.
    pub size: Option<u64>,
    pub modified: Option<SystemTime>,
}

/// OLE initialised on this thread until dropped.
pub(crate) struct Ole;

impl Drop for Ole {
    fn drop(&mut self) {
        unsafe { OleUninitialize() };
    }
}

/// Initialises OLE on the calling thread (a fresh worker thread: one
/// already in the multithreaded apartment fails).
pub(crate) fn init_ole() -> io::Result<Ole> {
    match unsafe { OleInitialize(None) } {
        Ok(()) => Ok(Ole),
        Err(e) if e.code() == RPC_E_CHANGED_MODE => Err(io::Error::other("Can't read the clipboard on this thread")),
        Err(e) => Err(io::Error::other(e)),
    }
}

/// The virtual files on the clipboard or of a drop (see the module docs).
pub struct VirtualFiles {
    // Fields drop in order: the data object before OLE goes.
    source: Source,
    items: Vec<VirtualItem>,
    _ole: Ole,
}

/// Where [`VirtualFiles`] reads the contents.
enum Source {
    /// From the data object as each file is opened. `op`: a drop whose
    /// source waits for the end of the operation (`IDataObjectAsyncCapability`).
    Data { data: IDataObject, contents: u16, op: Option<IDataObjectAsyncCapability> },
    /// Already read in, file `i` as the file named `i` in this folder
    /// (removed with it): a drop whose source wouldn't wait.
    Staged(PathBuf),
}

pub(crate) fn format(name: windows::core::PCWSTR) -> u16 {
    unsafe { RegisterClipboardFormatW(name) as u16 }
}

/// The clipboard formats of virtual files: (descriptors, contents); 0 if
/// they can't be registered.
pub(crate) fn formats() -> (u16, u16) {
    (format(CFSTR_FILEDESCRIPTORW), format(CFSTR_FILECONTENTS))
}

/// Whether the clipboard holds virtual files. Doesn't open the clipboard.
pub(crate) fn available() -> bool {
    let f = format(CFSTR_FILEDESCRIPTORW);
    f != 0 && unsafe { IsClipboardFormatAvailable(u32::from(f)) }.is_ok()
}

/// A medium handed back by `GetData`, released when dropped.
struct Medium(STGMEDIUM);

impl Drop for Medium {
    fn drop(&mut self) {
        unsafe { ReleaseStgMedium(&mut self.0) };
    }
}

fn get(data: &IDataObject, format: u16, index: i32, tymed: i32) -> io::Result<Medium> {
    let etc = FORMATETC {
        cfFormat: format,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: index,
        tymed: tymed as u32,
    };
    unsafe { data.GetData(&etc) }.map(Medium).map_err(io::Error::other)
}

/// The bytes of a global memory block.
fn global_bytes(mem: HGLOBAL) -> io::Result<Vec<u8>> {
    unsafe {
        let size = GlobalSize(mem);
        let ptr = GlobalLock(mem);
        if ptr.is_null() {
            return Err(io::Error::other("Can't read the clipboard data"));
        }
        let bytes = std::slice::from_raw_parts(ptr.cast::<u8>(), size).to_vec();
        let _ = GlobalUnlock(mem);
        Ok(bytes)
    }
}

fn filetime(ft: windows::Win32::Foundation::FILETIME) -> Option<SystemTime> {
    // 100 ns ticks since 1601.
    let ticks = (u64::from(ft.dwHighDateTime) << 32) | u64::from(ft.dwLowDateTime);
    const TO_UNIX: u64 = 116_444_736_000_000_000;
    let since_unix = ticks.checked_sub(TO_UNIX)?;
    UNIX_EPOCH.checked_add(Duration::from_nanos(since_unix.checked_mul(100)?))
}

/// The items of a FILEGROUPDESCRIPTORW block (a count, then packed
/// descriptors).
fn parse_descriptors(bytes: &[u8]) -> Vec<VirtualItem> {
    let Some(count) = bytes.get(..4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize) else {
        return Vec::new();
    };
    let size = size_of::<FILEDESCRIPTORW>();
    let mut items = Vec::new();
    for i in 0..count {
        let Some(chunk) = bytes.get(4 + i * size..4 + (i + 1) * size) else { break };
        // SAFETY: FILEDESCRIPTORW is packed plain data; the chunk holds one.
        let d = unsafe { chunk.as_ptr().cast::<FILEDESCRIPTORW>().read_unaligned() };
        let flags = d.dwFlags as i32;
        let name = d.cFileName;
        let len = name.iter().position(|&c| c == 0).unwrap_or(name.len());
        let attrs = d.dwFileAttributes;
        let is_dir = flags & FD_ATTRIBUTES.0 != 0 && attrs & FILE_ATTRIBUTE_DIRECTORY.0 != 0;
        let size = (flags & FD_FILESIZE.0 != 0).then(|| (u64::from(d.nFileSizeHigh) << 32) | u64::from(d.nFileSizeLow));
        let modified = if flags & FD_WRITESTIME.0 != 0 { filetime(d.ftLastWriteTime) } else { None };
        items.push(VirtualItem { name: String::from_utf16_lossy(&name[..len]), is_dir, size, modified });
    }
    items
}

/// The items `data` offers as virtual files (`descriptors`: the format of
/// [`formats`]), or `None` if it offers none.
pub(crate) fn read_items(data: &IDataObject, descriptors: u16) -> io::Result<Option<Vec<VirtualItem>>> {
    let Ok(medium) = get(data, descriptors, -1, TYMED_HGLOBAL.0) else { return Ok(None) };
    if medium.0.tymed != TYMED_HGLOBAL.0 as u32 {
        return Ok(None);
    }
    let bytes = global_bytes(unsafe { medium.0.u.hGlobal })?;
    drop(medium);
    let items = parse_descriptors(&bytes);
    Ok((!items.is_empty()).then_some(items))
}

/// The contents of file `index` (`item`) of `data` (`contents`: the format
/// of [`formats`]).
pub(crate) fn open_data(
    data: &IDataObject,
    contents: u16,
    index: usize,
    item: &VirtualItem,
) -> io::Result<Box<dyn Read + 'static>> {
    let medium = get(data, contents, index as i32, TYMED_ISTREAM.0 | TYMED_HGLOBAL.0)?;
    if medium.0.tymed == TYMED_ISTREAM.0 as u32 {
        // AddRef'd copy: the medium releases its own.
        let stream = unsafe { (*medium.0.u.pstm).clone() }.ok_or_else(|| io::Error::other("The source gave no data"))?;
        // Some sources hand the stream over positioned at its end.
        let _ = unsafe { stream.Seek(0, STREAM_SEEK_SET, None) };
        return Ok(Box::new(StreamReader(stream)));
    }
    if medium.0.tymed == TYMED_HGLOBAL.0 as u32 {
        let mut bytes = global_bytes(unsafe { medium.0.u.hGlobal })?;
        // A block may be larger than asked for: the size says how much is the file.
        if let Some(size) = item.size {
            bytes.truncate(usize::try_from(size).unwrap_or(usize::MAX));
        }
        return Ok(Box::new(io::Cursor::new(bytes)));
    }
    Err(io::Error::other("This kind of data can't be copied as a file"))
}

impl VirtualFiles {
    /// The virtual files on the clipboard now, or `None` if it holds none.
    /// Initialises OLE on the calling thread (see [`init_ole`]).
    pub fn from_clipboard() -> io::Result<Option<VirtualFiles>> {
        let ole = init_ole()?;
        let (descriptors, contents) = formats();
        if descriptors == 0 || contents == 0 {
            return Ok(None);
        }
        let data = unsafe { OleGetClipboard() }.map_err(io::Error::other)?;
        let Some(items) = read_items(&data, descriptors)? else { return Ok(None) };
        Ok(Some(VirtualFiles { source: Source::Data { data, contents, op: None }, items, _ole: ole }))
    }

    /// The virtual files of drop `id` (a `VirtualDrop` from our window's
    /// drop target), taken over: `None` if they were taken already. On a
    /// worker thread, like [`VirtualFiles::from_clipboard`]. The drop's
    /// source learns the outcome from [`VirtualFiles::finish`].
    pub fn from_drop(id: u64) -> io::Result<Option<VirtualFiles>> {
        let ole = match init_ole() {
            Ok(ole) => ole,
            Err(e) => {
                // Let a fresh thread end it, so the source doesn't wait.
                virtual_drop::discard(id);
                return Err(e);
            }
        };
        let Some(pending) = virtual_drop::take(id) else { return Ok(None) };
        let (source, items) = match pending {
            Pending::Live { stream, items, wait } => {
                // The call releases the stream, whatever it returns.
                let stream = std::mem::ManuallyDrop::new(stream.0);
                let data: IDataObject = unsafe { CoGetInterfaceAndReleaseStream(&*stream) }.map_err(io::Error::other)?;
                let op = if wait { data.cast::<IDataObjectAsyncCapability>().ok() } else { None };
                (Source::Data { data, contents: formats().1, op }, items)
            }
            Pending::Staged { dir, items } => (Source::Staged(dir), items),
            Pending::Failed(message) => return Err(io::Error::other(message)),
        };
        Ok(Some(VirtualFiles { source, items, _ole: ole }))
    }

    pub fn items(&self) -> &[VirtualItem] {
        &self.items
    }

    /// The contents of file `index` (of [`VirtualFiles::items`]). From a
    /// remote desktop they come over the connection as they are read.
    pub fn open(&self, index: usize) -> io::Result<Box<dyn Read + '_>> {
        match &self.source {
            Source::Data { data, contents, .. } => open_data(data, *contents, index, &self.items[index]),
            Source::Staged(dir) => Ok(Box::new(std::fs::File::open(dir.join(index.to_string()))?)),
        }
    }

    /// Tells a drop's source that the copy is done (`ok`) or failed. Only a
    /// copy is ever reported: the source never deletes its files. Dropping
    /// unfinished files reports a failure.
    pub fn finish(&mut self, ok: bool) {
        if let Source::Data { op: op @ Some(_), .. } = &mut self.source {
            let op = op.take().expect("matched Some");
            let (result, effect) = if ok { (S_OK, DROPEFFECT_COPY) } else { (E_ABORT, DROPEFFECT_NONE) };
            let _ = unsafe { op.EndOperation(result, None, effect.0) };
        }
    }
}

impl Drop for VirtualFiles {
    fn drop(&mut self) {
        self.finish(false);
        if let Source::Staged(dir) = &self.source {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

struct StreamReader(IStream);

impl Read for StreamReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let mut got = 0u32;
        let want = u32::try_from(buf.len()).unwrap_or(u32::MAX);
        let hr = unsafe { self.0.Read(buf.as_mut_ptr().cast(), want, Some(&mut got)) };
        // S_FALSE (end reached) is a success too.
        hr.ok().map_err(io::Error::other)?;
        Ok(got as usize)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_descriptors() {
        let mut bytes = 2u32.to_le_bytes().to_vec();
        for (name, flags, attrs, size) in [("dir", FD_ATTRIBUTES.0, FILE_ATTRIBUTE_DIRECTORY.0, 0u64), ("dir\\a.txt", FD_FILESIZE.0, 0, 5)] {
            let mut d: FILEDESCRIPTORW = unsafe { std::mem::zeroed() };
            d.dwFlags = flags as u32;
            d.dwFileAttributes = attrs;
            d.nFileSizeLow = size as u32;
            let mut file_name = [0u16; 260];
            for (slot, unit) in file_name.iter_mut().zip(name.encode_utf16()) {
                *slot = unit;
            }
            d.cFileName = file_name;
            bytes.extend_from_slice(unsafe {
                std::slice::from_raw_parts((&d as *const FILEDESCRIPTORW).cast::<u8>(), size_of::<FILEDESCRIPTORW>())
            });
        }
        let items = parse_descriptors(&bytes);
        assert_eq!(items.len(), 2);
        assert_eq!((items[0].name.as_str(), items[0].is_dir, items[0].size), ("dir", true, None));
        assert_eq!((items[1].name.as_str(), items[1].is_dir, items[1].size), ("dir\\a.txt", false, Some(5)));
        // Truncated block: only whole descriptors.
        assert_eq!(parse_descriptors(&bytes[..bytes.len() - 1]).len(), 1);
        assert!(parse_descriptors(&[]).is_empty());
    }
}

//! Drops of virtual files (see `virtual_clip.rs`) onto the main window:
//! files dragged out of a zip opened in Explorer, Outlook attachments,
//! files from a remote desktop session.
//!
//! winit registers an `IDropTarget` for the window that only takes
//! `CF_HDROP` (paths). [`install`] puts [`DropTarget`] in its place, which
//! hands every call to winit's target as before and only takes over drags
//! that winit refuses (no paths it can get; Explorer's zips list paths but
//! only give them once dropped) and that offer virtual files: those are
//! accepted as a copy
//! (never a move: the source must not delete anything) and announced as a
//! [`VirtualDrop`] to the sink set with [`set_sink`]. The files are read by
//! a job on a worker thread through [`VirtualFiles::from_drop`]
//! (`virtual_clip.rs`).
//!
//! A source that can wait (`IDataObjectAsyncCapability`: Explorer's zips,
//! Outlook) keeps its data object until the job calls `EndOperation`; the
//! object is marshalled to the worker. Other sources may let go of their
//! data once the drop returns, so their files are read into a temp folder
//! during the drop (the window doesn't respond meanwhile).

use std::cell::Cell;
use std::ffi::c_void;
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

use windows::core::{implement, w, Interface, Ref, Result as WinResult};
use windows::Win32::Foundation::{E_ABORT, HWND, POINT, POINTL};
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::System::Com::Marshal::CoMarshalInterThreadInterfaceInStream;
use windows::Win32::System::Com::{IDataObject, IStream, DVASPECT_CONTENT, FORMATETC, TYMED_HGLOBAL};
use windows::Win32::System::Memory::{
    VirtualQuery, MEMORY_BASIC_INFORMATION, MEM_COMMIT, MEM_IMAGE, PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE,
    PAGE_EXECUTE_WRITECOPY, PAGE_GUARD, PAGE_NOACCESS, PAGE_READONLY, PAGE_READWRITE, PAGE_WRITECOPY,
};
use windows::Win32::System::Ole::{
    IDropTarget, IDropTarget_Impl, RegisterDragDrop, RevokeDragDrop, DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_NONE,
};
use windows::Win32::System::SystemServices::MODIFIERKEYS_FLAGS;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Shell::IDataObjectAsyncCapability;
use windows::Win32::UI::WindowsAndMessaging::GetPropW;

use crate::virtual_clip::{formats, open_data, read_items, VirtualFiles};
use crate::{VirtualDrop, VirtualItem};

/// A marshalled data object, to be unmarshalled on the worker thread.
pub(crate) struct Marshalled(pub(crate) IStream);

// SAFETY: a stream from CoMarshalInterThreadInterfaceInStream is made to be
// handed to another thread of the process.
unsafe impl Send for Marshalled {}

/// A drop waiting for its job.
pub(crate) enum Pending {
    /// The source's data object; `wait`: the source waits for `EndOperation`.
    Live { stream: Marshalled, items: Vec<VirtualItem>, wait: bool },
    /// Read in already (file `i` as `dir\i`).
    Staged { dir: PathBuf, items: Vec<VirtualItem> },
    /// Reading during the drop failed: the job reports this.
    Failed(String),
}

static PENDING: Mutex<Vec<(u64, Pending)>> = Mutex::new(Vec::new());
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

type Sink = Box<dyn Fn(VirtualDrop) + Send>;
static SINK: Mutex<Option<Sink>> = Mutex::new(None);

/// Where [`VirtualDrop`]s go (replacing the earlier sink). Until one is set
/// virtual files are refused.
pub(crate) fn set_sink(sink: Sink) {
    *SINK.lock().unwrap_or_else(|e| e.into_inner()) = Some(sink);
}

fn send_to_sink(drop: VirtualDrop) -> bool {
    match &*SINK.lock().unwrap_or_else(|e| e.into_inner()) {
        Some(sink) => {
            sink(drop);
            true
        }
        None => false,
    }
}

fn add(pending: Pending) -> u64 {
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    PENDING.lock().unwrap_or_else(|e| e.into_inner()).push((id, pending));
    id
}

/// Takes drop `id` out of the waiting ones.
pub(crate) fn take(id: u64) -> Option<Pending> {
    let mut pending = PENDING.lock().unwrap_or_else(|e| e.into_inner());
    let at = pending.iter().position(|(i, _)| *i == id)?;
    Some(pending.swap_remove(at).1)
}

/// Gives up drop `id` (no job will copy it): its source is told the drop
/// failed and read-in files are removed. Returns at once.
pub(crate) fn discard(id: u64) {
    std::thread::spawn(move || drop(VirtualFiles::from_drop(id)));
}

/// Whether `data` offers clipboard format `format` in global memory.
fn offers(data: &IDataObject, format: u16) -> bool {
    let etc = FORMATETC {
        cfFormat: format,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
    };
    format != 0 && unsafe { data.QueryGetData(&etc) }.is_ok()
}

/// Offers virtual files.
fn has_virtual_files(data: &IDataObject) -> bool {
    let (descriptors, contents) = formats();
    contents != 0 && offers(data, descriptors)
}

/// Keeps the virtual files of `data` for a job: `(id, item count)`, or
/// `None` if it has none.
fn keep(data: &IDataObject) -> Option<(u64, usize)> {
    let (descriptors, contents) = formats();
    let items = read_items(data, descriptors).ok().flatten()?;
    let count = items.len();
    let op = data
        .cast::<IDataObjectAsyncCapability>()
        .ok()
        .filter(|op| unsafe { op.GetAsyncMode() }.is_ok_and(|on| on.as_bool()));
    if let Some(op) = op {
        if unsafe { op.StartOperation(None) }.is_ok() {
            let pending = match unsafe { CoMarshalInterThreadInterfaceInStream(&IDataObject::IID, data) } {
                Ok(stream) => Pending::Live { stream: Marshalled(stream), items, wait: true },
                Err(e) => {
                    let _ = unsafe { op.EndOperation(E_ABORT, None, DROPEFFECT_NONE.0) };
                    Pending::Failed(format!("Can't take the dropped files: {e}"))
                }
            };
            return Some((add(pending), count));
        }
    }
    Some((add(stage(data, contents, items)), count))
}

/// Reads all files of `data` into a new temp folder.
fn stage(data: &IDataObject, contents: u16, items: Vec<VirtualItem>) -> Pending {
    let dir = std::env::temp_dir().join(format!(
        "rc-drop-{}-{}",
        std::process::id(),
        NEXT_ID.fetch_add(1, Ordering::Relaxed)
    ));
    let result = std::fs::create_dir_all(&dir).and_then(|()| {
        for (index, item) in items.iter().enumerate().filter(|(_, i)| !i.is_dir) {
            let read = open_data(data, contents, index, item)
                .and_then(|mut input| io::copy(&mut input, &mut std::fs::File::create(dir.join(index.to_string()))?));
            read.map_err(|e| io::Error::other(format!("Can't read {}: {e}", item.name)))?;
        }
        Ok(())
    });
    match result {
        Ok(()) => Pending::Staged { dir, items },
        Err(e) => {
            let _ = std::fs::remove_dir_all(&dir);
            Pending::Failed(e.to_string())
        }
    }
}

/// Screen point `pt` in `hwnd`'s client area, in logical pixels.
fn client_point(hwnd: isize, pt: POINTL) -> Option<(f32, f32)> {
    let hwnd = HWND(hwnd as *mut c_void);
    let mut p = POINT { x: pt.x, y: pt.y };
    unsafe {
        if !ScreenToClient(hwnd, &mut p).as_bool() {
            return None;
        }
        let scale = GetDpiForWindow(hwnd).max(96) as f32 / 96.0;
        Some((p.x as f32 / scale, p.y as f32 / scale))
    }
}

/// The window's drop target (see the module docs).
#[implement(IDropTarget)]
pub(crate) struct DropTarget {
    /// winit's target: everything but virtual drags goes there.
    inner: IDropTarget,
    /// For the drop position; 0 = none (tests).
    hwnd: isize,
    /// Announces a drop; false = nobody takes it.
    send: Box<dyn Fn(VirtualDrop) -> bool>,
    /// The drag in progress is ours.
    ours: Cell<bool>,
}

impl DropTarget {
    pub(crate) fn new(inner: IDropTarget, hwnd: isize, send: Box<dyn Fn(VirtualDrop) -> bool>) -> DropTarget {
        DropTarget { inner, hwnd, send, ours: Cell::new(false) }
    }
}

/// Copy if the source allows it, else nothing.
fn copy_effect(effect: *mut DROPEFFECT) -> DROPEFFECT {
    let allowed = unsafe { effect.as_ref() }.copied().unwrap_or(DROPEFFECT_NONE);
    if allowed.0 & DROPEFFECT_COPY.0 != 0 { DROPEFFECT_COPY } else { DROPEFFECT_NONE }
}

fn set_effect(effect: *mut DROPEFFECT, value: DROPEFFECT) {
    if let Some(slot) = unsafe { effect.as_mut() } {
        *slot = value;
    }
}

impl IDropTarget_Impl for DropTarget_Impl {
    fn DragEnter(
        &self,
        data: Ref<IDataObject>,
        keys: MODIFIERKEYS_FLAGS,
        pt: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> WinResult<()> {
        let copy = copy_effect(effect);
        // winit hears of every drag and takes the ones whose paths it can
        // get (it says copy). Explorer's zips list paths but only give them
        // once dropped: winit refuses those, and they're ours.
        let result = unsafe { self.inner.DragEnter(data.as_ref(), keys, *pt, effect) };
        let refused = unsafe { effect.as_ref() }.is_none_or(|e| *e == DROPEFFECT_NONE);
        let ours = copy != DROPEFFECT_NONE && refused && data.as_ref().is_some_and(has_virtual_files);
        self.ours.set(ours);
        if ours {
            set_effect(effect, copy);
            return Ok(());
        }
        result
    }

    fn DragOver(&self, keys: MODIFIERKEYS_FLAGS, pt: &POINTL, effect: *mut DROPEFFECT) -> WinResult<()> {
        let copy = copy_effect(effect);
        let result = unsafe { self.inner.DragOver(keys, *pt, effect) };
        if self.ours.get() {
            set_effect(effect, copy);
            return Ok(());
        }
        result
    }

    fn DragLeave(&self) -> WinResult<()> {
        self.ours.set(false);
        unsafe { self.inner.DragLeave() }
    }

    fn Drop(&self, data: Ref<IDataObject>, keys: MODIFIERKEYS_FLAGS, pt: &POINTL, effect: *mut DROPEFFECT) -> WinResult<()> {
        if !self.ours.replace(false) {
            return unsafe { self.inner.Drop(data.as_ref(), keys, *pt, effect) };
        }
        let copy = copy_effect(effect);
        // winit saw no paths in this drag: it has nothing to clean up.
        let kept = data.as_ref().and_then(keep);
        let taken = kept.is_some_and(|(id, count)| {
            let position = (self.hwnd != 0).then(|| client_point(self.hwnd, *pt)).flatten();
            let sent = (self.send)(VirtualDrop { id, count, position, window: self.hwnd });
            if !sent {
                discard(id);
            }
            sent
        });
        set_effect(effect, if taken { copy } else { DROPEFFECT_NONE });
        Ok(())
    }
}

/// Whether `raw` points at readable memory whose first pointer (a COM
/// object's vtable) lies in this program's image: a target our program
/// (winit) registered, not something else.
fn our_object(raw: *const c_void) -> bool {
    fn query(at: *const c_void) -> Option<MEMORY_BASIC_INFORMATION> {
        let mut info = MEMORY_BASIC_INFORMATION::default();
        let size = size_of::<MEMORY_BASIC_INFORMATION>();
        (unsafe { VirtualQuery(Some(at), &mut info, size) } == size).then_some(info)
    }
    let readable = PAGE_READONLY | PAGE_READWRITE | PAGE_WRITECOPY | PAGE_EXECUTE_READ | PAGE_EXECUTE_READWRITE
        | PAGE_EXECUTE_WRITECOPY;
    let Some(object) = query(raw) else { return false };
    let end = object.BaseAddress as usize + object.RegionSize;
    if object.State != MEM_COMMIT
        || object.Protect.0 & readable.0 == 0
        || object.Protect.0 & (PAGE_GUARD.0 | PAGE_NOACCESS.0) != 0
        || !(raw as usize).is_multiple_of(align_of::<usize>())
        || raw as usize + size_of::<usize>() > end
    {
        return false;
    }
    let vtable = unsafe { *raw.cast::<*const c_void>() };
    let (Some(theirs), Some(ours)) = (query(vtable), query(our_object as *const c_void)) else { return false };
    theirs.Type == MEM_IMAGE && theirs.AllocationBase == ours.AllocationBase
}

/// Puts [`DropTarget`] in front of the target winit registered for
/// `window` (see the module docs). On the window's thread. Fails, changing
/// nothing, if that target isn't found.
pub(crate) fn install(window: isize) -> Result<(), String> {
    let hwnd = HWND(window as *mut c_void);
    // RegisterDragDrop keeps the target in this window property.
    let raw = unsafe { GetPropW(hwnd, w!("OleDropTargetInterface")) }.0;
    if raw.is_null() || !our_object(raw) {
        return Err("The window's drop target wasn't found".into());
    }
    let Some(inner) = (unsafe { IDropTarget::from_raw_borrowed(&raw) }).cloned() else {
        return Err("The window's drop target wasn't found".into());
    };
    let target: IDropTarget = DropTarget::new(inner.clone(), window, Box::new(send_to_sink)).into();
    unsafe { RevokeDragDrop(hwnd) }.map_err(|e| e.to_string())?;
    if let Err(e) = unsafe { RegisterDragDrop(hwnd, &target) } {
        // Put winit's back.
        let _ = unsafe { RegisterDragDrop(hwnd, &inner) };
        return Err(e.to_string());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;
    use std::sync::Arc;
    use std::time::{Duration, Instant};
    use windows::core::{BOOL, HRESULT};
    use windows::Win32::Foundation::{DV_E_FORMATETC, E_NOTIMPL, S_OK};
    use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_DIRECTORY;
    use windows::Win32::System::Com::{
        CoInitializeEx, IAdviseSink, IBindCtx, IDataObject_Impl, IEnumFORMATETC, IEnumSTATDATA, COINIT_MULTITHREADED,
        STGMEDIUM, STGMEDIUM_0, TYMED_ISTREAM,
    };
    use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
    use windows::Win32::System::Ole::{ReleaseStgMedium, CF_HDROP, DROPEFFECT_MOVE};
    use windows::Win32::UI::Shell::{
        IDataObjectAsyncCapability_Impl, SHCreateMemStream, FD_ATTRIBUTES, FD_FILESIZE, FILEDESCRIPTORW,
    };

    type Log = Arc<Mutex<Vec<String>>>;

    fn note(log: &Log, what: impl Into<String>) {
        log.lock().unwrap().push(what.into());
    }

    /// A folder and two files (one handed over in global memory, one as a stream).
    const FILES: [(&str, Option<&[u8]>); 3] = [("dir", None), (r"dir\a.txt", Some(b"hello")), ("b.txt", Some(b"stream data"))];

    /// Paths (`CF_HDROP`) a source offers.
    #[derive(Debug, Clone, Copy, PartialEq)]
    enum Paths {
        No,
        /// Listed but not given while dragging (Explorer's zips).
        Listed,
        Given,
    }

    /// A source's data object: [`FILES`] as virtual files, maybe `paths`
    /// too, maybe waiting for the end of the operation (`wait`).
    #[implement(IDataObject, IDataObjectAsyncCapability)]
    struct FakeData {
        paths: Paths,
        wait: bool,
        log: Log,
    }

    fn global(bytes: &[u8]) -> STGMEDIUM {
        unsafe {
            let mem = GlobalAlloc(GMEM_MOVEABLE, bytes.len().max(1)).unwrap();
            let ptr = GlobalLock(mem);
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr.cast::<u8>(), bytes.len());
            let _ = GlobalUnlock(mem);
            STGMEDIUM { tymed: TYMED_HGLOBAL.0 as u32, u: STGMEDIUM_0 { hGlobal: mem }, pUnkForRelease: Default::default() }
        }
    }

    fn descriptors() -> Vec<u8> {
        let mut bytes = (FILES.len() as u32).to_le_bytes().to_vec();
        for (name, data) in FILES {
            let mut d: FILEDESCRIPTORW = unsafe { std::mem::zeroed() };
            match data {
                None => {
                    d.dwFlags = FD_ATTRIBUTES.0 as u32;
                    d.dwFileAttributes = FILE_ATTRIBUTE_DIRECTORY.0;
                }
                Some(data) => {
                    d.dwFlags = FD_FILESIZE.0 as u32;
                    d.nFileSizeLow = data.len() as u32;
                }
            }
            let mut file_name = [0u16; 260];
            for (slot, unit) in file_name.iter_mut().zip(name.encode_utf16()) {
                *slot = unit;
            }
            d.cFileName = file_name;
            bytes.extend_from_slice(unsafe {
                std::slice::from_raw_parts((&d as *const FILEDESCRIPTORW).cast::<u8>(), size_of::<FILEDESCRIPTORW>())
            });
        }
        bytes
    }

    impl IDataObject_Impl for FakeData_Impl {
        fn GetData(&self, etc: *const FORMATETC) -> WinResult<STGMEDIUM> {
            let etc = unsafe { &*etc };
            let (descriptor, contents) = formats();
            if etc.cfFormat == CF_HDROP.0 {
                // Not a real DROPFILES block: the fake winit only asks for it.
                return if self.paths == Paths::Given { Ok(global(&[0; 20])) } else { Err(DV_E_FORMATETC.into()) };
            }
            if etc.cfFormat == descriptor {
                return Ok(global(&descriptors()));
            }
            let file = usize::try_from(etc.lindex).ok().and_then(|i| FILES.get(i)).and_then(|f| f.1);
            match file {
                Some(data) if etc.cfFormat == contents && etc.lindex == 1 => Ok(global(data)),
                Some(data) if etc.cfFormat == contents && etc.tymed & TYMED_ISTREAM.0 as u32 != 0 => {
                    let stream = unsafe { SHCreateMemStream(Some(data)) }.unwrap();
                    // Handed over at its end, as some sources do.
                    let _ = unsafe { stream.Seek(0, windows::Win32::System::Com::STREAM_SEEK_END, None) };
                    Ok(STGMEDIUM {
                        tymed: TYMED_ISTREAM.0 as u32,
                        u: STGMEDIUM_0 { pstm: std::mem::ManuallyDrop::new(Some(stream)) },
                        pUnkForRelease: Default::default(),
                    })
                }
                _ => Err(DV_E_FORMATETC.into()),
            }
        }
        fn GetDataHere(&self, _: *const FORMATETC, _: *mut STGMEDIUM) -> WinResult<()> {
            Err(E_NOTIMPL.into())
        }
        fn QueryGetData(&self, etc: *const FORMATETC) -> HRESULT {
            let format = unsafe { (*etc).cfFormat };
            let (descriptor, contents) = formats();
            if format == descriptor || format == contents || (self.paths != Paths::No && format == CF_HDROP.0) { S_OK } else { DV_E_FORMATETC }
        }
        fn GetCanonicalFormatEtc(&self, _: *const FORMATETC, _: *mut FORMATETC) -> HRESULT {
            E_NOTIMPL
        }
        fn SetData(&self, _: *const FORMATETC, _: *const STGMEDIUM, _: BOOL) -> WinResult<()> {
            Err(E_NOTIMPL.into())
        }
        fn EnumFormatEtc(&self, _: u32) -> WinResult<IEnumFORMATETC> {
            Err(E_NOTIMPL.into())
        }
        fn DAdvise(&self, _: *const FORMATETC, _: u32, _: Ref<IAdviseSink>) -> WinResult<u32> {
            Err(E_NOTIMPL.into())
        }
        fn DUnadvise(&self, _: u32) -> WinResult<()> {
            Err(E_NOTIMPL.into())
        }
        fn EnumDAdvise(&self) -> WinResult<IEnumSTATDATA> {
            Err(E_NOTIMPL.into())
        }
    }

    impl IDataObjectAsyncCapability_Impl for FakeData_Impl {
        fn SetAsyncMode(&self, _: BOOL) -> WinResult<()> {
            Ok(())
        }
        fn GetAsyncMode(&self) -> WinResult<BOOL> {
            Ok(self.wait.into())
        }
        fn StartOperation(&self, _: Ref<IBindCtx>) -> WinResult<()> {
            note(&self.log, "start");
            Ok(())
        }
        fn InOperation(&self) -> WinResult<BOOL> {
            Ok(false.into())
        }
        fn EndOperation(&self, result: HRESULT, _: Ref<IBindCtx>, effect: u32) -> WinResult<()> {
            note(&self.log, format!("end {:#x} {effect}", result.0));
            Ok(())
        }
    }

    /// Stands in for winit's target: copy if it gets paths, else nothing;
    /// leaves the effect of a drop alone.
    #[implement(IDropTarget)]
    struct FakeWinit {
        log: Log,
    }

    impl IDropTarget_Impl for FakeWinit_Impl {
        fn DragEnter(&self, data: Ref<IDataObject>, _: MODIFIERKEYS_FLAGS, _: &POINTL, effect: *mut DROPEFFECT) -> WinResult<()> {
            note(&self.log, "enter");
            let etc = FORMATETC {
                cfFormat: CF_HDROP.0,
                ptd: std::ptr::null_mut(),
                dwAspect: DVASPECT_CONTENT.0,
                lindex: -1,
                tymed: TYMED_HGLOBAL.0 as u32,
            };
            let paths = data.as_ref().is_some_and(|d| {
                unsafe { d.GetData(&etc) }.is_ok_and(|mut medium| {
                    unsafe { ReleaseStgMedium(&mut medium) };
                    true
                })
            });
            set_effect(effect, if paths { DROPEFFECT_COPY } else { DROPEFFECT_NONE });
            Ok(())
        }
        fn DragOver(&self, _: MODIFIERKEYS_FLAGS, _: &POINTL, _: *mut DROPEFFECT) -> WinResult<()> {
            note(&self.log, "over");
            Ok(())
        }
        fn DragLeave(&self) -> WinResult<()> {
            note(&self.log, "leave");
            Ok(())
        }
        fn Drop(&self, _: Ref<IDataObject>, _: MODIFIERKEYS_FLAGS, _: &POINTL, _: *mut DROPEFFECT) -> WinResult<()> {
            note(&self.log, "drop");
            Ok(())
        }
    }

    struct Setup {
        target: IDropTarget,
        data: IDataObject,
        log: Log,
        drops: Arc<Mutex<Vec<VirtualDrop>>>,
    }

    fn setup(paths: Paths, wait: bool, take: bool) -> Setup {
        // The test thread stands in for the window's; free-threaded, so the
        // worker's calls don't need it to pump messages.
        let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        let log = Log::default();
        let drops = Arc::new(Mutex::new(Vec::new()));
        let sent = drops.clone();
        let inner: IDropTarget = FakeWinit { log: log.clone() }.into();
        let send = Box::new(move |drop| {
            sent.lock().unwrap().push(drop);
            take
        });
        let target: IDropTarget = DropTarget::new(inner, 0, send).into();
        let data: IDataObject = FakeData { paths, wait, log: log.clone() }.into();
        Setup { target, data, log, drops }
    }

    /// Drags `data` over `target` and drops it; the effects after enter,
    /// over and drop.
    fn drag(s: &Setup, allowed: DROPEFFECT) -> [DROPEFFECT; 3] {
        let (keys, pt) = (MODIFIERKEYS_FLAGS(0), POINTL::default());
        let mut effects = [allowed; 3];
        unsafe {
            s.target.DragEnter(&s.data, keys, pt, &mut effects[0]).unwrap();
            s.target.DragOver(keys, pt, &mut effects[1]).unwrap();
            s.target.Drop(&s.data, keys, pt, &mut effects[2]).unwrap();
        }
        effects
    }

    /// Reads drop `id` on a worker thread, like a job: names and contents.
    fn read_drop(id: u64) -> Vec<(String, Option<Vec<u8>>)> {
        std::thread::spawn(move || {
            let mut files = VirtualFiles::from_drop(id).unwrap().expect("the drop");
            let read: Vec<_> = (0..files.items().len())
                .map(|i| {
                    let item = files.items()[i].clone();
                    let data = (!item.is_dir).then(|| {
                        let mut bytes = Vec::new();
                        files.open(i).unwrap().read_to_end(&mut bytes).unwrap();
                        bytes
                    });
                    (item.name, data)
                })
                .collect();
            files.finish(true);
            read
        })
        .join()
        .unwrap()
    }

    fn expected() -> Vec<(String, Option<Vec<u8>>)> {
        FILES.iter().map(|(name, data)| (name.to_string(), data.map(<[u8]>::to_vec))).collect()
    }

    #[test]
    fn virtual_files_are_copied() {
        for (paths, wait) in [(Paths::No, false), (Paths::No, true), (Paths::Listed, false), (Paths::Listed, true)] {
            let s = setup(paths, wait, true);
            let both = DROPEFFECT(DROPEFFECT_COPY.0 | DROPEFFECT_MOVE.0);
            // Only ever a copy: the source keeps its files.
            assert_eq!(drag(&s, both), [DROPEFFECT_COPY; 3], "{paths:?}, wait {wait}");
            // winit heard of the drag, not of the drop.
            let want: &[&str] = if wait { &["enter", "over", "start"] } else { &["enter", "over"] };
            assert_eq!(*s.log.lock().unwrap(), want);
            let drop = s.drops.lock().unwrap().pop().expect("announced");
            assert_eq!((drop.count, drop.position), (3, None));
            assert_eq!(read_drop(drop.id), expected(), "{paths:?}, wait {wait}");
            if wait {
                assert_eq!(s.log.lock().unwrap().last().unwrap(), &format!("end 0x0 {}", DROPEFFECT_COPY.0));
            }
            // Taken: a second job finds nothing.
            let again = std::thread::spawn(move || VirtualFiles::from_drop(drop.id).unwrap().is_none());
            assert!(again.join().unwrap());
        }
    }

    #[test]
    fn staged_files_are_removed() {
        let s = setup(Paths::No, false, true);
        drag(&s, DROPEFFECT_COPY);
        let id = s.drops.lock().unwrap()[0].id;
        let Some(Pending::Staged { dir, items }) = take(id) else { panic!("not staged") };
        assert_eq!(std::fs::read(dir.join("1")).unwrap(), b"hello");
        // Back for the job, which removes the folder when done.
        PENDING.lock().unwrap().push((id, Pending::Staged { dir: dir.clone(), items }));
        assert_eq!(read_drop(id), expected());
        assert!(!dir.exists());
    }

    #[test]
    fn paths_stay_with_winit() {
        let s = setup(Paths::Given, true, true);
        let both = DROPEFFECT(DROPEFFECT_COPY.0 | DROPEFFECT_MOVE.0);
        // winit's effects, as before: copy while dragging, the drop's left alone.
        assert_eq!(drag(&s, both), [DROPEFFECT_COPY, both, both]);
        assert_eq!(*s.log.lock().unwrap(), ["enter", "over", "drop"]);
        assert!(s.drops.lock().unwrap().is_empty());
    }

    #[test]
    fn move_only_sources_are_refused() {
        let s = setup(Paths::No, true, true);
        assert_eq!(drag(&s, DROPEFFECT_MOVE)[0], DROPEFFECT_NONE);
        assert!(s.drops.lock().unwrap().is_empty());
        assert!(!s.log.lock().unwrap().iter().any(|l| l == "start"));
    }

    #[test]
    fn unwanted_drops_end_the_operation() {
        // Nobody takes it: refused, and the waiting source is told so.
        let s = setup(Paths::No, true, false);
        assert_eq!(drag(&s, DROPEFFECT_COPY)[2], DROPEFFECT_NONE);
        let ended = format!("end {:#x} {}", E_ABORT.0, DROPEFFECT_NONE.0);
        let start = Instant::now();
        while !s.log.lock().unwrap().contains(&ended) {
            assert!(start.elapsed() < Duration::from_secs(10), "{:?}", s.log.lock().unwrap());
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

//! Windows Portable Devices (MTP phones and cameras) behind [`MtpDevice`].
//! COM objects belong to the thread that made them, so each open device has
//! its own worker thread (MTA) holding the `IPortableDevice` and the open
//! streams; the [`WpdDevice`] handle sends it closures through a channel
//! and waits for the answer. Streams stay on the worker too: a reader or a
//! file being written is a handle into its table, fed in chunks.

use std::collections::HashMap;
use std::io::{self, Read};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use windows::core::{Interface, GUID, HSTRING, PWSTR};
use windows::Win32::Devices::PortableDevices::*;
use windows::Win32::Foundation::{E_ACCESSDENIED, GENERIC_READ, GENERIC_WRITE, PROPERTYKEY, S_FALSE};
use windows::Win32::Storage::FileSystem::SECURITY_IMPERSONATION;
use windows::Win32::System::Com::StructuredStorage::{
    PropVariantToFileTime, PROPVARIANT, PROPVARIANT_0, PROPVARIANT_0_0, PROPVARIANT_0_0_0,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemAlloc, CoTaskMemFree, CoUninitialize, IStream, CLSCTX_INPROC_SERVER,
    COINIT_MULTITHREADED, STGC_DEFAULT, STGM_READ,
};
use windows::Win32::System::Variant::{PSTF_LOCAL, VT_LPWSTR};

use crate::mtp::{Device, Item, Kind, MtpDevice, ROOT};

/// Chunk sizes for reads and writes through the worker, whatever the
/// device suggests as optimal.
const MIN_CHUNK: usize = 64 * 1024;
const MAX_CHUNK: usize = 4 * 1024 * 1024;

fn chunk(optimal: u32) -> usize {
    (optimal as usize).clamp(MIN_CHUNK, MAX_CHUNK)
}

/// A COM error as an `io::Error`; Win32 codes wrapped in an HRESULT come
/// out as the OS error (so `NotFound`, `PermissionDenied` ... work).
fn io_err(e: windows::core::Error) -> io::Error {
    let hr = e.code().0 as u32;
    if hr & 0xFFFF_0000 == 0x8007_0000 {
        io::Error::from_raw_os_error((hr & 0xFFFF) as i32)
    } else {
        io::Error::other(format!("{} ({:#010x})", e.message(), hr))
    }
}

fn gone() -> io::Error {
    io::Error::new(io::ErrorKind::BrokenPipe, "The device connection was closed")
}

/// A string the callee allocated with `CoTaskMemAlloc`; frees it.
fn take(p: PWSTR) -> String {
    if p.is_null() {
        return String::new();
    }
    let s = unsafe { p.to_string() }.unwrap_or_default();
    unsafe { CoTaskMemFree(Some(p.0 as *const _)) };
    s
}

/// A `VT_LPWSTR` PROPVARIANT (object ids in collections must be that, not
/// a BSTR); `PropVariantClear` frees the copy on drop.
fn lpwstr(s: &str) -> io::Result<PROPVARIANT> {
    let wide: Vec<u16> = s.encode_utf16().chain([0]).collect();
    unsafe {
        let text = CoTaskMemAlloc(wide.len() * 2) as *mut u16;
        if text.is_null() {
            return Err(io::Error::from(io::ErrorKind::OutOfMemory));
        }
        std::ptr::copy_nonoverlapping(wide.as_ptr(), text, wide.len());
        Ok(PROPVARIANT {
            Anonymous: PROPVARIANT_0 {
                Anonymous: std::mem::ManuallyDrop::new(PROPVARIANT_0_0 {
                    vt: VT_LPWSTR,
                    wReserved1: 0,
                    wReserved2: 0,
                    wReserved3: 0,
                    Anonymous: PROPVARIANT_0_0_0 { pwszVal: PWSTR(text) },
                }),
            },
        })
    }
}

fn new_values() -> io::Result<IPortableDeviceValues> {
    unsafe { CoCreateInstance(&PortableDeviceValues, None, CLSCTX_INPROC_SERVER) }.map_err(io_err)
}

fn new_keys(keys: &[PROPERTYKEY]) -> io::Result<IPortableDeviceKeyCollection> {
    let c: IPortableDeviceKeyCollection =
        unsafe { CoCreateInstance(&PortableDeviceKeyCollection, None, CLSCTX_INPROC_SERVER) }.map_err(io_err)?;
    for k in keys {
        unsafe { c.Add(k) }.map_err(io_err)?;
    }
    Ok(c)
}

/// COM for the current thread (MTA) while this lives.
struct Com(bool);

impl Com {
    fn init() -> Self {
        Self(unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok())
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() };
        }
    }
}

// ---- Devices ------------------------------------------------------------

/// The connected devices, asked on a short-lived thread so the caller's
/// COM apartment doesn't matter.
pub(crate) fn devices() -> Vec<Device> {
    std::thread::Builder::new()
        .name("wpd-devices".into())
        .spawn(|| {
            let _com = Com::init();
            list_devices().unwrap_or_default()
        })
        .ok()
        .and_then(|t| t.join().ok())
        .unwrap_or_default()
}

/// One of the manager's text getters (two calls: length, then text).
fn manager_text(get: impl Fn(PWSTR, *mut u32) -> windows::core::Result<()>) -> String {
    let mut len = 0u32;
    if get(PWSTR::null(), &mut len).is_err() || len == 0 {
        return String::new();
    }
    let mut buf = vec![0u16; len as usize];
    if get(PWSTR(buf.as_mut_ptr()), &mut len).is_err() {
        return String::new();
    }
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

fn list_devices() -> io::Result<Vec<Device>> {
    let manager: IPortableDeviceManager =
        unsafe { CoCreateInstance(&PortableDeviceManager, None, CLSCTX_INPROC_SERVER) }.map_err(io_err)?;
    let _ = unsafe { manager.RefreshDeviceList() };
    let mut n = 0u32;
    unsafe { manager.GetDevices(std::ptr::null_mut(), &mut n) }.map_err(io_err)?;
    if n == 0 {
        return Ok(Vec::new());
    }
    let mut ids = vec![PWSTR::null(); n as usize];
    unsafe { manager.GetDevices(ids.as_mut_ptr(), &mut n) }.map_err(io_err)?;
    let ids: Vec<String> = ids.into_iter().take(n as usize).map(take).collect();
    Ok(ids
        .into_iter()
        // USB sticks and card readers show up too (through the WPD file
        // system driver, `SWD#WPDBUSENUM#...`); they have drive letters.
        .filter(|id| !id.to_ascii_lowercase().contains("wpdbusenum"))
        .map(|id| {
            let h = HSTRING::from(id.as_str());
            let friendly_name = manager_text(|p, len| unsafe { manager.GetDeviceFriendlyName(&h, p, len) });
            let manufacturer = manager_text(|p, len| unsafe { manager.GetDeviceManufacturer(&h, p, len) });
            let description = manager_text(|p, len| unsafe { manager.GetDeviceDescription(&h, p, len) });
            Device { id, friendly_name, manufacturer, description }
        })
        .collect())
}

// ---- Worker -------------------------------------------------------------

type Job = Box<dyn FnOnce(&mut Worker) + Send>;

/// Runs `f` on the worker and waits for its answer.
fn call<T, F>(tx: &Sender<Job>, f: F) -> io::Result<T>
where
    T: Send + 'static,
    F: FnOnce(&mut Worker) -> io::Result<T> + Send + 'static,
{
    let (reply, answer) = mpsc::channel();
    tx.send(Box::new(move |w| {
        let _ = reply.send(f(w));
    }))
    .map_err(|_| gone())?;
    answer.recv().map_err(|_| gone())?
}

/// The properties [`Worker::item`] reads.
const ITEM_KEYS: [PROPERTYKEY; 8] = [
    WPD_OBJECT_NAME,
    WPD_OBJECT_ORIGINAL_FILE_NAME,
    WPD_OBJECT_CONTENT_TYPE,
    WPD_FUNCTIONAL_OBJECT_CATEGORY,
    WPD_OBJECT_SIZE,
    WPD_OBJECT_DATE_MODIFIED,
    WPD_OBJECT_DATE_CREATED,
    WPD_OBJECT_FORMAT,
];

struct Worker {
    device: IPortableDevice,
    content: IPortableDeviceContent,
    props: IPortableDeviceProperties,
    resources: IPortableDeviceResources,
    item_keys: IPortableDeviceKeyCollection,
    /// Open streams by handle: files being read, and files being written
    /// (until committed; dropped uncommitted = not created).
    streams: HashMap<u64, IStream>,
    next: u64,
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.streams.clear();
        let _ = unsafe { self.device.Close() };
    }
}

fn string_value(v: &IPortableDeviceValues, key: &PROPERTYKEY) -> Option<String> {
    unsafe { v.GetStringValue(key) }.ok().map(take).filter(|s| !s.is_empty())
}

/// A date property (`VT_DATE`, local time, or `VT_FILETIME`).
fn date_value(v: &IPortableDeviceValues, key: &PROPERTYKEY) -> Option<SystemTime> {
    let pv = unsafe { v.GetValue(key) }.ok()?;
    let ft = unsafe { PropVariantToFileTime(&pv, PSTF_LOCAL) }.ok()?;
    let ticks = (u64::from(ft.dwHighDateTime) << 32) | u64::from(ft.dwLowDateTime);
    // 100 ns ticks since 1601 → since 1970.
    let since_1970 = ticks.checked_sub(116_444_736_000_000_000)?;
    Some(UNIX_EPOCH + Duration::from_nanos(since_1970.saturating_mul(100)))
}

impl Worker {
    /// Opens the device; read/write with `write` unless the device refuses
    /// that (then read-only). Also says whether it is writable.
    fn open(id: &str, write: bool) -> io::Result<(Worker, bool)> {
        match Self::open_with(id, write) {
            Err(e) if write && e.code() == E_ACCESSDENIED => Self::open_with(id, false),
            r => r,
        }
        .map_err(io_err)
    }

    fn open_with(id: &str, write: bool) -> windows::core::Result<(Worker, bool)> {
        let info: IPortableDeviceValues = unsafe { CoCreateInstance(&PortableDeviceValues, None, CLSCTX_INPROC_SERVER) }?;
        let access = if write { GENERIC_READ.0 | GENERIC_WRITE.0 } else { GENERIC_READ.0 };
        unsafe {
            info.SetStringValue(&WPD_CLIENT_NAME, &HSTRING::from("RustCommander"))?;
            info.SetUnsignedIntegerValue(&WPD_CLIENT_MAJOR_VERSION, 1)?;
            info.SetUnsignedIntegerValue(&WPD_CLIENT_MINOR_VERSION, 0)?;
            info.SetUnsignedIntegerValue(&WPD_CLIENT_REVISION, 0)?;
            info.SetUnsignedIntegerValue(&WPD_CLIENT_SECURITY_QUALITY_OF_SERVICE, SECURITY_IMPERSONATION.0)?;
            info.SetUnsignedIntegerValue(&WPD_CLIENT_DESIRED_ACCESS, access)?;
        }
        let device: IPortableDevice = unsafe { CoCreateInstance(&PortableDeviceFTM, None, CLSCTX_INPROC_SERVER) }?;
        unsafe { device.Open(&HSTRING::from(id), &info) }?;
        let content = unsafe { device.Content() }?;
        let props = unsafe { content.Properties() }?;
        let resources = unsafe { content.Transfer() }?;
        let item_keys = new_keys(&ITEM_KEYS).map_err(windows::core::Error::from)?;
        let worker = Worker { device, content, props, resources, item_keys, streams: HashMap::new(), next: 0 };
        Ok((worker, write))
    }

    fn run(mut self, jobs: Receiver<Job>) {
        // Ends when every handle (device, readers) is gone.
        for job in jobs {
            job(&mut self);
        }
    }

    fn add_stream(&mut self, s: IStream) -> u64 {
        self.next += 1;
        self.streams.insert(self.next, s);
        self.next
    }

    fn stream(&self, h: u64) -> io::Result<&IStream> {
        self.streams.get(&h).ok_or_else(|| io::Error::other("The transfer was closed"))
    }

    fn children(&self, parent: &str) -> io::Result<Vec<String>> {
        let no_filter = None::<&IPortableDeviceValues>;
        let ids = unsafe { self.content.EnumObjects(0, &HSTRING::from(parent), no_filter) }.map_err(io_err)?;
        let mut out = Vec::new();
        loop {
            let mut batch = [PWSTR::null(); 64];
            let mut got = 0u32;
            let hr = unsafe { ids.Next(&mut batch, &mut got) };
            out.extend(batch.into_iter().take(got as usize).map(take));
            hr.ok().map_err(io_err)?;
            if got == 0 || hr == S_FALSE {
                return Ok(out);
            }
        }
    }

    /// The object as an [`Item`]; `None` for functional objects that
    /// aren't storages (services etc., nothing to browse).
    fn item(&self, id: &str) -> io::Result<Option<Item>> {
        if id == ROOT {
            return Ok(Some(Item {
                object_id: ROOT.into(),
                name: String::new(),
                kind: Kind::Folder,
                size: 0,
                modified: None,
            }));
        }
        let v = unsafe { self.props.GetValues(&HSTRING::from(id), &self.item_keys) }.map_err(io_err)?;
        let content_type = unsafe { v.GetGuidValue(&WPD_OBJECT_CONTENT_TYPE) }.unwrap_or(GUID::zeroed());
        let kind = if content_type == WPD_CONTENT_TYPE_FUNCTIONAL_OBJECT {
            let category = unsafe { v.GetGuidValue(&WPD_FUNCTIONAL_OBJECT_CATEGORY) }.unwrap_or(GUID::zeroed());
            if category != WPD_FUNCTIONAL_CATEGORY_STORAGE {
                return Ok(None);
            }
            Kind::Storage
        } else if content_type == WPD_CONTENT_TYPE_FOLDER {
            Kind::Folder
        } else {
            Kind::File
        };
        let name = if kind == Kind::Storage {
            string_value(&v, &WPD_OBJECT_NAME).or_else(|| string_value(&v, &WPD_OBJECT_ORIGINAL_FILE_NAME))
        } else {
            // A file's NAME may lack the extension; the file name has it.
            string_value(&v, &WPD_OBJECT_ORIGINAL_FILE_NAME).or_else(|| string_value(&v, &WPD_OBJECT_NAME))
        }
        .unwrap_or_else(|| id.to_string());
        let size = if kind == Kind::File {
            unsafe { v.GetUnsignedLargeIntegerValue(&WPD_OBJECT_SIZE) }
                .or_else(|_| unsafe { v.GetUnsignedIntegerValue(&WPD_OBJECT_SIZE) }.map(u64::from))
                .unwrap_or(0)
        } else {
            0
        };
        let modified = date_value(&v, &WPD_OBJECT_DATE_MODIFIED).or_else(|| date_value(&v, &WPD_OBJECT_DATE_CREATED));
        Ok(Some(Item { object_id: id.to_string(), name, kind, size, modified }))
    }

    fn list(&self, parent: &str) -> io::Result<Vec<Item>> {
        let mut items = Vec::new();
        for id in self.children(parent)? {
            if let Some(item) = self.item(&id)? {
                items.push(item);
            }
        }
        Ok(items)
    }

    fn open_read(&mut self, id: &str) -> io::Result<(u64, usize)> {
        let mut optimal = 0u32;
        let mut stream = None;
        unsafe {
            self.resources.GetStream(&HSTRING::from(id), &WPD_RESOURCE_DEFAULT, STGM_READ.0, &mut optimal, &mut stream)
        }
        .map_err(io_err)?;
        let stream = stream.ok_or_else(|| io::Error::other("The device gave no data stream"))?;
        Ok((self.add_stream(stream), chunk(optimal)))
    }

    fn read(&self, h: u64, want: usize) -> io::Result<Vec<u8>> {
        let s = self.stream(h)?;
        let mut buf = vec![0u8; want];
        let mut got = 0u32;
        // S_FALSE (end reached) is a success too.
        unsafe { s.Read(buf.as_mut_ptr().cast(), want as u32, Some(&mut got)) }.ok().map_err(io_err)?;
        buf.truncate(got as usize);
        Ok(buf)
    }

    fn begin_create(&mut self, parent: &str, name: &str, size: u64) -> io::Result<(u64, usize)> {
        let v = new_values()?;
        unsafe {
            v.SetStringValue(&WPD_OBJECT_PARENT_ID, &HSTRING::from(parent)).map_err(io_err)?;
            v.SetStringValue(&WPD_OBJECT_ORIGINAL_FILE_NAME, &HSTRING::from(name)).map_err(io_err)?;
            v.SetStringValue(&WPD_OBJECT_NAME, &HSTRING::from(name)).map_err(io_err)?;
            v.SetUnsignedLargeIntegerValue(&WPD_OBJECT_SIZE, size).map_err(io_err)?;
            v.SetGuidValue(&WPD_OBJECT_CONTENT_TYPE, &WPD_CONTENT_TYPE_GENERIC_FILE).map_err(io_err)?;
            v.SetGuidValue(&WPD_OBJECT_FORMAT, &WPD_OBJECT_FORMAT_UNSPECIFIED).map_err(io_err)?;
        }
        let mut stream = None;
        let mut optimal = 0u32;
        let mut cookie = PWSTR::null();
        unsafe { self.content.CreateObjectWithPropertiesAndData(&v, &mut stream, &mut optimal, &mut cookie) }
            .map_err(io_err)?;
        take(cookie);
        let stream = stream.ok_or_else(|| io::Error::other("The device gave no data stream"))?;
        Ok((self.add_stream(stream), chunk(optimal)))
    }

    fn write(&self, h: u64, data: &[u8]) -> io::Result<()> {
        let s = self.stream(h)?;
        let mut done = 0;
        while done < data.len() {
            let mut wrote = 0u32;
            let part = &data[done..];
            unsafe { s.Write(part.as_ptr().cast(), part.len() as u32, Some(&mut wrote)) }.ok().map_err(io_err)?;
            if wrote == 0 {
                return Err(io::Error::from(io::ErrorKind::WriteZero));
            }
            done += wrote as usize;
        }
        Ok(())
    }

    fn commit(&mut self, h: u64) -> io::Result<String> {
        let s = self.streams.remove(&h).ok_or_else(|| io::Error::other("The transfer was closed"))?;
        unsafe { s.Commit(STGC_DEFAULT) }.map_err(io_err)?;
        let ds: IPortableDeviceDataStream = s.cast().map_err(io_err)?;
        Ok(take(unsafe { ds.GetObjectID() }.map_err(io_err)?))
    }

    fn make_dir(&self, parent: &str, name: &str) -> io::Result<String> {
        let v = new_values()?;
        unsafe {
            v.SetStringValue(&WPD_OBJECT_PARENT_ID, &HSTRING::from(parent)).map_err(io_err)?;
            v.SetStringValue(&WPD_OBJECT_NAME, &HSTRING::from(name)).map_err(io_err)?;
            v.SetStringValue(&WPD_OBJECT_ORIGINAL_FILE_NAME, &HSTRING::from(name)).map_err(io_err)?;
            v.SetGuidValue(&WPD_OBJECT_CONTENT_TYPE, &WPD_CONTENT_TYPE_FOLDER).map_err(io_err)?;
            v.SetGuidValue(&WPD_OBJECT_FORMAT, &WPD_OBJECT_FORMAT_PROPERTIES_ONLY).map_err(io_err)?;
        }
        let mut id = PWSTR::null();
        unsafe { self.content.CreateObjectWithPropertiesOnly(&v, &mut id) }.map_err(io_err)?;
        Ok(take(id))
    }

    fn delete_one(&self, id: &str, recursive: bool) -> windows::core::Result<()> {
        let ids: IPortableDevicePropVariantCollection =
            unsafe { CoCreateInstance(&PortableDevicePropVariantCollection, None, CLSCTX_INPROC_SERVER) }?;
        let pv = lpwstr(id).map_err(windows::core::Error::from)?;
        unsafe { ids.Add(&pv) }?;
        let option = if recursive { PORTABLE_DEVICE_DELETE_WITH_RECURSION } else { PORTABLE_DEVICE_DELETE_NO_RECURSION };
        unsafe { self.content.Delete(option.0 as u32, &ids, std::ptr::null_mut()) }
    }

    /// Deletes the object; with `recursive`, where the device won't delete a
    /// folder with contents in one go, its contents first, one by one.
    fn delete(&self, id: &str, recursive: bool) -> io::Result<()> {
        if id == ROOT {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, "The device can't be deleted"));
        }
        match self.delete_one(id, recursive) {
            Ok(()) => Ok(()),
            Err(e) if !recursive => Err(io_err(e)),
            Err(first) => {
                let children = self.children(id).map_err(|_| io_err(first.clone()))?;
                if children.is_empty() {
                    return Err(io_err(first));
                }
                for child in children {
                    self.delete(&child, true)?;
                }
                self.delete_one(id, false).map_err(io_err)
            }
        }
    }

    fn can_rename(&self, id: &str) -> bool {
        id != ROOT
            && unsafe { self.props.GetPropertyAttributes(&HSTRING::from(id), &WPD_OBJECT_ORIGINAL_FILE_NAME) }
                .and_then(|a| unsafe { a.GetBoolValue(&WPD_PROPERTY_ATTRIBUTE_CAN_WRITE) })
                .is_ok_and(|b| b.as_bool())
    }

    fn rename(&self, id: &str, name: &str) -> io::Result<()> {
        if !self.can_rename(id) {
            return Err(io::Error::new(io::ErrorKind::Unsupported, "The device doesn't allow renaming this"));
        }
        let v = new_values()?;
        unsafe { v.SetStringValue(&WPD_OBJECT_ORIGINAL_FILE_NAME, &HSTRING::from(name)) }.map_err(io_err)?;
        let results = unsafe { self.props.SetValues(&HSTRING::from(id), &v) }.map_err(io_err)?;
        // Per-property results: an error value where that one failed.
        if let Ok(hr) = unsafe { results.GetErrorValue(&WPD_OBJECT_ORIGINAL_FILE_NAME) } {
            hr.ok().map_err(io_err)?;
        }
        Ok(())
    }

    fn space(&self, id: &str) -> io::Result<Option<(u64, u64)>> {
        let keys = new_keys(&[WPD_STORAGE_FREE_SPACE_IN_BYTES, WPD_STORAGE_CAPACITY])?;
        let v = unsafe { self.props.GetValues(&HSTRING::from(id), &keys) }.map_err(io_err)?;
        let free = unsafe { v.GetUnsignedLargeIntegerValue(&WPD_STORAGE_FREE_SPACE_IN_BYTES) };
        let total = unsafe { v.GetUnsignedLargeIntegerValue(&WPD_STORAGE_CAPACITY) };
        Ok(free.ok().zip(total.ok()))
    }
}

// ---- Handles ------------------------------------------------------------

/// An open device; see the module docs. Dropping it (and every reader from
/// it) closes the device and ends its worker thread.
pub(crate) struct WpdDevice {
    tx: Sender<Job>,
    writable: bool,
}

impl WpdDevice {
    pub(crate) fn open(id: &str, write: bool) -> io::Result<Self> {
        let (tx, jobs) = mpsc::channel::<Job>();
        let (ready, opened) = mpsc::channel();
        let id = id.to_string();
        std::thread::Builder::new().name("wpd".into()).spawn(move || {
            let _com = Com::init();
            match Worker::open(&id, write) {
                Ok((worker, writable)) => {
                    let _ = ready.send(Ok(writable));
                    worker.run(jobs);
                }
                Err(e) => {
                    let _ = ready.send(Err(e));
                }
            }
        })?;
        let writable = opened.recv().map_err(|_| gone())??;
        Ok(Self { tx, writable })
    }

    fn call<T: Send + 'static>(&self, f: impl FnOnce(&mut Worker) -> io::Result<T> + Send + 'static) -> io::Result<T> {
        call(&self.tx, f)
    }
}

/// A file being read: chunks come from the worker's stream.
struct WpdReader {
    tx: Sender<Job>,
    handle: u64,
    chunk: usize,
    buf: Vec<u8>,
    pos: usize,
    eof: bool,
}

impl Read for WpdReader {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if self.pos == self.buf.len() && !self.eof && !out.is_empty() {
            let (h, want) = (self.handle, self.chunk);
            self.buf = call(&self.tx, move |w| w.read(h, want))?;
            self.pos = 0;
            self.eof = self.buf.is_empty();
        }
        let n = out.len().min(self.buf.len() - self.pos);
        out[..n].copy_from_slice(&self.buf[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }
}

/// Closes a stream on the worker (without waiting); for a file being
/// written and not committed, that means no file.
fn close_stream(tx: &Sender<Job>, h: u64) {
    let _ = tx.send(Box::new(move |w: &mut Worker| {
        w.streams.remove(&h);
    }));
}

impl Drop for WpdReader {
    fn drop(&mut self) {
        close_stream(&self.tx, self.handle);
    }
}

/// Reads until `buf` is full or `data` ends.
fn fill(data: &mut dyn Read, buf: &mut [u8]) -> io::Result<usize> {
    let mut n = 0;
    while n < buf.len() {
        match data.read(&mut buf[n..]) {
            Ok(0) => break,
            Ok(k) => n += k,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(n)
}

impl MtpDevice for WpdDevice {
    fn writable(&self) -> bool {
        self.writable
    }

    fn list(&self, parent: &str) -> io::Result<Vec<Item>> {
        let parent = parent.to_string();
        self.call(move |w| w.list(&parent))
    }

    fn stat(&self, object_id: &str) -> io::Result<Item> {
        let id = object_id.to_string();
        self.call(move |w| w.item(&id))?
            .ok_or_else(|| io::Error::new(io::ErrorKind::Unsupported, "Not a file, folder or storage"))
    }

    fn open(&self, object_id: &str) -> io::Result<Box<dyn Read + Send>> {
        let id = object_id.to_string();
        let (handle, chunk) = self.call(move |w| w.open_read(&id))?;
        Ok(Box::new(WpdReader { tx: self.tx.clone(), handle, chunk, buf: Vec::new(), pos: 0, eof: false }))
    }

    fn create_file(&self, parent: &str, name: &str, size: u64, data: &mut dyn Read) -> io::Result<String> {
        let (parent, name) = (parent.to_string(), name.to_string());
        let (h, chunk) = self.call(move |w| w.begin_create(&parent, &name, size))?;
        // Not committed on any error: the stream is dropped, no file.
        let result = (|| {
            let mut sent = 0u64;
            let mut buf = vec![0u8; chunk];
            loop {
                let n = fill(data, &mut buf)?;
                if n == 0 {
                    break;
                }
                sent += n as u64;
                if sent > size {
                    return Err(io::Error::new(io::ErrorKind::InvalidData, "The file grew while being copied"));
                }
                let part = buf[..n].to_vec();
                self.call(move |w| w.write(h, &part))?;
            }
            if sent != size {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "The file shrank while being copied"));
            }
            self.call(move |w| w.commit(h))
        })();
        if result.is_err() {
            close_stream(&self.tx, h);
        }
        result
    }

    fn make_dir(&self, parent: &str, name: &str) -> io::Result<String> {
        let (parent, name) = (parent.to_string(), name.to_string());
        self.call(move |w| w.make_dir(&parent, &name))
    }

    fn delete(&self, object_id: &str, recursive: bool) -> io::Result<()> {
        let id = object_id.to_string();
        self.call(move |w| w.delete(&id, recursive))
    }

    fn can_rename(&self, object_id: &str) -> bool {
        let id = object_id.to_string();
        self.writable && self.call(move |w| Ok(w.can_rename(&id))).unwrap_or(false)
    }

    fn rename(&self, object_id: &str, name: &str) -> io::Result<()> {
        let (id, name) = (object_id.to_string(), name.to_string());
        self.call(move |w| w.rename(&id, &name))
    }

    fn space(&self, storage_id: &str) -> io::Result<Option<(u64, u64)>> {
        let id = storage_id.to_string();
        self.call(move |w| w.space(&id))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The WPD device manager answers (with no devices connected too: then
    /// the list is empty rather than an error).
    #[test]
    fn manager_answers() {
        let listed = std::thread::spawn(|| {
            let _com = Com::init();
            list_devices().map(|d| d.len())
        })
        .join()
        .unwrap();
        assert!(listed.is_ok(), "{listed:?}");
    }

    #[test]
    fn open_unknown_device_fails() {
        assert!(WpdDevice::open("\\?\no-such-device", false).is_err());
    }

    #[test]
    fn errors_keep_win32_codes() {
        let e = io_err(windows::core::Error::from(windows::core::HRESULT::from_win32(2)));
        assert_eq!(e.kind(), io::ErrorKind::NotFound);
        assert_eq!(io_err(E_ACCESSDENIED.into()).kind(), io::ErrorKind::PermissionDenied);
    }
}

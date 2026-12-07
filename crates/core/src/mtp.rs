//! Phones and cameras (MTP) as a [`Vfs`]: paths `mtp:\<device>\<storage>\folder\...`
//! over `rc_platform::mtp` (`DeviceFs` per open device).
//!
//! `mtp:` alone is the list of connected devices (like the Network list
//! `net:`, no folder: nothing can be created there); `mtp:\<device>` lists
//! the device's storages. Device names are the devices' friendly names, made
//! unique with " (2)", " (3)", ... (two of the same phone). The devices are
//! kept in a registry: each one is opened once, on first use (slow, and the
//! phone may ask to allow access), and dropped when it is no longer
//! connected. No folder watching (like archives): F5 rereads ([`forget`]).
//!
//! Debug builds: `RC_FAKE_PHONE=1` adds an in-memory "Fake Phone" with a few
//! folders and files (`rc_platform::mtp::FakeDevice`), for UI tests without
//! a device; `RC_FAKE_PHONE=slow` makes its uploads slow.
//!
//! Writing (`crate::ops`): folders and files are created, deleted and renamed
//! inside a storage only ([`PhoneFs::create_file`] and the [`Vfs`] write
//! methods); the device list, a device and its storages stay as they are.

use crate::entry::{Entry, EntryKind};
use crate::vfs::Vfs;
use chrono::{DateTime, Local};
use rc_platform::mtp::{DeviceFs, Item, MtpDevice};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

/// The device list's path (and the start of every device path). No file
/// system path: a colon can't be in a file name, `mtp` is no drive letter
/// and no server scheme (`remote::split`).
pub const MTP: &str = "mtp:";

/// What the device list says when it is empty.
pub const NO_DEVICES: &str = "No devices: connect a phone or camera by USB and allow access on it (file transfer mode)";

/// Why a job that would change a phone in a way not supported (packing,
/// splitting, attributes, ...) is refused.
pub const NO_WRITES: &str = "Not possible on a phone: copy the files to a local folder first (F5)";

/// Why something would be created in the device list or on a device itself
/// (beside its storages).
pub const INTO_STORAGE: &str = "Files and folders go into a storage of the phone: open one first";

/// Why a storage can't be moved, renamed or deleted.
pub const STORAGE_FIXED: &str = "A phone's storage can't be moved, renamed or deleted: open it and select what's inside";

// ---- paths -------------------------------------------------------------------

/// (device name, `/`-separated path on the device) of an `mtp:` path; the
/// device is `""` for the device list itself. `.` and `..` are resolved,
/// `/` and `\` both separate. `None` for anything else.
pub fn split(path: &Path) -> Option<(String, String)> {
    let s = path.to_str()?;
    let rest = s.get(..MTP.len()).filter(|p| p.eq_ignore_ascii_case(MTP)).map(|_| &s[MTP.len()..])?;
    if !rest.is_empty() && !rest.starts_with(['\\', '/']) {
        return None;
    }
    let mut parts: Vec<&str> = Vec::new();
    for part in rest.split(['\\', '/']) {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            p => parts.push(p),
        }
    }
    let Some((device, inner)) = parts.split_first() else { return Some((String::new(), String::new())) };
    Some((device.to_string(), inner.join("/")))
}

/// True for the device list and any path on a device.
pub fn is_mtp(path: &Path) -> bool {
    split(path).is_some()
}

/// True for the device list (`mtp:`, also `mtp:\`, any case).
pub fn is_list(path: &Path) -> bool {
    split(path).is_some_and(|(device, _)| device.is_empty())
}

/// True for a device itself (`mtp:\<device>`, whose listing is its storages).
pub fn is_device(path: &Path) -> bool {
    split(path).is_some_and(|(device, inner)| !device.is_empty() && inner.is_empty())
}

/// The device list's path.
pub fn list_path() -> PathBuf {
    PathBuf::from(MTP)
}

/// The path of `inner` (`/`- or `\`-separated) on `device`; the device list
/// for an empty `device`.
pub fn path_of(device: &str, inner: &str) -> PathBuf {
    if device.is_empty() {
        return list_path();
    }
    let mut s = format!(r"{MTP}\{device}");
    for part in inner.split(['/', '\\']).filter(|p| !p.is_empty()) {
        s.push('\\');
        s.push_str(part);
    }
    PathBuf::from(s)
}

/// An `mtp:` path in its usual form (`mtp:\Phone\Storage\DCIM`, `.` and
/// `..` resolved); `None` for other paths.
pub fn normalize(path: &Path) -> Option<PathBuf> {
    split(path).map(|(device, inner)| path_of(&device, &inner))
}

/// The folder above an `mtp:` path and the name of the path in it; `None`
/// for the device list (the top) and other paths.
pub fn parent(path: &Path) -> Option<(PathBuf, String)> {
    let (device, inner) = split(path)?;
    if device.is_empty() {
        return None;
    }
    Some(match inner.rsplit_once('/') {
        Some((dir, name)) => (path_of(&device, dir), name.to_owned()),
        None if inner.is_empty() => (list_path(), device),
        None => (path_of(&device, ""), inner),
    })
}

/// True for a storage of a device (`mtp:\<device>\<storage>`).
pub fn is_storage(path: &Path) -> bool {
    split(path).is_some_and(|(device, inner)| !device.is_empty() && !inner.is_empty() && !inner.contains('/'))
}

/// True for a path inside a storage (a folder or file there), which can be
/// created, renamed or deleted.
pub fn in_storage(path: &Path) -> bool {
    split(path).is_some_and(|(device, inner)| !device.is_empty() && inner.contains('/'))
}

/// Whether `a` and `b` are on the same device.
pub fn same_device(a: &Path, b: &Path) -> bool {
    match (split(a), split(b)) {
        (Some((a, _)), Some((b, _))) => !a.is_empty() && a.eq_ignore_ascii_case(&b),
        _ => false,
    }
}

/// The path whose free space is shown for `path` (its storage,
/// `mtp:\<device>\<storage>`); `None` for the device list and a device.
pub fn space_key(path: &Path) -> Option<PathBuf> {
    let (device, inner) = split(path)?;
    let storage = inner.split('/').next().filter(|s| !s.is_empty())?;
    Some(path_of(&device, storage))
}

/// `base` made unique among `taken` (any case): `base`, `base (2)`, ...;
/// separators (which would split the path) become `_`.
fn unique_name(base: &str, taken: &[&str]) -> String {
    let clean = base.trim().replace(['\\', '/'], "_");
    let clean = if clean.is_empty() || clean == "." || clean == ".." { "Device".to_owned() } else { clean };
    let free = |name: &str| !taken.iter().any(|t| t.eq_ignore_ascii_case(name));
    if free(&clean) {
        return clean;
    }
    (2..).map(|n| format!("{clean} ({n})")).find(|name| free(name)).unwrap_or(clean)
}

// ---- device registry -----------------------------------------------------------

/// A connected (or registered) device.
struct Slot {
    /// The unique name in `mtp:` paths.
    name: String,
    /// The PnP id to open it with; empty for registered devices.
    pnp: String,
    /// Manufacturer and description, for the device list.
    comment: Option<String>,
    /// Opened on first use; dropped after an error so the next use opens again.
    fs: Mutex<Option<Arc<PhoneFs>>>,
    /// Registered with [`register`] (fake devices): kept when not enumerated,
    /// and never opened again.
    registered: bool,
}

static SLOTS: Mutex<Vec<Arc<Slot>>> = Mutex::new(Vec::new());

fn slots() -> MutexGuard<'static, Vec<Arc<Slot>>> {
    SLOTS.lock().unwrap_or_else(|e| e.into_inner())
}

fn lock_fs(slot: &Slot) -> MutexGuard<'_, Option<Arc<PhoneFs>>> {
    slot.fs.lock().unwrap_or_else(|e| e.into_inner())
}

/// Adds an open device (e.g. a `rc_platform::mtp::FakeDevice`) under `name`
/// (made unique); the name used. It stays until [`unregister`].
pub fn register(name: &str, dev: Arc<dyn MtpDevice>) -> String {
    let mut all = slots();
    let taken: Vec<&str> = all.iter().map(|s| s.name.as_str()).collect();
    let name = unique_name(name, &taken);
    let fs = Arc::new(PhoneFs { name: name.clone(), fs: DeviceFs::new(dev) });
    all.push(Arc::new(Slot { name: name.clone(), pnp: String::new(), comment: None, fs: Mutex::new(Some(fs)), registered: true }));
    name
}

/// Removes a device added with [`register`].
pub fn unregister(name: &str) {
    slots().retain(|s| !(s.registered && s.name == name));
}

/// Asks Windows for the connected devices (blocking: a worker thread) and
/// brings the registry up to date: devices gone are dropped (closing them),
/// new ones get a unique name, the others keep theirs.
fn enumerate() -> Vec<Arc<Slot>> {
    #[cfg(debug_assertions)]
    fake_from_env();
    let found = rc_platform::mtp::devices();
    let mut all = slots();
    all.retain(|s| s.registered || found.iter().any(|d| d.id == s.pnp));
    for dev in found {
        if all.iter().any(|s| s.pnp == dev.id) {
            continue;
        }
        let taken: Vec<&str> = all.iter().map(|s| s.name.as_str()).collect();
        let name = unique_name(&dev.friendly_name, &taken);
        let about: Vec<&str> = [dev.manufacturer.trim(), dev.description.trim()]
            .into_iter()
            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case(&name))
            .collect();
        let comment = (!about.is_empty()).then(|| about.join(" \u{b7} "));
        all.push(Arc::new(Slot { name, pnp: dev.id, comment, fs: Mutex::new(None), registered: false }));
    }
    all.clone()
}

/// The device list: one folder entry per connected device (no `..`: it is
/// the top, like the Network list). Blocking.
fn list_devices() -> Vec<Entry> {
    enumerate()
        .into_iter()
        .map(|s| Entry {
            path: path_of(&s.name, ""),
            name: s.name.clone(),
            kind: EntryKind::Dir,
            size: 0,
            modified: None,
            hidden: false,
            comment: s.comment.clone().map(String::into_boxed_str),
        })
        .collect()
}

fn find_slot(name: &str) -> Option<Arc<Slot>> {
    slots().iter().find(|s| s.name.eq_ignore_ascii_case(name)).cloned()
}

/// The open device `name`, opening it if needed (blocking, maybe slow).
fn device(name: &str) -> io::Result<Arc<PhoneFs>> {
    let slot = match find_slot(name) {
        Some(slot) => slot,
        None => {
            enumerate();
            find_slot(name).ok_or_else(|| {
                io::Error::new(io::ErrorKind::NotFound, format!("Device not connected: {name}"))
            })?
        }
    };
    let mut fs = lock_fs(&slot);
    if let Some(fs) = fs.as_ref() {
        return Ok(fs.clone());
    }
    let dev = rc_platform::mtp::open(&slot.pnp, true)
        .map_err(|e| io::Error::new(e.kind(), format!("Can't open {}: {e}", slot.name)))?;
    let opened = Arc::new(PhoneFs { name: slot.name.clone(), fs: DeviceFs::new(dev) });
    *fs = Some(opened.clone());
    Ok(opened)
}

/// After an error other than "not found" on device `name`: closes it, so the
/// next use opens it again (it may have been unplugged and plugged back in).
fn reset(name: &str) {
    if let Some(slot) = find_slot(name).filter(|s| !s.registered) {
        lock_fs(&slot).take();
    }
}

/// The file system of the device `path` is on. The device list itself is no
/// file system (`InvalidInput`).
pub(crate) fn open(path: &Path) -> io::Result<Arc<dyn Vfs>> {
    let (name, _) = split(path).ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "Not a device path"))?;
    if name.is_empty() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "The device list is no folder: open a device"));
    }
    Ok(device(&name)?)
}

/// The phone `path` is on, for writing to it ([`PhoneFs::create_file`]).
pub(crate) fn open_phone(path: &Path) -> io::Result<Arc<PhoneFs>> {
    match split(path) {
        Some((name, _)) if !name.is_empty() => device(&name),
        _ => Err(io::Error::new(io::ErrorKind::InvalidInput, INTO_STORAGE)),
    }
}

/// Lists `path`: the device list, a device's storages or a folder (with `..`
/// first). Blocking.
pub(crate) fn list(path: &Path) -> io::Result<Vec<Entry>> {
    let (name, _) = split(path).ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "Not a device path"))?;
    if name.is_empty() {
        return Ok(list_devices());
    }
    let listed = device(&name).and_then(|fs| fs.list(path));
    if listed.as_ref().is_err_and(|e| e.kind() != io::ErrorKind::NotFound) {
        reset(&name);
    }
    listed
}

/// Forgets what is cached about `path` and below (F5), if its device is open.
pub fn forget(path: &Path) {
    let Some((name, inner)) = split(path) else { return };
    let open = find_slot(&name).and_then(|s| lock_fs(&s).clone());
    if let Some(fs) = open {
        fs.fs.forget(&inner);
    }
}

/// (free, total) bytes of the storage holding `path`; `None` for the device
/// list, a device, or when the device doesn't say. Blocking.
pub fn free_space(path: &Path) -> Option<(u64, u64)> {
    let (name, inner) = split(path)?;
    if inner.is_empty() {
        return None;
    }
    device(&name).ok()?.fs.space(&inner).ok().flatten().filter(|&(_, total)| total > 0)
}

// ---- the file system -----------------------------------------------------------

/// One open device as a [`Vfs`].
pub struct PhoneFs {
    /// Its name in `mtp:` paths.
    name: String,
    fs: DeviceFs,
}

fn not_found(path: &Path) -> io::Error {
    io::Error::new(io::ErrorKind::NotFound, format!("Not found: {}", path.display()))
}

impl PhoneFs {
    /// The path on this device of `path`.
    fn inner(&self, path: &Path) -> io::Result<String> {
        match split(path) {
            Some((device, inner)) if device.eq_ignore_ascii_case(&self.name) => Ok(inner),
            _ => Err(io::Error::new(io::ErrorKind::InvalidInput, format!("Not on {}: {}", self.name, path.display()))),
        }
    }

    /// (folder, name) on this device of `path`, which must be inside a
    /// storage (nothing is created, renamed or deleted above that).
    fn in_storage(&self, path: &Path) -> io::Result<(String, String)> {
        let inner = self.inner(path)?;
        match inner.rsplit_once('/') {
            Some((dir, name)) => Ok((dir.to_owned(), name.to_owned())),
            None if inner.is_empty() => Err(io::Error::new(io::ErrorKind::PermissionDenied, INTO_STORAGE)),
            None => Err(io::Error::new(io::ErrorKind::PermissionDenied, STORAGE_FIXED)),
        }
    }

    /// Creates the file `path` from exactly `size` bytes of `data` (MTP
    /// needs the size first). An error from `data` (e.g. to cancel), or too
    /// few or too many bytes, leaves no file. `AlreadyExists` if the name is
    /// taken: delete the old file first to replace it.
    pub(crate) fn create_file(&self, path: &Path, size: u64, data: &mut dyn Read) -> io::Result<()> {
        let (dir, name) = self.in_storage(path)?;
        self.fs.create_file(&dir, &name, size, data).map(drop)
    }

    /// The entry of `item`, which is in the folder `dir` (path `dir_path`).
    fn entry(dir_path: &Path, item: Item) -> Entry {
        let dir = item.is_dir();
        Entry {
            path: dir_path.join(&item.name),
            hidden: item.name.starts_with('.'),
            kind: if dir { EntryKind::Dir } else { EntryKind::File },
            size: if dir { 0 } else { item.size },
            modified: item.modified.map(DateTime::<Local>::from),
            comment: None,
            name: item.name,
        }
    }
}

impl Vfs for PhoneFs {
    fn list(&self, dir: &Path) -> io::Result<Vec<Entry>> {
        let inner = self.inner(dir)?;
        let items = self.fs.list(&inner)?;
        let mut entries = Vec::with_capacity(items.len() + 1);
        if let Some((up, _)) = parent(dir) {
            entries.push(Entry::parent(up));
        }
        entries.extend(items.into_iter().map(|item| Self::entry(dir, item)));
        Ok(entries)
    }

    fn walk(&self, path: &Path) -> io::Result<Vec<Entry>> {
        let first = self.stat(path)?.ok_or_else(|| not_found(path))?;
        let mut out = vec![first];
        let mut i = 0;
        while i < out.len() {
            if out[i].kind == EntryKind::Dir {
                let dir = out[i].path.clone();
                // A subfolder that is forbidden or gone is skipped; other
                // errors (the phone unplugged) fail the walk.
                match self.fs.list(&self.inner(&dir)?) {
                    Ok(items) => out.extend(items.into_iter().map(|item| Self::entry(&dir, item))),
                    Err(e) if i > 0 && matches!(e.kind(), io::ErrorKind::PermissionDenied | io::ErrorKind::NotFound) => {}
                    Err(e) => return Err(e),
                }
            }
            i += 1;
        }
        Ok(out)
    }

    fn read_files(&self, files: &[PathBuf], each: &mut dyn FnMut(usize, &mut dyn Read) -> io::Result<bool>)
        -> io::Result<()> {
        for (i, path) in files.iter().enumerate() {
            let mut reader = self.fs.open(&self.inner(path)?)?;
            if !each(i, &mut reader)? {
                break;
            }
        }
        Ok(())
    }

    fn stat(&self, path: &Path) -> io::Result<Option<Entry>> {
        let inner = self.inner(path)?;
        if inner.is_empty() {
            let name = self.name.clone();
            return Ok(Some(Entry { name, path: path.to_path_buf(), kind: EntryKind::Dir, size: 0, modified: None, hidden: false, comment: None }));
        }
        match self.fs.stat(&inner) {
            Ok(item) => {
                let mut entry = Self::entry(path.parent().unwrap_or(path), item);
                entry.path = path.to_path_buf();
                Ok(Some(entry))
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn writable(&self) -> bool {
        self.fs.writable()
    }

    fn make_dir(&self, path: &Path) -> io::Result<()> {
        let (dir, name) = self.in_storage(path)?;
        self.fs.make_dir(&dir, &name).map(drop)
    }

    /// Deletes a file or an empty folder, permanently (phones have no
    /// Recycle Bin). A folder with contents is refused.
    fn remove(&self, path: &Path, _is_dir: bool) -> io::Result<()> {
        self.in_storage(path)?;
        self.fs.delete(&self.inner(path)?, false)
    }

    /// Renames within one folder; moving to another folder isn't possible
    /// in one step (`Unsupported`: copy, then delete).
    fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        let (dir, _) = self.in_storage(from)?;
        let (to_dir, name) = self.in_storage(to)?;
        if !to_dir.eq_ignore_ascii_case(&dir) {
            return Err(io::Error::new(io::ErrorKind::Unsupported, "On a phone only renaming within a folder is possible"));
        }
        self.fs.rename(&self.inner(from)?, &name)
    }
}

// ---- debug: a fake phone ---------------------------------------------------------

/// Debug builds with `RC_FAKE_PHONE` set: registers a "Fake Phone" once.
#[cfg(debug_assertions)]
fn fake_from_env() {
    static DONE: std::sync::Once = std::sync::Once::new();
    DONE.call_once(|| {
        match std::env::var("RC_FAKE_PHONE").as_deref() {
            Ok("" | "0") | Err(_) => {}
            Ok(how) => {
                register("Fake Phone", Arc::new(sample_device(how == "slow")));
            }
        }
    });
}

/// A small phone: an internal storage with camera pictures, downloads and
/// music, and an SD card. `slow` (`RC_FAKE_PHONE=slow`): uploads go at
/// about 3 MB/s, to cancel one midway.
#[cfg(debug_assertions)]
fn sample_device(slow: bool) -> rc_platform::mtp::FakeDevice {
    let mut dev = rc_platform::mtp::FakeDevice::new();
    if slow {
        dev = dev.on_write(|_, _| {
            std::thread::sleep(std::time::Duration::from_millis(20));
            Ok(())
        });
    }
    let internal = dev.add_storage("Internal shared storage");
    let dcim = dev.add_dir(&internal, "DCIM");
    let camera = dev.add_dir(&dcim, "Camera");
    for n in 1..=3 {
        dev.add_file(&camera, &format!("IMG_000{n}.jpg"), &vec![n as u8; 1000 * n]);
    }
    let download = dev.add_dir(&internal, "Download");
    let text: String = (1..=500).map(|n| format!("Line {n} of a text file on the fake phone\r\n")).collect();
    dev.add_file(&download, "long.txt", text.as_bytes());
    dev.add_file(&download, "notes.txt", b"Shopping list\r\nmilk\r\nneedle and thread\r\n");
    dev.add_dir(&internal, "Music");
    dev.add_dir(&internal, ".thumbnails");
    let sd = dev.add_storage("SD card");
    let backup = dev.add_dir(&sd, "Backup");
    dev.add_file(&backup, "contacts.vcf", b"BEGIN:VCARD\r\nFN:Someone\r\nEND:VCARD\r\n");
    dev
}

#[cfg(test)]
mod tests {
    use super::*;
    use rc_platform::mtp::FakeDevice;

    fn fake() -> Arc<FakeDevice> {
        let dev = FakeDevice::new();
        let internal = dev.add_storage("Internal");
        let dcim = dev.add_dir(&internal, "DCIM");
        dev.add_file(&dcim, "a.jpg", b"aaaa");
        dev.add_file(&dcim, "b.txt", b"hello phone");
        let sub = dev.add_dir(&dcim, "Sub");
        dev.add_file(&sub, "deep.txt", b"deep");
        dev.add_dir(&internal, ".hidden");
        dev.add_storage("SD card");
        Arc::new(dev)
    }

    #[test]
    fn paths_are_split_and_joined() {
        let s = |p: &str| split(Path::new(p));
        assert_eq!(s("mtp:"), Some((String::new(), String::new())));
        assert_eq!(s(r"MTP:\"), Some((String::new(), String::new())));
        assert_eq!(s("mtp:/"), Some((String::new(), String::new())));
        assert_eq!(s(r"mtp:\Pixel 7"), Some(("Pixel 7".into(), String::new())));
        assert_eq!(s(r"mtp:\Pixel 7\Internal\DCIM\"), Some(("Pixel 7".into(), "Internal/DCIM".into())));
        assert_eq!(s("mtp:/Pixel/Internal/./x/../DCIM"), Some(("Pixel".into(), "Internal/DCIM".into())));
        assert_eq!(s(r"mtp:\Pixel\.."), Some((String::new(), String::new())));
        assert_eq!(s("mtpx:"), None);
        assert_eq!(s("mtp:x"), None);
        assert_eq!(s(r"C:\mtp:"), None);
        assert_eq!(s("mt"), None);
        assert_eq!(s("net:"), None);
        assert!(crate::remote::split(Path::new(r"mtp:\Pixel\x")).is_none());

        assert_eq!(path_of("", "x"), PathBuf::from("mtp:"));
        assert_eq!(path_of("Pixel", ""), PathBuf::from(r"mtp:\Pixel"));
        assert_eq!(path_of("Pixel", "Internal/DCIM"), PathBuf::from(r"mtp:\Pixel\Internal\DCIM"));
        assert_eq!(normalize(Path::new("MTP:/Pixel//Internal/")), Some(PathBuf::from(r"mtp:\Pixel\Internal")));
        assert_eq!(normalize(Path::new(r"mtp:\")), Some(list_path()));
        assert!(is_list(Path::new("mtp:")) && !is_list(Path::new(r"mtp:\P")));
        assert!(is_device(Path::new(r"mtp:\P\")) && !is_device(Path::new(r"mtp:\P\S")) && !is_device(Path::new("mtp:")));
    }

    #[test]
    fn parents_and_space_keys() {
        let p = |s: &str| parent(Path::new(s));
        assert_eq!(p("mtp:"), None);
        assert_eq!(p(r"mtp:\Pixel"), Some((list_path(), "Pixel".into())));
        assert_eq!(p(r"mtp:\Pixel\Internal"), Some((PathBuf::from(r"mtp:\Pixel"), "Internal".into())));
        assert_eq!(p(r"mtp:\Pixel\Internal\DCIM"), Some((PathBuf::from(r"mtp:\Pixel\Internal"), "DCIM".into())));
        assert_eq!(p(r"C:\x"), None);
        assert_eq!(space_key(Path::new(r"mtp:\P\S\a\b")), Some(PathBuf::from(r"mtp:\P\S")));
        assert_eq!(space_key(Path::new(r"mtp:\P")), None);
        assert_eq!(space_key(Path::new("mtp:")), None);
    }

    #[test]
    fn names_are_made_unique() {
        assert_eq!(unique_name("Pixel 7", &[]), "Pixel 7");
        assert_eq!(unique_name("Pixel 7", &["pixel 7"]), "Pixel 7 (2)");
        assert_eq!(unique_name("Pixel 7", &["Pixel 7", "Pixel 7 (2)"]), "Pixel 7 (3)");
        assert_eq!(unique_name(" a/b\\c ", &[]), "a_b_c");
        assert_eq!(unique_name("", &[]), "Device");
        assert_eq!(unique_name("..", &[]), "Device");
    }

    #[test]
    fn a_registered_device_is_browsed() {
        let name = register("Test Phone list", fake());
        let root = path_of(&name, "");
        // The device: its storages, `..` to the device list.
        let storages = list(&root).unwrap();
        assert_eq!(storages[0].path, list_path());
        assert!(storages[0].is_parent());
        let names: Vec<&str> = storages[1..].iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["Internal", "SD card"]);
        assert_eq!(storages[1].path, path_of(&name, "Internal"));
        assert!(storages[1].is_dir());
        // A folder: files with sizes, hidden dot names, in device order.
        let dcim = list(&path_of(&name, "Internal/DCIM")).unwrap();
        assert_eq!(dcim[0].path, path_of(&name, "Internal"));
        let files: Vec<(&str, u64, bool)> = dcim[1..].iter().map(|e| (e.name.as_str(), e.size, e.is_dir())).collect();
        assert_eq!(files, [("a.jpg", 4, false), ("b.txt", 11, false), ("Sub", 0, true)]);
        assert!(dcim[1].modified.is_some());
        let internal = list(&path_of(&name, "Internal")).unwrap();
        assert!(internal.iter().any(|e| e.name == ".hidden" && e.hidden));
        // The device list shows it; other names don't resolve.
        assert!(list(&list_path()).unwrap().iter().any(|e| e.name == name && e.path == root && e.is_dir()));
        assert!(list(&path_of(&name, "Internal/nothing")).is_err_and(|e| e.kind() == io::ErrorKind::NotFound));
        assert!(open(&list_path()).is_err());
        unregister(&name);
        assert!(!list(&list_path()).unwrap().iter().any(|e| e.name == name));
    }

    #[test]
    fn stat_walk_and_read() {
        let name = register("Test Phone walk", fake());
        let vfs = open(&path_of(&name, "Internal")).unwrap();
        let dcim = path_of(&name, "Internal/DCIM");
        let entry = vfs.stat(&dcim).unwrap().unwrap();
        assert_eq!((entry.name.as_str(), entry.is_dir(), entry.path.clone()), ("DCIM", true, dcim.clone()));
        let file = vfs.stat(&dcim.join("b.txt")).unwrap().unwrap();
        assert_eq!((file.name.as_str(), file.size, file.kind), ("b.txt", 11, EntryKind::File));
        assert!(vfs.stat(&dcim.join("none")).unwrap().is_none());
        let device = vfs.stat(&path_of(&name, "")).unwrap().unwrap();
        assert!(device.is_dir() && device.name == name);
        assert!(vfs.writable());

        // Walk: the folder first, then its contents, folders before theirs.
        let walked: Vec<PathBuf> = vfs.walk(&dcim).unwrap().into_iter().map(|e| e.path).collect();
        assert_eq!(walked, [dcim.clone(), dcim.join("a.jpg"), dcim.join("b.txt"), dcim.join("Sub"), dcim.join(r"Sub\deep.txt")]);
        assert!(vfs.walk(&dcim.join("none")).is_err());

        let files = [dcim.join(r"Sub\deep.txt"), dcim.join("b.txt")];
        let mut got = Vec::new();
        vfs.read_files(&files, &mut |i, r| {
            let mut s = String::new();
            r.read_to_string(&mut s)?;
            got.push((i, s));
            Ok(true)
        })
        .unwrap();
        assert_eq!(got, [(0, "deep".to_owned()), (1, "hello phone".to_owned())]);
        // Stopping early.
        let mut n = 0;
        vfs.read_files(&files, &mut |_, _| {
            n += 1;
            Ok(false)
        })
        .unwrap();
        assert_eq!(n, 1);
        // Another device's path is refused.
        assert!(vfs.stat(&path_of("Other", "x")).is_err());

        // Through the generic vfs functions: virtual, listed, copied to temp.
        assert!(crate::vfs::is_virtual(&dcim) && crate::vfs::in_archive(&dcim));
        assert!(crate::vfs::split_archive(&dcim.join("x.zip")).is_none());
        let listed = crate::vfs::list(&dcim, false).unwrap();
        assert!(listed.iter().any(|e| e.name == "b.txt"));
        let copy = crate::vfs::extract_temp(&dcim.join("b.txt")).unwrap();
        assert_eq!(std::fs::read_to_string(&copy).unwrap(), "hello phone");
        assert_eq!(free_space(&dcim).map(|(_, total)| total), Some(1 << 30));
        assert_eq!(free_space(&path_of(&name, "")), None);
        unregister(&name);
    }

    #[test]
    fn forget_and_relist_see_changes() {
        let dev = fake();
        let name = register("Test Phone forget", dev.clone());
        let dcim = path_of(&name, "Internal/DCIM");
        let before = list(&dcim).unwrap();
        let sub = before.iter().find(|e| e.name == "Sub").unwrap().path.clone();
        assert!(list(&sub).is_ok());
        // The folder goes behind our back: F5 forgets and rereads.
        let sub_id = rc_platform::mtp::DeviceFs::new(dev.clone()).resolve("Internal/DCIM/Sub").unwrap();
        dev.remove(&sub_id);
        forget(&dcim);
        let after = list(&dcim).unwrap();
        assert!(!after.iter().any(|e| e.name == "Sub"));
        assert!(list(&sub).is_err());
        unregister(&name);
    }

    #[test]
    fn the_same_name_twice_gets_a_number() {
        let a = register("Twin Phone", fake());
        let b = register("Twin Phone", fake());
        assert_eq!(b, "Twin Phone (2)");
        assert!(list(&path_of(&b, "")).is_ok());
        unregister(&a);
        unregister(&b);
    }
}

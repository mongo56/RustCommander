//! Phones and cameras (MTP) through Windows Portable Devices: the connected
//! [`devices`], [`MtpDevice`] (calls by object id, which the WPD worker in
//! `wpd.rs` and the in-memory [`FakeDevice`] implement), and [`DeviceFs`],
//! the path layer on top with a path → object id cache.
//!
//! Object ids are opaque strings chosen by the device; the device itself is
//! [`ROOT`], its children are the storages ("Internal shared storage", "SD
//! card"), and under those come folders and files. Paths in [`DeviceFs`] are
//! relative to the device: `Internal shared storage/DCIM/Camera` (`/` or `\`).

use std::collections::HashMap;
use std::io::{self, Read};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime};

/// The object id of the device itself (`WPD_DEVICE_OBJECT_ID`).
pub const ROOT: &str = "DEVICE";

/// A connected portable device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Device {
    /// The PnP device id, for [`open`].
    pub id: String,
    pub friendly_name: String,
    pub manufacturer: String,
    pub description: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// A storage under the device ("Internal shared storage", "SD card").
    Storage,
    Folder,
    File,
}

/// An object on a device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    pub object_id: String,
    pub name: String,
    pub kind: Kind,
    /// Bytes; 0 for storages and folders.
    pub size: u64,
    pub modified: Option<SystemTime>,
}

impl Item {
    pub fn is_dir(&self) -> bool {
        self.kind != Kind::File
    }
}

/// One open device, by object id. All calls block; the WPD implementation
/// runs them on its own thread, so they may come from any thread.
pub trait MtpDevice: Send + Sync {
    /// Whether the device was opened for writing (it may still refuse some
    /// writes, e.g. on a read-only storage).
    fn writable(&self) -> bool;
    /// The children of `parent` ([`ROOT`] for the storages), in device order.
    fn list(&self, parent: &str) -> io::Result<Vec<Item>>;
    /// The object itself ([`ROOT`] is a nameless folder).
    fn stat(&self, object_id: &str) -> io::Result<Item>;
    /// The file's contents.
    fn open(&self, object_id: &str) -> io::Result<Box<dyn Read + Send>>;
    /// Creates the file `name` in `parent` from exactly `size` bytes of
    /// `data` (MTP needs the size first); the object id of the new file. A
    /// short or long `data`, or an error from it (e.g. to cancel), leaves no
    /// file. Names aren't checked for duplicates here (MTP allows them):
    /// [`DeviceFs::create_file`] does.
    fn create_file(&self, parent: &str, name: &str, size: u64, data: &mut dyn Read) -> io::Result<String>;
    /// Creates the folder `name` in `parent`; its object id.
    fn make_dir(&self, parent: &str, name: &str) -> io::Result<String>;
    /// Deletes the object; a folder with contents only with `recursive`.
    fn delete(&self, object_id: &str, recursive: bool) -> io::Result<()>;
    /// Whether [`MtpDevice::rename`] can work on this object.
    fn can_rename(&self, object_id: &str) -> bool;
    /// Renames the object in place (its id stays); `Unsupported` where the
    /// device doesn't allow it.
    fn rename(&self, object_id: &str, name: &str) -> io::Result<()>;
    /// (free, total) bytes of a storage; `None` if the device doesn't say.
    fn space(&self, storage_id: &str) -> io::Result<Option<(u64, u64)>>;
}

/// The connected portable devices (phones, cameras, media players); empty
/// when there are none or WPD isn't available.
pub fn devices() -> Vec<Device> {
    #[cfg(windows)]
    {
        crate::wpd::devices()
    }
    #[cfg(not(windows))]
    {
        Vec::new()
    }
}

/// Opens the device with the PnP id `id` (from [`devices`]) on its own
/// worker thread. With `write`, asks for read/write access and falls back
/// to read-only if the device refuses ([`MtpDevice::writable`] tells).
pub fn open(id: &str, write: bool) -> io::Result<Arc<dyn MtpDevice>> {
    #[cfg(windows)]
    {
        Ok(Arc::new(crate::wpd::WpdDevice::open(id, write)?))
    }
    #[cfg(not(windows))]
    {
        let _ = (id, write);
        Err(io::Error::new(io::ErrorKind::Unsupported, "portable devices need Windows"))
    }
}

// ---- Path layer ---------------------------------------------------------

/// A device addressed by paths. Object ids found while resolving or listing
/// are cached per path; names are unique per folder on MTP in practice, and
/// where they aren't the first object wins. An operation that fails on a
/// cached id (changed behind our back) relists the parent once and retries
/// if the id changed.
///
/// A folder listed a moment ago ([`LISTING_TRUSTED`], renewed by our own
/// changes in it) is taken to hold just what the cache says: a name not in
/// it doesn't exist, without listing the folder again. Copying many files
/// into a folder would otherwise list it once per file.
pub struct DeviceFs {
    dev: Arc<dyn MtpDevice>,
    /// Path key (components joined with `/`) → object id.
    ids: Mutex<HashMap<String, String>>,
    /// Path keys of folders whose children are all in `ids`, and since when.
    complete: Mutex<HashMap<String, Instant>>,
}

/// How long a folder's listing is trusted to be complete (see [`DeviceFs`]).
pub const LISTING_TRUSTED: Duration = Duration::from_secs(5);

/// The components of a device path; `..` and `.` are refused.
fn parts(path: &str) -> io::Result<Vec<&str>> {
    let parts: Vec<&str> = path.split(['/', '\\']).filter(|p| !p.is_empty()).collect();
    if parts.iter().any(|p| *p == "." || *p == "..") {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("Invalid device path: {path}")));
    }
    Ok(parts)
}

fn key(parts: &[&str]) -> String {
    parts.join("/")
}

/// The first component of `key` below the folder `dir`, if it is under it.
fn child_of<'a>(key: &'a str, dir: &str) -> Option<&'a str> {
    let rest = if dir.is_empty() { key } else { key.strip_prefix(dir)?.strip_prefix('/')? };
    (!rest.is_empty()).then(|| rest.split('/').next().unwrap_or(rest))
}

fn check_name(name: &str) -> io::Result<()> {
    if name.is_empty() || name == "." || name == ".." || name.contains(['/', '\\']) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("Invalid name: {name}")));
    }
    Ok(())
}

fn not_found(path: &str) -> io::Error {
    io::Error::new(io::ErrorKind::NotFound, format!("Not found on the device: {path}"))
}

impl DeviceFs {
    pub fn new(dev: Arc<dyn MtpDevice>) -> Self {
        Self { dev, ids: Mutex::new(HashMap::new()), complete: Mutex::new(HashMap::new()) }
    }

    pub fn device(&self) -> &Arc<dyn MtpDevice> {
        &self.dev
    }

    pub fn writable(&self) -> bool {
        self.dev.writable()
    }

    fn cache(&self) -> MutexGuard<'_, HashMap<String, String>> {
        self.ids.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn completes(&self) -> MutexGuard<'_, HashMap<String, Instant>> {
        self.complete.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Forgets the cached ids of `path` and everything under it (all of
    /// them for the device root), e.g. before a refresh.
    pub fn forget(&self, path: &str) {
        let Ok(parts) = parts(path) else { return };
        let k = key(&parts);
        self.drop_key(&k);
        // Its folder's listing lacks it now.
        if let Some((parent, _)) = parts.split_last().map(|(last, dir)| (key(dir), last)) {
            self.completes().remove(&parent);
        }
    }

    /// Drops the cached ids of `k` and everything under it, which are gone
    /// (deleted or renamed by us: the folder holding `k` stays complete).
    fn drop_key(&self, k: &str) {
        let under = |p: &String| p == k || child_of(p, k).is_some();
        if k.is_empty() {
            self.cache().clear();
            self.completes().clear();
        } else {
            self.cache().retain(|p, _| !under(p));
            self.completes().retain(|p, _| !under(p));
        }
    }

    /// Whether the folder `dir`'s cached children are all it holds (listed,
    /// or changed by us, a moment ago).
    fn trusted(&self, dir: &str) -> bool {
        self.completes().get(dir).is_some_and(|t| t.elapsed() < LISTING_TRUSTED)
    }

    /// Renews the trust in `dir`'s listing after we changed it (if it was
    /// complete).
    fn touch(&self, dir: &str) {
        if let Some(t) = self.completes().get_mut(dir) {
            *t = Instant::now();
        }
    }

    /// The cached child `name` of the folder `dir`: by exact name, else the
    /// first that differs only in case.
    fn cached_child(&self, dir: &str, name: &str) -> Option<String> {
        let ids = self.cache();
        let join = |n: &str| if dir.is_empty() { n.to_string() } else { format!("{dir}/{n}") };
        if let Some(id) = ids.get(&join(name)) {
            return Some(id.clone());
        }
        let lower = name.to_lowercase();
        ids.iter()
            .find(|(p, _)| child_of(p, dir).is_some_and(|c| c.to_lowercase() == lower && **p == join(c)))
            .map(|(_, id)| id.clone())
    }

    /// Lists the folder `dir_id` at path key `dir` and refreshes the cache
    /// of its children (first of equal names wins); cached paths under a
    /// child that is gone or has a new id are dropped.
    fn fill(&self, dir: &str, dir_id: &str) -> io::Result<Vec<Item>> {
        let items = self.dev.list(dir_id)?;
        let mut fresh: HashMap<&str, &str> = HashMap::new();
        for item in &items {
            fresh.entry(item.name.as_str()).or_insert(item.object_id.as_str());
        }
        let join = |name: &str| if dir.is_empty() { name.to_string() } else { format!("{dir}/{name}") };
        let mut ids = self.cache();
        // Children whose id is the same keep their subtree.
        let keep: Vec<String> = fresh
            .iter()
            .filter(|(name, id)| ids.get(&join(name)).is_some_and(|old| old == *id))
            .map(|(name, _)| name.to_string())
            .collect();
        let kept = |p: &String| child_of(p, dir).is_none_or(|c| keep.iter().any(|k| k == c));
        ids.retain(|p, _| kept(p));
        for (name, id) in fresh {
            ids.insert(join(name), id.to_string());
        }
        drop(ids);
        let mut complete = self.completes();
        complete.retain(|p, _| kept(p));
        complete.insert(dir.to_string(), Instant::now());
        Ok(items)
    }

    /// The object id of `parts`; `fresh` relists every level instead of
    /// trusting the cache. Also says whether a cached id was used.
    fn resolve_parts(&self, parts: &[&str]) -> io::Result<(String, bool)> {
        let mut id = ROOT.to_string();
        let mut cached = false;
        for i in 0..parts.len() {
            let k = key(&parts[..=i]);
            if let Some(found) = self.cache().get(&k) {
                id = found.clone();
                cached = true;
                continue;
            }
            let dir = key(&parts[..i]);
            if self.trusted(&dir) {
                id = self.cached_child(&dir, parts[i]).ok_or_else(|| not_found(&key(parts)))?;
                cached = true;
                continue;
            }
            let items = self.fill(&dir, &id)?;
            let name = parts[i];
            let found = self.cache().get(&k).cloned().or_else(|| {
                // Not there by exact name: the first that differs only in case.
                let lower = name.to_lowercase();
                items.iter().find(|it| it.name.to_lowercase() == lower).map(|it| it.object_id.clone())
            });
            id = found.ok_or_else(|| not_found(&key(parts)))?;
            // Remembered under the name asked for too (dropped by the next listing).
            self.cache().entry(k).or_insert_with(|| id.clone());
        }
        Ok((id, cached))
    }

    /// The object id of the device path `path` (`""` = the device).
    pub fn resolve(&self, path: &str) -> io::Result<String> {
        Ok(self.resolve_parts(&parts(path)?)?.0)
    }

    /// Runs `op` on the object at `parts`; if that fails with a cached id,
    /// relists the parent once and retries when the id has changed.
    fn with_id<T>(&self, parts: &[&str], op: impl Fn(&str) -> io::Result<T>) -> io::Result<T> {
        let (id, cached) = self.resolve_parts(parts)?;
        let err = match op(&id) {
            Err(e) if cached && !parts.is_empty() => e,
            done => return done,
        };
        let parent = &parts[..parts.len() - 1];
        let Ok((parent_id, _)) = self.resolve_parts(parent) else { return Err(err) };
        if self.fill(&key(parent), &parent_id).is_err() {
            return Err(err);
        }
        match self.resolve_parts(parts)? {
            (new, _) if new != id => op(&new),
            _ => Err(err),
        }
    }

    /// The folder `dir`'s entries (the storages for `""`), in device order.
    pub fn list(&self, dir: &str) -> io::Result<Vec<Item>> {
        let parts = parts(dir)?;
        let k = key(&parts);
        self.with_id(&parts, |id| self.fill(&k, id))
    }

    /// The object at `path`; the device root is a nameless folder.
    pub fn stat(&self, path: &str) -> io::Result<Item> {
        let parts = parts(path)?;
        if parts.is_empty() {
            return Ok(Item { object_id: ROOT.into(), name: String::new(), kind: Kind::Folder, size: 0, modified: None });
        }
        self.with_id(&parts, |id| self.dev.stat(id))
    }

    /// The file's contents.
    pub fn open(&self, path: &str) -> io::Result<Box<dyn Read + Send>> {
        self.with_id(&parts(path)?, |id| self.dev.open(id))
    }

    /// Whether `name` exists in the folder `dir` (from the cache, or by
    /// listing `dir` once).
    fn exists_in(&self, dir: &[&str], name: &str) -> io::Result<bool> {
        let mut path = dir.to_vec();
        path.push(name);
        match self.resolve_parts(&path) {
            Ok(_) => Ok(true),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e),
        }
    }

    fn refuse_existing(&self, dir: &[&str], name: &str) -> io::Result<()> {
        check_name(name)?;
        if self.exists_in(dir, name)? {
            let mut path = dir.to_vec();
            path.push(name);
            return Err(io::Error::new(io::ErrorKind::AlreadyExists, format!("Already exists: {}", key(&path))));
        }
        Ok(())
    }

    /// Notes the new child `name` (object `id`) of the folder `dir`.
    fn remember(&self, dir: &[&str], name: &str, id: String) {
        let mut path = dir.to_vec();
        path.push(name);
        self.cache().insert(key(&path), id);
        self.touch(&key(dir));
    }

    /// Creates the file `name` in the folder `dir` from exactly `size`
    /// bytes of `data`; `AlreadyExists` if the name is taken (delete first
    /// to replace). The new object id.
    pub fn create_file(&self, dir: &str, name: &str, size: u64, data: &mut dyn Read) -> io::Result<String> {
        let dir = parts(dir)?;
        self.refuse_existing(&dir, name)?;
        let parent = self.resolve_parts(&dir)?.0;
        let id = self.dev.create_file(&parent, name, size, data)?;
        self.remember(&dir, name, id.clone());
        Ok(id)
    }

    /// Creates the folder `name` in `dir`; `AlreadyExists` if the name is
    /// taken. The new object id.
    pub fn make_dir(&self, dir: &str, name: &str) -> io::Result<String> {
        let dir = parts(dir)?;
        self.refuse_existing(&dir, name)?;
        let parent = self.resolve_parts(&dir)?.0;
        let id = self.dev.make_dir(&parent, name)?;
        self.remember(&dir, name, id.clone());
        // New and empty: its (empty) listing is complete.
        let mut path = dir.clone();
        path.push(name);
        self.completes().insert(key(&path), Instant::now());
        Ok(id)
    }

    /// Deletes the object at `path` (a folder with contents only with
    /// `recursive`). The device root and storages can't be deleted.
    pub fn delete(&self, path: &str, recursive: bool) -> io::Result<()> {
        let parts = parts(path)?;
        if parts.len() < 2 {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, "A device or storage can't be deleted"));
        }
        self.with_id(&parts, |id| self.dev.delete(id, recursive))?;
        self.drop_key(&key(&parts));
        self.touch(&key(&parts[..parts.len() - 1]));
        Ok(())
    }

    /// Whether the object at `path` can be renamed.
    pub fn can_rename(&self, path: &str) -> bool {
        let Ok(parts) = parts(path) else { return false };
        parts.len() >= 2 && self.resolve_parts(&parts).is_ok_and(|(id, _)| self.dev.can_rename(&id))
    }

    /// Renames the object at `path` to `name` in the same folder;
    /// `AlreadyExists` if the name is taken (unless only its case changes).
    pub fn rename(&self, path: &str, name: &str) -> io::Result<()> {
        let parts = parts(path)?;
        if parts.len() < 2 {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, "A device or storage can't be renamed"));
        }
        let (dir, old) = parts.split_at(parts.len() - 1);
        if old[0] == name {
            return Ok(());
        }
        if !old[0].eq_ignore_ascii_case(name) {
            self.refuse_existing(dir, name)?;
        } else {
            check_name(name)?;
        }
        let id = self.with_id(&parts, |id| self.dev.rename(id, name).map(|_| id.to_string()))?;
        self.drop_key(&key(&parts));
        self.remember(dir, name, id);
        Ok(())
    }

    /// (free, total) bytes of the storage holding `path`; `None` for the
    /// device root or if the device doesn't say.
    pub fn space(&self, path: &str) -> io::Result<Option<(u64, u64)>> {
        let parts = parts(path)?;
        if parts.is_empty() {
            return Ok(None);
        }
        self.with_id(&parts[..1], |id| self.dev.space(id))
    }
}

// ---- Fake device --------------------------------------------------------

struct FakeObject {
    parent: String,
    name: String,
    kind: Kind,
    data: Vec<u8>,
    modified: Option<SystemTime>,
    /// Creation order, which is the listing order.
    seq: u64,
}

#[derive(Default)]
struct FakeState {
    objects: HashMap<String, FakeObject>,
    next: u64,
}

/// An in-memory device for tests: object ids `o1`, `o2`, ...; listing in
/// creation order; duplicate names allowed (as on MTP). Writes fail with
/// `PermissionDenied` when made read-only, renames with `Unsupported` when
/// renaming is switched off. [`FakeDevice::on_write`] watches uploads (to
/// fail or slow them down), [`FakeDevice::lists`] counts listings.
pub struct FakeDevice {
    state: Mutex<FakeState>,
    writable: bool,
    renames: bool,
    on_write: Option<WriteHook>,
    lists: AtomicUsize,
}

type WriteHook = Box<dyn Fn(&str, u64) -> io::Result<()> + Send + Sync>;

/// The chunk size [`FakeDevice`] reads uploads in.
const FAKE_CHUNK: usize = 64 * 1024;

impl Default for FakeDevice {
    fn default() -> Self {
        Self::new()
    }
}

impl FakeDevice {
    /// An empty writable device that can rename.
    pub fn new() -> Self {
        Self {
            state: Mutex::new(FakeState::default()),
            writable: true,
            renames: true,
            on_write: None,
            lists: AtomicUsize::new(0),
        }
    }

    /// Calls `hook(name, bytes so far)` after each chunk (64 KiB) of a file
    /// being created; an error from it fails the upload like a device error
    /// would (no file is created).
    pub fn on_write(mut self, hook: impl Fn(&str, u64) -> io::Result<()> + Send + Sync + 'static) -> Self {
        self.on_write = Some(Box::new(hook));
        self
    }

    /// How many times a folder was listed.
    pub fn lists(&self) -> usize {
        self.lists.load(Ordering::Relaxed)
    }

    pub fn read_only(mut self) -> Self {
        self.writable = false;
        self
    }

    pub fn without_rename(mut self) -> Self {
        self.renames = false;
        self
    }

    fn lock(&self) -> MutexGuard<'_, FakeState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn add(&self, parent: &str, name: &str, kind: Kind, data: Vec<u8>) -> String {
        let mut s = self.lock();
        s.next += 1;
        let id = format!("o{}", s.next);
        let seq = s.next;
        let modified = Some(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000 + seq));
        s.objects.insert(id.clone(), FakeObject { parent: parent.into(), name: name.into(), kind, data, modified, seq });
        id
    }

    /// Adds a storage under the device (no checks; for setting up tests).
    pub fn add_storage(&self, name: &str) -> String {
        self.add(ROOT, name, Kind::Storage, Vec::new())
    }

    /// Adds a folder (no checks: duplicates allowed).
    pub fn add_dir(&self, parent: &str, name: &str) -> String {
        self.add(parent, name, Kind::Folder, Vec::new())
    }

    /// Adds a file (no checks: duplicates allowed).
    pub fn add_file(&self, parent: &str, name: &str, data: &[u8]) -> String {
        self.add(parent, name, Kind::File, data.to_vec())
    }

    /// Removes an object and what's under it behind the [`DeviceFs`]'s back.
    pub fn remove(&self, id: &str) {
        let mut s = self.lock();
        let mut gone = vec![id.to_string()];
        while let Some(id) = gone.pop() {
            s.objects.remove(&id);
            gone.extend(s.objects.iter().filter(|(_, o)| o.parent == id).map(|(k, _)| k.clone()));
        }
    }

    /// A file's contents; `None` if there's no such file.
    pub fn data(&self, id: &str) -> Option<Vec<u8>> {
        self.lock().objects.get(id).filter(|o| o.kind == Kind::File).map(|o| o.data.clone())
    }

    /// The number of objects (not counting the device).
    pub fn len(&self) -> usize {
        self.lock().objects.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn item(id: &str, o: &FakeObject) -> Item {
        Item { object_id: id.into(), name: o.name.clone(), kind: o.kind, size: o.data.len() as u64, modified: o.modified }
    }

    fn check_write(&self) -> io::Result<()> {
        if self.writable {
            Ok(())
        } else {
            Err(io::Error::new(io::ErrorKind::PermissionDenied, "The device is read-only"))
        }
    }

    /// `parent` must be the device (for storages) or a storage or folder.
    fn check_parent(s: &FakeState, parent: &str) -> io::Result<()> {
        match s.objects.get(parent) {
            Some(o) if o.kind != Kind::File => Ok(()),
            _ => Err(io::Error::new(io::ErrorKind::NotFound, format!("No folder {parent}"))),
        }
    }
}

impl MtpDevice for FakeDevice {
    fn writable(&self) -> bool {
        self.writable
    }

    fn list(&self, parent: &str) -> io::Result<Vec<Item>> {
        self.lists.fetch_add(1, Ordering::Relaxed);
        let s = self.lock();
        if parent != ROOT && !s.objects.contains_key(parent) {
            return Err(io::Error::new(io::ErrorKind::NotFound, format!("No object {parent}")));
        }
        let mut items: Vec<(&u64, Item)> =
            s.objects.iter().filter(|(_, o)| o.parent == parent).map(|(id, o)| (&o.seq, Self::item(id, o))).collect();
        items.sort_by_key(|(seq, _)| **seq);
        Ok(items.into_iter().map(|(_, it)| it).collect())
    }

    fn stat(&self, object_id: &str) -> io::Result<Item> {
        if object_id == ROOT {
            return Ok(Item { object_id: ROOT.into(), name: String::new(), kind: Kind::Folder, size: 0, modified: None });
        }
        let s = self.lock();
        let o = s.objects.get(object_id).ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "No such object"))?;
        Ok(Self::item(object_id, o))
    }

    fn open(&self, object_id: &str) -> io::Result<Box<dyn Read + Send>> {
        let data = self.data(object_id).ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "No such file"))?;
        Ok(Box::new(io::Cursor::new(data)))
    }

    fn create_file(&self, parent: &str, name: &str, size: u64, data: &mut dyn Read) -> io::Result<String> {
        self.check_write()?;
        Self::check_parent(&self.lock(), parent)?;
        if parent == ROOT {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, "Files go into a storage"));
        }
        let mut bytes = Vec::new();
        let mut chunk = vec![0u8; FAKE_CHUNK];
        loop {
            let n = match data.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            };
            bytes.extend_from_slice(&chunk[..n]);
            if bytes.len() as u64 > size {
                break;
            }
            if let Some(hook) = &self.on_write {
                hook(name, bytes.len() as u64)?;
            }
        }
        if bytes.len() as u64 != size {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "The data doesn't match the size given"));
        }
        Ok(self.add(parent, name, Kind::File, bytes))
    }

    fn make_dir(&self, parent: &str, name: &str) -> io::Result<String> {
        self.check_write()?;
        Self::check_parent(&self.lock(), parent)?;
        if parent == ROOT {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, "Folders go into a storage"));
        }
        Ok(self.add(parent, name, Kind::Folder, Vec::new()))
    }

    fn delete(&self, object_id: &str, recursive: bool) -> io::Result<()> {
        self.check_write()?;
        {
            let s = self.lock();
            let o = s.objects.get(object_id).ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "No such object"))?;
            if o.kind == Kind::Storage {
                return Err(io::Error::new(io::ErrorKind::PermissionDenied, "A storage can't be deleted"));
            }
            if !recursive && s.objects.values().any(|c| c.parent == object_id) {
                return Err(io::Error::new(io::ErrorKind::DirectoryNotEmpty, "The folder isn't empty"));
            }
        }
        self.remove(object_id);
        Ok(())
    }

    fn can_rename(&self, object_id: &str) -> bool {
        self.writable && self.renames && self.lock().objects.get(object_id).is_some_and(|o| o.kind != Kind::Storage)
    }

    fn rename(&self, object_id: &str, name: &str) -> io::Result<()> {
        self.check_write()?;
        if !self.can_rename(object_id) {
            return Err(io::Error::new(io::ErrorKind::Unsupported, "The device can't rename this"));
        }
        let mut s = self.lock();
        let o = s.objects.get_mut(object_id).ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "No such object"))?;
        o.name = name.into();
        Ok(())
    }

    fn space(&self, storage_id: &str) -> io::Result<Option<(u64, u64)>> {
        let s = self.lock();
        match s.objects.get(storage_id) {
            Some(o) if o.kind == Kind::Storage => {
                let used: u64 = s.objects.values().map(|o| o.data.len() as u64).sum();
                let total = 1 << 30;
                Ok(Some((total - used.min(total), total)))
            }
            _ => Err(io::Error::new(io::ErrorKind::NotFound, "No such storage")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A device with storage `Phone` holding `DCIM/Camera/a.jpg` and `b.txt`.
    fn setup() -> (Arc<FakeDevice>, DeviceFs, [String; 4]) {
        let dev = Arc::new(FakeDevice::new());
        let storage = dev.add_storage("Phone");
        let dcim = dev.add_dir(&storage, "DCIM");
        let camera = dev.add_dir(&dcim, "Camera");
        let a = dev.add_file(&camera, "a.jpg", b"jpeg");
        dev.add_file(&storage, "b.txt", b"text");
        let fs = DeviceFs::new(dev.clone());
        (dev, fs, [storage, dcim, camera, a])
    }

    fn read_all(fs: &DeviceFs, path: &str) -> Vec<u8> {
        let mut out = Vec::new();
        fs.open(path).unwrap().read_to_end(&mut out).unwrap();
        out
    }

    fn names(items: &[Item]) -> Vec<&str> {
        items.iter().map(|i| i.name.as_str()).collect()
    }

    #[test]
    fn path_parts() {
        assert_eq!(parts("").unwrap(), Vec::<&str>::new());
        assert_eq!(parts("\\Phone/DCIM\\\\Camera\\").unwrap(), ["Phone", "DCIM", "Camera"]);
        assert!(parts("Phone/../x").is_err());
        assert_eq!(child_of("Phone/DCIM/Camera", "Phone"), Some("DCIM"));
        assert_eq!(child_of("Phone/DCIM", ""), Some("Phone"));
        assert_eq!(child_of("Phone2/DCIM", "Phone"), None);
        assert_eq!(child_of("Phone", "Phone"), None);
    }

    #[test]
    fn lists_and_resolves() {
        let (_dev, fs, [storage, dcim, camera, a]) = setup();
        let roots = fs.list("").unwrap();
        assert_eq!(names(&roots), ["Phone"]);
        assert_eq!(roots[0].kind, Kind::Storage);
        assert_eq!(names(&fs.list("Phone").unwrap()), ["DCIM", "b.txt"]);
        assert_eq!(fs.resolve("").unwrap(), ROOT);
        assert_eq!(fs.resolve("Phone").unwrap(), storage);
        assert_eq!(fs.resolve("Phone\\DCIM").unwrap(), dcim);
        assert_eq!(fs.resolve("Phone/DCIM/Camera").unwrap(), camera);
        assert_eq!(fs.resolve("Phone/DCIM/Camera/a.jpg").unwrap(), a);
        // Case differences are found when there's no exact match.
        assert_eq!(fs.resolve("phone/dcim/camera/A.JPG").unwrap(), a);
        assert_eq!(fs.resolve("Phone/nope").unwrap_err().kind(), io::ErrorKind::NotFound);
        let st = fs.stat("Phone/DCIM/Camera/a.jpg").unwrap();
        assert_eq!((st.kind, st.size, st.is_dir()), (Kind::File, 4, false));
        assert!(fs.stat("").unwrap().is_dir());
        assert_eq!(read_all(&fs, "Phone/DCIM/Camera/a.jpg"), b"jpeg");
        assert_eq!(fs.space("Phone/DCIM").unwrap(), Some(((1 << 30) - 8, 1 << 30)));
        assert_eq!(fs.space("").unwrap(), None);
    }

    #[test]
    fn duplicate_names_first_wins() {
        let (dev, fs, [storage, ..]) = setup();
        let first = dev.add_file(&storage, "dup.txt", b"1");
        dev.add_file(&storage, "dup.txt", b"2");
        assert_eq!(fs.list("Phone").unwrap().len(), 4);
        assert_eq!(fs.resolve("Phone/dup.txt").unwrap(), first);
        assert_eq!(read_all(&fs, "Phone/dup.txt"), b"1");
    }

    #[test]
    fn stale_cache_is_refreshed() {
        let (dev, fs, [storage, _, camera, a]) = setup();
        assert_eq!(fs.resolve("Phone/DCIM/Camera/a.jpg").unwrap(), a);
        // Replaced behind our back: same name, new id.
        dev.remove(&a);
        let new = dev.add_file(&camera, "a.jpg", b"new");
        assert_eq!(read_all(&fs, "Phone/DCIM/Camera/a.jpg"), b"new");
        assert_eq!(fs.resolve("Phone/DCIM/Camera/a.jpg").unwrap(), new);
        // A whole folder replaced: listing the parent drops the old subtree.
        let dcim = fs.resolve("Phone/DCIM").unwrap();
        dev.remove(&dcim);
        let dcim2 = dev.add_dir(&storage, "DCIM");
        assert_eq!(fs.list("Phone").unwrap().len(), 2);
        assert_eq!(fs.resolve("Phone/DCIM").unwrap(), dcim2);
        assert_eq!(fs.resolve("Phone/DCIM/Camera").unwrap_err().kind(), io::ErrorKind::NotFound);
        // Gone for good: an error, not a wrong object.
        dev.remove(&dcim2);
        assert!(fs.list("Phone/DCIM").is_err());
        // `forget` makes the next call relist.
        let dcim3 = dev.add_dir(&storage, "DCIM");
        fs.forget("Phone");
        assert_eq!(fs.resolve("Phone/DCIM").unwrap(), dcim3);
    }

    #[test]
    fn writes_keep_the_cache() {
        let (dev, fs, _) = setup();
        let id = fs.make_dir("Phone/DCIM", "New").unwrap();
        assert_eq!(fs.resolve("Phone/DCIM/New").unwrap(), id);
        assert_eq!(fs.make_dir("Phone/DCIM", "New").unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        let data = b"hello world";
        let f = fs.create_file("Phone/DCIM/New", "x.txt", data.len() as u64, &mut &data[..]).unwrap();
        assert_eq!(dev.data(&f).unwrap(), data);
        assert_eq!(fs.resolve("Phone/DCIM/New/x.txt").unwrap(), f);
        let err = fs.create_file("Phone/DCIM/New", "x.txt", 1, &mut &b"x"[..]).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
        // Wrong size: nothing created.
        let n = dev.len();
        assert!(fs.create_file("Phone/DCIM/New", "y.txt", 3, &mut &b"toolong"[..]).is_err());
        assert!(fs.create_file("Phone/DCIM/New", "y.txt", 30, &mut &b"short"[..]).is_err());
        assert_eq!(dev.len(), n);
        assert!(fs.make_dir("Phone", "a/b").is_err());
        assert!(fs.make_dir("", "Storage").is_err());

        // Rename keeps the id; the old path is gone, the new one cached.
        assert!(fs.can_rename("Phone/DCIM/New/x.txt"));
        assert!(!fs.can_rename("Phone"));
        fs.rename("Phone/DCIM/New/x.txt", "y.txt").unwrap();
        assert_eq!(fs.resolve("Phone/DCIM/New/y.txt").unwrap(), f);
        assert_eq!(fs.resolve("Phone/DCIM/New/x.txt").unwrap_err().kind(), io::ErrorKind::NotFound);
        fs.make_dir("Phone/DCIM/New", "z").unwrap();
        assert_eq!(fs.rename("Phone/DCIM/New/y.txt", "z").unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        fs.rename("Phone/DCIM/New/y.txt", "Y.TXT").unwrap();
        assert_eq!(names(&fs.list("Phone/DCIM/New").unwrap()), ["Y.TXT", "z"]);
        // A renamed folder's cached subtree is dropped and relisted on use.
        fs.rename("Phone/DCIM/New", "Old").unwrap();
        assert_eq!(fs.resolve("Phone/DCIM/Old/Y.TXT").unwrap(), f);
        assert!(fs.resolve("Phone/DCIM/New/Y.TXT").is_err());

        // Delete: a folder with contents only recursively.
        let kind = fs.delete("Phone/DCIM/Old", false).unwrap_err().kind();
        assert_eq!(kind, io::ErrorKind::DirectoryNotEmpty);
        fs.delete("Phone/DCIM/Old", true).unwrap();
        assert!(dev.data(&f).is_none());
        assert!(fs.resolve("Phone/DCIM/Old").is_err());
        assert_eq!(names(&fs.list("Phone/DCIM").unwrap()), ["Camera"]);
        assert!(fs.delete("Phone", true).is_err());
    }

    #[test]
    fn a_fresh_listing_is_trusted() {
        let (dev, fs, [_, _, camera, _]) = setup();
        fs.list("Phone/DCIM/Camera").unwrap();
        let before = dev.lists();
        // Many new files: no listing per file (names checked in the cache).
        for n in 0..20 {
            let name = format!("{n}.jpg");
            assert_eq!(fs.stat(&format!("Phone/DCIM/Camera/{name}")).unwrap_err().kind(), io::ErrorKind::NotFound);
            fs.create_file("Phone/DCIM/Camera", &name, 1, &mut &b"x"[..]).unwrap();
        }
        // Into a new folder too; a case-only difference is still a clash.
        fs.make_dir("Phone/DCIM/Camera", "Sub").unwrap();
        fs.create_file("Phone/DCIM/Camera/Sub", "s.txt", 1, &mut &b"s"[..]).unwrap();
        let err = fs.create_file("Phone/DCIM/Camera", "A.JPG", 1, &mut &b"x"[..]).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
        // Deleting keeps the folder trusted.
        fs.delete("Phone/DCIM/Camera/0.jpg", false).unwrap();
        assert!(fs.stat("Phone/DCIM/Camera/0.jpg").is_err());
        assert_eq!(dev.lists(), before);

        // Something added behind our back is seen once the trust ran out,
        // or after `forget` (F5).
        dev.add_file(&camera, "new.jpg", b"n");
        assert!(fs.stat("Phone/DCIM/Camera/new.jpg").is_err());
        fs.forget("Phone/DCIM/Camera/new.jpg");
        assert!(fs.stat("Phone/DCIM/Camera/new.jpg").is_ok());
        assert_eq!(dev.lists(), before + 1);
        fs.completes().insert("Phone/DCIM/Camera".into(), Instant::now() - LISTING_TRUSTED);
        dev.add_file(&camera, "later.jpg", b"l");
        assert!(fs.stat("Phone/DCIM/Camera/later.jpg").is_ok());
    }

    #[test]
    fn write_hook_failure_leaves_no_file() {
        let dev = FakeDevice::new().on_write(|name, n| match name == "big" && n > FAKE_CHUNK as u64 {
            true => Err(io::Error::other("unplugged")),
            false => Ok(()),
        });
        let dev = Arc::new(dev);
        let s = dev.add_storage("S");
        let fs = DeviceFs::new(dev.clone());
        let data = vec![7u8; FAKE_CHUNK * 3];
        assert!(fs.create_file("S", "big", data.len() as u64, &mut &data[..]).is_err());
        assert!(fs.stat("S/big").is_err());
        assert_eq!(dev.list(&s).unwrap().len(), 0);
        fs.create_file("S", "small", data.len() as u64, &mut &data[..]).unwrap();
        assert_eq!(fs.stat("S/small").unwrap().size, data.len() as u64);
    }

    #[test]
    fn read_only_and_no_rename() {
        let dev = Arc::new(FakeDevice::new().read_only());
        let s = dev.add_storage("Card");
        dev.add_file(&s, "a", b"a");
        let fs = DeviceFs::new(dev.clone());
        assert!(!fs.writable());
        assert_eq!(fs.make_dir("Card", "x").unwrap_err().kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(fs.delete("Card/a", false).unwrap_err().kind(), io::ErrorKind::PermissionDenied);
        assert!(!fs.can_rename("Card/a"));

        let dev = Arc::new(FakeDevice::new().without_rename());
        let s = dev.add_storage("Card");
        dev.add_file(&s, "a", b"a");
        let fs = DeviceFs::new(dev);
        assert!(!fs.can_rename("Card/a"));
        assert_eq!(fs.rename("Card/a", "b").unwrap_err().kind(), io::ErrorKind::Unsupported);
        assert!(fs.resolve("Card/a").is_ok());
    }

    /// Doesn't fail with no device connected (then it's empty); a device
    /// that is connected must at least have an id.
    #[test]
    fn devices_does_not_fail() {
        for d in devices() {
            assert!(!d.id.is_empty());
        }
    }

    /// Lists the storages and their top folders of every connected device,
    /// opened read-only. Run by hand: `cargo test -p rc-platform
    /// real_devices -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn real_devices_read_only() {
        for d in devices() {
            println!("{} | {} | {} | {}", d.friendly_name, d.manufacturer, d.description, d.id);
            let fs = match open(&d.id, false) {
                Ok(dev) => DeviceFs::new(dev),
                Err(e) => {
                    println!("  open failed: {e}");
                    continue;
                }
            };
            assert!(!fs.writable());
            for storage in fs.list("").unwrap() {
                println!("  [{}] {} space {:?}", storage.object_id, storage.name, fs.space(&storage.name).ok().flatten());
                for item in fs.list(&storage.name).unwrap().iter().take(30) {
                    println!("    {:?} {} {} {:?}", item.kind, item.name, item.size, item.modified);
                }
            }
        }
    }
}

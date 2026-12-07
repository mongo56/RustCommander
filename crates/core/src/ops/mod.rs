//! File operations (copy, move, delete) as blocking jobs meant to run on a
//! worker thread. The UI talks to a running job through [`JobHandle`] and
//! receives [`JobEvent`]s through a callback.
//!
//! Zip archives can be a destination or source too: every change to one
//! (copy/move in, delete, new folder, rename, move out) is a single rewrite
//! of the archive (`zip_edit`), done after all conflicts are answered, so a
//! cancelled or failed job leaves the archive as it was.
//!
//! Servers (`remote`) are written through their [`Vfs`] directly: uploads
//! file by file (conflicts asked as they come), deletes deepest first;
//! copies out of them are extracts like from an archive. Between servers
//! (or folders of one) each file is downloaded to a temp file, uploaded and
//! deleted; a move on one server is a rename.
//!
//! Phones (`mtp:`) are written like servers (`phone`): files are created
//! one by one (conflicts asked as they come), deletes go deepest first, a
//! move within a folder is a rename; copies off them are extracts. Only
//! inside a storage, and nothing goes from a phone into an archive
//! (`phone_refusal` says what is refused).

use crate::entry::Entry;
use crate::remote;
use crate::vfs::{self, LocalFs, Vfs};
use crate::zip_edit::{Edits, Rewrite};
use chrono::{DateTime, Local};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant, SystemTime};

mod archive;
#[cfg(windows)]
pub mod elevated;
mod local;
mod phone;
mod server;
mod virtual_paste;

use archive::*;
use local::*;
use phone::*;
use server::*;

const BUFFER_SIZE: usize = 1024 * 1024;
const REPORT_INTERVAL: Duration = Duration::from_millis(50);
const READONLY: &str = "Only zip, 7z, tar and gz archives can be changed (not rar or ones inside those)";

/// One top-level source and where it should end up (full path, not folder).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Transfer {
    pub src: PathBuf,
    pub dst: PathBuf,
}

#[derive(Debug, Clone)]
pub enum Job {
    Copy(Vec<Transfer>),
    Move(Vec<Transfer>),
    /// Paths inside an archive are always deleted permanently.
    Delete { paths: Vec<PathBuf>, to_trash: bool },
    /// Creates a folder (with its parents). Local folders are made by the
    /// UI directly; this is for folders inside archives (and local ones as
    /// administrator, `elevated`).
    MakeDir(PathBuf),
    /// Renames inside an archive, or a local item as administrator (`to` is
    /// the full new path).
    Rename { from: PathBuf, to: PathBuf },
    /// Packs `sources` into the archive `archive` (created if missing, else
    /// added to). With a `password` the archive must be a new zip or 7z: its
    /// files are encrypted with it (AES-256; a 7z's names too).
    Pack { sources: Vec<PathBuf>, archive: PathBuf, password: Option<Secret> },
    /// Unpacks each archive's contents into the folder `target`.
    Unpack { archives: Vec<PathBuf>, target: PathBuf },
    /// Puts the edited temp copy `src` back into its archive as the file `dst`
    /// (F4 inside an archive), replacing it without asking, but only if
    /// that file is still as `expect` says (see [`entry_stamp`]); otherwise
    /// it changed in the archive meanwhile and nothing is overwritten.
    Update { src: PathBuf, dst: PathBuf, expect: Stamp },
    /// Cuts the local file `src` into parts of `part_size` bytes in the folder
    /// `target` (`name.001`, ... and `name.crc`, see [`crate::split`]).
    Split { src: PathBuf, target: PathBuf, part_size: u64 },
    /// Joins the parts `x.001`, `x.002`, ... (`first` is the first) into the file `x`
    /// in the folder `target`, checking `x.crc` if it exists.
    Combine { first: PathBuf, target: PathBuf },
    /// Changes attributes and dates of local `paths` (and, with `recursive`,
    /// of everything inside the folders; links are not followed).
    SetAttrib { paths: Vec<PathBuf>, change: crate::attrib::Change, recursive: bool },
    /// Copies the virtual files on the clipboard (files without a path
    /// here, e.g. copied in a remote desktop session) into the local folder
    /// `target`; with `drop` those of that drop onto our window instead
    /// (`rc_platform::VirtualDrop::id`, taken by the job).
    PasteVirtual { target: PathBuf, drop: Option<u64> },
}

/// A password, shown as `***` in `Debug` output.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(pub String);

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("***")
    }
}

/// Why [`Job::Pack`] can't encrypt `archive` with `password`: the password
/// is empty, the archive can't be encrypted (only zip and 7z can), or it
/// exists already (only a new archive gets a password; files added to an
/// existing one would sit next to unencrypted ones).
pub fn pack_password_problem(archive: &Path, password: &Secret) -> Option<&'static str> {
    match archive.file_name().and_then(vfs::pack_encryptable) {
        _ if password.0.is_empty() => Some("The password is empty"),
        Some(true) if archive_exists(archive) => {
            Some("Files can't be added to an existing archive with a password: pack into a new one")
        }
        Some(true) => None,
        _ => Some(vfs::NO_ENCRYPTION),
    }
}

/// Size and date of a file inside an archive (`None`: there's no such
/// file), to tell whether it changed.
pub type Stamp = Option<(u64, Option<DateTime<Local>>)>;

/// The [`Stamp`] of `path` inside an archive, as it is now.
pub fn entry_stamp(path: &Path) -> io::Result<Stamp> {
    Ok(stamp_of(vfs::open(path)?.stat(path)?))
}

fn stamp_of(entry: Option<Entry>) -> Stamp {
    entry.filter(|e| !e.is_dir()).map(|e| (e.size, e.modified))
}

impl Job {
    /// Past-tense verb for summaries: "Copied", "Moved", ...
    pub fn done_verb(&self) -> &'static str {
        match self {
            Job::Copy(_) => "Copied",
            Job::Move(_) => "Moved",
            Job::Delete { to_trash: true, .. } => "Recycled",
            Job::Delete { .. } => "Deleted",
            Job::MakeDir(_) => "Created",
            Job::Rename { .. } => "Renamed",
            Job::Pack { .. } => "Packed",
            Job::Unpack { .. } => "Unpacked",
            Job::Update { .. } => "Updated",
            Job::Split { .. } => "Split",
            Job::Combine { .. } => "Combined",
            Job::SetAttrib { .. } => "Changed",
            Job::PasteVirtual { drop: Some(_), .. } => "Copied",
            Job::PasteVirtual { .. } => "Pasted",
        }
    }

    pub fn verb(&self) -> &'static str {
        match self {
            Job::Copy(_) => "Copying",
            Job::Move(_) => "Moving",
            Job::Delete { to_trash: true, .. } => "Recycling",
            Job::Delete { .. } => "Deleting",
            Job::MakeDir(_) => "Creating",
            Job::Rename { .. } => "Renaming",
            Job::Pack { .. } => "Packing",
            Job::Unpack { .. } => "Unpacking",
            Job::Update { .. } => "Updating",
            Job::Split { .. } => "Splitting",
            Job::Combine { .. } => "Combining",
            Job::SetAttrib { .. } => "Changing",
            Job::PasteVirtual { drop: Some(_), .. } => "Copying",
            Job::PasteVirtual { .. } => "Pasting",
        }
    }
}

/// Shared pause/cancel flags, checked between file chunks.
#[derive(Debug, Default)]
pub struct Control {
    cancel: AtomicBool,
    pause: AtomicBool,
}

impl Control {
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    pub fn set_paused(&self, paused: bool) {
        self.pause.store(paused, Ordering::Relaxed);
    }

    pub fn is_paused(&self) -> bool {
        self.pause.load(Ordering::Relaxed)
    }

    /// Blocks while paused. Returns false if the job should stop.
    fn checkpoint(&self) -> bool {
        while self.is_paused() && !self.is_cancelled() {
            std::thread::sleep(Duration::from_millis(50));
        }
        !self.is_cancelled()
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Progress {
    pub total_bytes: u64,
    pub done_bytes: u64,
    pub total_items: u64,
    pub done_items: u64,
    pub current: Option<PathBuf>,
}

impl Progress {
    pub fn fraction(&self) -> f32 {
        if self.total_bytes > 0 {
            (self.done_bytes as f64 / self.total_bytes as f64).min(1.0) as f32
        } else if self.total_items > 0 {
            (self.done_items as f64 / self.total_items as f64).min(1.0) as f32
        } else {
            0.0
        }
    }
}

/// A file already exists at the destination.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Conflict {
    pub src: PathBuf,
    pub dst: PathBuf,
    pub src_size: u64,
    pub dst_size: u64,
    pub src_modified: Option<DateTime<Local>>,
    pub dst_modified: Option<DateTime<Local>>,
    /// The existing file can be finished instead of replaced
    /// ([`Resolution::Resume`]): a download from or an upload to a server,
    /// and the existing file is smaller.
    pub resumable: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Resolution {
    Overwrite,
    OverwriteAll,
    /// Overwrite this and all later conflicts where the target is older.
    OverwriteOlder,
    Skip,
    SkipAll,
    /// Keep the existing (smaller) file and transfer only the rest of the
    /// new one onto its end. Only when the conflict is `resumable`; the
    /// result must end up as long as the new file, else it's an error.
    Resume,
    /// Resume this and all later resumable conflicts (the others are asked).
    ResumeAll,
    Cancel,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Outcome {
    pub done_items: u64,
    pub done_bytes: u64,
    pub skipped: u64,
    pub errors: Vec<(PathBuf, String)>,
    /// The paths of `errors` that were "access denied" (they may work with
    /// administrator rights: [`elevated::restrict`]).
    #[serde(default)]
    pub denied: Vec<PathBuf>,
    pub cancelled: bool,
    /// How to undo what the job did (Ctrl+Z): local renames, same-volume
    /// moves, copies to free places and recycling, of the items that
    /// completed. `None` when nothing can be undone, or the job overwrote
    /// anything (what was overwritten is gone). Not sent by the
    /// administrator helper (`elevated`).
    #[serde(skip)]
    pub undo: Option<crate::undo::UndoStep>,
}

#[derive(Debug, Clone)]
pub enum JobEvent {
    Progress(Progress),
    Conflict(Conflict),
    Finished(Outcome),
}

pub trait Reporter {
    fn progress(&mut self, progress: &Progress);
    /// Called on the worker thread; may block waiting for the user.
    fn conflict(&mut self, conflict: Conflict) -> Resolution;
}

// ---- planning -------------------------------------------------------------

/// Works out where each source goes, Total Commander style:
/// - target is an existing folder, ends with a separator, or there are
///   several sources: copy *into* it, keeping names;
/// - otherwise (single source): `target` is the new full path (copy+rename).
pub fn plan_transfer(sources: &[PathBuf], target: &Path) -> Result<Vec<Transfer>, String> {
    if sources.is_empty() {
        return Err("Nothing selected".into());
    }
    let ends_with_sep = target
        .as_os_str()
        .to_string_lossy()
        .ends_with(['/', '\\']);
    let into_dir = sources.len() > 1 || ends_with_sep || target.is_dir() || is_archive_dir(target);

    let mut transfers = Vec::with_capacity(sources.len());
    for src in sources {
        let name = src
            .file_name()
            .ok_or_else(|| format!("Invalid source: {}", src.display()))?;
        let dst = if into_dir { target.join(name) } else { target.to_path_buf() };

        // Names on phones match in any case (see `rc_platform::mtp::DeviceFs`).
        let on_phone = |p: &Path| crate::mtp::normalize(p).map(|n| PathBuf::from(n.to_string_lossy().to_lowercase()));
        let (src_n, dst_n) = match (on_phone(src), on_phone(&dst)) {
            (Some(a), Some(b)) => (a, b),
            _ => (normalize_entry(src), normalize_entry(&dst)),
        };
        if src_n == dst_n {
            return Err(format!("Cannot copy '{}' onto itself", name.to_string_lossy()));
        }
        let into_itself = match (remote::split(src), remote::split(&dst)) {
            // On a server only a folder can have something inside it.
            (Some((a, from)), Some((b, to))) => {
                a.eq_ignore_ascii_case(&b) && to.strip_prefix(from.as_str()).is_some_and(|rest| rest.starts_with('/'))
            }
            // The same on a phone.
            _ if crate::mtp::is_mtp(src) => dst_n.starts_with(&src_n),
            _ => !is_link(src) && src.is_dir() && dst_n.starts_with(&src_n),
        };
        if into_itself {
            return Err(format!(
                "Cannot copy folder '{}' into itself",
                name.to_string_lossy()
            ));
        }
        transfers.push(Transfer { src: src.clone(), dst });
    }
    Ok(transfers)
}

/// Why `job` can't be done for a phone (`mtp:`) path in it: that path and
/// the reason; `None` if it can. Copying and moving onto, off and on phones
/// (not from one into an archive), deleting, new folders and renaming work
/// inside a storage; the device list, devices and storages themselves stay
/// as they are (a storage can be copied off), and nothing else changes or
/// reads a phone.
fn phone_refusal(job: &Job) -> Option<(&Path, &'static str)> {
    use crate::mtp::{in_storage, is_mtp, is_storage, INTO_STORAGE, NO_WRITES, STORAGE_FIXED};
    const WHOLE: &str = "Can't copy a whole device: open it and select its folders or files";
    const INTO_ARCHIVE: &str = "Can't copy from a phone into an archive: copy to a local folder first";
    let on = |p: &PathBuf| is_mtp(p);
    let fixed = |p: &&PathBuf| is_mtp(p) && !in_storage(p);
    fn first(paths: &[PathBuf]) -> Option<(&Path, &'static str)> {
        paths.iter().find(|p| is_mtp(p)).map(|p| (p.as_path(), NO_WRITES))
    }
    match job {
        Job::Copy(ts) | Job::Move(ts) => ts.iter().find_map(|t| {
            let (src, dst) = (t.src.as_path(), t.dst.as_path());
            if is_mtp(src) && !in_storage(src) && !is_storage(src) {
                Some((src, WHOLE))
            } else if is_storage(src) && matches!(job, Job::Move(_)) {
                Some((src, STORAGE_FIXED))
            } else if is_mtp(dst) && !in_storage(dst) {
                Some((dst, INTO_STORAGE))
            } else if is_mtp(src) && !is_mtp(dst) && vfs::split_archive(dst).is_some() {
                Some((src, INTO_ARCHIVE))
            } else {
                None
            }
        }),
        Job::Delete { paths, .. } => paths.iter().find(fixed).map(|p| (p.as_path(), STORAGE_FIXED)),
        Job::MakeDir(path) => Some(path).filter(fixed).map(|p| (p.as_path(), INTO_STORAGE)),
        Job::Rename { from, to } => [from, to].into_iter().find(fixed).map(|p| (p.as_path(), STORAGE_FIXED)),
        Job::SetAttrib { paths, .. } => first(paths),
        Job::Pack { sources, archive, .. } => first(std::slice::from_ref(archive)).or_else(|| first(sources)),
        Job::Unpack { archives, target } => first(std::slice::from_ref(target)).or_else(|| first(archives)),
        Job::Update { src, dst, .. } => [src, dst].into_iter().find(|p| on(p)).map(|p| (p.as_path(), NO_WRITES)),
        Job::Split { src, target, .. } | Job::Combine { first: src, target } => {
            [src, target].into_iter().find(|p| on(p)).map(|p| (p.as_path(), NO_WRITES))
        }
        Job::PasteVirtual { target, .. } => first(std::slice::from_ref(target)),
    }
}

/// An archive (its root) or a folder inside one.
fn is_archive_dir(path: &Path) -> bool {
    vfs::in_archive(path) && vfs::open(path).and_then(|v| v.stat(path)).is_ok_and(|e| e.is_some_and(|e| e.is_dir()))
}

/// True if both paths refer to the same file (case-insensitive on Windows).
pub fn same_path(a: &Path, b: &Path) -> bool {
    normalize(a) == normalize(b)
}

fn is_link(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink())
}

/// Like `normalize`, but a link names itself, not its target (links are
/// copied as links, and an existing one is replaced, not written through).
fn normalize_entry(path: &Path) -> PathBuf {
    match (is_link(path), path.parent(), path.file_name()) {
        (true, Some(parent), Some(name)) if cfg!(windows) => {
            normalize(parent).join(name.to_string_lossy().to_lowercase())
        }
        (true, Some(parent), Some(name)) => normalize(parent).join(name),
        _ => normalize(path),
    }
}

/// Canonicalises the deepest existing ancestor and re-appends the rest, so
/// paths that don't exist yet can still be compared.
fn normalize(path: &Path) -> PathBuf {
    let mut rest = Vec::new();
    let mut cur = path;
    loop {
        if let Ok(canon) = fs::canonicalize(cur) {
            let mut out = canon;
            for c in rest.iter().rev() {
                out.push(c);
            }
            return out;
        }
        match (cur.parent(), cur.components().next_back()) {
            (Some(parent), Some(Component::Normal(name))) => {
                rest.push(name.to_os_string());
                cur = parent;
            }
            _ => return path.to_path_buf(),
        }
    }
}

// ---- running --------------------------------------------------------------

/// Whether recycling failed because access was denied (`E_ACCESSDENIED`,
/// or the shell copy engine's "access denied" for the source or target).
fn trash_denied(e: &trash::Error) -> bool {
    const DENIED: [u32; 3] = [0x8007_0005, 0x8027_0021, 0x8027_0022];
    matches!(e, trash::Error::Os { code, .. } if DENIED.contains(&(*code as u32)))
}

/// Handle to a job running on its own thread.
pub struct JobHandle {
    pub control: Arc<Control>,
    answers: mpsc::Sender<Resolution>,
}

impl JobHandle {
    pub fn answer(&self, resolution: Resolution) {
        let _ = self.answers.send(resolution);
    }

    pub fn cancel(&self) {
        self.control.cancel();
        // Unblock a pending conflict question, if any.
        let _ = self.answers.send(Resolution::Cancel);
    }
}

impl std::fmt::Debug for JobHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JobHandle").finish_non_exhaustive()
    }
}

/// Runs `job` on a new thread. `on_event` receives throttled progress,
/// conflicts (answer them with [`JobHandle::answer`]) and finally
/// [`JobEvent::Finished`].
pub fn spawn(job: Job, on_event: impl FnMut(JobEvent) + Send + 'static) -> JobHandle {
    spawn_with(job, false, on_event)
}

/// [`spawn`]; with `overwrite` every conflict is answered Overwrite without
/// asking (synchronising folders: the plan the user confirmed decides).
pub fn spawn_with(job: Job, overwrite: bool, on_event: impl FnMut(JobEvent) + Send + 'static) -> JobHandle {
    struct ChannelReporter<F> {
        on_event: F,
        answers: mpsc::Receiver<Resolution>,
    }
    impl<F: FnMut(JobEvent)> Reporter for ChannelReporter<F> {
        fn progress(&mut self, progress: &Progress) {
            (self.on_event)(JobEvent::Progress(progress.clone()));
        }
        fn conflict(&mut self, conflict: Conflict) -> Resolution {
            (self.on_event)(JobEvent::Conflict(conflict));
            self.answers.recv().unwrap_or(Resolution::Cancel)
        }
    }

    let control = Arc::new(Control::default());
    let (tx, rx) = mpsc::channel();
    let thread_control = control.clone();
    std::thread::spawn(move || {
        let mut reporter = ChannelReporter { on_event, answers: rx };
        let outcome = run_with(&job, overwrite, &thread_control, &mut reporter);
        (reporter.on_event)(JobEvent::Finished(outcome));
    });
    JobHandle { control, answers: tx }
}

/// Runs a job to completion on the current thread.
pub fn run(job: &Job, control: &Control, reporter: &mut dyn Reporter) -> Outcome {
    run_with(job, false, control, reporter)
}

/// [`run`]; with `overwrite` conflicts are answered Overwrite without asking.
pub fn run_with(job: &Job, overwrite: bool, control: &Control, reporter: &mut dyn Reporter) -> Outcome {
    let mut runner = Runner::new(control, reporter, overwrite);
    let mut undo = None;
    let refused = phone_refusal(job).map(|(path, why)| (path.to_path_buf(), why));

    match job {
        // What phones can't do (the UI refuses it first).
        _ if refused.is_some() => {
            if let Some((path, why)) = &refused {
                runner.fail_msg(path, *why);
            }
        }
        Job::Copy(transfers) | Job::Move(transfers) => {
            let is_move = matches!(job, Job::Move(_));
            // A move on one server is a rename: not worth walking the tree.
            let renamed = is_move && same_server(transfers);
            // From one server to another (or to another folder of the same
            // one) every byte goes down to a temp file and up again: both
            // halves count (`Runner::relayed` takes the first out again).
            // The same from a phone to a server, and onto a phone from
            // anywhere but a local folder.
            let relayed = |t: &Transfer| {
                (remote::is_remote(&t.dst) && relayed_to_server(&t.src))
                    || (crate::mtp::is_mtp(&t.dst) && vfs::is_virtual(&t.src))
            };
            let sizes: Vec<(u64, u64)> = transfers
                .iter()
                .map(|t| match (renamed || (is_move && phone_rename(t)), relayed(t)) {
                    (true, _) => (0, 1),
                    (false, true) => {
                        let (bytes, items) = measure(&t.src);
                        (bytes * 2, items)
                    }
                    (false, false) => measure(&t.src),
                })
                .collect();
            for (bytes, items) in &sizes {
                runner.progress.total_bytes += bytes;
                runner.progress.total_items += items;
            }
            runner.report(true);
            let from_server = transfers.iter().find(|t| remote::is_remote(&t.src));
            if transfers.iter().any(|t| remote::is_remote(&t.dst)) {
                match renamed {
                    true => runner.move_on_server(transfers),
                    false => runner.upload(transfers, is_move),
                }
            } else if transfers.iter().any(|t| crate::mtp::is_mtp(&t.dst)) {
                runner.copy_onto_phone(transfers, is_move);
            } else if let (Some(t), Some(_)) = (from_server, dst_archive(transfers)) {
                runner.fail_msg(&t.src, "Can't copy from a server into an archive: copy to a local folder first");
            } else if let Some(archive) = dst_archive(transfers) {
                let inside = |t: &Transfer| {
                    vfs::inner_path(&t.src).is_some_and(|(file, inner)| !inner.is_empty() && same_path(&file, &archive))
                };
                let (within, other): (Vec<Transfer>, Vec<Transfer>) = transfers.iter().cloned().partition(inside);
                let (from_archives, local): (Vec<Transfer>, Vec<Transfer>) =
                    other.into_iter().partition(|t| vfs::is_virtual(&t.src));
                if !within.is_empty() {
                    runner.relocate(&archive, &within, !is_move);
                }
                if !from_archives.is_empty() && runner.alive() {
                    runner.copy_between_archives(&archive, &from_archives, is_move);
                }
                if !local.is_empty() && runner.alive() {
                    runner.pack(&archive, &local, is_move);
                }
            } else {
                // Moved out of archives: deleted there once extracted.
                let mut extracted = Vec::new();
                // Local items renamed into place / copied to a free place (for undo).
                let mut undoable = Vec::new();
                for (t, size) in transfers.iter().zip(sizes) {
                    if !runner.alive() {
                        break;
                    }
                    if let Some(parent) = t.dst.parent() {
                        if let Err(e) = fs::create_dir_all(parent) {
                            runner.fail(parent, e);
                            continue;
                        }
                    }
                    if vfs::is_virtual(&t.src) {
                        let before = (runner.outcome.errors.len(), runner.outcome.skipped);
                        runner.extract(t);
                        if is_move && before == (runner.outcome.errors.len(), runner.outcome.skipped) {
                            extracted.push(t.src.clone());
                        }
                    } else if is_move {
                        if runner.move_item(t, size) {
                            undoable.push((t.src.clone(), t.dst.clone()));
                        }
                    } else {
                        let free = fs::symlink_metadata(&t.dst).is_err();
                        if runner.copy(&t.src, &t.dst, false) && free {
                            undoable.push((t.src.clone(), t.dst.clone()));
                        }
                    }
                }
                undo = match is_move {
                    true => crate::undo::UndoStep::moved(undoable),
                    false => crate::undo::UndoStep::copied(undoable),
                };
                if !extracted.is_empty() && runner.alive() {
                    // (Not counted again: the items are done once copied.)
                    let saved = runner.snapshot();
                    runner.delete_in_archives(&extracted);
                    runner.restore(saved);
                }
            }
        }
        Job::Delete { paths, .. } if paths.iter().any(|p| vfs::is_virtual(p)) => {
            runner.progress.total_items = paths.iter().map(|p| measure(p).1).sum();
            runner.report(true);
            if runner.delete_in_archives(paths) {
                runner.progress.done_items = runner.progress.total_items;
            }
        }
        Job::MakeDir(path) => {
            runner.progress.total_items = 1;
            runner.report(true);
            runner.make_dir(path);
        }
        Job::Rename { from, to } => {
            runner.progress.total_items = 1;
            runner.report(true);
            match vfs::split_archive(from) {
                None if remote::is_remote(from) => runner.move_on_server(&[Transfer { src: from.clone(), dst: to.clone() }]),
                None if crate::mtp::is_mtp(from) => runner.rename_on_phone(from, to),
                Some((archive, _)) => {
                    runner.relocate(&archive, &[Transfer { src: from.clone(), dst: to.clone() }], false);
                }
                None => {
                    // (`fs::rename` replaces a file: then it's not undoable.)
                    let free = fs::symlink_metadata(to).is_err() || same_path(from, to);
                    match fs::rename(from, to) {
                        Ok(()) => {
                            if free {
                                undo = crate::undo::UndoStep::renamed(from.clone(), to.clone());
                            }
                            runner.item_done(0)
                        }
                        Err(e) => {
                            runner.fail(from, e);
                        }
                    }
                }
            }
        }
        Job::Pack { sources, archive, password } => match password.as_ref().and_then(|p| pack_password_problem(archive, p)) {
            Some(problem) => {
                runner.fail_msg(archive, problem);
            }
            None => {
                runner.password = password.clone();
                let mut transfers = Vec::new();
                for src in sources {
                    match src.file_name() {
                        Some(name) => transfers.push(Transfer { src: src.clone(), dst: archive.join(name) }),
                        None => {
                            runner.fail_msg(src, "Can't pack a drive root");
                        }
                    }
                }
                for (bytes, items) in transfers.iter().map(|t| measure(&t.src)) {
                    runner.progress.total_bytes += bytes;
                    runner.progress.total_items += items;
                }
                runner.report(true);
                runner.pack(archive, &transfers, false);
            }
        },
        Job::Unpack { archives, target } => {
            let all: Vec<_> = archives.iter().map(|a| vfs::open(a).and_then(|v| v.walk(a))).collect();
            for items in all.iter().flatten() {
                runner.progress.total_bytes += items.iter().map(|e| e.size).sum::<u64>();
                runner.progress.total_items += items.len() as u64;
            }
            runner.report(true);
            for archive in archives {
                if !runner.alive() {
                    break;
                }
                if let Err(e) = fs::create_dir_all(target) {
                    runner.fail(target, e);
                    break;
                }
                runner.extract(&Transfer { src: archive.clone(), dst: target.clone() });
            }
        }
        Job::Update { src, dst, expect } => {
            let (bytes, items) = measure(src);
            runner.progress.total_bytes = bytes;
            runner.progress.total_items = items;
            runner.report(true);
            runner.update_entry(src, dst, expect);
        }
        Job::Split { src, target, part_size } => runner.split(src, target, *part_size),
        Job::PasteVirtual { target, drop } => runner.paste_virtual(target, *drop),
        Job::Combine { first, target } => runner.combine(first, target),
        Job::SetAttrib { paths, change, recursive } => {
            for path in paths {
                runner.progress.total_items += if *recursive { measure(path).1 } else { 1 };
            }
            runner.report(true);
            for path in paths {
                if !runner.alive() {
                    break;
                }
                runner.set_attrib(path, change, *recursive);
            }
        }
        Job::Delete { paths, to_trash: true } => {
            let mut recycled = Vec::new();
            runner.progress.total_items = paths.len() as u64;
            runner.report(true);
            for path in paths {
                if !runner.alive() {
                    break;
                }
                runner.progress.current = Some(path.clone());
                let from = crate::undo::unix_now();
                match trash::delete(path) {
                    Ok(()) => {
                        recycled.push(crate::undo::Recycled { path: path.clone(), from, to: crate::undo::unix_now() });
                        runner.item_done(0)
                    }
                    Err(e) => {
                        let denied = trash_denied(&e);
                        runner.fail_maybe_denied(path, e.to_string(), denied);
                    }
                }
            }
            undo = crate::undo::UndoStep::recycled(recycled);
        }
        Job::Delete { paths, to_trash: false } => {
            for path in paths {
                let (bytes, items) = measure(path);
                runner.progress.total_bytes += bytes;
                runner.progress.total_items += items;
            }
            runner.report(true);
            for path in paths {
                if !runner.alive() {
                    break;
                }
                runner.remove(path);
            }
        }
    }

    runner.progress.current = None;
    runner.report(true);
    runner.outcome.cancelled = control.is_cancelled();
    runner.outcome.done_items = runner.progress.done_items - runner.outcome.skipped.min(runner.progress.done_items);
    runner.outcome.done_bytes = runner.progress.done_bytes - runner.relayed.min(runner.progress.done_bytes);
    runner.outcome.undo = undo.filter(|_| !runner.overwrote);
    runner.outcome
}

struct Runner<'a> {
    control: &'a Control,
    reporter: &'a mut dyn Reporter,
    progress: Progress,
    outcome: Outcome,
    /// An "... all" answer that applies to every later conflict.
    sticky: Option<Resolution>,
    buffer: Vec<u8>,
    last_report: Instant,
    /// Temp copies of files from another archive, being packed into an archive:
    /// (temp path, the original), to show the original in errors and
    /// questions.
    staged: Vec<(PathBuf, PathBuf)>,
    /// Bytes of the download half of copies between servers (counted in
    /// the progress, not in the outcome).
    relayed: u64,
    /// [`Job::Pack`]'s password, taken by the one archive write it does.
    password: Option<Secret>,
    /// Some conflict was answered with Overwrite or Resume (the job can't
    /// be undone then).
    overwrote: bool,
}

impl<'a> Runner<'a> {
    fn new(control: &'a Control, reporter: &'a mut dyn Reporter, overwrite: bool) -> Self {
        Runner {
            control,
            reporter,
            progress: Progress::default(),
            outcome: Outcome::default(),
            sticky: overwrite.then_some(Resolution::OverwriteAll),
            buffer: vec![0; BUFFER_SIZE],
            last_report: Instant::now(),
            staged: Vec::new(),
            relayed: 0,
            password: None,
            overwrote: false,
        }
    }
}

impl Runner<'_> {
    fn alive(&self) -> bool {
        self.control.checkpoint()
    }

    fn report(&mut self, force: bool) {
        if force || self.last_report.elapsed() >= REPORT_INTERVAL {
            self.last_report = Instant::now();
            self.reporter.progress(&self.progress);
        }
    }

    fn item_done(&mut self, bytes: u64) {
        self.progress.done_items += 1;
        self.progress.done_bytes += bytes;
        self.report(false);
    }

    fn fail(&mut self, path: &Path, err: io::Error) -> bool {
        let denied = err.kind() == io::ErrorKind::PermissionDenied;
        self.fail_maybe_denied(path, err.to_string(), denied)
    }

    /// [`Runner::fail_msg`], noting the path in `Outcome::denied` if `denied`.
    fn fail_maybe_denied(&mut self, path: &Path, msg: String, denied: bool) -> bool {
        if denied {
            let origin = self.origin(path);
            self.outcome.denied.push(origin);
        }
        self.fail_msg(path, msg)
    }

    fn fail_msg(&mut self, path: &Path, msg: impl Into<String>) -> bool {
        let path = self.origin(path);
        self.outcome.errors.push((path, msg.into()));
        false
    }

    /// `path`, or the file in another archive it's a temp copy of.
    fn origin(&self, path: &Path) -> PathBuf {
        for (temp, original) in &self.staged {
            if let Ok(rest) = path.strip_prefix(temp) {
                return match rest.as_os_str().is_empty() {
                    true => original.clone(),
                    false => original.join(rest),
                };
            }
        }
        path.to_path_buf()
    }

    /// Asks (or applies a sticky answer). Returns Overwrite, Skip or Cancel.
    fn resolve(
        &mut self,
        src: &Path,
        src_stat: (u64, Option<SystemTime>),
        dst: &Path,
        dst_stat: (u64, Option<SystemTime>),
    ) -> Resolution {
        self.resolve_resumable(src, src_stat, dst, dst_stat, false)
    }

    /// [`Runner::resolve`] for a transfer that can resume (to or from a
    /// server): Resume is offered when `resumable` and the existing file is
    /// smaller. Returns Overwrite, Resume, Skip or Cancel.
    fn resolve_resumable(
        &mut self,
        src: &Path,
        (src_size, src_modified): (u64, Option<SystemTime>),
        dst: &Path,
        (dst_size, dst_modified): (u64, Option<SystemTime>),
        resumable: bool,
    ) -> Resolution {
        let target_older = matches!((src_modified, dst_modified), (Some(s), Some(d)) if d < s);
        let resumable = resumable && dst_size < src_size;

        let answer = match self.sticky {
            // Not resumable: asked after all.
            Some(Resolution::ResumeAll) if !resumable => None,
            other => other,
        };
        let answer = match answer {
            Some(sticky) => sticky,
            None => {
                let conflict = Conflict {
                    src: self.origin(src),
                    dst: dst.to_path_buf(),
                    src_size,
                    dst_size,
                    src_modified: src_modified.map(DateTime::from),
                    dst_modified: dst_modified.map(DateTime::from),
                    resumable,
                };
                self.reporter.conflict(conflict)
            }
        };

        match answer {
            Resolution::OverwriteAll | Resolution::SkipAll | Resolution::OverwriteOlder | Resolution::ResumeAll => {
                self.sticky = Some(answer)
            }
            _ => {}
        }
        let result = match answer {
            Resolution::Overwrite | Resolution::OverwriteAll => Resolution::Overwrite,
            Resolution::OverwriteOlder if target_older => Resolution::Overwrite,
            Resolution::Resume | Resolution::ResumeAll if resumable => Resolution::Resume,
            Resolution::Cancel => Resolution::Cancel,
            _ => Resolution::Skip,
        };
        self.overwrote |= matches!(result, Resolution::Overwrite | Resolution::Resume);
        result
    }

}

/// Size and modification time, as conflicts show them.
fn stat_of(meta: &fs::Metadata) -> (u64, Option<SystemTime>) {
    (meta.len(), meta.modified().ok())
}

#[cfg(test)]
mod tests;

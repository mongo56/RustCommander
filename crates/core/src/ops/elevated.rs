//! Jobs run with administrator rights (after "access denied"): the normal
//! process starts `rustcommander.exe --elevated-job <pipe>` through UAC
//! ([`spawn_elevated`]), sends it one job over a named pipe and turns what
//! comes back into the same [`JobEvent`]s as [`super::spawn`]. The helper
//! ([`run_helper`]) runs that one job with [`run_with`] and exits.
//!
//! Protocol: each message is a little-endian `u32` length and that many bytes
//! of JSON. Parent → helper: [`ToHelper::Job`] first, then answers to
//! conflicts and pause/cancel. Helper → parent: progress, conflicts (the
//! helper waits for the answer) and finally the outcome.
//!
//! The helper does what a non-elevated process asks with rights that
//! process lacks, so it trusts nothing it receives: only the job kinds of
//! [`ElevatedJob`] exist on the wire (no packing, attributes, user commands
//! or anything that runs a program), every path is checked
//! ([`check_path`]) by the helper itself, and message sizes are capped.
//! Who may talk to whom is checked in `rc_platform::elevation`.

use super::{run_with, Conflict, Control, Job, JobEvent, JobHandle, Outcome, Progress, Reporter, Resolution, Transfer};
use crate::vfs;
use rc_platform::elevation::{self, Helper, Pipe};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::io;
use std::path::{Component, Path, PathBuf, Prefix};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::Arc;
use std::time::Duration;

/// The command-line switch that makes `rustcommander.exe` the helper:
/// `rustcommander.exe --elevated-job <pipe name>`.
pub const HELPER_SWITCH: &str = "--elevated-job";

/// The job message (paths of a big selection). Threat for all caps: a
/// length prefix making the reader allocate gigabytes.
const MAX_JOB_MESSAGE: usize = 16 << 20;
/// Answers, pause and cancel after the job.
const MAX_CONTROL_MESSAGE: usize = 1024;
/// Progress, conflicts and the outcome.
const MAX_HELPER_MESSAGE: usize = 16 << 20;
/// Errors sent back in the outcome (the rest are counted in one line).
const MAX_ERRORS: usize = 1000;
/// How often the parent passes pause/cancel on to the helper.
const CONTROL_POLL: Duration = Duration::from_millis(50);

/// The jobs the helper runs: local copy, move, delete, new folder, rename.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ElevatedJob {
    Copy(Vec<Transfer>),
    Move(Vec<Transfer>),
    Delete { paths: Vec<PathBuf>, to_trash: bool },
    MakeDir(PathBuf),
    Rename { from: PathBuf, to: PathBuf },
}

impl ElevatedJob {
    /// `job` if it's of a kind the helper runs (`None` for the others).
    pub fn from_job(job: &Job) -> Option<ElevatedJob> {
        Some(match job {
            Job::Copy(ts) => ElevatedJob::Copy(ts.clone()),
            Job::Move(ts) => ElevatedJob::Move(ts.clone()),
            Job::Delete { paths, to_trash } => ElevatedJob::Delete { paths: paths.clone(), to_trash: *to_trash },
            Job::MakeDir(path) => ElevatedJob::MakeDir(path.clone()),
            Job::Rename { from, to } => ElevatedJob::Rename { from: from.clone(), to: to.clone() },
            _ => return None,
        })
    }

    pub fn into_job(self) -> Job {
        match self {
            ElevatedJob::Copy(ts) => Job::Copy(ts),
            ElevatedJob::Move(ts) => Job::Move(ts),
            ElevatedJob::Delete { paths, to_trash } => Job::Delete { paths, to_trash },
            ElevatedJob::MakeDir(path) => Job::MakeDir(path),
            ElevatedJob::Rename { from, to } => Job::Rename { from, to },
        }
    }

    fn paths(&self) -> Vec<&Path> {
        match self {
            ElevatedJob::Copy(ts) | ElevatedJob::Move(ts) => {
                ts.iter().flat_map(|t| [t.src.as_path(), t.dst.as_path()]).collect()
            }
            ElevatedJob::Delete { paths, .. } => paths.iter().map(PathBuf::as_path).collect(),
            ElevatedJob::MakeDir(path) => vec![path],
            ElevatedJob::Rename { from, to } => vec![from, to],
        }
    }

    /// [`check_path`] for every path: the first refused one and why.
    pub fn check(&self) -> Result<(), (PathBuf, String)> {
        for path in self.paths() {
            check_path(path).map_err(|why| (path.to_path_buf(), why))?;
        }
        Ok(())
    }
}

/// Whether the helper may use `path`: an absolute path on a local drive
/// (`C:\...`), below its root, of plain names, not in an archive or on a
/// server.
pub fn check_path(path: &Path) -> Result<(), String> {
    let mut parts = path.components();
    // Threats: UNC paths (another machine), `\\?\` paths (incl.
    // `\\?\GLOBALROOT\...`, any kernel object) and `\\.\` device paths;
    // relative paths would resolve against the helper's working folder.
    match (parts.next(), parts.next()) {
        (Some(Component::Prefix(p)), Some(Component::RootDir)) if matches!(p.kind(), Prefix::Disk(_)) => {}
        _ => return Err("Only full paths on a local drive (C:\\...) can be used as administrator".into()),
    }
    let mut named = false;
    for part in parts {
        // Threat: `..` leading somewhere the checks below didn't look at.
        let Component::Normal(name) = part else { return Err("The path contains \"..\"".into()) };
        // (Paths come from JSON: always valid Unicode.)
        let name = name.to_str().ok_or("The path is not valid Unicode")?;
        // Threats: a NUL cuts the name short in Win32 calls; wildcards could
        // be expanded by shell file operations (recycling); `:` past the drive
        // names an alternate data stream.
        if name.contains(['\0', '*', '?', '"', '<', '>', '|', ':']) || name.chars().any(char::is_control) {
            return Err("The path contains characters not allowed in names".into());
        }
        // Threat: DOS device names (CON, NUL, COM1, ...) open devices.
        if is_device_name(name) {
            return Err(format!("\"{name}\" is a device name"));
        }
        named = true;
    }
    // Threat: a slip deleting or replacing a whole drive.
    if !named {
        return Err("A drive itself can't be used as administrator".into());
    }
    // Threat: a mapped network drive is another machine's share.
    if !elevation::on_local_drive(path) {
        return Err("Only local drives (not network drives) can be used as administrator".into());
    }
    // Archives and servers go through code not meant to run elevated.
    if vfs::is_virtual(path) {
        return Err("Paths inside archives or on servers can't be used as administrator".into());
    }
    Ok(())
}

/// CON, PRN, AUX, NUL, COM0-9, LPT0-9 (also with ¹²³), CONIN$, CONOUT$,
/// with any extension and trailing spaces.
fn is_device_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or("").trim_end_matches(' ').to_ascii_uppercase();
    let numbered = |prefix: &str| {
        stem.strip_prefix(prefix)
            .is_some_and(|n| matches!(n, "0" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"))
    };
    matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$") || numbered("COM") || numbered("LPT")
}

/// Parent → helper.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
enum ToHelper {
    /// The first message, and only that one.
    Job { job: ElevatedJob, overwrite: bool },
    /// The answer to the last [`FromHelper::Conflict`].
    Answer(Resolution),
    Pause(bool),
    Cancel,
}

/// Helper → parent.
#[derive(Debug, Clone, Serialize, Deserialize)]
enum FromHelper {
    Progress(Progress),
    Conflict(Conflict),
    Finished(Outcome),
}

/// A message as sent: length, then JSON.
fn encode<T: Serialize>(msg: &T) -> io::Result<Vec<u8>> {
    let json = serde_json::to_vec(msg).map_err(io::Error::other)?;
    let len = u32::try_from(json.len()).map_err(|_| io::Error::other("message too large"))?;
    let mut bytes = Vec::with_capacity(4 + json.len());
    bytes.extend_from_slice(&len.to_le_bytes());
    bytes.extend_from_slice(&json);
    Ok(bytes)
}

/// Reads one message with `read_exact`, refusing one over `max` bytes
/// before reading it.
fn decode<T: DeserializeOwned>(mut read_exact: impl FnMut(&mut [u8]) -> io::Result<()>, max: usize) -> io::Result<T> {
    let mut len = [0; 4];
    read_exact(&mut len)?;
    let len = u32::from_le_bytes(len) as usize;
    if len > max {
        return Err(io::Error::new(io::ErrorKind::InvalidData, format!("message of {len} bytes is too large")));
    }
    let mut json = vec![0; len];
    read_exact(&mut json)?;
    serde_json::from_slice(&json).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

fn send<T: Serialize>(pipe: &Pipe, msg: &T, max: usize) -> io::Result<()> {
    let bytes = encode(msg)?;
    if bytes.len() - 4 > max {
        return Err(io::Error::other("message too large"));
    }
    pipe.write_all(&bytes)
}

fn receive<T: DeserializeOwned>(pipe: &Pipe, max: usize) -> io::Result<T> {
    decode(|buf| pipe.read_exact(buf), max)
}

/// How to start the helper.
#[derive(Debug, Clone)]
pub enum Launch {
    /// This program, through UAC ("runas"): the real thing.
    Elevated,
    /// The program `exe` (a RustCommander build) as a plain child process,
    /// without extra rights or a UAC prompt (tests).
    Plain(PathBuf),
    /// [`run_helper`] on a thread of this process (tests).
    Thread,
}

/// Runs `job` (copy, move, delete, new folder or rename of local paths)
/// with administrator rights in a helper process. Blocks while the UAC
/// prompt is up and until the helper connects: call it off the UI thread.
/// A declined prompt is an `Err` saying so. Then like [`super::spawn`]:
/// `on_event` gets progress, conflicts (answer them on the handle) and
/// finally [`JobEvent::Finished`] (without undo information).
pub fn spawn_elevated(job: Job, on_event: impl FnMut(JobEvent) + Send + 'static) -> io::Result<JobHandle> {
    spawn_helper(job, false, Launch::Elevated, on_event)
}

/// [`spawn_elevated`] without blocking (see [`start_helper`]).
pub fn start_elevated(job: Job, on_event: impl FnMut(JobEvent) + Send + 'static) -> JobHandle {
    start_helper(job, false, Launch::Elevated, on_event)
}

/// `job` again for the items that failed with "access denied" (`denied`,
/// from [`Outcome::denied`]), to run as administrator: `None` if none of
/// them belongs to the job, or the job is of a kind the helper doesn't run.
///
/// A copy is retried for exactly the denied files and folders (the rest
/// arrived). A move or delete is retried for the whole selected items the
/// denied paths are in: what was moved or deleted is gone from them, and a
/// folder left behind because something in it failed goes this time.
pub fn restrict(job: &Job, denied: &[PathBuf]) -> Option<Job> {
    let hit = |top: &Path| denied.iter().any(|d| d.starts_with(top));
    let job = match job {
        Job::Copy(ts) => {
            let mut retry: Vec<Transfer> = Vec::new();
            for d in denied {
                let sub = ts.iter().find_map(|t| {
                    if let Ok(rest) = d.strip_prefix(&t.src) {
                        Some(Transfer { src: d.clone(), dst: join(&t.dst, rest) })
                    } else {
                        let rest = d.strip_prefix(&t.dst).ok()?;
                        Some(Transfer { src: join(&t.src, rest), dst: d.clone() })
                    }
                });
                if let Some(sub) = sub {
                    if !retry.iter().any(|r| sub.src.starts_with(&r.src)) {
                        // A folder covers what was retried inside it.
                        retry.retain(|r| !r.src.starts_with(&sub.src));
                        retry.push(sub);
                    }
                }
            }
            Job::Copy(retry)
        }
        Job::Move(ts) => Job::Move(ts.iter().filter(|t| hit(&t.src) || hit(&t.dst)).cloned().collect()),
        Job::Delete { paths, to_trash } => {
            Job::Delete { paths: paths.iter().filter(|p| hit(p)).cloned().collect(), to_trash: *to_trash }
        }
        Job::MakeDir(path) if !denied.is_empty() => Job::MakeDir(path.clone()),
        Job::Rename { from, to } if !denied.is_empty() => Job::Rename { from: from.clone(), to: to.clone() },
        _ => return None,
    };
    match &job {
        Job::Copy(ts) | Job::Move(ts) if ts.is_empty() => None,
        Job::Delete { paths, .. } if paths.is_empty() => None,
        _ => Some(job),
    }
}

/// `base` + `rest` (`base` itself when `rest` is empty, no trailing `\`).
fn join(base: &Path, rest: &Path) -> PathBuf {
    match rest.as_os_str().is_empty() {
        true => base.to_path_buf(),
        false => base.join(rest),
    }
}

/// [`spawn_elevated`] with `overwrite` (see [`super::spawn_with`]) and a
/// choice of how the helper starts.
pub fn spawn_helper(
    job: Job,
    overwrite: bool,
    launch: Launch,
    on_event: impl FnMut(JobEvent) + Send + 'static,
) -> io::Result<JobHandle> {
    let pipe = start(job, overwrite, launch)?;
    let control = Arc::new(Control::default());
    let (answers, answers_rx) = mpsc::channel();
    attach(pipe, control.clone(), answers_rx, on_event);
    Ok(JobHandle { control, answers })
}

/// [`spawn_helper`] without blocking: returns the handle at once and starts
/// the helper on a thread (UAC prompt included). If it can't start (the
/// prompt was declined, say) the job finishes with that as its error.
/// Pause, cancel and answers given meanwhile take effect once it runs.
pub fn start_helper(
    job: Job,
    overwrite: bool,
    launch: Launch,
    mut on_event: impl FnMut(JobEvent) + Send + 'static,
) -> JobHandle {
    let control = Arc::new(Control::default());
    let (answers, answers_rx) = mpsc::channel();
    let thread_control = control.clone();
    std::thread::spawn(move || match start(job, overwrite, launch) {
        Ok(pipe) => attach(pipe, thread_control, answers_rx, on_event),
        Err(e) => on_event(JobEvent::Finished(Outcome {
            errors: vec![(PathBuf::new(), e.to_string())],
            cancelled: thread_control.is_cancelled(),
            ..Outcome::default()
        })),
    });
    JobHandle { control, answers }
}

/// Starts the helper and sends it the job. Blocks during the UAC prompt.
fn start(job: Job, overwrite: bool, launch: Launch) -> io::Result<Pipe> {
    let job = ElevatedJob::from_job(&job)
        .ok_or_else(|| io::Error::other("Only copy, move, delete, new folder and rename can run as administrator"))?;
    // The helper checks again; this only saves a UAC prompt for nothing.
    if let Err((path, why)) = job.check() {
        return Err(io::Error::other(format!("{}: {why}", path.display())));
    }
    let first = encode(&ToHelper::Job { job, overwrite })?;
    if first.len() - 4 > MAX_JOB_MESSAGE {
        return Err(io::Error::other("Too many items to run as administrator at once"));
    }
    let name = elevation::new_pipe_name();
    let pipe = elevation::serve(&name, || match launch {
        Launch::Elevated => elevation::run_elevated(&std::env::current_exe()?, &format!("{HELPER_SWITCH} {name}")),
        Launch::Plain(exe) => {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            let child = std::process::Command::new(exe)
                .args([HELPER_SWITCH, &name])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .creation_flags(CREATE_NO_WINDOW)
                .spawn()?;
            Ok(Helper::from_child(child))
        }
        Launch::Thread => {
            let name = name.clone();
            std::thread::spawn(move || run_helper(&name));
            Ok(Helper::in_process())
        }
    })?;
    pipe.write_all(&first)?;
    Ok(pipe)
}

/// Turns what the helper sends into `on_event` calls and passes `control`
/// and the answers on to it (two threads).
fn attach(
    pipe: Pipe,
    control: Arc<Control>,
    answers_rx: mpsc::Receiver<Resolution>,
    mut on_event: impl FnMut(JobEvent) + Send + 'static,
) {
    let pipe = Arc::new(pipe);
    let done = Arc::new(AtomicBool::new(false));

    let (reader_pipe, reader_control, reader_done) = (pipe.clone(), control.clone(), done.clone());
    std::thread::spawn(move || {
        let outcome = loop {
            match receive(&reader_pipe, MAX_HELPER_MESSAGE) {
                Ok(FromHelper::Progress(p)) => on_event(JobEvent::Progress(p)),
                Ok(FromHelper::Conflict(c)) => on_event(JobEvent::Conflict(c)),
                Ok(FromHelper::Finished(outcome)) => break outcome,
                Err(e) => {
                    break Outcome {
                        errors: vec![(PathBuf::new(), format!("The administrator helper stopped: {e}"))],
                        cancelled: reader_control.is_cancelled(),
                        ..Outcome::default()
                    }
                }
            }
        };
        reader_done.store(true, Ordering::Relaxed);
        on_event(JobEvent::Finished(outcome));
    });

    // Passes answers and the handle's pause/cancel flags on to the helper.
    let writer_control = control.clone();
    std::thread::spawn(move || {
        let (mut paused, mut cancelled, mut asking) = (false, false, true);
        while !done.load(Ordering::Relaxed) {
            let mut msgs = Vec::new();
            if asking {
                match answers_rx.recv_timeout(CONTROL_POLL) {
                    Ok(answer) => msgs.push(ToHelper::Answer(answer)),
                    Err(RecvTimeoutError::Timeout) => {}
                    // The handle is gone: nobody answers any more (like `spawn`).
                    Err(RecvTimeoutError::Disconnected) => {
                        msgs.push(ToHelper::Answer(Resolution::Cancel));
                        asking = false;
                    }
                }
            } else {
                std::thread::sleep(CONTROL_POLL);
            }
            if writer_control.is_paused() != paused {
                paused = !paused;
                msgs.push(ToHelper::Pause(paused));
            }
            if writer_control.is_cancelled() && !cancelled {
                cancelled = true;
                msgs.push(ToHelper::Cancel);
            }
            if msgs.iter().any(|m| send(&pipe, m, MAX_CONTROL_MESSAGE).is_err()) {
                break;
            }
        }
    });

}


/// The helper: connects to the pipe `pipe_name`, runs the one job it gets
/// and returns when it's done (or the pipe closed: the job is cancelled).
pub fn run_helper(pipe_name: &str) -> io::Result<()> {
    let pipe = Arc::new(elevation::connect(pipe_name)?);
    let (job, overwrite) = match receive(&pipe, MAX_JOB_MESSAGE)? {
        ToHelper::Job { job, overwrite } => (job, overwrite),
        _ => return Err(io::Error::other("expected a job")),
    };
    // Checked here again: the parent's check means nothing to us.
    if let Err((path, why)) = job.check() {
        let outcome = Outcome { errors: vec![(path, why.clone())], ..Outcome::default() };
        let _ = send_outcome(&pipe, outcome);
        return Err(io::Error::other(why));
    }

    let control = Arc::new(Control::default());
    let (answers, answers_rx) = mpsc::channel();
    let (reader_pipe, reader_control) = (pipe.clone(), control.clone());
    std::thread::spawn(move || loop {
        match receive(&reader_pipe, MAX_CONTROL_MESSAGE) {
            Ok(ToHelper::Answer(answer)) => {
                let _ = answers.send(answer);
            }
            Ok(ToHelper::Pause(paused)) => reader_control.set_paused(paused),
            Ok(ToHelper::Cancel) => reader_control.cancel(),
            // A second job, or the pipe closed (the parent is gone): stop.
            Ok(ToHelper::Job { .. }) | Err(_) => {
                reader_control.cancel();
                let _ = answers.send(Resolution::Cancel);
                break;
            }
        }
    });

    let mut reporter = PipeReporter { pipe: &pipe, answers: answers_rx, control: &control };
    let outcome = run_with(&job.into_job(), overwrite, &control, &mut reporter);
    send_outcome(&pipe, outcome)
}

/// Sends progress and conflicts to the parent; waits for conflict answers.
struct PipeReporter<'a> {
    pipe: &'a Pipe,
    answers: mpsc::Receiver<Resolution>,
    control: &'a Control,
}

impl Reporter for PipeReporter<'_> {
    fn progress(&mut self, progress: &Progress) {
        let mut progress = progress.clone();
        progress.current = progress.current.as_deref().map(lossy);
        if send(self.pipe, &FromHelper::Progress(progress), MAX_HELPER_MESSAGE).is_err() {
            self.control.cancel();
        }
    }

    fn conflict(&mut self, mut conflict: Conflict) -> Resolution {
        (conflict.src, conflict.dst) = (lossy(&conflict.src), lossy(&conflict.dst));
        if send(self.pipe, &FromHelper::Conflict(conflict), MAX_HELPER_MESSAGE).is_err() {
            self.control.cancel();
            return Resolution::Cancel;
        }
        self.answers.recv().unwrap_or(Resolution::Cancel)
    }
}

/// `path` as valid Unicode (JSON can't carry others; only shown anyway).
fn lossy(path: &Path) -> PathBuf {
    PathBuf::from(path.to_string_lossy().into_owned())
}

/// Sends the outcome, with at most [`MAX_ERRORS`] errors (fewer if they
/// don't fit in a message).
fn send_outcome(pipe: &Pipe, mut outcome: Outcome) -> io::Result<()> {
    outcome.undo = None;
    for (path, _) in &mut outcome.errors {
        *path = lossy(path);
    }
    outcome.denied.truncate(MAX_ERRORS);
    for path in &mut outcome.denied {
        *path = lossy(path);
    }
    let mut keep = MAX_ERRORS;
    loop {
        let mut sent = outcome.clone();
        let more = sent.errors.len().saturating_sub(keep);
        if more > 0 {
            sent.errors.truncate(keep);
            sent.errors.push((PathBuf::new(), format!("... and {more} more errors")));
        }
        let bytes = encode(&FromHelper::Finished(sent))?;
        if bytes.len() - 4 <= MAX_HELPER_MESSAGE {
            return pipe.write_all(&bytes);
        }
        if keep == 0 {
            return Err(io::Error::other("The outcome is too large to send"));
        }
        keep /= 2;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(name: &str) -> Self {
            let p = std::env::temp_dir().join(format!("rc-elevated-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&p);
            fs::create_dir_all(&p).unwrap();
            Self(p)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn round_trip<T: Serialize + DeserializeOwned>(msg: &T, max: usize) -> io::Result<T> {
        let bytes = encode(msg)?;
        let mut reader = io::Cursor::new(bytes);
        decode(|buf| io::Read::read_exact(&mut reader, buf), max)
    }

    #[test]
    fn messages_round_trip() {
        let transfers = vec![Transfer { src: r"C:\a\ä b.txt".into(), dst: r"D:\x\ä b.txt".into() }];
        for msg in [
            ToHelper::Job { job: ElevatedJob::Copy(transfers.clone()), overwrite: true },
            ToHelper::Job {
                job: ElevatedJob::Delete { paths: vec![r"C:\x".into()], to_trash: true },
                overwrite: false,
            },
            ToHelper::Job { job: ElevatedJob::Rename { from: r"C:\a".into(), to: r"C:\b".into() }, overwrite: false },
            ToHelper::Answer(Resolution::OverwriteOlder),
            ToHelper::Pause(true),
            ToHelper::Cancel,
        ] {
            assert_eq!(round_trip(&msg, MAX_JOB_MESSAGE).unwrap(), msg);
        }

        let progress =
            Progress { total_bytes: 9, done_bytes: 3, total_items: 2, done_items: 1, current: Some("C:\\f".into()) };
        let FromHelper::Progress(p) = round_trip(&FromHelper::Progress(progress), MAX_HELPER_MESSAGE).unwrap() else {
            panic!()
        };
        assert_eq!((p.total_bytes, p.done_bytes, p.total_items, p.done_items), (9, 3, 2, 1));
        assert_eq!(p.current, Some("C:\\f".into()));

        let when = chrono::Local::now();
        let conflict = Conflict {
            src: "C:\\s".into(),
            dst: "C:\\d".into(),
            src_size: 5,
            dst_size: 7,
            src_modified: Some(when),
            dst_modified: None,
            resumable: false,
        };
        let FromHelper::Conflict(c) = round_trip(&FromHelper::Conflict(conflict), MAX_HELPER_MESSAGE).unwrap() else {
            panic!()
        };
        assert_eq!((c.src_size, c.dst_size, c.src_modified, c.dst_modified), (5, 7, Some(when), None));

        let outcome = Outcome {
            done_items: 4,
            errors: vec![("C:\\e".into(), "Access is denied".into())],
            cancelled: true,
            undo: crate::undo::UndoStep::renamed("C:\\a".into(), "C:\\b".into()),
            ..Outcome::default()
        };
        let FromHelper::Finished(o) = round_trip(&FromHelper::Finished(outcome), MAX_HELPER_MESSAGE).unwrap() else {
            panic!()
        };
        assert_eq!((o.done_items, o.cancelled, o.errors.len()), (4, true, 1));
        assert!(o.undo.is_none());
    }

    #[test]
    fn oversized_and_broken_messages_are_refused() {
        let msg = ToHelper::Job { job: ElevatedJob::MakeDir(r"C:\x".repeat(400).into()), overwrite: false };
        assert!(round_trip(&msg, MAX_CONTROL_MESSAGE).is_err());
        // A huge length is refused before anything is allocated or read.
        let mut reader = io::Cursor::new(u32::MAX.to_le_bytes().to_vec());
        let r: io::Result<ToHelper> = decode(|buf| io::Read::read_exact(&mut reader, buf), MAX_JOB_MESSAGE);
        assert_eq!(r.unwrap_err().kind(), io::ErrorKind::InvalidData);
        // Cut short, and not JSON of a message.
        let mut bytes = encode(&ToHelper::Cancel).unwrap();
        bytes.pop();
        let mut reader = io::Cursor::new(bytes);
        assert!(decode::<ToHelper>(|buf| io::Read::read_exact(&mut reader, buf), 100).is_err());
        let mut reader = io::Cursor::new(encode(&"Pack").unwrap());
        assert!(decode::<ToHelper>(|buf| io::Read::read_exact(&mut reader, buf), 100).is_err());
        // A job kind that doesn't exist on the wire.
        let pack = serde_json::json!({"Job": {"job": {"Pack": []}, "overwrite": false}});
        let mut reader = io::Cursor::new(encode(&pack).unwrap());
        assert!(decode::<ToHelper>(|buf| io::Read::read_exact(&mut reader, buf), 100).is_err());
    }

    #[test]
    fn only_some_job_kinds_run_elevated() {
        let copy = Job::Copy(vec![Transfer { src: r"C:\a".into(), dst: r"C:\b".into() }]);
        let elevated = ElevatedJob::from_job(&copy).unwrap();
        assert!(matches!(elevated.into_job(), Job::Copy(ts) if ts.len() == 1));
        assert!(ElevatedJob::from_job(&Job::MakeDir(r"C:\a".into())).is_some());
        let pack = Job::Pack { sources: vec![r"C:\a".into()], archive: r"C:\a.zip".into(), password: None };
        assert!(ElevatedJob::from_job(&pack).is_none());
        assert!(ElevatedJob::from_job(&Job::PasteVirtual { target: r"C:\a".into(), drop: None }).is_none());
        assert!(spawn_helper(pack, false, Launch::Thread, |_| {}).is_err());
    }

    #[test]
    fn paths_are_checked() {
        let tmp = TempDir::new("paths");
        assert_eq!(check_path(&tmp.0.join("new folder").join("x.txt")), Ok(()));
        let zip = tmp.0.join("a.zip");
        fs::write(&zip, b"").unwrap();
        assert_eq!(check_path(&zip), Ok(()));
        let bad = [
            r"relative\x".into(),
            r"C:x".into(),
            r"\x".into(),
            r"C:\".into(),
            r"\\server\share\x".into(),
            r"\\?\C:\x".into(),
            r"\\?\GLOBALROOT\Device\HarddiskVolume1\x".into(),
            r"\\.\PhysicalDrive0".into(),
            r"\\.\C:\x".into(),
            r"C:\a\..\b".into(),
            r"C:\a\CON".into(),
            r"C:\a\nul.txt".into(),
            r"C:\a\com1 .log".into(),
            r"C:\a\LPT¹".into(),
            r"C:\a\file.txt:stream".into(),
            r"C:\a\*.txt".into(),
            "C:\\a\\b\0c".into(),
            "C:\\a\\b\nc".into(),
            zip.join("inner.txt"),
        ];
        for path in bad {
            assert!(check_path(&path).is_err(), "{}", path.display());
        }
        assert!(!is_device_name("console"));
        assert!(!is_device_name("com10"));
        assert!(!is_device_name("lpt"));
    }

    /// Collects a helper job's events; answers conflicts with `answers`.
    fn run_via_helper(job: Job, answers: &[Resolution]) -> (Outcome, usize) {
        let (tx, rx) = mpsc::channel();
        let handle = spawn_helper(job, false, Launch::Thread, move |e| tx.send(e).unwrap()).unwrap();
        let mut answers = answers.iter();
        let mut conflicts = 0;
        loop {
            match rx.recv_timeout(Duration::from_secs(20)).expect("helper events") {
                JobEvent::Progress(_) => {}
                JobEvent::Conflict(_) => {
                    conflicts += 1;
                    handle.answer(*answers.next().unwrap_or(&Resolution::Cancel));
                }
                JobEvent::Finished(outcome) => return (outcome, conflicts),
            }
        }
    }

    #[test]
    fn helper_copies_a_tree_over_a_pipe() {
        let tmp = TempDir::new("copy");
        let src = tmp.0.join("src");
        fs::create_dir_all(src.join("sub/deep")).unwrap();
        fs::write(src.join("a.txt"), b"aaa").unwrap();
        fs::write(src.join("sub/b.bin"), vec![7u8; 3 * 1024 * 1024 + 5]).unwrap();
        fs::write(src.join("sub/deep/c.txt"), b"c").unwrap();
        let dest = tmp.0.join("dest");
        fs::create_dir(&dest).unwrap();

        let ts = super::super::plan_transfer(std::slice::from_ref(&src), &dest).unwrap();
        let (o, conflicts) = run_via_helper(Job::Copy(ts.clone()), &[]);
        assert!(o.errors.is_empty(), "{:?}", o.errors);
        assert_eq!((conflicts, o.cancelled), (0, false));
        assert_eq!(fs::read(dest.join("src/sub/b.bin")).unwrap().len(), 3 * 1024 * 1024 + 5);
        assert_eq!(fs::read(dest.join("src/sub/deep/c.txt")).unwrap(), b"c");

        // Again: conflicts asked over the pipe, answered per file.
        fs::write(src.join("a.txt"), b"new").unwrap();
        let (o, conflicts) = run_via_helper(Job::Copy(ts), &[Resolution::Overwrite; 3]);
        assert!(o.errors.is_empty(), "{:?}", o.errors);
        assert_eq!(conflicts, 3);
        assert_eq!(fs::read(dest.join("src/a.txt")).unwrap(), b"new");

        // Rename, new folder and delete.
        let renamed = tmp.0.join("renamed");
        let (o, _) = run_via_helper(Job::Rename { from: dest.join("src"), to: renamed.clone() }, &[]);
        assert!(o.errors.is_empty() && renamed.join("a.txt").exists(), "{:?}", o.errors);
        let made = tmp.0.join("made/deeper");
        let (o, _) = run_via_helper(Job::MakeDir(made.clone()), &[]);
        assert!(o.errors.is_empty() && made.is_dir(), "{:?}", o.errors);
        let (o, _) = run_via_helper(Job::Delete { paths: vec![renamed.clone()], to_trash: false }, &[]);
        assert!(o.errors.is_empty() && !renamed.exists(), "{:?}", o.errors);
    }

    #[test]
    fn cancel_reaches_the_helper() {
        let tmp = TempDir::new("cancel");
        fs::write(tmp.0.join("a"), b"1").unwrap();
        fs::write(tmp.0.join("b"), b"2").unwrap();
        let (tx, rx) = mpsc::channel();
        let job = Job::Copy(vec![Transfer { src: tmp.0.join("a"), dst: tmp.0.join("b") }]);
        let handle = spawn_helper(job, false, Launch::Thread, move |e| tx.send(e).unwrap()).unwrap();
        loop {
            match rx.recv_timeout(Duration::from_secs(20)).unwrap() {
                JobEvent::Conflict(c) => {
                    assert_eq!(c.dst, tmp.0.join("b"));
                    handle.cancel();
                }
                JobEvent::Finished(o) => {
                    assert!(o.cancelled);
                    break;
                }
                JobEvent::Progress(_) => {}
            }
        }
        assert_eq!(fs::read(tmp.0.join("b")).unwrap(), b"2");
    }

    /// Talks to a helper thread directly, as a parent that skipped its checks.
    fn raw_helper() -> (Pipe, std::thread::JoinHandle<io::Result<()>>) {
        let name = elevation::new_pipe_name();
        let (tx, rx) = mpsc::channel();
        let pipe = elevation::serve(&name, || {
            let name = name.clone();
            tx.send(std::thread::spawn(move || run_helper(&name))).unwrap();
            Ok(Helper::in_process())
        })
        .unwrap();
        (pipe, rx.recv().unwrap())
    }

    #[test]
    fn helper_refuses_bad_jobs_itself() {
        let (pipe, helper) = raw_helper();
        let job = ElevatedJob::Delete { paths: vec![r"\\?\GLOBALROOT\Device\x".into()], to_trash: false };
        send(&pipe, &ToHelper::Job { job, overwrite: false }, MAX_JOB_MESSAGE).unwrap();
        let FromHelper::Finished(o) = receive(&pipe, MAX_HELPER_MESSAGE).unwrap() else { panic!() };
        assert_eq!(o.errors.len(), 1);
        assert!(helper.join().unwrap().is_err());

        // Something else than a job first.
        let (pipe, helper) = raw_helper();
        send(&pipe, &ToHelper::Pause(true), MAX_JOB_MESSAGE).unwrap();
        assert!(helper.join().unwrap().is_err());

        // A huge length prefix.
        let (pipe, helper) = raw_helper();
        pipe.write_all(&u32::MAX.to_le_bytes()).unwrap();
        assert!(helper.join().unwrap().is_err());
    }

    #[test]
    fn helper_stops_when_the_pipe_closes() {
        let tmp = TempDir::new("closed");
        fs::write(tmp.0.join("a"), b"1").unwrap();
        fs::write(tmp.0.join("b"), b"2").unwrap();
        let (pipe, helper) = raw_helper();
        let job = ElevatedJob::Copy(vec![Transfer { src: tmp.0.join("a"), dst: tmp.0.join("b") }]);
        send(&pipe, &ToHelper::Job { job, overwrite: false }, MAX_JOB_MESSAGE).unwrap();
        // Wait for the conflict question, then go away without answering.
        loop {
            if let FromHelper::Conflict(_) = receive(&pipe, MAX_HELPER_MESSAGE).unwrap() {
                break;
            }
        }
        drop(pipe);
        let _ = helper.join().unwrap();
        assert_eq!(fs::read(tmp.0.join("b")).unwrap(), b"2");
    }

    #[test]
    fn restrict_keeps_only_denied_items() {
        let t = |src: &str, dst: &str| Transfer { src: src.into(), dst: dst.into() };
        let copy = Job::Copy(vec![t(r"C:\s\a", r"D:\d\a"), t(r"C:\s\b", r"D:\d\b"), t(r"C:\s\f.txt", r"D:\d\f.txt")]);
        // Denied on the source, on the target, and twice inside one folder.
        let denied: Vec<PathBuf> =
            vec![r"C:\s\a\x\1.txt".into(), r"D:\d\f.txt".into(), r"C:\s\a\x".into(), r"C:\elsewhere".into()];
        let Some(Job::Copy(ts)) = restrict(&copy, &denied) else { panic!("copy") };
        assert_eq!(ts, vec![t(r"C:\s\f.txt", r"D:\d\f.txt"), t(r"C:\s\a\x", r"D:\d\a\x")]);
        let Some(Job::Copy(ts)) = restrict(&copy, &[r"D:\d\b\deep\z".into()]) else { panic!("copy") };
        assert_eq!(ts, vec![t(r"C:\s\b\deep\z", r"D:\d\b\deep\z")]);

        let Job::Copy(all) = copy else { unreachable!() };
        let Some(Job::Move(ts)) = restrict(&Job::Move(all.clone()), &[r"D:\d\b\deep\z".into()]) else { panic!("move") };
        assert_eq!(ts, vec![all[1].clone()]);

        let delete = Job::Delete { paths: vec![r"C:\s\a".into(), r"C:\s\b".into()], to_trash: true };
        let Some(Job::Delete { paths, to_trash }) = restrict(&delete, &[r"C:\s\b\x".into()]) else { panic!("delete") };
        assert_eq!((paths, to_trash), (vec![PathBuf::from(r"C:\s\b")], true));

        assert!(restrict(&delete, &[r"C:\other".into()]).is_none());
        assert!(restrict(&delete, &[]).is_none());
        assert!(matches!(restrict(&Job::MakeDir(r"C:\a\b".into()), &[r"C:\a".into()]), Some(Job::MakeDir(_))));
        assert!(restrict(&Job::MakeDir(r"C:\a\b".into()), &[]).is_none());
        let unpack = Job::Unpack { archives: vec![r"C:\a.zip".into()], target: r"C:\t".into() };
        assert!(restrict(&unpack, &[r"C:\t".into()]).is_none());
    }

    /// A folder the current user may not add files to (a deny ACE set with
    /// `icacls`), removed again on drop. `None` if icacls isn't usable.
    struct Locked(PathBuf);
    impl Locked {
        fn new(dir: &Path) -> Option<Self> {
            fs::create_dir_all(dir).unwrap();
            let user = std::env::var("USERNAME").ok()?;
            let status = std::process::Command::new("icacls")
                .arg(dir)
                .args(["/deny", &format!("{user}:(W)")])
                .stdout(std::process::Stdio::null())
                .status()
                .ok()?;
            status.success().then(|| Locked(dir.to_path_buf()))
        }
    }
    impl Drop for Locked {
        fn drop(&mut self) {
            let user = std::env::var("USERNAME").unwrap_or_default();
            let _ = std::process::Command::new("icacls")
                .arg(&self.0)
                .args(["/remove:d", &user])
                .stdout(std::process::Stdio::null())
                .status();
        }
    }

    #[test]
    fn access_denied_is_noted_and_restricts_the_retry() {
        let tmp = TempDir::new("denied");
        fs::write(tmp.0.join("a.txt"), b"a").unwrap();
        fs::write(tmp.0.join("b.txt"), b"b").unwrap();
        let Some(locked) = Locked::new(&tmp.0.join("locked")) else { return };
        let open = tmp.0.join("open");
        fs::create_dir(&open).unwrap();
        let copy = Job::Copy(vec![
            Transfer { src: tmp.0.join("a.txt"), dst: locked.0.join("a.txt") },
            Transfer { src: tmp.0.join("b.txt"), dst: open.join("b.txt") },
        ]);
        let outcome = super::super::run(&copy, &Control::default(), &mut Silent);
        assert_eq!(outcome.errors.len(), 1, "{:?}", outcome.errors);
        assert_eq!(outcome.denied, vec![tmp.0.join("a.txt")]);
        let Some(Job::Copy(ts)) = restrict(&copy, &outcome.denied) else { panic!("retry") };
        assert_eq!(ts, vec![Transfer { src: tmp.0.join("a.txt"), dst: locked.0.join("a.txt") }]);

        // Over the pipe too (not elevated here, so still denied), and with
        // the non-blocking start.
        let (tx, rx) = mpsc::channel();
        let _handle = start_helper(Job::Copy(ts), false, Launch::Thread, move |e| tx.send(e).unwrap());
        let outcome = loop {
            if let JobEvent::Finished(o) = rx.recv_timeout(Duration::from_secs(20)).expect("helper events") {
                break o;
            }
        };
        assert_eq!(outcome.denied, vec![tmp.0.join("a.txt")]);
        drop(locked);
    }

    #[test]
    fn a_helper_that_cannot_start_finishes_the_job_with_the_error() {
        let (tx, rx) = mpsc::channel();
        let job = Job::MakeDir(r"\server\share\x".into());
        let _handle = start_helper(job, false, Launch::Thread, move |e| tx.send(e).unwrap());
        let Ok(JobEvent::Finished(o)) = rx.recv_timeout(Duration::from_secs(20)) else { panic!("finished") };
        assert_eq!(o.errors.len(), 1);
        assert!(o.errors[0].1.contains("local drive"), "{:?}", o.errors);
    }

    struct Silent;
    impl Reporter for Silent {
        fn progress(&mut self, _: &Progress) {}
        fn conflict(&mut self, _: Conflict) -> Resolution {
            Resolution::Cancel
        }
    }
}

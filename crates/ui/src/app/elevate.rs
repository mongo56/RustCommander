//! "Retry as administrator": after access was denied to items of a copy,
//! move, delete, new folder or rename, offer to run that again (restricted to
//! the denied items) in the administrator helper (`rc_core::ops::elevated`).

use super::*;

/// The job kept with a running job to retry denied items as administrator:
/// `None` for kinds the administrator helper doesn't run.
pub(in crate::app) fn retry_copy(job: &Job) -> Option<Job> {
    #[cfg(windows)]
    {
        ops::elevated::ElevatedJob::from_job(job).map(|_| job.clone())
    }
    #[cfg(not(windows))]
    {
        let _ = job;
        None
    }
}

impl App {
    /// For the F1 help.
    pub(super) const ELEVATE_KEYS: &'static [(&'static str, &'static str)] = &[
        ("A, Enter", "Retry the denied items as administrator (Windows asks for permission first)"),
        ("Left, Right, Tab", "Move between the buttons"),
        ("Esc", "Close without retrying"),
    ];

    /// A job finished with `denied` items: offers to run `job` again for them
    /// as administrator, if all its paths may be used there (local drives).
    pub(in crate::app) fn offer_elevation(&mut self, job: &Job, denied: &[PathBuf]) -> Task<Message> {
        #[cfg(windows)]
        {
            let Some(retry) = ops::elevated::restrict(job, denied) else { return Task::none() };
            let allowed = ops::elevated::ElevatedJob::from_job(&retry).is_some_and(|j| j.check().is_ok());
            // Not over another question or an edit: the status line already
            // shows the error.
            let busy = self.ws.dialog.is_some() || self.ws.rename.is_some() || self.ws.path_edit.is_some() || self.ws.screen.is_some();
            if !allowed || busy {
                return Task::none();
            }
            let task = self.open_dialog(Dialog::Elevate { job: retry, count: denied.len() });
            // The default button: retry.
            self.ws.dialog_focus = Some(1);
            task
        }
        #[cfg(not(windows))]
        {
            let _ = (job, denied);
            Task::none()
        }
    }

    /// F7 or F2 done directly in the UI failed with `result`: on "access
    /// denied", offers `job` (`Job::MakeDir` / `Job::Rename`) as administrator.
    pub(in crate::app) fn offer_elevation_for(&mut self, result: &io::Result<()>, job: Job, path: &Path) {
        if matches!(result, Err(e) if e.kind() == io::ErrorKind::PermissionDenied) {
            let task = self.offer_elevation(&job, &[path.to_path_buf()]);
            self.deferred.push(task);
        }
    }

    /// Runs `job` in the administrator helper (UAC prompt first) as a job
    /// row of its own; a new folder or renamed item gets the cursor after.
    #[cfg(windows)]
    pub(in crate::app) fn start_elevated_job(&mut self, job: Job) -> Task<Message> {
        let id = self.next_job_id;
        self.next_job_id += 1;
        let done_verb = job.done_verb();
        let title = format!("{} {} (as administrator)", job.verb(), job_items(&job));
        let focus = match &job {
            // The first new folder of "a\b" (the one the panel shows).
            Job::MakeDir(path) | Job::Rename { to: path, .. } => {
                let shown = path.strip_prefix(&self.panel(self.ws.active).path).ok().and_then(|p| p.iter().next());
                shown.map(|n| (self.ws.active, n.to_string_lossy().into_owned()))
            }
            _ => None,
        };

        let (tx, rx) = iced::futures::channel::mpsc::unbounded();
        let handle = ops::elevated::start_helper(job, false, helper_launch(), move |event| {
            let _ = tx.unbounded_send(event);
        });
        self.jobs.push(RunningJob {
            id,
            title,
            done_verb,
            window: self.ws.id,
            source_side: None,
            handle,
            progress: Progress::default(),
            conflict: None,
            started: Instant::now(),
            focus,
            retry: None,
            elevated: true,
        });
        Task::run(rx, move |event| Message::Job(id, event))
    }

    #[cfg(not(windows))]
    pub(in crate::app) fn start_elevated_job(&mut self, _job: Job) -> Task<Message> {
        Task::none()
    }

}

/// The question for retrying `job` (`count` denied items) as administrator.
pub(in crate::app) fn question(job: &Job, count: usize) -> String {
    let items = if count > 1 { format!(" ({count} items)") } else { String::new() };
    format!(
        "Access was denied while {} {}{items}. Retry as administrator? Windows asks for permission first. What \
         is done as administrator can't be undone with Ctrl+Z.",
        job.verb().to_lowercase(),
        job_items(job)
    )
}

/// How the helper starts: through UAC; debug builds with `RC_ELEVATE_PLAIN=1`
/// start it as a plain child process instead (UI tests without a UAC prompt:
/// it then lacks the rights too, so access stays denied).
#[cfg(windows)]
fn helper_launch() -> ops::elevated::Launch {
    #[cfg(debug_assertions)]
    if std::env::var_os("RC_ELEVATE_PLAIN").is_some_and(|v| v == "1") {
        if let Ok(exe) = std::env::current_exe() {
            return ops::elevated::Launch::Plain(exe);
        }
    }
    ops::elevated::Launch::Elevated
}

/// What a job works on: "a.txt → C:\x", "3 items", ...
fn job_items(job: &Job) -> String {
    let name = |p: &Path| p.file_name().unwrap_or(p.as_os_str()).to_string_lossy().into_owned();
    match job {
        Job::Copy(ts) | Job::Move(ts) => match ts.as_slice() {
            [t] => format!("{} → {}", name(&t.src), t.dst.parent().unwrap_or(&t.dst).display()),
            ts => format!("{} items", ts.len()),
        },
        Job::Delete { paths, .. } => describe(paths),
        Job::MakeDir(path) => name(path),
        Job::Rename { from, to } => format!("{} → {}", name(from), name(to)),
        _ => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn question_names_what_was_denied() {
        let copy = Job::Copy(vec![ops::Transfer { src: r"C:\s\a.txt".into(), dst: r"C:\locked\a.txt".into() }]);
        let q = question(&copy, 1);
        assert!(q.starts_with(r"Access was denied while copying a.txt → C:\locked. Retry as administrator?"), "{q}");
        let q = question(&Job::Rename { from: r"C:\d\x".into(), to: r"C:\d\y".into() }, 3);
        assert!(q.starts_with("Access was denied while renaming x → y (3 items)."), "{q}");
    }
}

//! Background file jobs and what they report.

use super::*;

impl App {
    // ---- jobs -------------------------------------------------------------

    pub(in crate::app) fn start_job(&mut self, job: Job, title: String) -> Task<Message> {
        self.start_job_with(job, title, false)
    }

    /// [`App::start_job`]; with `overwrite` the job replaces existing files
    /// without asking (synchronising: the confirmed plan decides) and
    /// leaves the panels' selections alone.
    pub(in crate::app) fn start_job_with(&mut self, job: Job, title: String, overwrite: bool) -> Task<Message> {
        let id = self.next_job_id;
        self.next_job_id += 1;
        let done_verb = job.done_verb();
        let retry = elevate::retry_copy(&job);

        let (tx, rx) = iced::futures::channel::mpsc::unbounded();
        let handle = ops::spawn_with(job, overwrite, move |event| {
            let _ = tx.unbounded_send(event);
        });
        self.jobs.push(RunningJob {
            id,
            title,
            done_verb,
            window: self.ws.id,
            source_side: (!overwrite).then_some(self.ws.active),
            handle,
            progress: Progress::default(),
            conflict: None,
            started: Instant::now(),
            focus: None,
            retry,
            elevated: false,
        });
        Task::run(rx, move |event| Message::Job(id, event))
    }

    pub(in crate::app) fn on_job_event(&mut self, id: u64, event: JobEvent) -> Task<Message> {
        match event {
            JobEvent::Progress(progress) => {
                if let Some(job) = self.job(id) {
                    job.progress = progress;
                }
            }
            JobEvent::Conflict(conflict) => {
                self.conflict_focus = None;
                if let Some(job) = self.job(id) {
                    job.conflict = Some(conflict);
                }
            }
            JobEvent::Finished(outcome) => {
                let Some(pos) = self.jobs.iter().position(|j| j.id == id) else { return Task::none() };
                let job = self.jobs.remove(pos);
                // The other main windows show the changes too.
                let others: Vec<_> = self.ws.ids().into_iter().filter(|&w| w != job.window).collect();
                let reload: Vec<_> = others
                    .into_iter()
                    .map(|w| {
                        self.in_window(w, |app| {
                            app.reload_panels();
                            app.after_change();
                            Task::none()
                        })
                    })
                    .collect();
                // It reports in its own window, or in the home window once that closed.
                let open = self.ws.has(job.window);
                let window = if open { job.window } else { self.ws.home() };
                let done = self.in_window(window, |app| app.job_finished(id, job, outcome, open));
                return Task::batch(reload.into_iter().chain([done]));
            }
        }
        Task::none()
    }

    /// Job `id` finished in the current window; `own`: the window it was
    /// started in (else its sides aren't meant).
    fn job_finished(&mut self, id: u64, job: RunningJob, mut outcome: Outcome, own: bool) -> Task<Message> {
        self.push_undo(outcome.undo.take());
        let clean = outcome.errors.is_empty() && !outcome.cancelled && outcome.skipped == 0;
        if let Some(side) = job.source_side.filter(|_| own && clean) {
            self.panel_mut(side).deselect_all();
        }
        self.read_space_again();
        self.reload_panels();
        if let Some((side, name)) = job.focus.filter(|_| own && outcome.errors.is_empty()) {
            self.focus_after_reload(side, &name);
        }
        let mut status = summarize(job.done_verb, &outcome);
        if job.elevated {
            status.0.insert_str(0, "As administrator (can't be undone): ");
        }
        self.ws.status = Some(status);
        let task = self.archive_edit_job_done(id, &outcome);
        let du = self.du_job_done(id, self.ws.status.clone());
        let next = self.sync_job_done(id, &outcome);
        self.after_change();
        let elevate = match &job.retry {
            Some(retry) if !outcome.denied.is_empty() && !outcome.cancelled => {
                self.offer_elevation(retry, &outcome.denied)
            }
            _ => Task::none(),
        };
        Task::batch([task, du, next, elevate])
    }

    pub(in crate::app) fn job(&mut self, id: u64) -> Option<&mut RunningJob> {
        self.jobs.iter_mut().find(|j| j.id == id)
    }

    // ---- helpers ----------------------------------------------------------

    /// If `side` shows an archive (or a folder in one) where `what` can't be
    /// done, says so and returns true. `zip_ok`: it can be done in an archive
    /// that can be changed (rar is read-only).
    pub(in crate::app) fn refuse_in_archive(&mut self, side: usize, what: &str, zip_ok: bool) -> bool {
        if let Some(place) = net_listing_name(&self.panel(side).path) {
            self.info(format!("Can't {what} in {place}: open a share first"));
            return true;
        }
        // Phones: inside a storage what can be done in a zip (as jobs).
        if mtp::is_list(&self.panel(side).path) {
            self.info(format!("Can't {what} in the device list: open a device first"));
            return true;
        }
        if mtp::is_device(&self.panel(side).path) {
            self.info(format!("Can't {what} here: these are the device's storages, open one first"));
            return true;
        }
        if mtp::is_mtp(&self.panel(side).path) {
            if !zip_ok {
                self.info(format!("Can't {what} on a phone: copy the files to a local folder first (F5)"));
            }
            return !zip_ok;
        }
        if remote::is_remote(&self.panel(side).path) {
            if !zip_ok {
                self.info(format!("Can't {what} on a server: copy the files to a local folder first"));
            }
            return !zip_ok;
        }
        let Some(writable) = vfs::archive_writable(&self.panel(side).path) else { return false };
        if zip_ok && writable {
            return false;
        }
        let msg = match zip_ok {
            true => format!("Read-only archive (only zip, 7z, tar and gz archives can be changed): can't {what} here"),
            false => format!("Can't {what} inside archives"),
        };
        self.info(msg);
        true
    }

    /// Asks for the password of the archive `path` is in (or is).
    pub(in crate::app) fn ask_password(&mut self, path: PathBuf, retry: Option<usize>) -> Task<Message> {
        let archive = vfs::split_archive(&path).map_or(path, |(file, _)| file);
        self.open_dialog(Dialog::Password { archive, input: String::new(), retry })
    }

    /// Alt+F9: asks where to unpack the selected archives (the other
    /// panel's folder).
    pub(in crate::app) fn open_unpack(&mut self) -> Task<Message> {
        let archives: Vec<PathBuf> = self
            .panel(self.ws.active)
            .targets()
            .into_iter()
            .filter(|e| e.kind == EntryKind::File && vfs::is_archive_name(&e.name))
            .map(|e| e.path.clone())
            .collect();
        if archives.is_empty() {
            self.info("Select archives (zip, 7z, rar, tar, ...) to unpack");
            return Task::none();
        }
        if archives.iter().any(|a| remote::is_remote(a)) {
            self.info("Can't unpack on a server: copy the archive to a local folder first");
            return Task::none();
        }
        let target = self.panel(1 - self.ws.active).path.clone();
        if vfs::in_archive(&target) {
            self.info("Can't unpack into an archive or onto a server");
            return Task::none();
        }
        let mut input = target.display().to_string();
        if !input.ends_with(MAIN_SEPARATOR) {
            input.push(MAIN_SEPARATOR);
        }
        let base = self.panel(self.ws.active).path.clone();
        self.open_dialog(Dialog::Unpack { archives, base, input })
    }
}

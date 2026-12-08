//! Listing folders and navigating: reloads, compare, directory sizes, restoring tabs.

use super::*;

impl App {
    /// Re-reads the visible tab on both sides after something changed. Each
    /// folder is listed on a worker thread; one that answers within
    /// `SYNC_LISTING_WAIT` (a local disk, as a rule) is shown at once, a slow
    /// one (a server, a network share, a USB disk waking up) arrives later as
    /// `Message::Listed`. Put the cursor on a new item with `focus_after_reload`.
    pub(in crate::app) fn reload_panels(&mut self) {
        for side in 0..2 {
            let path = self.panel(side).path.clone();
            if self.panel(side).results().is_some() {
                let _ = self.panel_mut(side).reload();
                continue;
            }
            if side == 1 && self.panel(0).path == path && self.panel(0).results().is_none() {
                continue; // listed for the left side, which updates both
            }
            if remote::is_remote(&path) {
                let task = self.list_in_background(path);
                self.deferred.push(task);
                continue;
            }
            self.list_briefly(path);
        }
    }

    /// Lists `path` on a worker thread and waits up to `SYNC_LISTING_WAIT`:
    /// in time, every tab showing it is updated now; otherwise when the
    /// listing arrives (`Message::Listed`).
    fn list_briefly(&mut self, path: PathBuf) {
        self.next_listing += 1;
        let seq = self.next_listing;
        self.ws.listings.insert(path.clone(), seq);
        let dir = path.clone();
        match wait_briefly(move || vfs::list(&dir, true).map_err(|e| e.to_string())) {
            Ok(result) => self.apply_listing(path, seq, result),
            Err(later) => {
                let task = Task::perform(later, move |result| Message::Listed(path.clone(), seq, result));
                self.deferred.push(task);
            }
        }
    }

    /// Puts the cursor of `side` on `name` after `reload_panels`: now if its
    /// folder is listed, else once the listing arrives.
    pub(super) fn focus_after_reload(&mut self, side: usize, name: &str) {
        let path = self.panel(side).path.clone();
        if self.ws.listings.contains_key(&path) {
            self.ws.focus_after_listing.retain(|(p, _)| *p != path);
            self.ws.focus_after_listing.push((path, name.to_string()));
        } else {
            self.panel_mut(side).focus(name);
        }
    }

    /// The folder of `side` can't be listed any more: it may be gone, so walk
    /// up to something that exists (on a worker: the disk may be slow).
    fn folder_unreadable(&mut self, side: usize, error: String) {
        self.ws.nav[side] = None;
        // On a server: a vanished folder goes up there; a lost connection
        // just says so.
        let path = self.panel(side).path.clone();
        // On a phone: a vanished folder goes up there; anything else (the
        // phone unplugged or locked) just says so.
        if mtp::is_mtp(&path) {
            let gone = error.contains("Not found");
            match self.panel(side).parent_nav().filter(|_| gone) {
                Some(nav) => {
                    let task = self.start_nav(side, nav);
                    self.deferred.push(task);
                }
                None => self.error(error),
            }
            return;
        }
        if remote::is_remote(&path) {
            let gone = !error.contains("Not connected") && !error.contains("timed out") && !error.contains("in time");
            match self.panel(side).parent_nav().filter(|_| gone) {
                Some(nav) => {
                    let task = self.start_nav(side, nav);
                    self.deferred.push(task);
                }
                None => self.error(error),
            }
            return;
        }
        // A network folder whose server doesn't answer: just say so (walking
        // up would leave the share).
        let gone = ["(os error 2)", "(os error 3)"].iter().any(|code| error.contains(code));
        if rc_platform::is_network_path(&path) && !gone {
            self.error(error);
            return;
        }
        // Walk up as a restored tab does: the folder, else its closest
        // parent that can be listed.
        if !self.ws.restoring.insert(path.clone()) {
            return;
        }
        let task = Task::perform(
            async move {
                let (tx, rx) = iced::futures::channel::oneshot::channel();
                let dir = path.clone();
                std::thread::spawn(move || {
                    let _ = tx.send(read_restored(&dir));
                });
                let result = rx.await.unwrap_or_else(|_| Err("listing thread failed".into()));
                (path, result)
            },
            |(path, result)| Message::Restored(path, result),
        );
        self.deferred.push(task);
    }

    /// Shift+F2: selects, in both panels, the entries missing from the other
    /// side or newer there (`rc_core::compare`, with `compare_opts`). With
    /// options that read the disk it runs on a worker (Esc cancels).
    pub(in crate::app) fn compare_dirs(&mut self) -> Task<Message> {
        if (0..2).any(|side| self.panel(side).results().is_some()) {
            self.info("Can't compare search results");
            return Task::none();
        }
        if self.panel(0).path == self.panel(1).path {
            self.info("Both panels show the same folder");
            return Task::none();
        }
        if let Some((cancel, ..)) = self.ws.comparing.take() {
            cancel.store(true, Ordering::Relaxed);
        }
        let opts = CompareOptions { show_hidden: self.panel(0).show_hidden && self.panel(1).show_hidden, ..self.compare_opts };
        if opts.reads_disk() && (0..2).any(|side| vfs::in_archive(&self.panel(side).path)) {
            let msg = "Compare by content or with subfolders doesn't work in archives yet";
            self.info(msg);
            return Task::none();
        }
        if !opts.reads_disk() {
            let never = AtomicBool::new(false);
            let diff = rc_core::compare::compare_with(&self.panel(0).entries, &self.panel(1).entries, opts, &never);
            self.apply_compare(diff.unwrap_or_default());
            return Task::none();
        }
        let (left, right) = (self.panel(0).entries.clone(), self.panel(1).entries.clone());
        let cancel = Arc::new(AtomicBool::new(false));
        self.ws.comparing = Some((cancel.clone(), self.panel(0).path.clone(), self.panel(1).path.clone()));
        self.info("Comparing\u{2026} (Esc cancels)");
        let (tx, rx) = iced::futures::channel::oneshot::channel();
        std::thread::spawn(move || {
            let diff = rc_core::compare::compare_with(&left, &right, opts, &cancel);
            let _ = tx.send((cancel, diff));
        });
        Task::perform(rx, |r| match r {
            Ok((token, diff)) => Message::Compared(token, diff),
            Err(_) => Message::Compared(Arc::new(AtomicBool::new(true)), None),
        })
    }

    /// Selects a compare result in both panels and reports it.
    pub(in crate::app) fn apply_compare(&mut self, diff: Differences) {
        let msg = if diff.is_empty() {
            ("Folders are identical".to_string(), Tone::Success)
        } else {
            (format!("Differences: {} left, {} right", diff.left.len(), diff.right.len()), Tone::Info)
        };
        self.panel_mut(0).set_selection(diff.left);
        self.panel_mut(1).set_selection(diff.right);
        self.ws.status = Some(msg);
    }

    /// Counts the sizes of folders `names` of `side`'s folder on a worker
    /// thread, one `Message::DirSize` each. Folders already counted (or
    /// being counted) are skipped.
    pub(in crate::app) fn count_dirs(&mut self, side: usize, names: Vec<String>) -> Task<Message> {
        // Computers have no size to count.
        if vfs::is_network(&self.panel(side).path) {
            return Task::none();
        }
        let panel = self.panel_mut(side);
        let names: Vec<String> = names.into_iter().filter(|n| panel.start_dir_size(n)).collect();
        if names.is_empty() {
            return Task::none();
        }
        let dir = panel.path.clone();
        let cancel = Arc::new(AtomicBool::new(false));
        self.ws.counts.push((dir.clone(), cancel.clone()));
        let (tx, rx) = iced::futures::channel::mpsc::unbounded();
        std::thread::spawn(move || {
            for name in names {
                let path = dir.join(&name);
                let size = if vfs::is_virtual(&path) {
                    // Inside an archive: sum the sizes from its index.
                    vfs::open(&path).and_then(|v| v.walk(&path)).map_or(0, |items| items.iter().map(|e| e.size).sum())
                } else {
                    rc_core::fs::dir_size(&path, &cancel)
                };
                if cancel.load(Ordering::Relaxed) || tx.unbounded_send((dir.clone(), name, size)).is_err() {
                    break;
                }
            }
        });
        Task::run(rx, |(dir, name, size)| Message::DirSize(dir, name, size))
    }

    /// Stops counts whose folder no panel shows any more and forgets
    /// finished ones (their thread dropped its flag).
    pub(in crate::app) fn prune_counts(&mut self) {
        let ws = &mut *self.ws;
        let shown: Vec<&Path> = ws.sides.iter().flat_map(|s| s.tabs.iter()).map(|p| p.path.as_path()).collect();
        ws.counts.retain(|(dir, cancel)| {
            let keep = Arc::strong_count(cancel) > 1 && shown.contains(&dir.as_path());
            if !keep {
                cancel.store(true, Ordering::Relaxed);
            }
            keep
        });
    }

    /// Esc: stops all folder size counts.
    pub(in crate::app) fn cancel_counts(&mut self) {
        for (_, cancel) in self.ws.counts.drain(..) {
            cancel.store(true, Ordering::Relaxed);
        }
        for panel in self.ws.sides.iter_mut().flat_map(|s| s.tabs.iter_mut()) {
            panel.drop_pending_dir_sizes();
        }
    }

    /// Lists `path` on a worker thread; the result updates every visible tab
    /// still showing it (`Message::Listed`).
    pub(in crate::app) fn list_in_background(&mut self, path: PathBuf) -> Task<Message> {
        self.next_listing += 1;
        let seq = self.next_listing;
        self.ws.listings.insert(path.clone(), seq);
        Task::perform(
            async move {
                let (tx, rx) = iced::futures::channel::oneshot::channel();
                let dir = path.clone();
                std::thread::spawn(move || {
                    let _ = tx.send(vfs::list(&dir, true).map_err(|e| e.to_string()));
                });
                let result = rx.await.unwrap_or_else(|_| Err("listing thread failed".into()));
                (path, result)
            },
            move |(path, result)| Message::Listed(path, seq, result),
        )
    }

    /// Changes the folder of `side`. The target is listed on a worker
    /// thread; if that takes longer than `SYNC_LISTING_WAIT` the panel keeps
    /// showing the old folder (path bar says "reading") until
    /// `Message::Navigated` arrives. Esc or another navigation abandons it.
    pub(in crate::app) fn start_nav(&mut self, side: usize, nav: Nav) -> Task<Message> {
        self.start_nav_to(side, nav, false)
    }

    /// `start_nav`; with `file_ok` a target that is a file opens its folder
    /// with the cursor on it.
    pub(in crate::app) fn start_nav_to(&mut self, side: usize, nav: Nav, file_ok: bool) -> Task<Message> {
        use std::sync::mpsc;
        self.ws.nav[side] = None;
        let Some(path) = self.panel(side).nav_target(&nav) else { return Task::none() };
        self.next_listing += 1;
        let seq = self.next_listing;
        let (tx, rx) = mpsc::channel();
        let dir = path.clone();
        std::thread::spawn(move || {
            let _ = tx.send(list_nav_target(&dir, file_ok));
        });
        let failed = || Err("listing thread failed".to_string());
        match rx.recv_timeout(SYNC_LISTING_WAIT) {
            Ok(result) => self.finish_nav(side, nav, result),
            Err(mpsc::RecvTimeoutError::Disconnected) => self.finish_nav(side, nav, failed()),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                self.ws.nav[side] = Some(PendingNav { seq, tab: self.ws.sides[side].current, nav, path });
                Task::perform(
                    async move {
                        // Hand the blocking receive to a thread of its own.
                        let (tx, done) = iced::futures::channel::oneshot::channel();
                        std::thread::spawn(move || {
                            let _ = tx.send(rx.recv().unwrap_or_else(|_| failed()));
                        });
                        done.await.unwrap_or_else(|_| failed())
                    },
                    move |result| Message::Navigated(side, seq, result),
                )
            }
        }
    }

    pub(in crate::app) fn finish_nav(&mut self, side: usize, nav: Nav, result: Listing) -> Task<Message> {
        // A share that wants a login: ask for it.
        if result.as_ref().is_err_and(|e| share_login::is_logon_error(e)) {
            let target = self.panel(side).nav_target(&nav);
            if let Some(task) = target.and_then(|t| self.ask_share_login(side, &t)) {
                return task;
            }
        }
        // A found computer not reachable by name: try its address.
        if let Err(e) = &result {
            let target = self.panel(side).nav_target(&nav);
            if let Some(task) = target.and_then(|t| self.net_retry_by_address(side, &t, e)) {
                return task;
            }
        }
        match result {
            Ok(Listed { file: Some(name), entries }) => {
                // The target was a file: show its folder, cursor on it.
                let panel = self.panel_mut(side);
                if let Some(parent) = panel.nav_target(&nav).as_deref().and_then(Path::parent) {
                    let nav = Nav::To { path: parent.to_path_buf(), focus: Some(name) };
                    panel.arrive(&nav, entries);
                }
                self.after_change();
                Task::none()
            }
            Ok(Listed { file: None, entries }) => {
                self.ws.share_retry = None;
                let was_network = vfs::is_network(&self.panel(side).path);
                self.panel_mut(side).arrive(&nav, entries);
                self.after_change();
                self.devices_arrived(side);
                if !was_network && vfs::is_network(&self.panel(side).path) {
                    return self.net_arrived();
                }
                // Entering an encrypted archive asks for its password.
                let path = self.panel(side).path.clone();
                if self.ws.dialog.is_none() && vfs::needs_password(&path) {
                    return self.ask_password(path, None);
                }
                Task::batch([remote_space(&path), self.refresh_drive_icon(&path)])
            }
            Err(e) if e.contains(vfs::PASSWORD_REQUIRED) && self.ws.dialog.is_none() => {
                match self.panel(side).nav_target(&nav) {
                    Some(target) => self.ask_password(target, Some(side)),
                    None => {
                        self.error(e);
                        Task::none()
                    }
                }
            }
            // A vanished history folder: try the one before it.
            Err(_) if self.panel_mut(side).forget_target(&nav) => self.start_nav(side, nav),
            Err(e) => {
                self.error(e);
                Task::none()
            }
        }
    }

    /// Target of the navigation `side` is waiting for, if any.
    pub(super) fn pending_nav(&self, side: usize) -> Option<&Path> {
        self.ws.nav[side].as_ref().map(|p| p.path.as_path())
    }

    pub(in crate::app) fn apply_listing(&mut self, path: PathBuf, seq: u64, result: Result<Vec<Entry>, String>) {
        // A newer listing of this folder is on its way.
        if self.ws.listings.get(&path) != Some(&seq) {
            return;
        }
        self.ws.listings.remove(&path);
        for side in 0..2 {
            if self.panel(side).path != path {
                continue;
            }
            match &result {
                Ok(entries) => self.panel_mut(side).apply_listing(entries.clone()),
                Err(e) => self.folder_unreadable(side, e.clone()),
            }
        }
        if result.is_ok() {
            self.focus_new_item(&path);
            let wanted: Vec<String> = self
                .ws.focus_after_listing
                .iter()
                .filter(|(p, _)| *p == path)
                .map(|(_, n)| n.clone())
                .collect();
            for name in wanted {
                for side in 0..2 {
                    if self.panel(side).path == path {
                        self.panel_mut(side).focus(&name);
                    }
                }
            }
        }
        self.ws.focus_after_listing.retain(|(p, _)| *p != path);
        self.after_change();
    }

    /// After a reload of `path`: if a shell menu verb was waiting to show
    /// its new item there, puts the cursor on it (exactly one new item and
    /// the cursor not moved by the user meanwhile). The wait ends after one
    /// new item, several, a moved cursor, another folder or the deadline.
    fn focus_new_item(&mut self, path: &Path) {
        let Some(wait) = &self.ws.focus_new else { return };
        let panel = self.panel(wait.side);
        if panel.path != wait.folder || Instant::now() > wait.deadline {
            self.ws.focus_new = None;
            return;
        }
        if wait.folder != path {
            return;
        }
        let after: NameSet = panel.entries.iter().filter(|e| e.name != "..").map(|e| e.name.clone().into()).collect();
        if after.difference(&wait.before).next().is_none() {
            return; // nothing yet: the verb may still be working
        }
        let new = single_new(&wait.before, &after).map(|n| n.to_string_lossy().into_owned());
        let unmoved = panel.current().map(|e| &e.name) == wait.cursor.as_ref();
        let side = wait.side;
        self.ws.focus_new = None;
        if let (Some(name), true) = (new, unmoved) {
            self.panel_mut(side).focus(&name);
        }
    }

    /// Lists every tab's folder on worker threads, the visible tabs first;
    /// each answer is a `Message::Restored`. Tabs on the same folder share
    /// one listing.
    pub(in crate::app) fn restore_tabs(&mut self) -> Task<Message> {
        let visible = (0..2).map(|side| self.panel(side).path.clone());
        let all = self.ws.sides.iter().flat_map(|s| s.tabs.iter().map(|t| t.path.clone()));
        let paths: Vec<PathBuf> = visible.chain(all).collect();
        let mut tasks = Vec::new();
        for path in paths {
            if !self.ws.restoring.insert(path.clone()) {
                continue;
            }
            tasks.push(Task::perform(
                async move {
                    let (tx, rx) = iced::futures::channel::oneshot::channel();
                    let dir = path.clone();
                    std::thread::spawn(move || {
                        let _ = tx.send(read_restored(&dir));
                    });
                    let result = rx.await.unwrap_or_else(|_| Err("listing thread failed".into()));
                    (path, result)
                },
                |(path, result)| Message::Restored(path, result),
            ));
        }
        Task::batch(tasks)
    }

    /// Fills the tabs still on `path` (the user may have moved on) with its
    /// listing; a folder that is gone gives way to its closest parent.
    pub(in crate::app) fn tab_restored(&mut self, path: PathBuf, result: Result<(PathBuf, Vec<Entry>), String>) {
        if !self.ws.restoring.remove(&path) {
            return;
        }
        crate::startup::mark(&format!("tab listed: {}", path.display()));
        match result {
            Ok((found, entries)) => {
                for tab in self.ws.sides.iter_mut().flat_map(|s| s.tabs.iter_mut()).filter(|t| t.path == path) {
                    tab.path = found.clone();
                    tab.apply_listing(entries.clone());
                }
            }
            Err(e) => self.error(format!("{}: {e}", path.display())),
        }
        self.after_change();
    }

    /// Whether the visible tab of `side` waits for its startup listing.
    pub(super) fn restoring(&self, side: usize) -> bool {
        self.ws.restoring.contains(&self.panel(side).path)
    }
}

//! Tabs, quick search and filter, inline rename and the path bar.

use super::*;

impl App {
    /// Ends an in-place rename (keeping the new name), path editing and
    /// quick search — e.g. when the user clicks elsewhere.
    pub(in crate::app) fn leave_edits(&mut self) {
        self.ws.path_edit = None;
        self.ws.quick_search = None;
        self.ws.filter_edit = None;
        if self.ws.rename.is_some() {
            self.commit_rename();
        }
        self.tree_leave_naming();
    }

    // ---- tabs -------------------------------------------------------------

    pub(in crate::app) fn open_tab(&mut self, side: usize, path: PathBuf, switch: bool) -> Task<Message> {
        if !switch {
            // Opened in the background: the tab appears once its folder is
            // listed, as there's nowhere to show progress.
            let dir = path.clone();
            return match wait_briefly(move || vfs::list(&dir, true).map_err(|e| e.to_string())) {
                Ok(result) => {
                    self.add_background_tab(side, path, result);
                    Task::none()
                }
                Err(later) => Task::perform(later, move |result| Message::BackgroundTab(side, path.clone(), result)),
            };
        }
        self.ws.nav[side] = None;
        let panel = self.panel(side).clone();
        let same = panel.path == path;
        let s = &mut self.ws.sides[side];
        s.tabs.insert(s.current + 1, panel);
        s.current += 1;
        self.ws.active = side;
        if same { self.list_in_background(path) } else { self.start_nav(side, Nav::to(path)) }
    }

    /// Adds a tab on `path` right after the current one of `side`, which
    /// stays shown (the new tab's history starts from it).
    pub(in crate::app) fn add_background_tab(&mut self, side: usize, path: PathBuf, result: Result<Vec<Entry>, String>) {
        match result {
            Ok(entries) => {
                let mut panel = self.panel(side).clone();
                if panel.path == path {
                    panel.apply_listing(entries);
                } else {
                    panel.arrive(&Nav::to(path), entries);
                }
                let s = &mut self.ws.sides[side];
                s.tabs.insert(s.current + 1, panel);
            }
            Err(e) => self.error(e),
        }
    }

    pub(in crate::app) fn close_tab(&mut self, side: usize, index: usize) -> Task<Message> {
        let s = &mut self.ws.sides[side];
        if s.tabs.len() <= 1 || index >= s.tabs.len() {
            return Task::none();
        }
        s.tabs.remove(index);
        if s.current > index || s.current >= s.tabs.len() {
            s.current = s.current.saturating_sub(1);
        }
        self.ws.nav[side] = None;
        let path = self.panel(side).path.clone();
        self.list_in_background(path)
    }

    pub(in crate::app) fn select_tab(&mut self, side: usize, index: usize) -> Task<Message> {
        if index >= self.ws.sides[side].tabs.len() {
            return Task::none();
        }
        self.ws.sides[side].current = index;
        self.ws.nav[side] = None;
        self.after_change();
        // Tabs in the background may be stale.
        let path = self.panel(side).path.clone();
        self.list_in_background(path)
    }

    // ---- quick search -----------------------------------------------------

    pub(in crate::app) fn quick_search_type(&mut self, typed: &str) -> Task<Message> {
        let side = self.ws.active;
        let mut text = match &self.ws.quick_search {
            Some(q) if q.side == side => q.text.clone(),
            _ => String::new(),
        };
        text.push_str(typed);
        let panel = self.panel(side);
        // Stay on the current entry if it still matches.
        let Some(index) = panel.find_prefix(&text, panel.cursor, true) else {
            // No match: ignore the key but keep the box open.
            return match &self.ws.quick_search {
                Some(q) => self.quick_search_timer(q.seq),
                None => Task::none(),
            };
        };
        let seq = self.ws.quick_search.as_ref().map_or(0, |q| q.seq + 1);
        self.ws.quick_search = Some(QuickSearch { side, text, seq });
        self.jump_to(side, index);
        self.quick_search_timer(seq)
    }

    pub(in crate::app) fn quick_search_back(&mut self) -> Task<Message> {
        let Some(q) = &mut self.ws.quick_search else { return Task::none() };
        q.text.pop();
        q.seq += 1;
        let (side, text, seq) = (q.side, q.text.clone(), q.seq);
        if text.is_empty() {
            self.ws.quick_search = None;
            return Task::none();
        }
        if let Some(index) = self.panel(side).find_prefix(&text, 0, true) {
            self.jump_to(side, index);
        }
        self.quick_search_timer(seq)
    }

    pub(in crate::app) fn quick_search_step(&mut self, forward: bool) -> Task<Message> {
        let Some(q) = &mut self.ws.quick_search else { return Task::none() };
        q.seq += 1;
        let (side, text, seq) = (q.side, q.text.clone(), q.seq);
        let panel = self.panel(side);
        let len = panel.entries.len().max(1);
        let from = if forward { (panel.cursor + 1) % len } else { (panel.cursor + len - 1) % len };
        if let Some(index) = panel.find_prefix(&text, from, forward) {
            self.jump_to(side, index);
        }
        self.quick_search_timer(seq)
    }

    fn quick_search_timer(&self, seq: u64) -> Task<Message> {
        delayed(QUICK_SEARCH_TIMEOUT, Message::QuickSearchTimeout(seq))
    }

    // ---- quick filter -----------------------------------------------------

    /// Sets the active panel's quick filter and keeps the cursor in view.
    pub(in crate::app) fn set_filter(&mut self, filter: String) -> Task<Message> {
        let rows = self.panel_rows(self.ws.active);
        let panel = self.panel_mut(self.ws.active);
        panel.set_filter(&filter);
        panel.ensure_visible(rows);
        Task::none()
    }

    fn jump_to(&mut self, side: usize, index: usize) {
        let rows = self.panel_rows(side);
        let panel = self.panel_mut(side);
        panel.set_cursor(index);
        panel.ensure_visible(rows);
    }

    // ---- inline rename ----------------------------------------------------

    pub(in crate::app) fn start_rename(&mut self) -> Task<Message> {
        let side = self.ws.active;
        let Some(entry) = self.panel(side).current().filter(|e| !e.is_parent()) else {
            return Task::none();
        };
        let is_dir = entry.is_dir();
        let mut rename = InlineRename {
            side,
            src: entry.path.clone(),
            text: entry.file_name().to_owned(),
            is_dir,
            part: Part::initial(is_dir),
        };
        let select = rename.select(Part::initial(is_dir));
        self.ws.path_edit = None;
        self.ws.rename = Some(rename);
        // Focus the input, then select the stem.
        iced::widget::operation::focus(rename_input_id()).chain(select)
    }

    pub(in crate::app) fn commit_rename(&mut self) {
        let Some(InlineRename { side, src, text, .. }) = self.ws.rename.take() else { return };
        let name = text.trim();
        let Some(parent) = src.parent() else { return };
        if name.is_empty() || src.file_name().is_some_and(|n| n == name) {
            return;
        }
        let dst = parent.join(name);
        if vfs::is_virtual(&src) {
            let title = format!("Renaming {} → {name}", src.file_name().unwrap_or_default().to_string_lossy());
            let task = self.start_job(Job::Rename { from: src, to: dst }, title);
            if let Some(job) = self.jobs.last_mut() {
                job.focus = Some((side, name.to_owned()));
            }
            self.deferred.push(task);
            return;
        }
        // Allow case-only renames, which "exist" on Windows.
        let result = if dst.exists() && !ops::same_path(&src, &dst) {
            Err(io::Error::new(io::ErrorKind::AlreadyExists, format!("'{name}' already exists")))
        } else {
            std::fs::rename(&src, &dst)
        };
        let ok = result.is_ok();
        if ok {
            self.push_undo(rc_core::undo::UndoStep::renamed(src.clone(), dst.clone()));
        }
        self.offer_elevation_for(&result, Job::Rename { from: src.clone(), to: dst.clone() }, &src);
        self.report(result);
        // Search results show the hit under its new name (before the
        // refresh would drop the old path).
        let mut focus = name.to_owned();
        if ok {
            for s in 0..2 {
                if let Some(n) = self.panel_mut(s).result_renamed(&src, &dst) {
                    if s == side {
                        focus = n;
                    }
                }
            }
        }
        self.reload_panels();
        if ok {
            self.focus_after_reload(side, &focus);
            self.after_change();
        }
    }

    // ---- path bar ---------------------------------------------------------

    pub(in crate::app) fn path_edit_key(&mut self, named: Option<Named>) -> Task<Message> {
        let Some(edit) = &mut self.ws.path_edit else { return Task::none() };
        let count = edit.suggestions.len();
        match named {
            Some(Named::Escape) => self.ws.path_edit = None,
            Some(Named::ArrowDown) if count > 0 => {
                edit.selected = Some(edit.selected.map_or(0, |i| (i + 1) % count));
            }
            Some(Named::ArrowUp) if count > 0 => {
                edit.selected = Some(edit.selected.map_or(count - 1, |i| (i + count - 1) % count));
            }
            Some(Named::Tab) if count > 0 => {
                // Complete to the highlighted (or first) suggestion and keep going.
                let pick = &edit.suggestions[edit.selected.unwrap_or(0)];
                let mut text = pick.display().to_string();
                if !text.ends_with(MAIN_SEPARATOR) {
                    text.push(MAIN_SEPARATOR);
                }
                edit.text = text;
                return Task::batch([self.refresh_suggestions(), iced::widget::operation::move_cursor_to_end(path_input_id())]);
            }
            _ => {}
        }
        Task::none()
    }

    /// Recomputes the folder suggestions for the typed path. Folders are
    /// read in the background (`Message::Subfolders`): typing a network
    /// path must not block.
    pub(in crate::app) fn refresh_suggestions(&mut self) -> Task<Message> {
        let Some(side) = self.ws.path_edit.as_ref().map(|e| e.side) else { return Task::none() };
        let base = self.panel(side).path.clone();
        let Some(edit) = &mut self.ws.path_edit else { return Task::none() };
        edit.selected = None;
        edit.suggestions.clear();

        let raw = edit.text.trim().trim_matches('"');
        if raw.is_empty() {
            return Task::none();
        }
        let path = resolve_typed_path(raw, &base);
        let ends_with_sep = raw.ends_with(['\\', '/']) || (raw.len() == 2 && raw.ends_with(':'));
        let (dir, prefix) = if ends_with_sep {
            (path.clone(), String::new())
        } else if let Some((server, share)) = vfs::unc_share_parent(&path) {
            // `\\server\sh`: the server's shares.
            (server, share.to_lowercase())
        } else {
            match (path.parent(), path.file_name()) {
                (Some(parent), Some(name)) => (parent.to_path_buf(), name.to_string_lossy().to_lowercase()),
                _ => return Task::none(),
            }
        };

        if edit.cache.as_ref().is_none_or(|(cached, _)| *cached != dir) {
            edit.cache = Some((dir.clone(), None));
            return Task::perform(
                async move {
                    let (tx, rx) = iced::futures::channel::oneshot::channel();
                    let d = dir.clone();
                    std::thread::spawn(move || {
                        let _ = tx.send(list_subfolders(&d));
                    });
                    (dir, rx.await.unwrap_or_default())
                },
                |(dir, names)| Message::Subfolders(dir, names),
            );
        }
        let Some((_, Some(names))) = &edit.cache else { return Task::none() };
        edit.suggestions = names
            .iter()
            .filter(|n| n.to_lowercase().starts_with(&prefix))
            .take(MAX_SUGGESTIONS)
            .map(|n| dir.join(n))
            .collect();
        // Don't suggest exactly what's already typed.
        if edit.suggestions.len() == 1 && normalize_lexically(&edit.suggestions[0]) == normalize_lexically(&path) {
            edit.suggestions.clear();
        }
        Task::none()
    }

    pub(in crate::app) fn submit_path(&mut self) -> Task<Message> {
        let Some(edit) = self.ws.path_edit.as_ref() else { return Task::none() };
        let raw = edit.text.trim().trim_matches('"').to_string();
        if raw.is_empty() {
            self.ws.path_edit = None;
            return Task::none();
        }
        let path = resolve_typed_path(&raw, &self.panel(edit.side).path);
        self.go_to_path(path)
    }

    /// Navigates the edited side to `path`: a folder, or a file to focus.
    pub(in crate::app) fn go_to_path(&mut self, path: PathBuf) -> Task<Message> {
        let Some(edit) = self.ws.path_edit.take() else { return Task::none() };
        self.start_nav_to(edit.side, Nav::to(normalize_lexically(&path)), true)
    }
}

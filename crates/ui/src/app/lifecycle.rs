//! Session, config, quit and drive icons.

use super::*;

impl App {
    /// The session: the first main window's state in the old fields, the
    /// other windows' in `windows`.
    fn session(&self) -> Session {
        let first = self.ws.all().next().expect("a main window");
        Session {
            width: first.window_width,
            height: first.window_height,
            active: first.active,
            left: workspace::side_state(&first.sides[0]),
            right: workspace::side_state(&first.sides[1]),
            hotlist: self.hotlist.clone(),
            hotlist_tree: first.tree.shown,
            hide_left: first.tree.hide_left,
            tree_width: first.tree.width,
            compare: self.compare_unsaved,
            recent_commands: self.recent_commands.iter().map(|c| c.id().to_owned()).collect(),
            skipped_update: self.skipped_update.clone(),
            terminal_zoom: self.term_zoom,
            terminal_drop: (self.term_drop_h != term::DROP_DEFAULT_H).then_some(self.term_drop_h),
            terminal_window: self.term_win_place.map(Into::into),
            terminal_detached: self.term_win.is_some() || self.term_detach_next,
            tool_windows: self.tool_places.iter().map(|(k, p)| (k.clone(), (*p).into())).collect(),
            panel_zoom: self.panel_zoom,
            hide_markdown_toc: !self.md_toc,
            split: first.split,
            du_split: self.du_split,
            columns: self.columns,
            window: first.placement.map(Into::into),
            editor: String::new(),
            windows: self.window_states(),
        }
    }

    /// Re-reads `config.toml` if it changed since the last read and applies
    /// it (key bindings, colours). A broken file keeps the previous settings
    /// and reports the error.
    pub(in crate::app) fn refresh_config(&mut self) {
        let stamp = crate::config::file().and_then(|p| std::fs::metadata(p).ok()).and_then(|m| m.modified().ok());
        if self.config_stamp == Some(stamp) {
            return;
        }
        let first = self.config_stamp.is_none();
        self.config_stamp = Some(stamp);
        match self.apply_config() {
            Ok(()) if !self.config_notes.is_empty() => {
                self.error(format!("config.toml: {}", self.config_notes.join("; ")));
            }
            Ok(()) if !first => self.info("Settings reloaded"),
            Ok(()) => {}
            Err(e) => self.error(format!("Bad config: {e}")),
        }
    }

    /// Reads `config.toml` now (after the settings view wrote it) and
    /// applies it; `refresh_config` then sees it unchanged.
    pub(in crate::app) fn reload_config(&mut self) -> Result<(), String> {
        let stamp = crate::config::file().and_then(|p| std::fs::metadata(p).ok()).and_then(|m| m.modified().ok());
        self.config_stamp = Some(stamp);
        self.apply_config()
    }

    /// Loads `config.toml` and applies it (key bindings, colours); a broken
    /// file keeps the previous settings.
    fn apply_config(&mut self) -> Result<(), String> {
        let config = crate::config::load()?;
        let keymap = keymap::Keymap::new(&config.keys).map_err(|e| format!("config.toml [keys]: {e}"))?;
        let colors = config.colors().map_err(|e| format!("config.toml: {e}"))?;
        let term_colors = config.terminal_colors().map_err(|e| format!("config.toml: {e}"))?;
        if let Some(compare) = config.compare {
            self.compare_opts = compare.into();
        }
        let (cmds, keys, notes) = crate::config::resolve_user_commands(&config, &keymap);
        self.user_cmds = cmds;
        self.user_keys = keys;
        self.config_notes = notes;
        let font = |c: &crate::config::Config| (c.terminal_font.clone(), c.terminal_font_size);
        if font(&config) != font(&self.config) {
            self.term_metrics.get_mut().clear();
        }
        self.config = config;
        self.git_missing = false; // look for git again
        self.keymap = keymap;
        theme::set(colors);
        theme::set_term(term_colors);
        theme::set_term_ansi(theme::preset(&self.config.theme).map_or(theme::TERM_DARK_ANSI, |p| p.ansi));
        term::set_bold_bright(self.config.terminal_bold_is_bright);
        self.refresh_terms();
        Ok(())
    }

    /// Opens `path` in the editor from `config.toml` (F4, Shift+F4).
    pub(in crate::app) fn edit_file(&mut self, path: &Path, name: &str) {
        self.refresh_config();
        self.ws.status = Some(match crate::editor::launch(&self.config.editor, path) {
            Ok(_) => (format!("Editing {name}"), Tone::Success),
            Err(e) => (format!("Can't start the editor: {e}"), Tone::Error),
        });
    }

    /// Ctrl+F9: an external terminal in the active panel's folder (the nearest real one
    /// above an archive or server location).
    pub(in crate::app) fn open_terminal(&mut self) {
        self.refresh_config();
        let dir = self.panel(self.ws.active).path.ancestors().find(|p| !vfs::is_virtual(p) && p.is_dir()).map(Path::to_owned);
        self.ws.status = Some(match dir {
            None => ("No folder on disk here to open a terminal in".into(), Tone::Error),
            Some(dir) => match crate::terminal::launch(&self.config.terminal, &dir) {
                Ok(()) => (format!("Terminal opened in {}", dir.display()), Tone::Success),
                Err(e) => (format!("Can't start the terminal: {e}"), Tone::Error),
            },
        });
    }

    /// Writes `compare_opts` to `config.toml` `[compare]`; when that fails
    /// they're kept in the session instead.
    pub(in crate::app) fn save_compare(&mut self) -> Result<(), String> {
        let state = crate::config::CompareState::from(self.compare_opts);
        if let Err(e) = crate::config::write(&[crate::config::Edit::Compare(state)]) {
            self.compare_unsaved = Some(state);
            self.save_session();
            return Err(e);
        }
        if self.compare_unsaved.take().is_some() {
            self.save_session();
        }
        self.reload_config()
    }

    pub(in crate::app) fn save_session(&self) {
        if let Err(e) = session::save(&self.session()) {
            eprintln!("could not save session: {e}");
        }
    }

    /// Reads the windows' positions, then saves the session and exits
    /// (`Message::Quit`).
    pub(in crate::app) fn quit(&self) -> Task<Message> {
        self.net.cancel();
        let main = self.read_window_places().chain(Task::done(Message::Quit(None)));
        // The detached terminal's and the tool windows' places first, for the session.
        let tools = self.read_tool_places();
        match &self.term_win {
            Some(w) => self.read_term_win_place(w.id).chain(tools).chain(main),
            None => tools.chain(main),
        }
    }

    /// After a folder on drive `path` listed: reads that drive's icon again
    /// (at most every 10 s), so a network drive that was offline when its
    /// icon was first read stops showing the red cross once it's back.
    pub(in crate::app) fn refresh_drive_icon(&mut self, path: &Path) -> Task<Message> {
        let Some(drive) = self.drives.iter().find(|d| path.starts_with(d.as_str())).cloned() else {
            return Task::none();
        };
        if self.drive_icon_at.get(&drive).is_some_and(|at| at.elapsed() < Duration::from_secs(10)) {
            return Task::none();
        }
        self.read_drive_icons(vec![drive])
    }

    /// Reads the icons of `drives` on a worker thread (`Message::DriveIcons`):
    /// the shell may ask a network drive's server, which can be slow.
    pub(in crate::app) fn read_drive_icons(&mut self, drives: Vec<String>) -> Task<Message> {
        let now = Instant::now();
        for drive in &drives {
            self.drive_icon_at.insert(drive.clone(), now);
        }
        Task::perform(
            async {
                let (tx, rx) = iced::futures::channel::oneshot::channel();
                std::thread::spawn(move || {
                    let icons = rc_platform::drive_icons(&drives);
                    let _ = tx.send(drives.into_iter().zip(icons).collect());
                });
                rx.await.unwrap_or_default()
            },
            Message::DriveIcons,
        )
    }

    pub(in crate::app) fn after_change(&mut self) {
        let rows = [self.panel_rows(0), self.panel_rows(1)];
        for (side, rows) in self.ws.sides.iter_mut().zip(rows) {
            side.tabs[side.current].ensure_visible(rows);
        }
    }
}

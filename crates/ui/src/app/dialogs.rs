//! Opening and answering the copy/move/delete/... dialogs.

use super::*;

impl App {
    // ---- dialogs ----------------------------------------------------------

    pub(in crate::app) fn open_transfer(&mut self, is_move: bool, sources: Vec<PathBuf>, target: &Path) -> Task<Message> {
        if sources.is_empty() {
            return Task::none();
        }
        if let Some(msg) = archive_transfer_problem(is_move, &sources, target) {
            self.info(msg);
            return Task::none();
        }
        let mut input = remote::display(target);
        // A trailing separator says "into this folder" (on a server that
        // spares asking it whether the target is a folder).
        let sep = if remote::is_remote(target) { '/' } else { MAIN_SEPARATOR };
        if !input.ends_with(['/', '\\']) {
            input.push(sep);
        }
        let base = self.panel(self.ws.active).path.clone();
        self.open_dialog(Dialog::Transfer { is_move, sources, base, input })
    }

    pub(in crate::app) fn open_dialog(&mut self, dialog: Dialog) -> Task<Message> {
        self.leave_edits();
        self.ws.dialog = Some(dialog);
        self.ws.dialog_focus = None;
        Task::batch([iced::widget::operation::focus(dialog_input_id()), iced::widget::operation::select_all(dialog_input_id())])
    }

    /// Enter: the focused button (Cancel or the default one).
    pub(in crate::app) fn dialog_enter(&mut self) -> Task<Message> {
        if self.ws.dialog_focus == Some(0) {
            self.ws.dialog = None;
            self.ws.dialog_focus = None;
            return Task::none();
        }
        self.submit_dialog()
    }

    pub(in crate::app) fn submit_dialog(&mut self) -> Task<Message> {
        self.ws.dialog_focus = None;
        let Some(dialog) = self.ws.dialog.take() else { return Task::none() };
        match dialog {
            Dialog::Transfer { is_move, sources, base, input } => {
                let target = resolve_typed_path(input.trim(), &base);
                if let Some(msg) = archive_transfer_problem(is_move, &sources, &target) {
                    self.info(msg);
                    return Task::none();
                }
                match ops::plan_transfer(&sources, &target) {
                    Ok(transfers) => {
                        let title = format!(
                            "{} {} → {}",
                            if is_move { "Moving" } else { "Copying" },
                            describe(&sources),
                            target.display()
                        );
                        let job = if is_move { Job::Move(transfers) } else { Job::Copy(transfers) };
                        return self.start_job(job, title);
                    }
                    Err(msg) => self.error(msg),
                }
            }
            Dialog::MakeDir { input } => {
                let name = input.trim();
                if name.is_empty() {
                    return Task::none();
                }
                let dir = self.panel(self.ws.active).path.clone();
                if vfs::in_archive(&dir) {
                    let first = Path::new(name).components().next().map(|c| c.as_os_str().to_string_lossy().into_owned());
                    let task = self.start_job(Job::MakeDir(dir.join(name)), format!("Creating folder {name}"));
                    if let (Some(job), Some(first)) = (self.jobs.last_mut(), first) {
                        job.focus = Some((self.ws.active, first));
                    }
                    return task;
                }
                let made = rc_core::undo::missing_dirs(&dir.join(name));
                let panel = self.panel_mut(self.ws.active);
                let result = std::fs::create_dir_all(panel.path.join(name)).and_then(|_| panel.reload());
                if result.is_ok() {
                    self.push_undo(rc_core::undo::UndoStep::made_dirs(made));
                }
                let path = dir.join(name);
                self.offer_elevation_for(&result, Job::MakeDir(path.clone()), &path);
                let panel = self.panel_mut(self.ws.active);
                // Focus the first component of what was created ("a\b" → "a").
                if let Some(first) = Path::new(name).components().next() {
                    panel.focus(&first.as_os_str().to_string_lossy());
                }
                self.after_change();
                self.report(result);
            }
            Dialog::EditNew { input } => {
                let name = input.trim();
                if name.is_empty() {
                    return Task::none();
                }
                let path = self.panel(self.ws.active).path.join(name);
                if vfs::in_archive(&path) {
                    return self.new_in_archive(path, name);
                }
                let created = !path.exists();
                if created {
                    let made = path
                        .parent()
                        .map_or(Ok(()), std::fs::create_dir_all)
                        .and_then(|_| std::fs::File::create_new(&path).map(drop));
                    if let Err(e) = made {
                        self.error(format!("Can't create {name}: {e}"));
                        return Task::none();
                    }
                    self.push_undo(rc_core::undo::UndoStep::new_file(path.clone()));
                    let panel = self.panel_mut(self.ws.active);
                    let _ = panel.reload();
                    if let Some(first) = Path::new(name).components().next() {
                        panel.focus(&first.as_os_str().to_string_lossy());
                    }
                    self.after_change();
                }
                self.edit_file(&path, name);
            }
            Dialog::Split { src, size, target, input } => return self.split_submit(src, size, target, input),
            Dialog::Unpack { archives, base, input } => {
                let target = resolve_typed_path(input.trim().trim_matches('"'), &base);
                if vfs::in_archive(&target) {
                    self.info("Can't unpack into an archive");
                    return Task::none();
                }
                let title = format!("Unpacking {} → {}", describe(&archives), target.display());
                return self.start_job(Job::Unpack { archives, target }, title);
            }
            Dialog::Password { archive, input, retry } => match vfs::try_password(&archive, &input) {
                Ok(true) => {
                    self.success("Password accepted");
                    if let Some(side) = retry {
                        return self.start_nav(side, Nav::to(archive));
                    }
                }
                Ok(false) => {
                    self.error("Wrong password");
                    self.ws.dialog = Some(Dialog::Password { archive, input: String::new(), retry });
                    return iced::widget::operation::focus(dialog_input_id());
                }
                Err(e) => self.error(format!("Can't open the archive: {e}")),
            },
            Dialog::Delete { paths, to_trash } => {
                // No recycle bin inside archives.
                let to_trash = to_trash && !paths.iter().any(|p| vfs::is_virtual(p));
                let verb = if to_trash { "Recycling" } else { "Deleting" };
                let title = format!("{verb} {}", describe(&paths));
                let id = self.next_job_id;
                let task = self.start_job(Job::Delete { paths: paths.clone(), to_trash }, title);
                self.du_delete_started(id, &paths);
                return task;
            }
            Dialog::Hotlist(menu) => {
                let selected = menu.selected;
                self.ws.dialog = Some(Dialog::Hotlist(menu));
                return self.hotlist_pick(selected);
            }
            Dialog::History { selected } => return self.history_pick(selected),
            Dialog::Palette(palette) => {
                let selected = palette.selected;
                self.ws.dialog = Some(Dialog::Palette(palette));
                return self.palette_pick(selected);
            }
            Dialog::RemoveGroup { path, .. } => self.tree_remove_now(&path),
            Dialog::CloseTerm { ids, .. } => self.close_term_now(&ids),
            Dialog::QuitTerms => return self.quit(),
            Dialog::Undo { .. } => return self.run_undo(),
            Dialog::Elevate { job, .. } => return self.start_elevated_job(job),
            Dialog::HotEdit { path, name, comment, back, .. } => {
                if let Some(item) = crate::hotlist::get_mut(&mut self.hotlist, &path) {
                    item.set_note(&name, &comment);
                    self.save_session();
                }
                if let Some((at, selected)) = back {
                    self.ws.dialog = Some(Dialog::Hotlist(hotlist::HotlistMenu { at, selected, ..Default::default() }));
                }
            }
            // Its buttons send their own messages.
            Dialog::Update(d) => self.ws.dialog = Some(Dialog::Update(d)),
            Dialog::Checksum(d) => self.ws.dialog = Some(Dialog::Checksum(d)),
            Dialog::Attrib(d) => self.ws.dialog = Some(Dialog::Attrib(d)),
            Dialog::ShareLogin(d) => self.ws.dialog = Some(Dialog::ShareLogin(d)),
            Dialog::Pack(d) => self.ws.dialog = Some(Dialog::Pack(d)),
            Dialog::Compare { opts } => {
                let changed = self.compare_opts != opts;
                self.compare_opts = opts;
                if changed {
                    if let Err(e) = self.save_compare() {
                        self.error(format!("Compare options not saved: {e}"));
                    }
                }
                return self.compare_dirs();
            }
        }
        Task::none()
    }
}

//! Running a `Command` (`App::run`) and the paths it works on.

use super::*;

impl App {
    #[allow(clippy::unit_arg)] // `Ok(panel.move_cursor(..))` reads better here
    pub(in crate::app) fn run(&mut self, cmd: Command) -> Task<Message> {
        use Command::*;
        self.ws.status = None;
        self.ws.quick_search = None;
        // With the tree focused, commands act on the last active panel as if
        // it had the focus; ones that need typing there move the focus.
        if self.tree_focused() && hotlist_tree::takes_focus(cmd) {
            self.ws.tree.focused = false;
        }
        let rows = self.panel_rows(self.ws.active);
        let page = rows.saturating_sub(1).max(1) as isize;
        let active = self.ws.active;
        let other = 1 - active;
        if self.left_hidden() && matches!(cmd, CompareDirs | CompareDirsOptions | CompareFiles | SyncOtherPanel | SyncFolders) {
            self.info("The left panel is hidden: show it first (Show left button / command)");
            return Task::none();
        }

        // In archives: zips, tars and gz files can be changed (as jobs), others can't; nothing can
        // be edited in place. `bool` = allowed in a zip or tar.
        let refused = match cmd {
            // Files in archives are edited as temp copies (`archive_edit`).
            Edit | EditNew if remote::is_remote(&self.panel(active).path) || mtp::is_mtp(&self.panel(active).path) => {
                Some(("edit files", false))
            }
            Edit => None,
            // A new file in an archive is added, then edited as a temp copy.
            EditNew => Some(("create files", true)),
            MultiRename => Some(("multi-rename", false)),
            MakeDir => Some(("create folders", true)),
            Rename => Some(("rename", true)),
            Delete | DeletePermanent => Some(("delete", true)),
            _ => None,
        };
        if let Some((what, zip_ok)) = refused {
            if self.refuse_in_archive(active, what, zip_ok) {
                return Task::none();
            }
        }

        // Commands that touch more than the active panel or open dialogs.
        match cmd {
            Quit => return self.request_quit(),
            View => return self.view_file(),
            DetachViewer => return self.detach_viewer(),
            NewWindow => return self.new_window(),
            CloseWindow => return self.close_window(),
            QuickView => {
                self.toggle_quick_view();
                return Task::none();
            }
            MultiRename => return self.open_multi_rename(),
            CompareFiles => return self.open_file_diff(),
            DetachDiff => return self.detach_diff(),
            FindFiles => return self.open_find(),
            SyncFolders => return self.open_sync(),
            BranchView => return self.branch_view(),
            CalcChecksum => return self.calc_checksum(),
            SetAttrib => return self.open_attrib(),
            VerifyChecksum => return self.verify_checksum(),
            SplitFile => return self.open_split(),
            CombineFiles => return self.combine_files(),
            DiskUsage => return self.open_disk_usage(),
            Connect => return self.open_connect(),
            Disconnect => return self.disconnect(),
            Help => return self.open_help(),
            CheckForUpdates => return self.check_for_updates(),
            Configuration => return self.open_settings(),
            CommandPalette => return self.open_palette(),
            Undo => return self.ask_undo(),
            Edit => {
                if let Some(e) = self.panel(active).current().filter(|e| e.kind == EntryKind::File) {
                    let (path, name) = (e.path.clone(), e.name.clone());
                    if vfs::is_virtual(&path) {
                        return self.edit_in_archive(path);
                    }
                    self.edit_file(&path, &name);
                }
                return Task::none();
            }
            EditConfig => {
                if let Err(e) = crate::config::create_if_missing("", Some(self.compare_opts.into())) {
                    self.error(format!("Can't create config.toml: {e}"));
                } else if let Some(path) = crate::config::file() {
                    self.edit_file(&path, "config.toml");
                }
                return Task::none();
            }
            EditNew => {
                let input = self
                    .panel(active)
                    .current()
                    .filter(|e| e.kind == EntryKind::File)
                    .map_or_else(String::new, |e| e.name.clone());
                return self.open_dialog(Dialog::EditNew { input });
            }
            SwitchPanel => {
                // Quick view keeps the focus off the preview (only the tree takes it).
                if self.ws.quick_view.is_some() {
                    if self.tree_visible() {
                        self.ws.tree.focused = !self.ws.tree.focused;
                    }
                    return Task::none();
                }
                self.switch_focus();
                return Task::none();
            }
            SyncOtherPanel => {
                let path = self.panel(active).path.clone();
                return self.start_nav(other, Nav::to(path));
            }
            Copy | Move => {
                let sources = self.target_paths(active);
                if sources.is_empty() {
                    return Task::none();
                }
                let target = self.panel(other).path.clone();
                return self.open_transfer(cmd == Move, sources, &target);
            }
            CopyToClipboard | CutToClipboard => return self.clip_files(cmd == CutToClipboard),
            PasteFromClipboard => return self.paste_files(),
            Rename => return self.start_rename(),
            MakeDir => return self.open_dialog(Dialog::MakeDir { input: String::new() }),
            Pack => return self.open_pack(),
            Unpack => return self.open_unpack(),
            InternalTerminal => return self.open_term(),
            DropTerminal => return self.toggle_drop(),
            ToggleTerminal => return self.toggle_term(),
            DetachTerminal => return self.toggle_detach(),
            NewTerminal => return self.new_term(),
            NextTerminal | PrevTerminal => {
                self.cycle_term(if cmd == NextTerminal { 1 } else { -1 });
                return Task::none();
            }
            CloseTerminal => {
                self.close_shown_term();
                return Task::none();
            }
            TerminalFolderToPanel => return self.term_folder_to_panel(),
            SendFolderToTerminal => return self.send_folder_to_terminal(),
            SplitTerminalRight => return self.split_term(iced::widget::pane_grid::Axis::Vertical),
            SplitTerminalDown => return self.split_term(iced::widget::pane_grid::Axis::Horizontal),
            // In a terminal they zoom it; over the panels, the file lists.
            TerminalZoomIn | TerminalZoomOut | TerminalZoomReset => {
                let step = match cmd {
                    TerminalZoomIn => Some(1),
                    TerminalZoomOut => Some(-1),
                    _ => None,
                };
                if self.ws.screen.is_some() || self.drop_keys_term().is_some() {
                    return self.zoom_term(None, step);
                }
                self.zoom_panels(step);
                return Task::none();
            }
            FocusTerminalLeft | FocusTerminalRight | FocusTerminalUp | FocusTerminalDown => {
                use iced::widget::pane_grid::Direction;
                let dir = match cmd {
                    FocusTerminalLeft => Direction::Left,
                    FocusTerminalRight => Direction::Right,
                    FocusTerminalUp => Direction::Up,
                    _ => Direction::Down,
                };
                self.focus_term_pane(dir);
                return Task::none();
            }
            MoveTerminalLeft | MoveTerminalRight | MoveTerminalUp | MoveTerminalDown => {
                use iced::widget::pane_grid::Direction;
                let dir = match cmd {
                    MoveTerminalLeft => Direction::Left,
                    MoveTerminalRight => Direction::Right,
                    MoveTerminalUp => Direction::Up,
                    _ => Direction::Down,
                };
                self.move_term_pane(dir);
                return Task::none();
            }
            ZoomTerminalPane => {
                self.zoom_term_pane();
                return Task::none();
            }
            Terminal => {
                self.open_terminal();
                return Task::none();
            }
            Hotlist => {
                self.open_hotlist();
                return self.popup_snap();
            }
            HotlistTree => return self.toggle_tree(),
            HotlistTreeHideLeft => return self.toggle_hide_left(),
            DirHistory => {
                self.open_history();
                return self.popup_snap();
            }
            Delete | DeletePermanent => {
                let paths = self.target_paths(active);
                if paths.is_empty() {
                    return Task::none();
                }
                self.ws.dialog = Some(Dialog::Delete { paths, to_trash: cmd == Delete });
                self.ws.dialog_focus = None;
                return Task::none();
            }
            NewTab => {
                let path = self.panel(active).path.clone();
                return self.open_tab(active, path, true);
            }
            CloseTab => return self.close_tab(active, self.ws.sides[active].current),
            NextTab | PrevTab => {
                let s = &self.ws.sides[active];
                let n = s.tabs.len();
                let next = if cmd == NextTab { (s.current + 1) % n } else { (s.current + n - 1) % n };
                return self.select_tab(active, next);
            }
            OpenInNewTab => {
                let dir = self.panel(active).current().filter(|e| e.is_dir()).map(|e| e.path.clone());
                return dir.map_or(Task::none(), |path| self.open_tab(active, path, true));
            }
            Refresh => {
                self.drives = rc_platform::roots();
                self.disk.borrow_mut().clear();
                let path = self.panel(active).path.clone();
                // A phone: forget the cached object ids, the folder is read anew.
                mtp::forget(&path);
                let labels = read_drive_labels(self.drives.clone());
                let icons = self.read_drive_icons(self.drives.clone());
                // The Network list: search the network again.
                let net = if vfs::is_network(&path) { self.start_net_search() } else { Task::none() };
                return Task::batch([self.list_in_background(path.clone()), remote_space(&path), labels, icons, net]);
            }
            Network => return self.open_network(active),
            Devices => return self.open_devices(active),
            QuickFilter => {
                if self.ws.filter_edit == Some(active) {
                    self.ws.filter_edit = None;
                } else {
                    self.leave_edits();
                    self.ws.filter_edit = Some(active);
                }
                return Task::none();
            }
            ToggleSelect { advance } => {
                let panel = self.panel_mut(active);
                // Space also counts a folder's size, like in TC.
                let dir = panel.current().filter(|e| !advance && e.kind == EntryKind::Dir).map(|e| e.name.clone());
                panel.toggle_select_current();
                panel.mark_anchor();
                if advance {
                    panel.move_cursor(1);
                }
                panel.ensure_visible(rows);
                return self.count_dirs(active, dir.into_iter().collect());
            }
            CompareDirs => return self.compare_dirs(),
            CompareDirsOptions => {
                self.ws.dialog = Some(Dialog::Compare { opts: self.compare_opts });
                self.ws.dialog_focus = None;
                return Task::none();
            }
            CountDirSizes => {
                let names = self.panel(active).entries.iter().filter(|e| e.kind == EntryKind::Dir);
                let names = names.map(|e| e.name.clone()).collect();
                return self.count_dirs(active, names);
            }
            Thumbnails => {
                self.toggle_thumbnails();
                return Task::none();
            }
            ToggleHidden => {
                let panel = self.panel_mut(active);
                panel.show_hidden = !panel.show_hidden;
                let state = if panel.show_hidden { "shown" } else { "hidden" };
                self.info(format!("Hidden files {state}"));
                let path = self.panel(active).path.clone();
                return self.list_in_background(path);
            }
            _ => {}
        }

        // Folder changes list the target first, maybe in the background.
        let nav = match cmd {
            Open => match self.panel(active).activate() {
                Activated::Navigate(nav) => Some(nav),
                _ => None,
            },
            GoParent => self.panel(active).parent_nav(),
            GoRoot => self.panel(active).root_nav(),
            HistoryBack => Some(Nav::Back(1)),
            HistoryForward => Some(Nav::Forward(1)),
            _ => None,
        };
        if let Some(nav) = nav {
            return self.start_nav(active, nav);
        }

        if cmd == DeselectAll {
            if let Some((cancel, ..)) = self.ws.comparing.take() {
                cancel.store(true, Ordering::Relaxed);
                self.info("Compare cancelled");
            }
            if let Some(b) = self.ws.branching.take() {
                b.stop();
                self.info("Listing cancelled");
            }
            self.cancel_counts();
        }
        let extend = self.ws.modifiers.shift();
        let panel = self.panel_mut(active);

        // Enter on a file: open it (or mount a disk image). Handled before
        // the shared panel work below because mounting needs &mut self for
        // the drive bar and navigation.
        if cmd == Open {
            if let Activated::File(path) = panel.activate() {
                // Markdown (setting): the viewer, rendered, like F3 (also in
                // archives and on servers, where the viewer reads the file itself).
                if self.config.markdown_in_viewer && markdown::is_markdown(&path) {
                    return self.view_file();
                }
                // Inside an archive: extract to a temp copy first.
                if vfs::is_virtual(&path) {
                    return open_extracted(path);
                }
                // A script (setting): run in a new built-in terminal.
                if self.config.run_scripts_in_terminal && term::script_kind(&path).is_some() {
                    return self.run_script(&path);
                }
                // A disk image mounts instead of opening, like Explorer.
                if is_disk_image(&path) {
                    return mount_disk_image(path, active);
                }
                // Plain file: open with the default app.
                match launch(&path) {
                    Ok(msg) => self.success(msg),
                    Err(e) => self.report(Err(e)),
                }
                return Task::none();
            }
            // Folder / `..` falls through to the shared navigation below.
        }

        let result: io::Result<()> = match cmd {
            // Left / Right only move in the thumbnail grid.
            CursorLeft | CursorRight if !panel.thumbnails => Ok(()),
            CursorUp | CursorDown | PageUp | PageDown | CursorHome | CursorEnd | CursorLeft | CursorRight => {
                let last = panel.entries.len().saturating_sub(1);
                let target = if panel.thumbnails {
                    let page = panel.grid().1.saturating_sub(1).max(1) as isize;
                    match cmd {
                        CursorUp => panel.grid_target(0, -1),
                        CursorDown => panel.grid_target(0, 1),
                        CursorLeft => panel.grid_target(-1, 0),
                        CursorRight => panel.grid_target(1, 0),
                        PageUp => panel.grid_target(0, -page),
                        PageDown => panel.grid_target(0, page),
                        CursorHome => 0,
                        _ => last,
                    }
                } else {
                    let to = match cmd {
                        CursorUp => -1,
                        CursorDown => 1,
                        PageUp => -page,
                        PageDown => page,
                        CursorHome => -(last as isize) - 1,
                        _ => last as isize + 1,
                    };
                    (panel.cursor as isize + to).clamp(0, last as isize) as usize
                };
                // Shift+cursor keys extend the selection from the anchor.
                if extend {
                    panel.select_range_to(target, false);
                } else {
                    panel.set_cursor(target);
                    panel.mark_anchor();
                }
                Ok(())
            }
            CursorBy(n) => Ok(panel.move_cursor(n as isize)),
            // At the root / no history: nothing to do.
            // Open on a non-file (or no current entry) is handled above.
            GoParent | GoRoot | HistoryBack | HistoryForward | Open => Ok(()),
            SelectAll => Ok(panel.select_all()),
            DeselectAll => Ok(panel.deselect_all()),
            SortBy(key) => Ok(panel.sort_by(key)),
            _ => unreachable!("handled above"),
        };
        panel.ensure_visible(rows);
        self.report(result);
        Task::none()
    }

    pub(in crate::app) fn target_paths(&self, side: usize) -> Vec<PathBuf> {
        self.panel(side).targets().into_iter().map(|e| e.path.clone()).collect()
    }
}

//! The big `Message` match: what each message does.

use super::*;

impl App {
    pub(in crate::app) fn handle(&mut self, message: Message) -> Task<Message> {
        if !self.ws.counts.is_empty() {
            self.prune_counts();
        }
        // Grid layouts follow the last drawn size of each side.
        self.sync_grids();
        match message {
            Message::Thumb(key, handle) => self.thumb_done(key, handle),
            Message::Key(key, physical, mods, text, captured) => {
                return self.on_key_in(false, key, physical, mods, text, captured);
            }
            Message::Window(id, msg) if self.tool_windows.contains_key(&id) => return self.tool_window_event(id, *msg),
            Message::Window(id, msg) => return self.window_event(id, *msg),
            Message::ToolPlaced(kind, place) => self.tool_placed(kind, place),
            Message::KeyReleased(key) => {
                if let keyboard::Key::Named(Named::Enter) = key {
                    self.ws.leaked_enter = false;
                }
            }
            Message::WindowFocused => {
                self.ws.focused = true;
                // Messages for no window in particular now run in this one.
                let id = self.ws.id;
                self.ws.set_home(id);
                self.term_looked_at();
            }
            Message::WindowUnfocused => self.ws.focused = false,
            Message::Modifiers(m) => self.ws.modifiers = m,
            Message::Run(cmd) => return self.run(cmd),
            Message::Click(side, index) => {
                self.leave_edits();
                self.focus_panel(side);
                let (ctrl, shift) = (self.ws.modifiers.control(), self.ws.modifiers.shift());
                if ctrl || shift {
                    // Selecting: Ctrl+click toggles, Shift+click picks the
                    // range from the anchor, Ctrl+Shift+click adds it. No
                    // drag, no double click.
                    let panel = self.panel_mut(side);
                    if shift {
                        panel.select_range_to(index, ctrl);
                    } else {
                        panel.toggle_at(index);
                    }
                    self.ws.drag = None;
                    self.ws.last_click = None;
                    return Task::none();
                }
                let panel = self.panel_mut(side);
                // Explorer behaviour: a plain click drops the selection; on a
                // selected item that waits for the release, so the whole
                // selection can still be dragged.
                let on_selected = panel.click_at(index);
                self.ws.drag = Some(Drag {
                    side,
                    start: None,
                    active: false,
                    sources: Vec::new(),
                    right: false,
                    collapse: on_selected,
                    index,
                });
                let now = Instant::now();
                let double = matches!(
                    self.ws.last_click,
                    Some((s, i, t)) if s == side && i == index && now - t < DOUBLE_CLICK
                );
                if double {
                    self.ws.last_click = None;
                    self.ws.drag = None;
                    return self.run(Command::Open);
                }
                self.ws.last_click = Some((side, index, now));
            }
            Message::SweepPress(side, index) => return self.sweep_press(side, index),
            Message::SweepMove(side, y) => {
                if let Some(sweep) = self.ws.sweep.as_mut().filter(|s| s.side == side) {
                    sweep.local_y = Some(y);
                }
            }
            Message::SweepTick => return self.sweep_tick(),
            Message::MiddleClick(side, index) => {
                self.leave_edits();
                let entry = self.panel(side).entries.get(index);
                if let Some(path) = entry.filter(|e| e.is_dir()).map(|e| e.path.clone()) {
                    return self.open_tab(side, path, false);
                }
            }
            Message::RightPress(side, index) => {
                self.leave_edits();
                self.focus_panel(side);
                let panel = self.panel_mut(side);
                let Some(entry) = panel.entries.get(index) else { return Task::none() };
                // Explorer behaviour: right-clicking outside the selection
                // makes the clicked item the only target.
                if !entry.is_parent() && !panel.is_selected(entry) {
                    panel.deselect_all();
                    panel.set_cursor(index);
                }
                // The context menu opens on release, unless this turns into
                // a right-button drag.
                self.ws.drag = Some(Drag {
                    side,
                    start: None,
                    active: false,
                    sources: Vec::new(),
                    right: true,
                    collapse: false,
                    index,
                });
            }
            Message::ClickBackground(side) => {
                self.leave_edits();
                self.focus_panel(side);
                self.panel_mut(side).deselect_all();
            }
            Message::RightClickBackground(side) => {
                self.leave_edits();
                self.focus_panel(side);
                return self.context_menu(side, true);
            }
            Message::ContextDone(side, result, made, snap) => match result {
                Ok(MenuAction::Nothing) => {}
                Ok(MenuAction::Rename) => {
                    self.focus_panel(side);
                    return self.run(Command::Rename);
                }
                Ok(MenuAction::Delete) => {
                    self.focus_panel(side);
                    return self.run(Command::Delete);
                }
                Ok(MenuAction::RunInTerminal) => {
                    if let Some(script) = made {
                        return self.run_script(&script);
                    }
                }
                Ok(MenuAction::RunExternal) => {
                    if let Some(script) = made {
                        self.run_script_external(&script);
                    }
                }
                Ok(MenuAction::Invoked(_verb)) => {
                    // "New > Folder" made "New folder" without asking: take
                    // it back (it is empty and was just created) and ask for
                    // the name like F7 does.
                    let background = snap.as_ref().is_some_and(|s| s.background);
                    if background && made.as_ref().is_some_and(|p| p.is_dir() && std::fs::remove_dir(p).is_ok()) {
                        self.focus_panel(side);
                        self.reload_panels();
                        return self.run(Command::MakeDir);
                    }
                    // "New > Text Document" etc. made a file with a default
                    // name (it may hold a template, so keep it): put the
                    // cursor on it and rename it inline, like Explorer does.
                    if let Some(file) = made.clone().filter(|p| background && p.is_file()) {
                        self.push_undo(rc_core::undo::UndoStep::new_file(file.clone()));
                        self.focus_panel(side);
                        self.reload_panels();
                        if self.panel(side).path.as_path() == file.parent().unwrap_or(&file) {
                            let name = file.file_name().unwrap_or_default().to_string_lossy().into_owned();
                            self.focus_after_reload(side, &name);
                            if self.panel(side).current().is_some_and(|e| e.path == file) {
                                return self.run(Command::Rename);
                            }
                        }
                        return Task::none();
                    }
                    // An item menu verb made one item at once (Create
                    // shortcut, ...): the cursor goes to it, no rename.
                    if let Some(item) = &made {
                        self.reload_panels();
                        let name = item.file_name().unwrap_or_default().to_string_lossy().into_owned();
                        if self.panel(side).path.as_path() == item.parent().unwrap_or(item) {
                            self.focus_after_reload(side, &name);
                        }
                        return Task::none();
                    }
                    // Verbs that finish later (paste, extract, ...) are
                    // picked up by the folder watcher; the cursor then goes
                    // to the one new item (see `apply_listing`).
                    if let Some(s) = snap {
                        let cursor = self.panel(side).current().map(|e| e.name.clone());
                        let deadline = Instant::now() + Duration::from_secs(5);
                        self.ws.focus_new = Some(FocusNew { side, folder: s.folder, before: s.before, deadline, cursor });
                    }
                    self.reload_panels();
                }
                Err(e) => self.error(e),
            },
            Message::Hover(side, index) => {
                self.ws.hover = Some((side, index));
                self.sweep_to(side, index);
            }
            // Only that row's hover: the next row's enter may come first.
            Message::HoverRowEnd(side, index) => {
                if self.ws.hover == Some((side, index)) {
                    self.ws.hover = None;
                }
            }
            Message::HoverEnd(side) => {
                if self.ws.hover.is_some_and(|(s, _)| s == side) {
                    self.ws.hover = None;
                }
            }
            Message::MouseMoved(position) => {
                self.ws.mouse = position;
                if self.ws.split_drag {
                    let old = self.ws.split;
                    self.drag_split_to(position.x);
                    if theme::software() {
                        self.ws.split_ghost = Some(self.split_x());
                        self.ws.split = old;
                    } else {
                        self.sync_grids();
                    }
                }
                self.column_dragged(position.x);
                self.du_divider_dragged(position.y);
                self.term_drop_dragged(position.y);
                self.tree_mouse_moved();
                let pan = self.viewer_mouse_moved();
                let sweep = self.sweep_moved(position);
                return Task::batch([pan, self.update_drag(), sweep]);
            }
            Message::SplitPress => {
                let now = Instant::now();
                if matches!(self.ws.split_click, Some(t) if now - t < DOUBLE_CLICK) {
                    self.ws.split_click = None;
                    self.ws.split_drag = false;
                    self.ws.split = 0.5;
                    self.sync_grids();
                } else {
                    self.ws.split_click = Some(now);
                    self.ws.split_drag = true;
                }
            }
            Message::ColumnPress(side, col) => {
                let now = Instant::now();
                if matches!(self.ws.column_click, Some((c, t)) if c == col && now - t < DOUBLE_CLICK) {
                    self.ws.column_click = None;
                    self.ws.column_drag = None;
                    self.columns[col] = session::DEFAULT_COLUMNS[col];
                } else {
                    self.ws.column_click = Some((col, now));
                    self.column_press(side, col);
                }
            }
            Message::MouseUp(right) => {
                if !right {
                    self.ws.sweep = None;
                }
                if std::mem::take(&mut self.ws.split_drag) && self.ws.split_ghost.take().is_some() {
                    self.drag_split_to(self.ws.mouse.x);
                    self.sync_grids();
                }
                self.ws.column_drag = None;
                self.ws.du_drag = None;
                self.ws.term_drop_drag = false;
                if !right {
                    self.viewer_release();
                    if self.tree_tracks_mouse() {
                        return self.tree_release();
                    }
                }
                return self.finish_drag(right);
            }
            Message::ClipboardSet(result, cut) => {
                self.ws.status = Some(match result {
                    Ok(n) => {
                        let verb = if cut { "Cut" } else { "Copied" };
                        let what = if n == 1 { "1 item".to_owned() } else { format!("{n} items") };
                        (format!("{verb} {what} to the clipboard"), Tone::Success)
                    }
                    Err(e) => (format!("Can't use the clipboard: {e}"), Tone::Error),
                });
                return Task::none();
            }
            Message::DragOutDone(side, result) => {
                self.reload_panels();
                // Dropped back onto our own window: that drop is handled as
                // FileDropped, and the effect reported by the window's drop
                // target isn't meaningful.
                let dropped_on_self = !self.ws.dropped.is_empty() || matches!(self.ws.dialog, Some(Dialog::Transfer { .. }));
                if dropped_on_self {
                    return Task::none();
                }
                match result {
                    Ok(DragOutcome::Cancelled) => {}
                    Ok(outcome) => {
                        let verb = match outcome {
                            DragOutcome::Moved => "Moved",
                            DragOutcome::Linked => "Linked",
                            _ => "Copied",
                        };
                        self.success(format!("{verb} to another app"));
                        if outcome == DragOutcome::Moved {
                            self.panel_mut(side).deselect_all();
                        }
                    }
                    Err(e) => self.error(e),
                }
            }
            Message::DropMenuDone(side, result) => {
                self.reload_panels();
                match result {
                    Ok(DragOutcome::Moved) => self.panel_mut(side).deselect_all(),
                    Ok(_) => {}
                    Err(e) => self.error(e),
                }
            }
            Message::RightDropPicked(drop, choice) => {
                let drop = *drop;
                match choice {
                    Ok(rc_platform::DropChoice::Copy) => return self.open_transfer(false, drop.sources, &drop.target),
                    Ok(rc_platform::DropChoice::Move) => return self.open_transfer(true, drop.sources, &drop.target),
                    Ok(rc_platform::DropChoice::More) => {
                        return self.drop_menu(drop.side, drop.folder, drop.items, drop.target);
                    }
                    Ok(rc_platform::DropChoice::Cancel) => {}
                    Err(e) => self.error(e),
                }
            }
            Message::Hovered => {
                // One hover event arrives per file; the button is still held
                // while hovering, so any of them reads it. No drop has
                // arrived yet, so this is still the drag in progress.
                if self.ws.dropped.is_empty() {
                    self.ws.drop_right = rc_platform::right_button_down();
                }
            }
            Message::HoverLeft => self.ws.drop_right = false,
            Message::FileDropped(path) => {
                self.ws.dropped.push(path);
                // Several events arrive for one drop; ask for the position once.
                if self.ws.dropped.len() == 1 {
                    return window::run(self.ws.id, |h| rc_platform::cursor_in_window(native_handle(h)))
                        .map(Message::DropPosition);
                }
            }
            Message::DropPosition(position) => {
                let sources = std::mem::take(&mut self.ws.dropped);
                // Take the flag: it belongs to this drop only.
                let drop_right = self.ws.drop_right;
                self.ws.drop_right = false;
                self.ws.status = None;
                // A drop from another app leaves that app in front, which
                // can hide our drop menu or Copy dialog: come to the front
                // first (winit's focus gets past Windows' foreground lock).
                let focus = window::gain_focus(self.ws.id);
                // On the terminal (whole window, or the drop-down down to its bottom edge).
                let on_drop = self.drop_bottom().is_some_and(|bottom| position.is_some_and(|(_, y)| y < bottom));
                if matches!(self.ws.screen, Some(Screen::Term(_))) || on_drop {
                    self.term_drop(&sources);
                    return focus;
                }
                if position.is_some_and(|(x, _)| self.tree_visible() && x < self.panels_x()) {
                    return focus.chain(self.tree_drop_external(sources));
                }
                let side = position.map(|(x, _)| usize::from(x >= self.split_x())).unwrap_or(self.ws.active);
                self.focus_panel(side);
                let target = self.panel(side).path.clone();
                // A right drag from outside lands our drop menu, like an
                // internal one; archives and servers can't take it, so
                // those keep the Copy dialog.
                let usable = !vfs::in_archive(&target)
                    && !remote::is_remote(&target)
                    && !vfs::is_net_listing(&target);
                if drop_right && usable {
                    // Desktop drags can mix folders (the user's Desktop and
                    // the Public Desktop); the shell's data object takes one
                    // folder, so only the sources under the first one go.
                    if let Some(folder) = sources.first().and_then(|p| p.parent()).map(Path::to_path_buf) {
                        let mut items = sources.clone();
                        items.retain(|p| p.parent() == Some(folder.as_path()));
                        return focus.chain(self.right_drop(RightDrop { side, sources, folder, items, target }));
                    }
                }
                return focus.chain(self.open_transfer(false, sources, &target));
            }
            Message::VirtualDropped(drop) => return self.virtual_dropped(drop),
            // Ctrl+wheel zooms the file lists (one step a notch).
            Message::Wheel(_, lines) if self.ws.modifiers.control() => {
                let step = lines.round() as i32;
                if step != 0 {
                    self.zoom_panels(Some(step));
                }
            }
            Message::Wheel(side, lines) => {
                let rows = self.panel_rows(side);
                // Three lines a notch in the list, one row of thumbnails.
                let step = if self.panel(side).thumbnails { -lines } else { -lines * 3.0 };
                // Keep the fraction, but drop it when the direction flips.
                if self.ws.wheel_rest * step < 0.0 {
                    self.ws.wheel_rest = 0.0;
                }
                let total = self.ws.wheel_rest + step;
                let whole = total.trunc();
                self.ws.wheel_rest = total - whole;
                if whole != 0.0 {
                    self.panel_mut(side).scroll_by(whole as isize, rows);
                }
            }
            Message::ScrollTo(side, start, rows) => self.panel_mut(side).scroll_to(start, rows),
            Message::Drive(side, drive) => {
                self.leave_edits();
                self.focus_panel(side);
                self.drives = rc_platform::roots();
                return self.start_nav(side, Nav::to(drive));
            }
            Message::DriveMiddle(side, drive) => {
                self.leave_edits();
                self.drives = rc_platform::roots();
                return self.open_tab(side, PathBuf::from(drive), false);
            }
            Message::DriveRight(side, drive) => {
                self.leave_edits();
                self.focus_panel(side);
                return self.drive_context_menu(side, drive);
            }
            Message::DrivesChanged(drives) => {
                self.drives = drives;
                return Task::batch([read_drive_labels(self.drives.clone()), self.read_drive_icons(self.drives.clone())]);
            }
            Message::DriveLabels(labels) => self.drive_labels = labels,
            Message::IconRetry => self.icon_retry = false,
            Message::DriveIcons(icons) => {
                // A failed read keeps the cached icon: the shell returns none on
                // the worker while the UI thread reads its first icons (startup).
                let mut cache = self.icons.borrow_mut();
                for (drive, icon) in icons {
                    let Some(i) = icon else { continue };
                    let handle = image::Handle::from_rgba(i.width, i.height, i.rgba);
                    cache.insert(rc_platform::icon_key(Path::new(&drive), true), Some(handle));
                }
            }
            Message::Sort(side, key) => {
                self.focus_panel(side);
                self.panel_mut(side).sort_by(key);
            }
            Message::CloseRequested => return self.close_window(),
            Message::WindowReady(id, hwnd) => {
                if let Some(ws) = self.ws.get_mut(id) {
                    ws.hwnd = Some(hwnd);
                }
            }
            Message::WindowPlaced(id, place) => self.window_placed(id, place),
            Message::Quit(placement) => {
                if placement.is_some() {
                    self.ws.placement = placement;
                }
                self.archive_edits_flush();
                self.save_session();
                self.close_terms();
                if self.restart {
                    // The session is saved: the new process opens where this one was.
                    if let Err(e) = std::env::current_exe().and_then(|exe| std::process::Command::new(exe).spawn()) {
                        crate::error_log::record(&format!("Couldn't start RustCommander again: {e}"));
                    }
                }
                return iced::exit();
            }
            Message::RenderStalled => {
                // The window can't draw an in-app question: ask in a native one.
                let text = "RustCommander's window has stopped updating: the graphics driver keeps failing to \
                    show it. This can happen after the displays change (a monitor turned off, a remote \
                    desktop connection).\n\nRestart RustCommander now? Tabs and folders are kept; copies \
                    still running and the built-in terminals are stopped.\n\nIf this keeps happening, turn on \
                    Software rendering in Settings.";
                if rc_platform::ask_yes_no(self.ws.hwnd.unwrap_or(0), "RustCommander", text) {
                    self.restart = true;
                    return self.quit();
                }
            }
            // Minimising reports a zero size; keep the last real one.
            Message::Resized(size) if size.width > 0.0 && size.height > 0.0 => {
                self.ws.window_width = size.width;
                self.ws.window_height = size.height;
            }
            Message::Resized(_) => {}
            Message::TabSelect(side, index) => {
                self.leave_edits();
                self.focus_panel(side);
                return self.select_tab(side, index);
            }
            Message::TabClose(side, index) => {
                self.leave_edits();
                return self.close_tab(side, index);
            }
            Message::TabBarClick(side) => {
                let now = Instant::now();
                let double = matches!(self.ws.last_tab_bar_click, Some((s, t)) if s == side && now - t < DOUBLE_CLICK);
                self.ws.last_tab_bar_click = (!double).then_some((side, now));
                if double {
                    return self.update(Message::TabNew(side));
                }
            }
            Message::TabNew(side) => {
                self.leave_edits();
                self.focus_panel(side);
                let path = self.panel(side).path.clone();
                return self.open_tab(side, path, true);
            }
            Message::EditPath(side) => {
                self.leave_edits();
                self.focus_panel(side);
                let text = remote::display(&self.panel(side).path);
                self.ws.path_edit = Some(PathEdit { side, text, suggestions: Vec::new(), selected: None, cache: None });
                return Task::batch([iced::widget::operation::focus(path_input_id()), iced::widget::operation::select_all(path_input_id())]);
            }
            Message::PathInput(value) => {
                if let Some(edit) = &mut self.ws.path_edit {
                    edit.text = value;
                }
                return self.refresh_suggestions();
            }
            Message::Compared(token, diff) => {
                if self.ws.comparing.as_ref().is_some_and(|(c, ..)| Arc::ptr_eq(c, &token)) {
                    let (_, left, right) = self.ws.comparing.take().unwrap();
                    match diff {
                        Some(diff) if self.panel(0).path == left && self.panel(1).path == right => {
                            self.apply_compare(diff)
                        }
                        _ => self.info("Compare cancelled"),
                    }
                }
            }
            Message::CompareToggle(i) => {
                if let Some(Dialog::Compare { opts }) = &mut self.ws.dialog {
                    toggle_compare_option(opts, i);
                }
            }
            Message::DirSize(dir, name, size) => {
                for panel in self.ws.sides.iter_mut().flat_map(|s| s.tabs.iter_mut()).filter(|p| p.path == dir) {
                    panel.set_dir_size(&name, size);
                }
            }
            Message::Subfolders(dir, names) => {
                if let Some(edit) = &mut self.ws.path_edit {
                    if edit.cache.as_ref().is_some_and(|(cached, _)| *cached == dir) {
                        edit.cache = Some((dir, Some(names)));
                        return self.refresh_suggestions();
                    }
                }
            }
            Message::PathSubmit => {
                let picked = self
                    .ws.path_edit
                    .as_ref()
                    .and_then(|e| e.selected.and_then(|i| e.suggestions.get(i).cloned()));
                return match picked {
                    Some(path) => self.go_to_path(path),
                    None => self.submit_path(),
                };
            }
            Message::PathPick(path) => return self.go_to_path(path),
            Message::RenameInput(value) => {
                if let Some(rename) = &mut self.ws.rename {
                    rename.text = value;
                }
            }
            Message::RenameSubmit => self.commit_rename(),
            Message::QuickSearchTimeout(seq) => {
                if self.ws.quick_search.as_ref().is_some_and(|q| q.seq == seq) {
                    self.ws.quick_search = None;
                }
            }
            Message::DialogComment(value) => {
                if let Some(Dialog::HotEdit { comment, .. }) = &mut self.ws.dialog {
                    *comment = value;
                }
            }
            Message::DialogInput(value) => {
                if let Some(
                    Dialog::Transfer { input, .. }
                    | Dialog::MakeDir { input }
                    | Dialog::EditNew { input }
                    | Dialog::Split { input, .. }
                    | Dialog::Unpack { input, .. }
                    | Dialog::Password { input, .. },
                ) = &mut self.ws.dialog
                {
                    *input = value;
                } else if let Some(Dialog::HotEdit { name, .. }) = &mut self.ws.dialog {
                    *name = value;
                }
            }
            Message::DialogSubmit => return self.submit_dialog(),
            Message::DialogEnter => return self.dialog_enter(),
            Message::DialogCancel => {
                self.ws.dialog = None;
                self.ws.dialog_focus = None;
            }
            Message::HotlistPick(i) => return self.hotlist_pick(i),
            Message::HotlistNewTab(i) => return self.hotlist_new_tab(i),
            Message::HotlistBack => self.hotlist_back(),
            Message::Tree(msg) => return self.tree_update(msg),
            Message::HistoryPick(i) => return self.history_pick(i),
            Message::PalettePick(i) => return self.palette_pick(i),
            Message::Job(id, event) => return self.on_job_event(id, event),
            Message::UndoDone(result) => self.undo_done(result),
            Message::JobPause(id) => {
                if let Some(job) = self.job(id) {
                    let control = &job.handle.control;
                    control.set_paused(!control.is_paused());
                }
            }
            Message::JobCancel(id) => {
                if let Some(job) = self.job(id) {
                    job.handle.cancel();
                    job.conflict = None;
                }
            }
            Message::Answer(id, resolution) => {
                self.conflict_focus = None;
                if let Some(job) = self.job(id) {
                    job.conflict = None;
                    job.handle.answer(resolution);
                }
            }
            Message::FsChanged(path) => {
                if crate::config::dir().as_ref() == Some(&path) {
                    self.refresh_config();
                    if (0..2).all(|side| self.panel(side).path != path) {
                        return Task::none();
                    }
                }
                return self.list_in_background(path);
            }
            Message::Git(msg) => return self.git_update(msg),
            Message::Listed(path, seq, result) => self.apply_listing(path, seq, result),
            Message::RemoteSpace(key, space) => {
                self.space_reading.borrow_mut().remove(&key);
                self.disk.borrow_mut().insert(key, (Instant::now(), space));
            }
            Message::BackgroundTab(side, path, result) => self.add_background_tab(side, path, result),
            Message::Restored(path, result) => self.tab_restored(path, result),
            Message::Net(msg) => return self.net_update(msg),
            Message::Devices(msg) => return self.devices_update(msg),
            Message::Extracted(result) => {
                self.ws.status = Some(match result.and_then(|p| launch(&p).map_err(|e| e.to_string())) {
                    Ok(msg) => (msg, Tone::Success),
                    Err(e) => (e, Tone::Error),
                });
            }
            Message::Mounted { active, result } => match result {
                Ok(new) => {
                    self.drives = rc_platform::roots();
                    if let Some(drive) = new {
                        self.success(format!("Mounted as {drive}"));
                        return self.start_nav(active, Nav::to(PathBuf::from(drive)));
                    }
                    // No new drive letter: already mounted, or still coming.
                    self.info("Mounted (no new drive letter appeared)");
                }
                Err(e) => self.error(e),
            },
            Message::Viewer(msg) => return self.viewer_update(msg),
            Message::QuickView(msg) => return self.quick_view_update(msg),
            Message::MultiRename(msg) => return self.multi_rename_update(msg),
            Message::FileDiff(msg) => return self.file_diff_update(msg),
            Message::Find(msg) => return self.find_update(msg),
            Message::Sync(msg) => return self.sync_update(msg),
            Message::Branch(seq, msg) => return self.branch_update(seq, msg),
            Message::DiskUsage(msg) => return self.disk_usage_update(msg),
            Message::Term(msg) => return self.term_update(msg),
            Message::Connect(msg) => return self.connect_update(msg),
            Message::Settings(msg) => return self.settings_update(msg),
            Message::NoteExpired(gen) => self.note_expired(gen),
            Message::StatusExpired(gen) => self.status_expired(gen),
            Message::HelpHover(row) => {
                if let Some(h) = self.ws.screen.help_mut() {
                    h.hovered = row;
                }
            }
            Message::Update(msg) => return self.update_msg(msg),
            Message::Checksum(msg) => return self.checksum_msg(msg),
            Message::Attrib(msg) => return self.attrib_msg(msg),
            Message::Share(msg) => return self.share_msg(msg),
            Message::Pack(msg) => return self.pack_msg(msg),
            Message::ArchiveEdit(msg) => return self.archive_edit_update(msg),
            Message::Navigated(side, seq, result) => {
                let current = self.ws.sides[side].current;
                let pending = self.ws.nav[side].take_if(|p| p.seq == seq && p.tab == current);
                // Abandoned, superseded, or the history changed meanwhile.
                if let Some(p) = pending.filter(|p| self.panel(side).nav_target(&p.nav).as_ref() == Some(&p.path)) {
                    return self.finish_nav(side, p.nav, result);
                }
            }
        }
        Task::none()
    }
}

//! Drag and drop, selection sweeps, the clipboard and the shell context menus.

use super::*;

impl App {
    // ---- drag & drop ------------------------------------------------------

    pub(in crate::app) fn update_drag(&mut self) -> Task<Message> {
        let mouse = self.ws.mouse;
        let (width, height) = (self.ws.window_width, self.ws.window_height);
        let Some(drag) = &mut self.ws.drag else { return Task::none() };

        if drag.active {
            // Leaving the window hands the drag over to Windows, so it can
            // be dropped on Explorer, the desktop or another app.
            let outside = mouse.x < 0.0 || mouse.y < 0.0 || mouse.x > width || mouse.y > height;
            if outside {
                if let Some(drag) = self.ws.drag.take() {
                    self.ws.hover = None;
                    let Some((folder, items)) = self.shell_items_extracted(drag.side, drag.sources) else {
                        return Task::none();
                    };
                    return self.drag_out(drag.side, folder, items);
                }
            }
            return Task::none();
        }

        let start = *drag.start.get_or_insert(mouse);
        if mouse.distance(start) < DRAG_THRESHOLD {
            return Task::none();
        }
        let side = drag.side;
        let sources = self.target_paths(side);
        match &mut self.ws.drag {
            Some(drag) if !sources.is_empty() => {
                drag.sources = sources;
                drag.active = true;
            }
            _ => self.ws.drag = None, // e.g. dragging ".."
        }
        Task::none()
    }

    /// Left press outside a row's name. Shift picks a range as on the name;
    /// otherwise the drag that follows selects the rows it passes over
    /// (with Ctrl: on top of the selection, deselecting if the row was
    /// selected). A plain click moves the cursor; a double click opens.
    pub(in crate::app) fn sweep_press(&mut self, side: usize, index: usize) -> Task<Message> {
        let (ctrl, shift) = (self.ws.modifiers.control(), self.ws.modifiers.shift());
        if shift {
            return self.handle(Message::Click(side, index));
        }
        self.leave_edits();
        self.focus_panel(side);
        self.ws.drag = None;
        let panel = self.panel_mut(side);
        let Some(entry) = panel.entries.get(index) else { return Task::none() };
        let select = !(ctrl && !entry.is_parent() && panel.is_selected(entry));
        let base = if ctrl { panel.selection().clone() } else { HashSet::new() };
        if ctrl {
            panel.sweep_to(index, index, &base, select);
        } else {
            panel.deselect_all();
            panel.set_cursor(index);
        }
        panel.mark_anchor();
        self.ws.sweep =
            Some(Sweep { side, start: index, base, select, applied: ctrl, top: None, local_y: None, edge: 0.0, ticking: false });
        if ctrl {
            self.ws.last_click = None;
            return Task::none();
        }
        let now = Instant::now();
        if matches!(self.ws.last_click, Some((s, i, t)) if s == side && i == index && now - t < DOUBLE_CLICK) {
            self.ws.last_click = None;
            self.ws.sweep = None;
            return self.run(Command::Open);
        }
        self.ws.last_click = Some((side, index, now));
        Task::none()
    }

    /// The mouse entered row `index` of `side` during a sweep.
    pub(in crate::app) fn sweep_to(&mut self, side: usize, index: usize) {
        let Some(mut sweep) = self.ws.sweep.take() else { return };
        if sweep.side == side && (sweep.applied || index != sweep.start) {
            sweep.applied = true;
            self.ws.last_click = None;
            self.panel_mut(side).sweep_to(sweep.start, index, &sweep.base, sweep.select);
        }
        self.ws.sweep = Some(sweep);
    }

    /// Window mouse move during a sweep: inside the list it sweeps to the
    /// row under the mouse (rows are recycled while scrolling, so their own
    /// enter events miss some); above or below it, auto-scroll starts.
    pub(in crate::app) fn sweep_moved(&mut self, position: Point) -> Task<Message> {
        let ws = &mut *self.ws;
        let Some(sweep) = ws.sweep.as_mut() else { return Task::none() };
        if let Some(y) = sweep.local_y.take() {
            sweep.top = Some(position.y - y);
        }
        let (side, Some(top)) = (sweep.side, sweep.top) else { return Task::none() };
        let bottom = top + ws.list_h[side].get();
        sweep.edge = if position.y < top {
            position.y - top
        } else if position.y >= bottom {
            position.y - bottom + 1.0
        } else {
            0.0
        };
        if sweep.edge != 0.0 {
            return self.sweep_schedule();
        }
        let (rows, row_h) = (self.panel_rows(side), self.row_h());
        let panel = self.panel(side);
        if panel.thumbnails || panel.entries.is_empty() {
            return Task::none();
        }
        let start = panel.view_start(rows);
        let last = (start + rows).min(panel.entries.len()) - 1;
        let index = (start + ((position.y - top) / row_h) as usize).min(last);
        self.sweep_to(side, index);
        Task::none()
    }

    /// Schedules the next auto-scroll step unless one is on its way.
    fn sweep_schedule(&mut self) -> Task<Message> {
        match self.ws.sweep.as_mut() {
            Some(sweep) if sweep.edge != 0.0 && !sweep.ticking => {
                sweep.ticking = true;
                delayed(SWEEP_TICK, Message::SweepTick)
            }
            _ => Task::none(),
        }
    }

    /// Auto-scroll step: sweeps one row further (more the farther the mouse
    /// is past the edge) and keeps the cursor in view.
    pub(in crate::app) fn sweep_tick(&mut self) -> Task<Message> {
        let Some(sweep) = self.ws.sweep.as_mut() else { return Task::none() };
        sweep.ticking = false;
        let (side, edge) = (sweep.side, sweep.edge);
        if edge == 0.0 {
            return Task::none();
        }
        let step = ((edge.abs() / self.row_h()) as usize + 1).min(10);
        let panel = self.panel(side);
        let Some(last) = panel.entries.len().checked_sub(1) else { return Task::none() };
        let index = if edge < 0.0 { panel.cursor.saturating_sub(step) } else { (panel.cursor + step).min(last) };
        self.sweep_to(side, index);
        let rows = self.panel_rows(side);
        self.panel_mut(side).ensure_visible(rows);
        self.sweep_schedule()
    }

    pub(in crate::app) fn finish_drag(&mut self, right: bool) -> Task<Message> {
        if self.ws.drag.as_ref().is_none_or(|d| d.right != right) {
            return Task::none();
        }
        let Some(drag) = self.ws.drag.take() else { return Task::none() };
        // Before `hover` is cleared: it names the folder row under the mouse.
        let target = self.drop_target(&drag);
        self.ws.hover = None;
        if !drag.active {
            if drag.collapse {
                let panel = self.panel_mut(drag.side);
                if drag.index < panel.entries.len() {
                    panel.deselect_all();
                }
            }
            if drag.right {
                let on_parent = self.panel(drag.side).entries.get(drag.index).is_none_or(|e| e.is_parent());
                return self.context_menu(drag.side, on_parent);
            }
            return Task::none();
        }
        // On the drop-down terminal: the paths are typed there, like a drop from Explorer.
        if self.mouse_over_drop() {
            return self.drag_to_term(&drag.sources);
        }
        if self.tree_under_mouse() {
            return self.tree_drop_files(drag.side, &drag.sources);
        }
        let Some(target) = target else { return Task::none() };
        self.focus_panel(drag.side);
        // The shell's drop menu can't take files inside archives.
        let in_archive = vfs::in_archive(&self.panel(drag.side).path)
            || vfs::in_archive(&target)
            || vfs::is_net_listing(&target);
        if drag.right && !in_archive {
            let (folder, items) = self.shell_items(drag.side, drag.sources.clone());
            return self.right_drop(RightDrop { side: drag.side, sources: drag.sources, folder, items, target });
        }
        self.open_transfer(self.ws.modifiers.shift(), drag.sources, &target)
    }

    /// Right-button drop: our own small menu (Copy here / Move here / More
    /// options / Cancel). Copy and Move use the app's transfer dialog and job.
    pub(in crate::app) fn right_drop(&self, drop: RightDrop) -> Task<Message> {
        window::run(self.ws.id, |handle| rc_platform::drop_choice(native_handle(handle)))
            .map(move |choice| Message::RightDropPicked(Box::new(drop.clone()), choice))
    }

    /// "More options": let the shell show its drop menu for the target
    /// folder. `(folder, items)` is the drop's data object: from inside our
    /// window `shell_items` picks it; an outside drop hands over its own.
    pub(in crate::app) fn drop_menu(&self, side: usize, folder: PathBuf, items: Vec<PathBuf>, target: PathBuf) -> Task<Message> {
        window::run(self.ws.id, move |handle| {
            rc_platform::drop_menu(native_handle(handle), &folder, &items, &target)
        })
            .map(move |result| Message::DropMenuDone(side, result))
    }

    /// Ctrl+C / Ctrl+X: puts the active panel's targets on the system
    /// clipboard. Files in archives are copied as their temp copies; they
    /// (and files on servers) can't be cut.
    pub(in crate::app) fn clip_files(&mut self, cut: bool) -> Task<Message> {
        let side = self.ws.active;
        let mut items = self.target_paths(side);
        if items.is_empty() {
            return Task::none();
        }
        if items.iter().any(|p| vfs::is_virtual(p)) {
            if cut {
                self.info("Can't cut files in an archive or on a server: move them with F6");
                return Task::none();
            }
            match self.shell_items_extracted(side, items) {
                Some((_, local)) => items = local,
                None => return Task::none(),
            }
        }
        let n = items.len();
        window::run(self.ws.id, move |handle| {
            rc_platform::set_clipboard_files(native_handle(handle), &items, cut)
        })
            .map(move |result| Message::ClipboardSet(result.map(|()| n), cut))
    }

    /// Ctrl+V: copies (or, if they were cut, moves) the files on the system
    /// clipboard into the active panel, through the usual transfer dialog.
    pub(in crate::app) fn paste_files(&mut self) -> Task<Message> {
        let target = self.panel(self.ws.active).path.clone();
        let Some((sources, cut)) = rc_platform::clipboard_files() else {
            if !rc_platform::clipboard_has_virtual_files() {
                self.info("No files on the clipboard");
                return Task::none();
            }
            // Files without a path here (copied in a remote desktop session,
            // Outlook attachments, ...): their contents are read and written
            // into the folder.
            if vfs::in_archive(&target) || vfs::is_net_listing(&target) || !target.is_dir() {
                self.info("These files can only be pasted into a local folder");
                return Task::none();
            }
            let title = format!("Pasting from the clipboard → {}", target.display());
            return self.start_job(Job::PasteVirtual { target, drop: None }, title);
        };
        self.open_transfer(cut, sources, &target)
    }

    /// Files without a path here dropped from another app (a zip opened in
    /// Explorer, Outlook attachments, a remote desktop): copied into the
    /// folder of the panel they were dropped on, like Ctrl+V pastes them.
    pub(in crate::app) fn virtual_drop(&mut self, drop: rc_platform::VirtualDrop) -> Task<Message> {
        self.ws.status = None;
        // The source app is still in front (see `DropPosition`).
        let focus = window::gain_focus(self.ws.id);
        let position = drop.position;
        let on_term = matches!(self.ws.screen, Some(Screen::Term(_)))
            || self.drop_bottom().is_some_and(|bottom| position.is_some_and(|(_, y)| y < bottom));
        let on_tree = position.is_some_and(|(x, _)| self.tree_visible() && x < self.panels_x());
        if on_term || on_tree {
            rc_platform::discard_virtual_drop(drop.id);
            self.info("These files can only be dropped onto a panel");
            return focus;
        }
        let side = position.map(|(x, _)| usize::from(x >= self.split_x())).unwrap_or(self.ws.active);
        self.focus_panel(side);
        let target = self.panel(side).path.clone();
        if vfs::in_archive(&target) || vfs::is_net_listing(&target) || !target.is_dir() {
            rc_platform::discard_virtual_drop(drop.id);
            self.info("These files can only be dropped into a local folder");
            return focus;
        }
        let title = format!("Copying dropped files → {}", target.display());
        focus.chain(self.start_job(Job::PasteVirtual { target, drop: Some(drop.id) }, title))
    }

    fn drag_out(&self, side: usize, folder: PathBuf, items: Vec<PathBuf>) -> Task<Message> {
        window::run(self.ws.id, move |handle| {
            rc_platform::drag_out(native_handle(handle), &folder, &items)
        })
            .map(move |result| Message::DragOutDone(side, result))
    }

    /// Side the mouse is over (0 = left, 1 = right; left also over the
    /// hotlist tree, see `tree_under_mouse`).
    pub(in crate::app) fn side_under_mouse(&self) -> usize {
        usize::from(self.ws.mouse.x >= self.split_x())
    }

    /// The mouse is over the hotlist tree (or its divider).
    pub(super) fn tree_under_mouse(&self) -> bool {
        self.tree_visible() && self.ws.mouse.x < self.panels_x()
    }

    /// Panel `side` has the keyboard focus (not the hotlist tree).
    pub(super) fn panel_focused(&self, side: usize) -> bool {
        side == self.ws.active && !self.tree_focused()
    }

    /// Gives panel `side` the focus (taking it from the hotlist tree).
    pub(super) fn focus_panel(&mut self, side: usize) {
        self.ws.active = if self.left_hidden() { 1 } else { side };
        self.ws.tree.focused = false;
    }

    /// Tab: the other panel, or with the hotlist tree shown the next of
    /// tree, left, right (Shift+Tab: backwards).
    pub(in crate::app) fn switch_focus(&mut self) {
        if !self.tree_visible() {
            self.focus_panel(1 - self.ws.active);
            return;
        }
        if self.left_hidden() {
            // Only tree and right panel.
            if self.tree_focused() {
                self.focus_panel(1);
            } else {
                self.ws.tree.focused = true;
            }
            return;
        }
        // 0 = tree, 1 = left, 2 = right.
        let at = if self.tree_focused() { 0 } else { self.ws.active + 1 };
        let step = if self.ws.modifiers.shift() { 2 } else { 1 };
        match (at + step) % 3 {
            0 => self.ws.tree.focused = true,
            n => self.focus_panel(n - 1),
        }
    }

    /// Where a drop at the current mouse position would go: the folder row
    /// under the mouse, else the other panel's folder. `None` means "no
    /// valid target" (e.g. back onto the same panel).
    pub(in crate::app) fn drop_target(&self, drag: &Drag) -> Option<PathBuf> {
        if self.tree_under_mouse() || self.mouse_over_drop() {
            return None;
        }
        let side = self.side_under_mouse();
        let panel = self.panel(side);
        if let Some((hover_side, index)) = self.ws.hover {
            if hover_side == side {
                if let Some(entry) = panel.entries.get(index) {
                    if entry.is_dir() && !drag.sources.contains(&entry.path) {
                        return Some(entry.path.clone());
                    }
                }
            }
        }
        (side != drag.side).then(|| panel.path.clone())
    }

    /// The folder the shell resolves `items` in, and the items it can take:
    /// the panel's folder and all of them, except in search results, whose
    /// items may come from several folders: there the first item's folder
    /// and only the items in it.
    fn shell_items(&self, side: usize, mut items: Vec<PathBuf>) -> (PathBuf, Vec<PathBuf>) {
        let panel = self.panel(side);
        let parent = items.first().and_then(|p| p.parent()).map(Path::to_path_buf);
        match parent.filter(|_| panel.results().is_some()) {
            Some(parent) => {
                items.retain(|p| p.parent() == Some(parent.as_path()));
                (parent, items)
            }
            None => (panel.path.clone(), items),
        }
    }

    /// Like [`Self::shell_items`], but items inside an archive are first
    /// extracted to their temp copies (`vfs::extract_temp_all`), which the
    /// shell then gets. `None` (with a status) if that failed.
    fn shell_items_extracted(&mut self, side: usize, items: Vec<PathBuf>) -> Option<(PathBuf, Vec<PathBuf>)> {
        if !items.iter().any(|p| vfs::is_virtual(p)) {
            return Some(self.shell_items(side, items));
        }
        // Downloading here would block the window.
        if items.iter().any(|p| remote::is_remote(p)) {
            self.info("Not for files on a server: copy them to a local folder first (F5)");
            return None;
        }
        if items.iter().any(|p| mtp::is_mtp(p)) {
            self.info("Not for files on a phone: copy them to a local folder first (F5)");
            return None;
        }
        match vfs::extract_temp_all(&items) {
            Ok(local) => {
                let folder = local.first().and_then(|p| p.parent()).map(Path::to_path_buf)?;
                Some((folder, local))
            }
            Err(e) => {
                self.error(format!("Can't extract from the archive: {e}"));
                None
            }
        }
    }

    // ---- context menu -----------------------------------------------------

    pub(in crate::app) fn context_menu(&mut self, side: usize, background: bool) -> Task<Message> {
        if background && remote::is_remote(&self.panel(side).path) {
            self.info("No context menu on a server");
            return Task::none();
        }
        if background && mtp::is_mtp(&self.panel(side).path) {
            self.info("No context menu on a phone");
            return Task::none();
        }
        if background && vfs::in_archive(&self.panel(side).path) {
            self.info("No context menu for the archive's folders; right-click a file");
            return Task::none();
        }
        let items = if background { Vec::new() } else { self.target_paths(side) };
        // One local script: our own Run items at the top (and with the
        // setting, "Run with PowerShell" goes to the built-in terminal).
        self.refresh_config();
        let script = match items.as_slice() {
            [one] if !vfs::is_virtual(one) && term::script_kind(one).is_some() => {
                Some(rc_platform::ScriptMenu { take_run_with_powershell: self.config.run_scripts_in_terminal })
            }
            _ => None,
        };
        let script_path = script.and(items.first().cloned());
        // Items in archives: the menu acts on temp copies.
        self.ws.focus_new = None;
        let in_archive = items.iter().any(|p| vfs::is_virtual(p));
        let Some((folder, items)) = self.shell_items_extracted(side, items) else { return Task::none() };
        let extended = self.ws.modifiers.shift();
        let before = if in_archive { Default::default() } else { entry_names(&folder) };
        // (Items from an archive are temp copies: nothing to follow there.)
        let snap = (!in_archive).then(|| MenuSnap { background, folder: folder.clone(), before: before.clone() });

        window::run(self.ws.id, move |handle| {
            let result =
                rc_platform::show_context_menu(native_handle(handle), &folder, &items, extended, script);
            // What the menu created at once (New > Folder, New > Text
            // Document, Create shortcut, ...).
            let made = match (&result, in_archive) {
                (Ok(MenuAction::Invoked(_)), false) => {
                    single_new(&before, &entry_names(&folder)).map(|one| folder.join(one))
                }
                _ => None,
            };
            (result, made)
        })
            .map(move |(result, made)| match result {
                Ok(MenuAction::RunInTerminal | MenuAction::RunExternal) => {
                    Message::ContextDone(side, result, script_path.clone(), None)
                }
                _ => Message::ContextDone(side, result, made, snap.clone()),
            })
    }

    /// The shell menu of a drive root (right-click on a drive button): the
    /// drive is an item of the "This PC" folder, which gives Properties,
    /// Eject, Format, ...
    pub(in crate::app) fn drive_context_menu(&mut self, side: usize, drive: String) -> Task<Message> {
        const THIS_PC: &str = "::{20D04FE0-3AEA-1069-A2D8-08002B30309D}";
        let folder = PathBuf::from(THIS_PC);
        let items = vec![PathBuf::from(drive)];
        let extended = self.ws.modifiers.shift();

        window::run(self.ws.id, move |handle| {
            rc_platform::show_context_menu(native_handle(handle), &folder, &items, extended, None)
        })
            .map(move |result| Message::ContextDone(side, result, None, None))
    }
}

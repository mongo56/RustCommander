//! Keyboard input: the keys outside the keymap, and `on_key_in`.

use super::*;

impl App {
    /// Panel keys and mouse actions outside the keymap (`on_key`, mouse
    /// handling), for the F1 help. Keep in sync.
    pub(in crate::app) const PANEL_KEYS: &'static [(&'static str, &'static str)] = &[
        ("Letters, digits", "Quick search: jump to the next name starting with the typed text"),
        ("Up, Down (quick search)", "Previous / next match"),
        ("Backspace, Esc (quick search)", "Delete a character / end the quick search"),
        ("Typing, Backspace (quick filter)", "Edit the filter; Esc drops it, other keys keep it"),
        ("Esc", "Cancel a slow folder change, drop the filter, then clear the selection"),
        ("Dialogs: Left/Right, Tab", "Move the focus between the buttons (Left/Right only without a text box); Enter presses the focused one, Esc cancels"),
        ("F2 / Shift+F6 (renaming)", "Select the name without extension, the extension, the whole name; Enter renames, Esc cancels"),
        ("Click, double-click", "Move the cursor and drop the selection (a selected item keeps it while dragging), open"),
        ("Ctrl+click", "Select / unselect one item"),
        ("Shift+click", "Select the range from the last clicked item to this one"),
        ("Ctrl+Shift+click", "Add that range to the selection"),
        ("Drag outside the name (size, date, ...)", "Select the rows passed over; with Ctrl add to the selection, or unselect when started on a selected row"),
        ("Shift+Up/Down/PgUp/PgDn/Home/End", "Move and select the range from the cursor's starting point"),
        ("Thumbnail view (Ctrl+Shift+F5)", "Arrows move in the grid (Shift+arrows select), PgUp/PgDn by a screen; Enter, Space/Ins, quick search, clicks and dragging work as in the list. Picture size: thumbnail_size in config.toml"),
        ("Middle-click a folder, drive or the Network button", "Open it in a new tab"),
        ("Right-click a drive", "Windows menu for the drive"),
        ("Enter on a .iso, .img, .vhd, .vhdx", "Mount the disk image (Windows' Mount) and open the new drive"),
        ("Enter / Ctrl+PgDn on a .zip, .7z, .rar, .tar, .tar.gz, .gz, ...", "Browse the archive like a folder: view, copy out, Enter opens a temp copy; in a zip, 7z, tar or gz also copy/move in (also from other archives), F7, F2, F8 (rar is read-only)"),
        ("Ctrl+F7, then Enter", "Connect to an SFTP/FTP/FTPS server: browse, F3 view, F5/F6 download and upload, F7, F2, F8 work there; Ctrl+Shift+F disconnects"),
        ("Right-click", "Explorer context menu"),
        ("Drag and drop", "Copy (Shift = move) between panels and other apps; right drag = drop menu"),
        ("Mouse wheel", "Scroll the view (the cursor stays)"),
        ("Double-click the empty tab bar", "New tab"),
        ("Mouse back / forward", "Previous / next folder"),
        ("Click the path bar", "Edit the path (%VAR% and ~ expand): Tab completes, Up/Down pick a suggestion, Enter goes, Esc cancels"),
        ("Click a drive", "Change drive"),
        ("Tab bar: click, middle-click", "Switch tab, close tab"),
    ];

    /// A key for the open tool (`self.ws.screen`): over the panels, or in a
    /// tool's window of its own (`tool_window.rs`, with that tool swapped in).
    pub(in crate::app) fn screen_key(
        &mut self,
        named: Option<Named>,
        key: &keyboard::Key,
        physical: &keyboard::key::Physical,
        mods: keyboard::Modifiers,
        text: Option<String>,
        captured: bool,
    ) -> Task<Message> {
        let escape = named == Some(Named::Escape);
        match self.ws.screen {
            Some(Screen::Help(_)) => self.help_key(named, key, mods, text.as_deref()),
            Some(Screen::Settings(_)) => self.settings_key(named, key, physical, mods, text.as_deref(), captured),
            Some(Screen::MultiRename(_)) => self.multi_rename_key(named, key, mods, captured),
            Some(Screen::Find(_)) => self.find_key(named, key, mods, captured),
            Some(Screen::Sync(_)) => self.sync_key(named, key, mods),
            Some(Screen::DiskUsage(_)) => self.disk_usage_key(named, key, mods),
            Some(Screen::Connect(_)) => self.connect_key(named, key, mods, captured),
            Some(Screen::FileDiff(_)) => self.file_diff_key(named, key, mods),
            // Keys the search box used must not act again: in a fast
            // burst its submit (closing the box) is handled before the
            // typed letters arrive here.
            Some(Screen::Viewer(_)) if captured && !escape => Task::none(),
            Some(Screen::Viewer(_)) => self.viewer_key(key, mods, text.as_deref()),
            Some(Screen::Term(_)) => self.term_key(key, mods, text.as_deref()),
            None => Task::none(),
        }
    }

    /// A key press in the main window, or (`in_term_win`) in the detached
    /// terminal window.
    pub(in crate::app) fn on_key_in(
        &mut self,
        in_term_win: bool,
        key: keyboard::Key,
        physical: keyboard::key::Physical,
        mods: keyboard::Modifiers,
        text: Option<String>,
        captured: bool,
    ) -> Task<Message> {
        self.refresh_config();
        let named = match &key {
            keyboard::Key::Named(n) => Some(*n),
            _ => None,
        };
        let escape = named == Some(Named::Escape);

        // A key press arriving while we still think we're unfocused is winit's
        // synthetic key-down for a key held in the window we just left (it
        // comes before the `Focused` event); ignore it, and for Enter also its
        // auto-repeats until the key-up, so a terminal's `exit` + Enter doesn't
        // open the selected file.
        if !(if in_term_win { self.term_area_focused() } else { self.ws.focused }) {
            if named == Some(Named::Enter) {
                self.ws.leaked_enter = true;
            }
            return Task::none();
        }
        if named == Some(Named::Enter) && self.ws.leaked_enter {
            return Task::none();
        }

        // A pending overwrite question blocks everything else.
        // (Shown in the main window: the terminal window's keys don't answer it.)
        let pending = self
            .jobs
            .iter()
            .find_map(|j| j.conflict.as_ref().map(|c| (j.id, c.resumable)))
            .filter(|_| !in_term_win);
        if let Some((id, resumable)) = pending {
            if escape {
                return self.update(Message::Answer(id, Resolution::Cancel));
            }
            let answers = button_focus::conflict_answers(resumable);
            let count = answers.len();
            match named {
                Some(Named::ArrowLeft) => self.conflict_focus = Some(button_focus::step(self.conflict_focus, count, true)),
                Some(Named::ArrowRight) => {
                    self.conflict_focus = Some(button_focus::step(self.conflict_focus, count, false));
                }
                Some(Named::Tab) => {
                    self.conflict_focus = Some(button_focus::step(self.conflict_focus, count, mods.shift()));
                }
                Some(Named::Enter) => {
                    if let Some(i) = self.conflict_focus {
                        if let Some(&(_, answer)) = answers.get(i) {
                            return self.update(Message::Answer(id, answer));
                        }
                    }
                }
                _ => {}
            }
            return Task::none();
        }
        // Keys bound by their place (the key left of 1 slides the terminal
        // down or up): over the panels and terminals, not while typing in a box.
        if !captured && self.ws.dialog.is_none() && (in_term_win || matches!(self.ws.screen, None | Some(Screen::Term(_)))) {
            if let Some(cmd) = self.keymap.command_physical(&physical, mods) {
                // On some layouts (Slovenian: `¸`) the key is a dead key that
                // would otherwise change the next letter typed.
                rc_platform::clear_dead_key();
                return self.run(cmd);
            }
        }
        // A terminal's close question shows in the window it was asked in.
        let term_question = matches!(self.ws.dialog, Some(Dialog::CloseTerm { .. })) && self.term_win.is_some();
        if in_term_win && !term_question {
            if self.ws.dialog.is_some() || named.is_some_and(is_modifier_key) {
                return Task::none();
            }
            return self.term_key(&key, mods, text.as_deref());
        }
        if term_question && !in_term_win {
            return Task::none();
        }
        // The drop-down terminal with the keys gets them all (like the full-window one).
        if self.ws.screen.is_none() && self.ws.dialog.is_none() && self.drop_keys_term().is_some() {
            if named.is_some_and(is_modifier_key) {
                return Task::none();
            }
            return self.term_key(&key, mods, text.as_deref());
        }
        // (A dialog over a terminal or the disk usage tool gets the keys itself.)
        let dialog_over = self.ws.dialog.is_some() && (self.ws.screen.term().is_some() || self.ws.screen.disk_usage().is_some());
        if self.ws.screen.is_some() && !dialog_over && !in_term_win {
            if named.is_some_and(is_modifier_key) {
                return Task::none();
            }
            return self.screen_key(named, &key, &physical, mods, text, captured);
        }
        if let Some(Dialog::Hotlist(_) | Dialog::History { .. } | Dialog::Palette(_)) = self.ws.dialog {
            if named.is_some_and(is_modifier_key) {
                return Task::none();
            }
            let task = match self.ws.dialog {
                Some(Dialog::History { .. }) => self.history_key(named, text.as_deref()),
                Some(Dialog::Palette(_)) => self.palette_key(named, &key, mods, text.as_deref()),
                _ => self.hotlist_key(named, text.as_deref(), mods),
            };
            return Task::batch([task, self.popup_snap()]);
        }
        if let Some(Dialog::Update(_)) = self.ws.dialog {
            if named.is_some_and(is_modifier_key) || captured {
                return Task::none();
            }
            return self.update_key(named, mods.shift());
        }
        if let Some(Dialog::ShareLogin(_)) = self.ws.dialog {
            if named.is_some_and(is_modifier_key) {
                return Task::none();
            }
            return self.share_key(named, mods.shift(), captured);
        }
        if let Some(Dialog::Pack(_)) = self.ws.dialog {
            if named.is_some_and(is_modifier_key) {
                return Task::none();
            }
            return self.pack_key(named, mods.shift(), captured);
        }
        if let Some(Dialog::Attrib(_)) = self.ws.dialog {
            if named.is_some_and(is_modifier_key) {
                return Task::none();
            }
            return self.attrib_key(named, mods.shift(), captured);
        }
        if let Some(Dialog::Checksum(_)) = self.ws.dialog {
            if named.is_some_and(is_modifier_key) || captured {
                return Task::none();
            }
            return self.checksum_key(named, mods.shift());
        }
        if let Some(Dialog::Compare { opts }) = &mut self.ws.dialog {
            let option = match text.as_deref().map(str::to_ascii_lowercase).as_deref() {
                Some("c") => Some(0),
                Some("d") => Some(1),
                Some("s") => Some(2),
                _ => None,
            };
            if let Some(i) = option {
                toggle_compare_option(opts, i);
                return Task::none();
            }
        }
        if matches!(self.ws.dialog, Some(Dialog::Elevate { .. }))
            && text.as_deref().is_some_and(|t| t.eq_ignore_ascii_case("a"))
            && !mods.control()
            && !mods.alt()
        {
            // A: retry as administrator.
            return self.submit_dialog();
        }
        if self.ws.dialog.is_some() {
            // Dialogs with a text box keep Left/Right for its cursor.
            let has_input =
                !matches!(self.ws.dialog, Some(
                    Dialog::Delete { .. }
                        | Dialog::Compare { .. }
                        | Dialog::RemoveGroup { .. }
                        | Dialog::CloseTerm { .. }
                        | Dialog::QuitTerms
                        | Dialog::Undo { .. }
                        | Dialog::Elevate { .. }
                ));
            if let (Some(Named::Tab), Some(Dialog::HotEdit { field, .. })) = (named, &mut self.ws.dialog) {
                // Tab flips between the name and comment boxes.
                *field = 1 - *field;
                let id = if *field == 0 { dialog_input_id() } else { dialog_comment_id() };
                return Task::batch([iced::widget::operation::focus(id.clone()), iced::widget::operation::select_all(id)]);
            }
            let back = match named {
                Some(Named::Tab) => Some(mods.shift()),
                Some(Named::ArrowLeft) if !has_input => Some(true),
                Some(Named::ArrowRight) if !has_input => Some(false),
                _ => None,
            };
            if let (Some(Named::ArrowUp | Named::ArrowDown), Some(Dialog::Split { input, .. })) = (named, &mut self.ws.dialog) {
                // Up/Down step through the preset sizes.
                *input = split::step_preset(input, named == Some(Named::ArrowDown));
                return Task::none();
            }
            if escape {
                self.ws.dialog = None;
                self.ws.dialog_focus = None;
            } else if let Some(back) = back {
                self.ws.dialog_focus = Some(button_focus::step(Some(self.ws.dialog_focus.unwrap_or(1)), 2, back));
            } else if named == Some(Named::Enter) && !captured {
                return self.dialog_enter();
            }
            return Task::none();
        }
        if let Some(task) = self.tree_modal_key(named) {
            return task;
        }
        if let Some(rename) = &mut self.ws.rename {
            if escape {
                self.ws.rename = None;
            } else if self.keymap.command(&key, mods) == Some(Command::Rename) {
                // F2 / Shift+F6 again: stem → extension → whole name.
                return rename.select(rename.part.next(&rename.text, rename.is_dir));
            }
            return Task::none();
        }
        if self.ws.path_edit.is_some() {
            return self.path_edit_key(named);
        }
        if escape && self.ws.nav[self.ws.active].is_some() {
            let active = self.ws.active;
            self.ws.nav[active] = None;
            self.info("Cancelled");
            return Task::none();
        }
        if escape && self.ws.drag.as_ref().is_some_and(|d| d.active) {
            self.ws.drag = None;
            return Task::none();
        }
        if escape && self.tree_tracks_mouse() {
            self.tree_cancel_drag();
            return Task::none();
        }
        if captured {
            return Task::none();
        }

        // Modifier and lock keys on their own (e.g. Shift before a capital
        // letter) must not end a quick search or trigger anything.
        if named.is_some_and(is_modifier_key) {
            return Task::none();
        }

        // The hotlist tree has keys of its own; other commands run on the
        // last active panel (`run`).
        if self.tree_focused() {
            if let Some(task) = self.tree_key(&key, named, mods, text.as_deref()) {
                return task;
            }
            return match self.keymap.command(&key, mods) {
                Some(cmd) => self.run(cmd),
                None => match self.user_key(&key, mods) {
                    Some(i) => self.run_user(i),
                    None => Task::none(),
                },
            };
        }

        // Quick search: plain typing jumps to matching names.
        let plain = !mods.control() && !mods.alt() && !mods.logo();
        let typed = text.filter(|t| plain && !t.is_empty() && !t.chars().any(char::is_control));
        if self.ws.filter_edit == Some(self.ws.active) {
            let mut filter = self.panel(self.ws.active).filter().to_owned();
            if let Some(t) = &typed {
                filter.push_str(t);
                return self.set_filter(filter);
            }
            match named {
                Some(Named::Backspace) => {
                    filter.pop();
                    return self.set_filter(filter);
                }
                Some(Named::Escape) => {
                    self.ws.filter_edit = None;
                    return self.set_filter(String::new());
                }
                // Moving the cursor keeps the filter box open.
                Some(
                    Named::ArrowUp | Named::ArrowDown | Named::PageUp | Named::PageDown | Named::Home | Named::End,
                ) if !mods.control() && !mods.alt() => {}
                _ => {
                    self.ws.filter_edit = None;
                    // Ctrl+S again just closes the box, keeping the filter.
                    if self.keymap.command(&key, mods) == Some(Command::QuickFilter) {
                        return Task::none();
                    }
                }
            }
        } else if escape && !self.panel(self.ws.active).filter().is_empty() {
            // Esc drops an active filter before it clears the selection.
            return self.set_filter(String::new());
        }

        let searching = self.ws.quick_search.as_ref().is_some_and(|q| q.side == self.ws.active);
        // With the hotlist tree shown, + adds the panel's folder to it (while not quick searching).
        if !searching && self.tree_visible() && hotlist_tree::is_plus(&key, typed.as_deref(), mods) {
            self.tree_add_from_panel();
            return Task::none();
        }
        if let Some(t) = typed {
            if t != " " || searching {
                return self.quick_search_type(&t);
            }
        }
        if searching {
            match named {
                Some(Named::Backspace) => return self.quick_search_back(),
                Some(Named::Escape) => {
                    self.ws.quick_search = None;
                    return Task::none();
                }
                Some(Named::ArrowDown) => return self.quick_search_step(true),
                Some(Named::ArrowUp) => return self.quick_search_step(false),
                _ => self.ws.quick_search = None,
            }
        }

        match self.keymap.command(&key, mods) {
            Some(cmd) => self.run(cmd),
            None => match self.user_key(&key, mods) {
                Some(i) => self.run_user(i),
                None => Task::none(),
            },
        }
    }
}

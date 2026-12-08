use crate::panel::SortKey;

/// Builds `enum Command`, `id`, `description`, `short_label` and `ALL` from
/// one table. Each command is one row: `Variant => "cm_Id", "description",
/// "Label";`. A variant with data gives its fields after a colon and then
/// one row per value, written as the fields part of the value:
/// `SortBy: (SortKey)` then `(SortKey::Name) => ...;`. Rows under
/// `bindable` are listed in `ALL` in table order; `mouse_only` rows are not.
macro_rules! commands {
    (bindable { $($bindable:tt)* } mouse_only { $($mouse:tt)* }) => {
        commands!(@gen [$($bindable)* $($mouse)*] [$($bindable)*]);
    };
    (@gen [
        $(
            $(#[$doc:meta])*
            $v:ident $(: $decl:tt)?
            $( $(($($targ:tt)*))? $({$($sarg:tt)*})? => $id:literal, $desc:literal, $label:literal; )+
        )*
    ] [
        $(
            $(#[$bdoc:meta])*
            $bv:ident $(: $bdecl:tt)?
            $( $(($($btarg:tt)*))? $({$($bsarg:tt)*})? => $bid:literal, $bdesc:literal, $blabel:literal; )+
        )*
    ]) => {
        /// Every user action goes through a `Command`. Key bindings, the function-key
        /// bar, menus and the command palette all map onto these, the same idea
        /// as Total Commander's `cm_*` internal commands.
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub enum Command {
            $( $(#[$doc])* $v $($decl)?, )*
        }

        impl Command {
            /// Stable identifier, used for config files and the command palette.
            pub fn id(self) -> &'static str {
                match self {
                    $($( Command::$v $(($($targ)*))? $({$($sarg)*})? => $id, )+)*
                }
            }

            /// What the command does, for the F1 help list and the palette.
            pub fn description(self) -> &'static str {
                match self {
                    $($( Command::$v $(($($targ)*))? $({$($sarg)*})? => $desc, )+)*
                }
            }

            /// A one-word label for the function-key bar.
            pub fn short_label(self) -> &'static str {
                match self {
                    $($( Command::$v $(($($targ)*))? $({$($sarg)*})? => $label, )+)*
                }
            }

            /// Every command a key can be bound to (all but the mouse-only ones).
            pub const ALL: &'static [Command] = &[
                $($( Command::$bv $(($($btarg)*))? $({$($bsarg)*})?, )+)*
            ];
        }
    };
}

commands! {
    bindable {
        CursorUp => "cm_CursorUp", "Cursor up", "CursorUp";
        CursorDown => "cm_CursorDown", "Cursor down", "CursorDown";
        PageUp => "cm_PageUp", "Cursor one page up", "PageUp";
        PageDown => "cm_PageDown", "Cursor one page down", "PageDown";
        CursorHome => "cm_GoToFirstEntry", "Cursor to the first entry", "GoToFirstEntry";
        CursorEnd => "cm_GoToLastEntry", "Cursor to the last entry", "GoToLastEntry";
        /// Previous / next entry in the thumbnail view (Left / Right).
        CursorLeft => "cm_CursorLeft", "Cursor to the previous entry (thumbnail view)", "CursorLeft";
        CursorRight => "cm_CursorRight", "Cursor to the next entry (thumbnail view)", "CursorRight";
        Open => "cm_Return",
            "Open the folder, archive (zip, 7z, tar, gz: browse like a folder) or file under the cursor", "Open";
        GoParent => "cm_GoToParent", "Go to the parent folder", "Up";
        GoRoot => "cm_GoToRoot", "Go to the root of the drive", "Root";
        /// Previous / next folder in the panel's history (Alt+Left/Right).
        HistoryBack => "cm_PrevDir", "Back to the previous folder", "PrevDir";
        HistoryForward => "cm_NextDir", "Forward to the next folder", "NextDir";
        /// The panel's folder history as a popup list (Alt+Down).
        DirHistory => "cm_DirectoryHistory",
            "Folder history list: jump back or forward to any folder visited in this tab", "DirectoryHistory";
        /// Directory hotlist popup (Ctrl+D).
        Hotlist => "cm_DirectoryHotlist", "Directory hotlist: favourite folders, with submenus", "Hotlist";
        /// Show / hide the hotlist tree left of the panels
        /// (Ctrl+Shift+D; needs the `hotlist_tree` setting).
        HotlistTree => "cm_HotlistTree",
            "Hotlist tree: show or hide the hotlist as a folder tree left of the panels", "Tree";
        /// With the hotlist tree shown: hide / show the left panel, leaving
        /// the tree and the right panel.
        HotlistTreeHideLeft => "cm_HotlistTreeHideLeft",
            "Hotlist tree: hide or show the left panel while the tree is shown", "HideLeft";
        SwitchPanel => "cm_FocusSwap", "Switch to the other panel", "Switch";
        /// Toggle selection on the cursor entry, optionally moving down.
        ToggleSelect: { advance: bool }
            { advance: true } => "cm_Select", "Select / deselect the entry and move down", "Select";
            { advance: false } => "cm_SelectNoMove", "Select / deselect the entry", "SelectNoMove";
        /// Compute the size of every folder in the panel (Alt+Shift+Enter).
        CountDirSizes => "cm_CountDirContent", "Compute the size of every folder in the panel", "CountDirContent";
        /// Select the entries that differ from the other panel (Shift+F2).
        CompareDirs => "cm_CompareDirs",
            "Compare folders: select the entries that differ from the other panel", "CmpDirs";
        /// Compare-folders options, then compare (Ctrl+Shift+F2).
        CompareDirsOptions => "cm_CompareDirsOptions",
            "Compare folders with options (by content, ignore dates, subfolders)", "CmpDirs";
        /// Compare both panels' folders recursively and copy the differences (Alt+Shift+F2).
        SyncFolders => "cm_SyncDirs",
            "Synchronize folders: compare the two panels' folders recursively and copy the differences", "Sync";
        /// Side-by-side diff of two files (Alt+F2).
        CompareFiles => "cm_CompareFilesByContent", "Compare two files by content, side by side", "CmpFiles";
        /// Move the open file comparison into a window of its own (from the
        /// panels: compare the files to compare in a new window).
        DetachDiff => "cm_DetachDiff", "Compare files in a window of its own (moves an open comparison there)",
            "CmpWin";
        /// SHA-256 of the selected files, with a dialog to copy or save them.
        CalcChecksum => "cm_CalcChecksum", "Calculate the SHA-256 checksum of the selected files (copy or save as .sha256)", "Checksum";
        /// Check the files listed in the .sha256 file under the cursor.
        VerifyChecksum => "cm_VerifyChecksum", "Verify the files listed in the .sha256 file under the cursor", "Verify";
        /// Cut the file under the cursor into parts (name.001, name.002, ...) in the other panel.
        SplitFile => "cm_SplitFile", "Split the file under the cursor into parts (name.001, ...) in the other panel's folder", "Split";
        /// Join the parts name.001, name.002, ... into the other panel's folder.
        CombineFiles => "cm_CombineFiles", "Join the parts (name.001, name.002, ...) from the file under the cursor into the other panel's folder", "Combine";
        /// Attributes and dates of the selected files, in a dialog (Ctrl+Shift+A).
        SetAttrib => "cm_SetAttrib", "Change attributes and dates of the selected files", "Attrib";
        /// Find files by name and contents (Ctrl+F).
        FindFiles => "cm_SearchFor", "Find files by name and contents", "Find";
        /// Every file of the folder and its subfolders in one list (Ctrl+B).
        BranchView => "cm_BranchView", "Branch view: every file in this folder and its subfolders in one list", "Branch";
        /// What takes up space in a folder, as a tree (Alt+Shift+F7).
        DiskUsage => "cm_DiskUsage",
            "Show what takes up space in the folder under the cursor (or the current folder)", "DiskUse";
        /// Saved server connections; connect one in this panel (Ctrl+F7).
        Connect => "cm_FtpConnect",
            "Connect to a server (SFTP, FTP, FTPS): saved connections, new, edit, delete", "Connect";
        /// Close the connection of the panel's server (Ctrl+Shift+F).
        Disconnect => "cm_FtpDisconnect", "Close the connection of the server shown in the panel", "Disconn";
        /// The Network list in this panel (computers found on the network), searching again.
        Network => "cm_Network", "Show computers and shares on the network", "Network";
        /// The device list in this panel (`mtp:`: phones and cameras connected by USB).
        Devices => "cm_Devices", "Show the connected phones and cameras (MTP)", "Devices";
        SelectAll => "cm_SelectAll", "Select all entries", "SelAll";
        DeselectAll => "cm_ClearAll", "Clear the selection", "SelNone";
        Refresh => "cm_RereadSource", "Reread the folder", "Refresh";
        ToggleHidden => "cm_SwitchHidSys", "Show / hide hidden and system files", "Hidden";
        /// Thumbnail view on / off for the tab (Ctrl+Shift+F5).
        Thumbnails => "cm_SrcThumbs",
            "Thumbnail view on / off: pictures, videos and documents as a grid of previews", "Thumbs";
        /// Show only entries matching a typed filter (Ctrl+S).
        QuickFilter => "cm_QuickFilter", "Quick filter: show only entries matching typed text", "Filter";
        SortBy: (SortKey)
            (SortKey::Name) => "cm_SortByName", "Sort by name", "ByName";
            (SortKey::Ext) => "cm_SortByExt", "Sort by extension", "ByExt";
            (SortKey::Size) => "cm_SortBySize", "Sort by size", "BySize";
            (SortKey::Modified) => "cm_SortByDateTime", "Sort by date", "ByDate";
        /// Make the other panel show the same folder.
        SyncOtherPanel => "cm_TransferPath", "Show this folder in the other panel too", "TransferPath";
        View => "cm_View", "View the file (text, hex, images, rendered Markdown)", "View";
        /// Move the open viewer into a window of its own (from the panels: view
        /// the cursor file in a new window); several can be open.
        DetachViewer => "cm_DetachViewer", "View the file in a window of its own (moves an open viewer there)",
            "ViewWin";
        /// Open another main window with its own panels (on this window's folders).
        NewWindow => "cm_NewWindow", "Open another window with its own panels", "NewWin";
        /// Toggle the other panel's area into a live preview of the cursor entry.
        QuickView => "cm_QuickView", "Quick view: the other panel previews the file under the cursor", "QView";
        Edit => "cm_Edit", "Edit the file in the configured editor", "Edit";
        /// Ask for a file name, create it if missing and edit it (Shift+F4).
        EditNew => "cm_EditNewFile", "Create a new file and edit it", "NewFile";
        Copy => "cm_Copy", "Copy to the other panel", "Copy";
        Move => "cm_RenMov", "Move / rename to the other panel", "Move";
        /// Put the selected files on the system clipboard (Ctrl+C / Ctrl+X),
        /// for pasting here or in Explorer.
        CopyToClipboard => "cm_CopyToClipboard", "Copy the files to the clipboard", "ClipCopy";
        CutToClipboard => "cm_CutToClipboard", "Cut the files to the clipboard (paste moves them)", "ClipCut";
        /// Copy or move the files on the clipboard into the panel (Ctrl+V).
        PasteFromClipboard => "cm_PasteFromClipboard", "Paste files from the clipboard into this panel", "Paste";
        /// Rename the cursor entry in place (Shift+F6).
        Rename => "cm_RenameOnly", "Rename in place", "Rename";
        /// Rename the selected files by mask (Ctrl+M).
        MultiRename => "cm_MultiRenameFiles", "Multi-rename the selected files by mask", "MultiRen";
        MakeDir => "cm_MkDir", "Create a folder", "MkDir";
        /// Undo the last file operation, if nothing changed since (Ctrl+Z).
        Undo => "cm_Undo", "Undo the last file operation (rename, move, copy, new folder/file, recycle)", "Undo";
        /// Pack the selected files into a zip in the other panel (Alt+F5).
        Pack => "cm_PackFiles", "Pack the selected files into a zip archive in the other panel", "Pack";
        /// Unpack the selected archives into the other panel (Alt+F9).
        Unpack => "cm_UnpackFiles", "Unpack the selected archives (zip, 7z, tar, gz) into the other panel", "Unpack";
        /// Show the built-in terminal in the whole window (F9): the one used
        /// last, or a new one in the active panel's folder.
        InternalTerminal => "cm_InternalTerminal",
            "Show the built-in terminal in the whole window (starts one in this folder if none runs; the \"builtin_shell\" setting)", "Term";
        /// Slide the built-in terminal down over the panels, or up again (the
        /// key left of 1, bound by its place on the keyboard: Shift+it still
        /// types its character in a terminal).
        DropTerminal => "cm_DropTerminal",
            "Slide the built-in terminal down over the panels, or hide it again (starts one in this folder if none runs)", "DropTerm";
        /// Switch between the panels and the built-in terminal in the whole
        /// window (Ctrl+Shift+F9).
        ToggleTerminal => "cm_ToggleTerminal", "Switch between the panels and the built-in terminal in the whole window (it keeps running)", "Switch";
        /// Move the built-in terminals (all tabs and panes) into a window of
        /// their own, or back into the main window.
        DetachTerminal => "cm_DetachTerminal", "Move the built-in terminals into a window of their own, or back into the main window", "TermWin";
        /// Open another built-in terminal in the active panel's folder (the
        /// "+" of the terminal tabs; Ctrl+Shift+T).
        NewTerminal => "cm_NewTerminal", "Open another built-in terminal in this folder", "NewTerm";
        /// Show the next built-in terminal, round again after the last
        /// (Ctrl+Shift+Down); with none shown, the drop-down terminal.
        NextTerminal => "cm_NextTerminal", "Show the next built-in terminal (terminal 1, 2, ...)", "NextTerm";
        /// Show the previous built-in terminal (Ctrl+Shift+Up).
        PrevTerminal => "cm_PrevTerminal", "Show the previous built-in terminal", "PrevTerm";
        /// End the shown built-in terminal and close it (Ctrl+Shift+W).
        CloseTerminal => "cm_CloseTerminal", "End the shown built-in terminal and close it", "CloseTerm";
        /// Show the folder the shown (or last used) built-in terminal is in in the active panel and return to the panels.
        TerminalFolderToPanel => "cm_TerminalFolderToPanel", "Go to the built-in terminal's current folder in the active panel", "TermDir";
        /// Change the focused built-in terminal's folder to the folder under
        /// the cursor (else the active panel's folder) by typing `cd` at its
        /// prompt (Ctrl+Shift+Enter).
        SendFolderToTerminal => "cm_SendFolderToTerminal",
            "Change the built-in terminal's folder to the folder selected in the panel", "ToTerm";
        /// Split the focused built-in terminal: another shell to its right, in
        /// its current folder, in the same tab (Ctrl+Shift+E).
        SplitTerminalRight => "cm_SplitTerminalRight",
            "Split the built-in terminal: another shell to the right, in the same folder", "SplitRight";
        /// Split the focused built-in terminal: another shell below it (Ctrl+Shift+O).
        SplitTerminalDown => "cm_SplitTerminalDown",
            "Split the built-in terminal: another shell below, in the same folder", "SplitDown";
        /// Move the keyboard focus to the split terminal pane on the left (Alt+Shift+Left).
        FocusTerminalLeft => "cm_FocusTerminalLeft", "Focus the split terminal pane on the left", "PaneLeft";
        /// Move the keyboard focus to the split terminal pane on the right (Alt+Shift+Right).
        FocusTerminalRight => "cm_FocusTerminalRight", "Focus the split terminal pane on the right", "PaneRight";
        /// Move the keyboard focus to the split terminal pane above (Alt+Shift+Up).
        FocusTerminalUp => "cm_FocusTerminalUp", "Focus the split terminal pane above", "PaneUp";
        /// Move the keyboard focus to the split terminal pane below (Alt+Shift+Down).
        FocusTerminalDown => "cm_FocusTerminalDown", "Focus the split terminal pane below", "PaneDown";
        /// Move the focused split terminal pane left: swap with its neighbour, or to the left edge (Ctrl+Alt+Shift+Left).
        MoveTerminalLeft => "cm_MoveTerminalLeft",
            "Move the focused split terminal pane left (swap with the pane there, or to the left edge)", "MoveLeft";
        /// Move the focused split terminal pane right (Ctrl+Alt+Shift+Right).
        MoveTerminalRight => "cm_MoveTerminalRight",
            "Move the focused split terminal pane right (swap with the pane there, or to the right edge)", "MoveRight";
        /// Move the focused split terminal pane up (Ctrl+Alt+Shift+Up).
        MoveTerminalUp => "cm_MoveTerminalUp",
            "Move the focused split terminal pane up (swap with the pane there, or to the top edge)", "MoveUp";
        /// Move the focused split terminal pane down (Ctrl+Alt+Shift+Down).
        MoveTerminalDown => "cm_MoveTerminalDown",
            "Move the focused split terminal pane down (swap with the pane there, or to the bottom edge)", "MoveDown";
        /// Show the focused split terminal pane alone, or all of them again (Ctrl+Shift+Z).
        ZoomTerminalPane => "cm_ZoomTerminalPane",
            "Zoom the focused split terminal pane (show it alone), or show all panes again", "Zoom";
        /// Bigger text: one font size step in the built-in terminal with the
        /// keys, or in the panels' file lists (Ctrl++, Ctrl+=). The id keeps
        /// its old name so `[keys]` bindings stay valid.
        TerminalZoomIn => "cm_TerminalZoomIn", "Bigger text in this terminal, or in the file panels (font size +1)", "Zoom+";
        /// Smaller text in the terminal or the file panels (Ctrl+-).
        TerminalZoomOut => "cm_TerminalZoomOut", "Smaller text in this terminal, or in the file panels (font size -1)", "Zoom-";
        /// Text size back to normal (`terminal_font_size` in a terminal) (Ctrl+0).
        TerminalZoomReset => "cm_TerminalZoomReset",
            "Normal text size in this terminal (the terminal_font_size setting), or in the file panels", "Zoom0";
        /// Open an external terminal in the active panel's folder (Ctrl+F9).
        Terminal => "cm_ExecuteTerm", "Open an external terminal in this folder (the \"terminal\" setting)", "Term";
        /// Delete to the recycle bin.
        Delete => "cm_Delete", "Delete to the recycle bin", "Delete";
        /// Delete permanently (Shift+F8 / Shift+Del).
        DeletePermanent => "cm_DeletePermanent", "Delete permanently", "DelPerm";
        NewTab => "cm_OpenNewTab", "New tab", "NewTab";
        CloseTab => "cm_CloseCurrentTab", "Close the tab", "CloseTab";
        NextTab => "cm_SwitchToNextTab", "Next tab", "SwitchToNextTab";
        PrevTab => "cm_SwitchToPreviousTab", "Previous tab", "SwitchToPreviousTab";
        /// Open the folder under the cursor in a new tab.
        OpenInNewTab => "cm_OpenDirInNewTab", "Open the folder under the cursor in a new tab", "OpenDirInNewTab";
        /// Open `config.toml` in the editor (Ctrl+,).
        EditConfig => "cm_EditConfig", "Edit config.toml (editor, [keys], [colors])", "Config";
        /// Settings view: preferences, key bindings, colours (F10).
        Configuration => "cm_Configuration", "Settings: preferences, key bindings, colour themes", "Settings";
        /// Popup to find a command by name, id or key and run it (Ctrl+Space).
        CommandPalette => "cm_CommandPalette",
            "Command palette: find a command by name, id or key and run it", "Palette";
        /// Searchable list of keys and features (F1).
        Help => "cm_HelpIndex", "This help: all keys and features", "Help";
        /// Look for a newer release on GitHub; download and install it.
        CheckForUpdates => "cm_CheckForUpdates",
            "Check for updates: look for a newer release on GitHub, download and install it", "Update";
        /// Close this main window; closing the last one quits.
        CloseWindow => "cm_CloseWindow", "Close this window (the last one exits)", "Close";
        Quit => "cm_Exit", "Exit", "Exit";
    }
    mouse_only {
        /// Scroll the cursor by n rows (mouse wheel).
        CursorBy: (i32)
            (_) => "cm_Scroll", "Scroll the cursor (mouse wheel)", "Scroll";
    }
}

/// Ids that were renamed: old config files may still use them, so `from_id` accepts them.
/// Saving writes the new id (`Command::id`). Keep this table small; add a row only on a rename.
const OLD_IDS: &[(&str, Command)] = &[("cm_ExecuteDOS", Command::Terminal)];

impl Command {
    /// The command with this id (case-insensitive), for config files. Also accepts old ids (`OLD_IDS`).
    pub fn from_id(id: &str) -> Option<Command> {
        Self::ALL
            .iter()
            .copied()
            .find(|c| c.id().eq_ignore_ascii_case(id))
            .or_else(|| OLD_IDS.iter().find(|(old, _)| old.eq_ignore_ascii_case(id)).map(|&(_, c)| c))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_unique_and_round_trip() {
        let mut ids: Vec<_> = Command::ALL.iter().map(|c| c.id()).collect();
        for &c in Command::ALL {
            assert_eq!(Command::from_id(c.id()), Some(c));
        }
        assert_eq!(Command::from_id("CM_COPY"), Some(Command::Copy));
        assert_eq!(Command::from_id("cm_Nope"), None);
        assert_eq!(Command::from_id("cm_ExecuteTerm"), Some(Command::Terminal));
        assert_eq!(Command::from_id("cm_executedos"), Some(Command::Terminal));
        assert_eq!(Command::Terminal.id(), "cm_ExecuteTerm");
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), Command::ALL.len());
    }

    #[test]
    fn every_command_has_a_description() {
        for &c in Command::ALL {
            assert!(!c.description().trim().is_empty(), "{}", c.id());
        }
        assert!(!Command::CursorBy(1).description().is_empty());
    }
}

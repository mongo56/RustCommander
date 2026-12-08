//! Session persistence: tabs, paths, sorting and window size are saved on
//! exit to `session.toml` in the config folder and restored on start.

use crate::config::CompareState;
use crate::hotlist::HotItem;
use rc_core::{Panel, SortKey};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Session {
    pub width: f32,
    pub height: f32,
    /// Active side: 0 = left, 1 = right.
    pub active: usize,
    pub left: SideState,
    pub right: SideState,
    /// Directory hotlist (Ctrl+D), in menu order. Older versions wrote a
    /// list of paths, which still loads (a folder is a plain path).
    #[serde(default)]
    pub hotlist: Vec<HotItem>,
    /// The hotlist tree is shown left of the panels (when the
    /// `hotlist_tree` setting is on).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub hotlist_tree: bool,
    /// The left panel is hidden while the tree is shown.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub hide_left: bool,
    /// Width of the hotlist tree; older files lack it.
    #[serde(default = "default_tree_width")]
    pub tree_width: f32,
    /// Window position and maximised state (Windows).
    #[serde(default)]
    pub window: Option<WindowState>,
    /// Share of the width the left panel gets; older files lack it.
    #[serde(default = "default_split")]
    pub split: f32,
    /// Share of the height the disk usage tool's list gets; older files lack it.
    #[serde(default = "default_du_split")]
    pub du_split: f32,
    /// Widths of the Ext / Size / Modified columns; older files lack them.
    #[serde(default = "default_columns")]
    pub columns: [f32; 3],
    /// Compare-folders options from older versions, moved to `config.toml`
    /// on start (`main`). Written back only while that move failed, so
    /// they aren't lost.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compare: Option<CompareState>,
    /// Ids of the commands last run from the command palette (Ctrl+Space),
    /// most recent first.
    #[serde(default)]
    pub recent_commands: Vec<String>,
    /// Release version skipped in the update dialog: the startup check
    /// doesn't offer it again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skipped_update: Option<String>,
    /// Font size steps the built-in terminals are zoomed by (Ctrl++ / Ctrl+-)
    /// from `config.toml`'s `terminal_font_size`.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub terminal_zoom: i32,
    /// Height of the drop-down terminal as a share of the window's (dragged
    /// at its bottom edge); `None` = the default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terminal_drop: Option<f32>,
    /// Where the detached terminal window was last (`DetachTerminal`); it
    /// opens there again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terminal_window: Option<WindowState>,
    /// The terminals were in their own window at quit: the next terminal
    /// opened after a start goes there too.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub terminal_detached: bool,
    /// Where each kind of tool window (`viewer`: `DetachViewer`) was last;
    /// the next one opens there.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub tool_windows: BTreeMap<String, WindowState>,
    /// Text size steps the panels' file lists are zoomed by (Ctrl++ / Ctrl+-,
    /// Ctrl+wheel over the panels).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub panel_zoom: i32,
    /// The viewer's contents sidebar of rendered Markdown is collapsed (Ctrl+T).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub hide_markdown_toc: bool,
    /// Editor setting from older versions; read once to seed `config.toml`.
    #[serde(default, skip_serializing)]
    pub editor: String,
    /// The other main windows (`NewWindow`); the fields above are the
    /// first one's. Older files lack them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub windows: Vec<MainWindowState>,
}

/// A main window other than the first: its panels and place.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MainWindowState {
    #[serde(default = "default_width")]
    pub width: f32,
    #[serde(default = "default_height")]
    pub height: f32,
    /// Active side: 0 = left, 1 = right.
    #[serde(default)]
    pub active: usize,
    #[serde(default = "default_split")]
    pub split: f32,
    #[serde(default)]
    pub left: SideState,
    #[serde(default)]
    pub right: SideState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<WindowState>,
}

fn default_width() -> f32 {
    1280.0
}

fn default_height() -> f32 {
    800.0
}

fn is_zero(n: &i32) -> bool {
    *n == 0
}

fn default_split() -> f32 {
    0.5
}

fn default_du_split() -> f32 {
    0.5
}

/// Default width of the hotlist tree.
pub const DEFAULT_TREE_WIDTH: f32 = 260.0;

fn default_tree_width() -> f32 {
    DEFAULT_TREE_WIDTH
}

/// Default widths of the Ext / Size / Modified columns.
pub const DEFAULT_COLUMNS: [f32; 3] = [60.0, 80.0, 120.0];

fn default_columns() -> [f32; 3] {
    DEFAULT_COLUMNS
}

/// [`rc_platform::Placement`] in the session file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowState {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
    pub maximized: bool,
}

impl From<rc_platform::Placement> for WindowState {
    fn from(p: rc_platform::Placement) -> Self {
        Self { left: p.left, top: p.top, right: p.right, bottom: p.bottom, maximized: p.maximized }
    }
}

impl From<WindowState> for rc_platform::Placement {
    fn from(w: WindowState) -> Self {
        Self { left: w.left, top: w.top, right: w.right, bottom: w.bottom, maximized: w.maximized }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SideState {
    pub current: usize,
    pub tabs: Vec<TabState>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TabState {
    pub path: PathBuf,
    #[serde(default = "default_sort")]
    pub sort: String,
    #[serde(default)]
    pub descending: bool,
    #[serde(default)]
    pub show_hidden: bool,
    /// Thumbnail view (Ctrl+Shift+F5) instead of the list.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub thumbnails: bool,
}

fn default_sort() -> String {
    "name".into()
}

impl TabState {
    pub fn from_panel(panel: &Panel) -> Self {
        let sort = match panel.sort.key {
            SortKey::Name => "name",
            SortKey::Ext => "ext",
            SortKey::Size => "size",
            SortKey::Modified => "modified",
        };
        Self {
            path: panel.path.clone(),
            sort: sort.into(),
            descending: panel.sort.descending,
            show_hidden: panel.show_hidden,
            thumbnails: panel.thumbnails,
        }
    }

    /// The tab with its settings but no entries: the folder is read in the
    /// background at startup (`App::new`), so the window shows at once.
    pub fn panel(&self) -> Panel {
        let mut panel = Panel::unlisted(&self.path);
        panel.sort.key = match self.sort.as_str() {
            "ext" => SortKey::Ext,
            "size" => SortKey::Size,
            "modified" => SortKey::Modified,
            _ => SortKey::Name,
        };
        panel.sort.descending = self.descending;
        panel.show_hidden = self.show_hidden;
        panel.thumbnails = self.thumbnails;
        panel
    }
}

fn file() -> Option<PathBuf> {
    Some(crate::config::dir()?.join("session.toml"))
}

pub fn load() -> Option<Session> {
    let text = std::fs::read_to_string(file()?).ok()?;
    toml::from_str(&text).ok()
}

pub fn save(session: &Session) -> std::io::Result<()> {
    let path = file().ok_or_else(|| std::io::Error::other("no config folder"))?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let text = toml::to_string_pretty(session).map_err(std::io::Error::other)?;
    // Write then rename, so a crash never leaves a half-written file.
    let tmp = path.with_extension("toml.tmp");
    std::fs::write(&tmp, text)?;
    std::fs::rename(tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_through_toml() {
        let dir = std::env::temp_dir();
        let session = Session {
            width: 1000.0,
            height: 700.0,
            active: 1,
            left: SideState {
                current: 0,
                tabs: vec![TabState { path: dir.clone(), sort: "size".into(), descending: true, show_hidden: true, thumbnails: true }],
            },
            right: SideState::default(),
            hotlist: vec![
                HotItem::folder_at(dir.clone()),
                HotItem::Menu { name: "Work".into(), expanded: true, items: vec![HotItem::folder_at(dir.join("x"))] },
                HotItem::Menu { name: "Empty".into(), expanded: false, items: vec![] },
            ],
            hotlist_tree: true,
            hide_left: true,
            tree_width: 310.0,
            window: Some(WindowState { left: -8, top: 0, right: 1200, bottom: 800, maximized: true }),
            compare: Some(CompareState { by_content: true, ignore_date: false, subfolders: true }),
            recent_commands: vec!["cm_MkDir".into(), "cm_Copy".into()],
            skipped_update: Some("0.9.1".into()),
            terminal_zoom: -2,
            terminal_drop: Some(0.625),
            terminal_window: Some(WindowState { left: 1300, top: 100, right: 2200, bottom: 550, maximized: false }),
            terminal_detached: true,
            tool_windows: BTreeMap::from([(
                "viewer".into(),
                WindowState { left: 10, top: 20, right: 810, bottom: 620, maximized: true },
            )]),
            panel_zoom: 3,
            hide_markdown_toc: true,
            split: 0.3,
            du_split: 0.65,
            columns: [45.0, 95.0, 150.0],
            editor: r#""my editor.exe" -n %1"#.into(),
            windows: vec![MainWindowState {
                width: 900.0,
                height: 600.0,
                active: 1,
                split: 0.4,
                left: SideState { current: 1, tabs: vec![TabState::from_panel(&Panel::unlisted(&dir)); 2] },
                right: SideState::default(),
                window: Some(WindowState { left: 50, top: 60, right: 950, bottom: 660, maximized: false }),
            }],
        };
        let text = toml::to_string_pretty(&session).unwrap();
        let back: Session = toml::from_str(&text).unwrap();
        assert_eq!(back.active, 1);
        assert_eq!(back.split, 0.3);
        assert_eq!(back.du_split, 0.65);
        assert_eq!(back.columns, [45.0, 95.0, 150.0]);
        assert_eq!(back.hotlist, session.hotlist);
        assert!(back.hotlist_tree);
        assert!(back.hide_left);
        assert_eq!(back.tree_width, 310.0);
        assert_eq!(back.recent_commands, session.recent_commands);
        assert_eq!(back.skipped_update.as_deref(), Some("0.9.1"));
        assert_eq!(back.terminal_zoom, -2);
        assert_eq!(back.terminal_window.map(|w| (w.left, w.bottom)), Some((1300, 550)));
        assert!(back.terminal_detached);
        assert_eq!(back.tool_windows.get("viewer").map(|w| (w.top, w.maximized)), Some((20, true)));
        // The second main window.
        let w = &back.windows[0];
        assert_eq!((back.windows.len(), w.width, w.height, w.active, w.split), (1, 900.0, 600.0, 1, 0.4));
        assert_eq!((w.left.current, w.left.tabs.len(), w.left.tabs[1].path.clone()), (1, 2, dir.clone()));
        assert_eq!(w.window.map(|p| (p.left, p.bottom)), Some((50, 660)));
        let single = toml::to_string_pretty(&Session { windows: Vec::new(), ..back.clone() }).unwrap();
        assert!(!single.contains("[[windows]]"), "{single}");
        let docked = toml::to_string_pretty(&Session {
            terminal_detached: false,
            terminal_window: None,
            tool_windows: BTreeMap::new(),
            ..back.clone()
        })
        .unwrap();
        assert!(!docked.contains("terminal_window") && !docked.contains("terminal_detached"), "{docked}");
        assert!(!docked.contains("tool_windows"), "{docked}");
        let unzoomed = toml::to_string_pretty(&Session { terminal_zoom: 0, ..back.clone() }).unwrap();
        assert!(!unzoomed.contains("terminal_zoom"), "{unzoomed}");
        assert_eq!(back.panel_zoom, 3);
        let unzoomed = toml::to_string_pretty(&Session { panel_zoom: 0, ..back.clone() }).unwrap();
        assert!(!unzoomed.contains("panel_zoom"), "{unzoomed}");
        assert!(back.hide_markdown_toc);
        let shown = toml::to_string_pretty(&Session { hide_markdown_toc: false, ..back.clone() }).unwrap();
        assert!(!shown.contains("markdown_toc"), "{shown}");
        // Compare options not yet moved to config.toml are kept...
        assert_eq!(back.compare, session.compare);
        // ...and dropped once they were.
        let moved = toml::to_string_pretty(&Session { compare: None, ..back.clone() }).unwrap();
        assert!(!moved.contains("compare"), "{moved}");
        assert_eq!(toml::from_str::<Session>(&moved).unwrap().compare, None);
        let panel = back.left.tabs[0].panel();
        assert_eq!(panel.sort.key, SortKey::Size);
        assert!(panel.sort.descending && panel.show_hidden && panel.thumbnails);
        // List-view tabs don't write the switch.
        assert_eq!(text.matches("thumbnails").count(), 1, "{text}");
    }

    #[test]
    fn loads_old_plain_hotlist() {
        let text = r#"
            width = 800.0
            height = 600.0
            active = 0
            hotlist = ['C:\Users', 'D:\Work']
            [left]
            current = 0
            tabs = []
            [right]
            current = 0
            tabs = []
            [compare]
            by_content = true
            subfolders = true
        "#;
        let session: Session = toml::from_str(text).unwrap();
        assert_eq!(session.compare, Some(CompareState { by_content: true, ignore_date: false, subfolders: true }));
        let folders = [r"C:\Users", r"D:\Work"].map(|p| HotItem::folder_at(PathBuf::from(p)));
        assert_eq!(session.hotlist, folders);
        assert_eq!(session.split, 0.5);
        assert_eq!(session.du_split, 0.5);
        assert!(!session.hotlist_tree);
        assert!(!session.hide_left);
        assert_eq!(session.tree_width, DEFAULT_TREE_WIDTH);
        assert_eq!(session.columns, DEFAULT_COLUMNS);
        // One main window only.
        assert!(session.windows.is_empty());
        // Saved again, plain folders keep the old form.
        let saved = toml::to_string_pretty(&session).unwrap();
        assert!(saved.contains("Users"), "{saved}");
        let back: Session = toml::from_str(&saved).unwrap();
        assert_eq!(back.hotlist, folders);
    }
}

//! Application state and update logic. Drawing lives in [`view`].

mod commands;
mod dialogs;
mod elevate;
mod drag;
mod handle;
mod icons;
mod jobs;
mod keys;
mod lifecycle;
mod nav;
mod space;
mod tabs;
mod view;
mod button_focus;
mod archive_edit;
mod connect;
mod disk_usage;
mod file_diff;
mod help;
mod hotlist;
mod hotlist_tree;
mod markdown;
mod md_text;
mod network;
mod devices;
mod palette;
mod screen;
mod attrib;
mod share_login;
mod checksum;
mod split;
mod pack;
mod quick_view;
mod find_files;
mod sync;
mod branch;
mod git;
mod multi_rename;
mod settings;
mod term;
pub use term::load_fonts;
mod term_activity;
mod term_glyphs;
mod term_links;
mod term_osc;
mod thumbs;
mod tool_window;
mod workspace;
#[cfg(test)]
mod frame_bench;
mod undo;
mod update;
mod user_cmds;
mod viewer;

use self::screen::{NoteState, Screen, ScreenSlot};
use crate::keymap;
use crate::name_part::Part;
use crate::scrollbar;
use crate::session::{self, Session, SideState, TabState};
use crate::theme;
use crate::watch;
use iced::keyboard::key::Named;
use iced::widget::{image, text_input};
use iced::{event, keyboard, mouse, window, Event, Point, Size, Subscription, Task, Theme};
use rc_core::ops::{self, Conflict, Job, JobEvent, JobHandle, Outcome, Progress, Resolution};
use rc_core::compare::{CompareOptions, Differences};
use rc_core::entry::Entry;
use rc_core::{mtp, remote, vfs, Activated, Command, EntryKind, Nav, Panel, SortKey};
use rc_platform::{DragOutcome, MenuAction};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::io;
use std::path::{Component, Path, PathBuf, MAIN_SEPARATOR};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Width of the divider between the panels, and the narrowest a panel gets.
const SPLIT_W: f32 = 5.0;
const MIN_PANEL: f32 = 200.0;
/// Narrowest the hotlist tree gets.
const MIN_TREE: f32 = 120.0;
/// Narrowest the Ext / Size / Modified columns get, and the narrowest the
/// name column is kept (columns that would squeeze it further are hidden).
const MIN_COLUMNS: [f32; 3] = [30.0, 50.0, 70.0];
const MAX_COLUMN: f32 = 400.0;
const MIN_NAME: f32 = 100.0;
const ROW_H: f32 = 22.0;
/// Approximate height of everything that isn't file rows (tabs, headers,
/// footers, function-key bar). Only used to size PageUp/PageDown jumps.
const CHROME_H: f32 = 206.0;
/// Height of the function-key buttons row, which `CHROME_H` includes.
const FKEYS_H: f32 = 30.0;
const JOB_ROW_H: f32 = 30.0;
const DOUBLE_CLICK: Duration = Duration::from_millis(400);
/// How far the mouse must move with the button down before a drag starts.
const DRAG_THRESHOLD: f32 = 6.0;
/// Quick search closes after this long without typing.
const QUICK_SEARCH_TIMEOUT: Duration = Duration::from_secs(4);
const MAX_SUGGESTIONS: usize = 12;

fn dialog_input_id() -> iced::widget::Id {
    iced::widget::Id::new("dialog-input")
}

fn dialog_comment_id() -> iced::widget::Id {
    iced::widget::Id::new("dialog-comment")
}

fn path_input_id() -> iced::widget::Id {
    iced::widget::Id::new("path-input")
}

fn rename_input_id() -> iced::widget::Id {
    iced::widget::Id::new("rename-input")
}

pub struct App {
    /// The main windows' own state; reads as the current window's.
    ws: workspace::Workspaces,
    drives: Vec<String>,
    /// Explorer's names of the drives ("Local Disk (C:)"), for the drive
    /// buttons' tooltips; read by `read_drive_labels`.
    drive_labels: HashMap<String, String>,
    /// When each drive's icon was last read again (`refresh_drive_icon`).
    drive_icon_at: HashMap<String, Instant>,
    /// Focused button of the overwrite question (`None` = none yet).
    conflict_focus: Option<usize>,
    /// Favourite folders (Ctrl+D), saved with the session.
    hotlist: Vec<crate::hotlist::HotItem>,
    /// Commands last run from the command palette, most recent first
    /// (saved with the session).
    recent_commands: Vec<Command>,
    jobs: Vec<RunningJob>,
    next_job_id: u64,
    /// Finished operations Ctrl+Z can undo, newest last (`undo.rs`; not
    /// saved with the session).
    undo: Vec<rc_core::undo::UndoStep>,
    /// An undo runs in the background.
    undo_running: bool,
    /// Tasks started where none can be returned (an archive rename committed
    /// by `leave_edits`); `update` runs them.
    deferred: Vec<Task<Message>>,
    /// Compare-folders options (Ctrl+Shift+F2), saved in `config.toml`
    /// `[compare]`.
    compare_opts: CompareOptions,
    /// Compare options that couldn't be written to `config.toml` (or moved
    /// there from an old session); saved with the session meanwhile.
    compare_unsaved: Option<crate::config::CompareState>,
    /// Share of the height the disk usage tool's list gets (Ctrl+Up / Ctrl+Down there).
    du_split: f32,
    /// Widths of the Ext / Size / Modified columns, shared by all panels.
    columns: [f32; 3],
    /// Icon cache keyed by `rc_platform::icon_key`. Filled lazily from
    /// `view`, hence the RefCell.
    icons: RefCell<HashMap<String, Option<image::Handle>>>,
    /// Icon keys whose last read failed: when, and how many reads failed.
    /// Read again after [`ICON_RETRY`], up to [`ICON_TRIES`] times.
    icon_failed: RefCell<HashMap<String, (Instant, u8)>>,
    /// A `Message::IconRetry` is on its way.
    icon_retry: bool,
    /// Free/total space per volume root, refreshed every few seconds.
    disk: RefCell<HashMap<PathBuf, DiskEntry>>,
    /// Volumes whose free space space_check is reading (one read each).
    space_reading: RefCell<HashSet<PathBuf>>,
    /// Number of the next background listing (`Workspace::listings`).
    next_listing: u64,
    /// `git` turned out not to be installed (`git_status` setting).
    git_missing: bool,
    /// The closed find tool (fields and results), kept for the next Ctrl+F.
    find_last: Option<find_files::FindFiles>,
    /// The jobs a confirmed folder synchronisation still has to start, and
    /// the id of the one running (`sync.rs`): they run one after another.
    sync_chain: Option<(u64, Vec<(Job, String)>)>,
    /// The closed disk usage tool with its last tree, for reopening the same folder.
    disk_usage_last: Option<disk_usage::DiskUsage>,
    /// Built-in terminals (F9), running whether shown or not; `Screen::Term`
    /// names the one shown.
    terms: Vec<term::TermSession>,
    /// The terminals' blink cycle.
    term_blink: term::Blink,
    /// Font size steps from `terminal_font_size` that a new terminal starts
    /// with: the last zoom set in any terminal (`TerminalZoomIn/Out`; session).
    /// Each terminal then zooms on its own (`TermSession::zoom`).
    term_zoom: i32,
    /// Text size steps of the panels' file lists (`zoom_panels`; session).
    panel_zoom: i32,
    /// The viewer's contents sidebar of rendered Markdown is open (Ctrl+T; session).
    md_toc: bool,
    /// The grids' cell size and faces per font size (`term_metrics_at`),
    /// measured on first use; emptied when the font or its size changes.
    term_metrics: std::cell::RefCell<Vec<(u32, term::Metrics)>>,
    /// The terminal tabs: each holds one or more of `terms` in split panes.
    term_tabs: Vec<term::TermTab>,
    next_term_id: u64,
    /// The terminal shown last (F9 shows it again).
    term_last: Option<u64>,
    /// The drop-down terminal's height, a share of the window's (session).
    term_drop_h: f32,
    /// The terminals' own window while they are detached (`DetachTerminal`,
    /// `term_window.rs`).
    term_win: Option<term::TermWindow>,
    /// Files dropped on it, typed in once the drop's last event is in.
    term_win_dropped: Vec<PathBuf>,
    /// A terminal was shown in it: raise it after this update.
    raise_term_win: bool,
    /// Where it was last (session): it opens there again.
    term_win_place: Option<rc_platform::Placement>,
    /// The terminals were detached at the last quit (session): the first
    /// terminal started goes into its own window (`after_update`).
    term_detach_next: bool,
    /// Tools in windows of their own (`DetachViewer`, `tool_window.rs`).
    tool_windows: HashMap<window::Id, tool_window::ToolWindow>,
    /// The tool window whose tool is swapped into `screen` right now
    /// (`in_tool_window`); `None`: `screen` is the main window's.
    tool_window: Option<window::Id>,
    /// Where each kind of tool window was last (session): the next opens there.
    tool_places: std::collections::BTreeMap<String, rc_platform::Placement>,
    /// Multi-rename settings, kept between uses.
    rename_opts: rc_core::rename::Options,
    /// `(new, old)` paths of the last multi-rename batch, kept after the
    /// tool closes so Ctrl+Z in a reopened tool still undoes it.
    rename_undo: Vec<(PathBuf, PathBuf)>,
    /// Last good `config.toml` and the key bindings built from it.
    config: crate::config::Config,
    keymap: keymap::Keymap,
    /// The valid `[[user_commands]]`, the key of each (canonical key name ->
    /// index) and what was wrong with the others (`apply_config`).
    user_cmds: Vec<crate::config::UserCommand>,
    user_keys: std::collections::HashMap<String, usize>,
    config_notes: Vec<String>,
    /// Modification time of `config.toml` when it was last read; `None` =
    /// not read yet.
    config_stamp: Option<Option<std::time::SystemTime>>,
    /// Files from zips open in the editor (F4), put back on save.
    archive_edits: archive_edit::ArchiveEdits,
    /// A newer release found by the startup check: the status-line notice
    /// (shown when there's no other status; a click opens the dialog).
    update_notice: Option<(String, crate::update::Release)>,
    /// Version the user chose to skip in the update dialog (session).
    skipped_update: Option<String>,
    /// The computers of the Network list (`net:`) and the search running.
    net: network::NetSearch,
}

/// A main window's own state: its panels, tools and everything in progress
/// in it. `App::ws` holds one per main window and reads as the current one.
struct Workspace {
    /// Left and right side, each with its tabs.
    sides: [Side; 2],
    active: usize,
    status: Option<(String, Tone)>,
    /// Its window (file panels). `main` runs iced as a daemon, so `new`
    /// opens the first; native calls needing an HWND go to this one.
    id: window::Id,
    window_width: f32,
    window_height: f32,
    last_click: Option<(usize, usize, Instant)>,
    /// Last click on the empty part of a tab bar (double-click opens a tab).
    last_tab_bar_click: Option<(usize, Instant)>,
    dialog: Option<Dialog>,
    /// Focused button of the open dialog (`None` = the default, the last one).
    dialog_focus: Option<usize>,
    /// Share we just connected with new credentials (no second login prompt for it).
    share_retry: Option<String>,
    /// The hotlist tree left of the panels (setting `hotlist_tree`).
    tree: hotlist_tree::HotTree,
    /// Folder size counts running (Space / Alt+Shift+Enter): the folder
    /// listed and the batch's cancel flag.
    counts: Vec<(PathBuf, Arc<AtomicBool>)>,
    /// A compare running on a worker: its cancel flag and the folders
    /// compared (results for other folders are dropped).
    comparing: Option<(Arc<AtomicBool>, PathBuf, PathBuf)>,
    /// A branch view listing running on a worker (Ctrl+B).
    branching: Option<branch::Branching>,
    path_edit: Option<PathEdit>,
    rename: Option<InlineRename>,
    quick_search: Option<QuickSearch>,
    /// Side whose quick filter (Ctrl+S) is being typed.
    filter_edit: Option<usize>,
    drag: Option<Drag>,
    /// Selecting by dragging outside the name column.
    sweep: Option<Sweep>,
    /// Height of each side's list as last drawn (sweep auto-scroll).
    list_h: [std::cell::Cell<f32>; 2],
    /// Files dropped in from other apps, waiting for the drop position.
    dropped: Vec<PathBuf>,
    /// Was an outside drag held with the right button? Read during hover: by
    /// the drop the button is already released.
    drop_right: bool,
    /// Last known mouse position (window coordinates); tracked while a
    /// mouse button is down.
    mouse: Point,
    /// Share of the width the left panel gets (0.5 = equal).
    split: f32,
    /// The divider between its list and map is dragged: mouse y (known from
    /// the first move) and `du_split` when pressed.
    du_drag: Option<(Option<f32>, f32)>,
    /// The divider between the panels is being dragged.
    split_drag: bool,
    /// When the divider was last pressed (double click resets it).
    split_click: Option<Instant>,
    /// Window x of the line drawn where a dragged divider (panels or
    /// hotlist tree) would go; with the software renderer the size is
    /// only applied on release (see `theme::software`).
    split_ghost: Option<f32>,
    /// A column header edge is being dragged.
    column_drag: Option<ColumnDrag>,
    /// Column edge last pressed and when (double click resets the width).
    column_click: Option<(usize, Instant)>,
    /// Row under the mouse while dragging: (side, index).
    hover: Option<(usize, usize)>,
    /// Wheel movement (in list rows) not yet scrolled: touchpads send small
    /// pixel deltas that would each round to nothing.
    wheel_rest: f32,
    modifiers: keyboard::Modifiers,
    /// Whether the window has keyboard focus, as last reported. On Windows,
    /// winit synthesizes key-downs for keys still held when focus arrives and
    /// delivers them *before* the `Focused` event, so a key press seen while
    /// this is false was held in the window we just left (e.g. the Enter of a
    /// terminal's `exit`).
    focused: bool,
    /// The held Enter leaked in from another window; it and its auto-repeats
    /// are ignored until the key-up.
    leaked_enter: bool,
    /// Thumbnail view: decoded thumbnails, decodes running, grid sizes.
    thumbs: thumbs::Thumbs,
    /// Latest background listing requested per folder (`Message::Listed`).
    listings: HashMap<PathBuf, u64>,
    /// Git status per panel side (`git_status` setting) and the request counter.
    git: [git::GitSide; 2],
    git_gen: u64,
    /// Tab folders from the session still being read at startup
    /// (`Message::Restored`); their path bar says "reading".
    restoring: HashSet<PathBuf>,
    /// Folder change per side still waiting for its listing (slow or
    /// network folders); see `start_nav`.
    nav: [Option<PendingNav>; 2],
    /// The full-window tool covering the panels while open: viewer (F3),
    /// multi-rename (Ctrl+M), compare files (Alt+F2), find files (Ctrl+F),
    /// connect (Ctrl+F7), help (F1), settings (F10) or a built-in terminal
    /// (F9). See `screen.rs`.
    screen: Option<Screen>,
    /// Bumped for every new footer note of the open tool, so only the latest note's timer clears it
    /// (see `screen::NoteState`).
    note_gen: u32,
    /// The same for the status line (`status`): only the latest status's timer clears it.
    status_gen: u32,
    /// A shell menu verb that may still create an item (paste, extract):
    /// the cursor goes to it when the folder watcher's reload shows it.
    focus_new: Option<FocusNew>,
    /// The drop-down terminal (`DropTerminal`, `term_drop.rs`): the terminal
    /// it shows while it is down over the panels (also while sliding).
    term_drop: Option<u64>,
    /// The drop-down has the keys (else the panels under it do).
    term_drop_keys: bool,
    /// The slide in progress: when it started, and whether it opens.
    term_slide: Option<(Instant, bool)>,
    /// The drop-down's bottom edge is being dragged.
    term_drop_drag: bool,
    /// (folder, name): put the cursor on `name` once a background listing
    /// of `folder` arrives (after a job on a server).
    focus_after_listing: Vec<(PathBuf, String)>,
    /// Window position from the last session or the last quit, saved with
    /// the session.
    placement: Option<rc_platform::Placement>,
    /// Quick view: the other panel's area previews the cursor entry (not saved).
    quick_view: Option<quick_view::QuickView>,
}

/// A navigation whose target folder is being listed in the background.
struct PendingNav {
    seq: u64,
    /// Tab it was started in; switching tabs abandons it.
    tab: usize,
    nav: Nav,
    path: PathBuf,
}

/// How long navigation waits for a listing before showing the folder as
/// loading and finishing in the background. Local folders list well within
/// this, so keys typed right after Enter still apply to the new folder.
const SYNC_LISTING_WAIT: Duration = Duration::from_millis(150);
/// Auto-scroll step interval while a selecting drag is past the list's edge.
const SWEEP_TICK: Duration = Duration::from_millis(60);
/// How long a failed icon read waits before it is tried again.
const ICON_RETRY: Duration = Duration::from_millis(500);
/// Reads of one icon before it is shown as missing for good.
const ICON_TRIES: u8 = 5;

/// One side of the window: a set of tabs, one of them shown.
struct Side {
    tabs: Vec<Panel>,
    current: usize,
}

/// When the space was read, and (free, total) bytes.
type DiskEntry = (Instant, Option<(u64, u64)>);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tone {
    Info,
    Success,
    Error,
}

/// Modal dialogs opened by commands.
#[derive(Debug)]
enum Dialog {
    Transfer { is_move: bool, sources: Vec<PathBuf>, base: PathBuf, input: String },
    MakeDir { input: String },
    /// Alt+F5: the archive to pack into and its password (`pack.rs`).
    Pack(Box<pack::PackDialog>),
    /// Alt+F9: the folder to unpack `archives` into.
    Unpack { archives: Vec<PathBuf>, base: PathBuf, input: String },
    /// The password of an encrypted archive; `retry`: a side to take there
    /// once it's accepted (its listing needed it).
    Password { archive: PathBuf, input: String, retry: Option<usize> },
    /// Shift+F4: name of the file to create (if missing) and edit.
    EditNew { input: String },
    Delete { paths: Vec<PathBuf>, to_trash: bool },
    /// Hotlist menu (Ctrl+D).
    Hotlist(hotlist::HotlistMenu),
    /// Folder history list (Alt+Down); `selected` indexes `Panel::history`.
    History { selected: usize },
    /// Command palette (Ctrl+Space).
    Palette(palette::Palette),
    /// Compare-folders options; Enter compares with them.
    Compare { opts: CompareOptions },
    /// Remove a hotlist group with entries (Del in the hotlist tree).
    RemoveGroup { path: Vec<usize>, name: String, count: usize },
    /// F2 on a hotlist folder: its display name and comment. `back`: the
    /// Ctrl+D popup (menu, selected) to return to. `field`: 0 name, 1 comment.
    HotEdit { path: Vec<usize>, dir: String, name: String, comment: String, back: Option<(Vec<usize>, usize)>, field: u8 },
    /// Check for updates: result, offer, download progress.
    Update(update::UpdateDialog),
    /// SHA-256 calculation / verification (`checksum.rs`).
    Checksum(checksum::ChecksumDialog),
    /// Attributes and dates of files (`attrib.rs`).
    Attrib(Box<attrib::AttribDialog>),
    /// Login for a network share (`share_login.rs`).
    ShareLogin(Box<share_login::ShareLogin>),
    /// Split `src` (`size` bytes) into parts in `target` (`split.rs`); `input`: the part size.
    Split { src: PathBuf, size: u64, target: PathBuf, input: String },
    /// Closing terminals `ids` (one, or a tab's split panes) while `program` runs in them.
    CloseTerm { ids: Vec<u64>, program: String },
    /// Quitting while terminals run.
    QuitTerms,
    /// Ctrl+Z: "Undo: `what`?" (the newest undo step).
    Undo { what: String },
    /// Access was denied to `count` items: run `job` (restricted to them)
    /// as administrator? (`elevate.rs`)
    Elevate { job: Job, count: usize },
}

/// The path bar of one side being edited, with folder suggestions.
#[derive(Debug)]
struct PathEdit {
    side: usize,
    text: String,
    suggestions: Vec<PathBuf>,
    selected: Option<usize>,
    /// Last folder listed for suggestions, to avoid re-reading it per key;
    /// `None` names while it's being read in the background.
    cache: Option<(PathBuf, Option<Vec<String>>)>,
}

/// A file being renamed in place.
#[derive(Debug)]
struct InlineRename {
    side: usize,
    src: PathBuf,
    text: String,
    is_dir: bool,
    /// The selected part of the name.
    part: Part,
}

impl InlineRename {
    /// Selects `part` of the current text.
    fn select(&mut self, part: Part) -> Task<Message> {
        self.part = part;
        let (start, end) = self.selection();
        iced::widget::operation::select_range(rename_input_id(), start, end)
    }

    /// The grapheme range to select.
    fn selection(&self) -> (usize, usize) {
        self.part.range(&self.text, self.is_dir).unwrap_or((0, 0))
    }
}

/// Type-to-jump in the active panel.
#[derive(Debug)]
struct QuickSearch {
    side: usize,
    text: String,
    /// Bumped on every keystroke so stale timeouts are ignored.
    seq: u64,
}

#[derive(Debug)]
/// Dragging the edge in front of a column of the panel header: `visible`
/// are the fixed columns shown when it was pressed, left to right, and
/// `edge` the position of the dragged column in them (see `drag_edge`).
#[derive(Clone)]
struct ColumnDrag {
    side: usize,
    visible: Vec<usize>,
    edge: usize,
    /// Mouse x at the first move; widths are changed relative to it.
    x0: Option<f32>,
    start: [f32; 3],
}

fn clamp_columns(widths: [f32; 3]) -> [f32; 3] {
    let mut out = widths;
    for (i, w) in out.iter_mut().enumerate() {
        *w = if w.is_finite() { w.clamp(MIN_COLUMNS[i], MAX_COLUMN) } else { session::DEFAULT_COLUMNS[i] };
    }
    out
}

/// A right-button drop waiting for the user's choice. `sources` go through
/// the Copy/Move dialog; `folder` + `items` are the shell's data object for
/// "More options".
#[derive(Debug, Clone)]
pub struct RightDrop {
    side: usize,
    sources: Vec<PathBuf>,
    folder: PathBuf,
    items: Vec<PathBuf>,
    target: PathBuf,
}

struct Drag {
    side: usize,
    /// Where the drag started; set by the first mouse move after the press.
    start: Option<Point>,
    /// Becomes true once the mouse moved past the threshold.
    active: bool,
    sources: Vec<PathBuf>,
    /// Started with the right button: a click shows the context menu, a
    /// drop shows the shell's drop menu.
    right: bool,
    /// Left press on a selected item: if no drag follows, the release
    /// leaves only that item selected.
    collapse: bool,
    /// Row the right button went down on.
    index: usize,
}

/// Left drag that started outside the name column (Total Commander): the
/// rows it passes over are selected, or deselected when it started on a
/// selected row with Ctrl held.
struct Sweep {
    side: usize,
    /// Row the press was on.
    start: usize,
    /// Selection before the sweep; the swept rows are applied on top of it.
    base: HashSet<String>,
    select: bool,
    /// Applied yet: a plain press only moves the cursor until the mouse
    /// reaches another row.
    applied: bool,
    /// Window y of the list's top, once the mouse moved over the list.
    top: Option<f32>,
    /// Mouse y within the list from the list's own move event, turned into
    /// `top` by the window's move event for the same motion.
    local_y: Option<f32>,
    /// How far the mouse is above (< 0) or below (> 0) the list: the list
    /// scrolls by itself while it isn't 0.
    edge: f32,
    /// A `Message::SweepTick` is on its way.
    ticking: bool,
}

struct RunningJob {
    id: u64,
    title: String,
    done_verb: &'static str,
    /// Side whose selection is cleared when the job succeeds.
    source_side: Option<usize>,
    handle: JobHandle,
    progress: Progress,
    conflict: Option<Conflict>,
    started: Instant,
    /// Name to put the cursor on in a side once the job is done.
    focus: Option<(usize, String)>,
    /// The job, kept to retry what was denied as administrator (only kinds
    /// the administrator helper runs, and not for jobs already run by it).
    retry: Option<Job>,
    /// Runs in the administrator helper.
    elevated: bool,
}

#[derive(Debug, Clone)]
pub enum Message {
    /// Key press with the text it produced; `bool` is true if a widget
    /// (e.g. a text input) already used it.
    /// The physical key comes along for bindings by place (`keymap::physical_name`).
    Key(keyboard::Key, keyboard::key::Physical, keyboard::Modifiers, Option<String>, bool),
    /// A key was released (tracked so a leaked Enter's repeats can be dropped).
    KeyReleased(keyboard::Key),
    /// The window gained focus.
    WindowFocused,
    /// The window lost focus.
    WindowUnfocused,
    Modifiers(keyboard::Modifiers),
    Run(Command),
    Click(usize, usize),
    MiddleClick(usize, usize),
    /// Left press on a row outside its name: starts a [`Sweep`].
    SweepPress(usize, usize),
    /// The mouse moved over a side's list during a sweep: its y in the list.
    SweepMove(usize, f32),
    /// Auto-scroll step of a sweep past the list's top or bottom.
    SweepTick,
    RightPress(usize, usize),
    RightClickBackground(usize),
    ClickBackground(usize),
    /// The context menu closed: what was picked, and the folder it made
    /// (New > Folder) or, for the script items, the script.
    ContextDone(usize, Result<MenuAction, String>, Option<PathBuf>, Option<MenuSnap>),
    Hover(usize, usize),
    HoverEnd(usize),
    /// The mouse left that row (side, index) during a drag.
    HoverRowEnd(usize, usize),
    MouseMoved(Point),
    /// Press on the divider between the panels / double click on it.
    SplitPress,
    /// Press on the edge in front of a column (0 = Ext, 1 = Size, 2 = Modified) in a panel's header.
    ColumnPress(usize, usize),
    /// Mouse button released; `true` for the right button.
    MouseUp(bool),
    DragOutDone(usize, Result<DragOutcome, String>),
    /// Files put on the system clipboard: how many, and whether cut.
    ClipboardSet(Result<usize, String>, bool),
    DropMenuDone(usize, Result<DragOutcome, String>),
    /// Our right-drop menu closed: the pending drop and the choice.
    RightDropPicked(Box<RightDrop>, Result<rc_platform::DropChoice, String>),
    FileDropped(PathBuf),
    DropPosition(Option<(f32, f32)>),
    /// Files without a path here dropped from another app (`drag.rs`
    /// `virtual_drop`).
    VirtualDropped(rc_platform::VirtualDrop),
    /// Files from another app hovered over our window (once per file); the
    /// mouse button is still held.
    Hovered,
    /// The hovering files left our window: the drag they were part of is over.
    HoverLeft,
    Wheel(usize, f32),
    /// Scrollbar dragged/clicked: first row to show, rows on screen.
    ScrollTo(usize, usize, usize),
    Drive(usize, String),
    DriveMiddle(usize, String),
    DriveRight(usize, String),
    /// The set of drives changed (mount, eject, USB plug-in, ...).
    DrivesChanged(Vec<String>),
    /// Names of the drives, read on a worker thread.
    DriveLabels(HashMap<String, String>),
    /// Drive icons read again on a worker thread (a network drive's icon
    /// shows whether it's connected).
    DriveIcons(Vec<(String, Option<rc_platform::Icon>)>),
    /// Re-render so icons whose read failed are read again.
    IconRetry,
    Sort(usize, SortKey),
    Resized(Size),
    CloseRequested,
    /// An event from a window other than the main one (`term_window.rs`).
    Window(window::Id, Box<Message>),
    /// Where a tool window of a kind is (read before it closes; `tool_window.rs`).
    ToolPlaced(&'static str, Option<rc_platform::Placement>),
    /// Quitting, with the window position read just before.
    Quit(Option<rc_platform::Placement>),
    TabSelect(usize, usize),
    TabClose(usize, usize),
    TabNew(usize),
    TabBarClick(usize),
    EditPath(usize),
    PathInput(String),
    PathSubmit,
    PathPick(PathBuf),
    RenameInput(String),
    RenameSubmit,
    QuickSearchTimeout(u64),
    DialogInput(String),
    /// The comment box of the hotlist entry editor.
    DialogComment(String),
    DialogSubmit,
    /// Enter in a dialog's text box: activates the focused button.
    DialogEnter,
    DialogCancel,
    HotlistPick(usize),
    /// Open hotlist entry `i` in a new tab (Shift+Enter / middle-click).
    HotlistNewTab(usize),
    HotlistBack,
    /// The hotlist tree left of the panels.
    Tree(hotlist_tree::TreeMsg),
    HistoryPick(usize),
    /// Run the palette's `n`th shown command (a click).
    PalettePick(usize),
    Job(u64, JobEvent),
    /// An undo (Ctrl+Z) finished.
    UndoDone(Result<rc_core::undo::Undone, String>),
    JobPause(u64),
    JobCancel(u64),
    Answer(u64, Resolution),
    /// A watched folder changed on disk.
    FsChanged(PathBuf),
    Git(git::GitMsg),
    /// A background listing of a folder finished (`u64`: request number).
    Listed(PathBuf, u64, Result<Vec<Entry>, String>),
    /// A tab folder from the session was read at startup: the folder the
    /// tabs had, the one found (it or its closest existing parent) and its
    /// entries.
    Restored(PathBuf, Result<(PathBuf, Vec<Entry>), String>),
    /// The Network list: its button, the search's progress.
    Net(network::NetMsg),
    /// The Devices button (phones, `mtp:`).
    Devices(devices::DevMsg),
    Viewer(viewer::ViewerMsg),
    QuickView(quick_view::QvMsg),
    MultiRename(multi_rename::MrMsg),
    FileDiff(file_diff::DiffMsg),
    Find(find_files::FindMsg),
    Sync(sync::SyncMsg),
    DiskUsage(disk_usage::DuMsg),
    Term(term::TermMsg),
    Connect(connect::ConnectMsg),
    Settings(settings::SettingsMsg),
    /// Help: the row under the mouse (index over all shown rows), if any.
    HelpHover(Option<usize>),
    /// The open tool's footer note with this generation has been shown long enough.
    NoteExpired(u32),
    /// The status line's message with this generation has been shown long enough.
    StatusExpired(u32),
    Update(update::UpdateMsg),
    Checksum(checksum::ChecksumMsg),
    Attrib(attrib::AttribMsg),
    Share(share_login::ShareMsg),
    Pack(pack::PackMsg),
    /// Background listing for a pending navigation: (side, seq, listing).
    Navigated(usize, u64, Listing),
    /// A file inside an archive was extracted to a temp copy to be opened.
    Extracted(Result<PathBuf, String>),
    /// A disk image finished mounting on a worker thread.
    Mounted { active: usize, result: Result<Option<String>, String> },
    /// F4 inside an archive: extracted, or time to check the edited copies.
    ArchiveEdit(archive_edit::EditMsg),
    /// Subfolders of a folder, for path bar suggestions.
    Subfolders(PathBuf, Vec<String>),
    /// Free/total space of a server (its key), read after a navigation;
    /// `None` when the server can't tell.
    RemoteSpace(PathBuf, Option<(u64, u64)>),
    /// A folder opened in a background tab was listed: (side, folder, entries).
    BackgroundTab(usize, PathBuf, Result<Vec<Entry>, String>),
    /// A folder size: (folder listed, entry name, size).
    DirSize(PathBuf, String, u64),
    /// A background compare finished (`None` = cancelled).
    Compared(Arc<AtomicBool>, Option<Differences>),
    /// Progress of the branch view listing with that sequence number.
    Branch(u64, branch::BranchMsg),
    /// Compare dialog option clicked: 0 content, 1 ignore date, 2 subfolders.
    CompareToggle(u8),
    /// A thumbnail was decoded (`None`: the file has none).
    Thumb(thumbs::ThumbKey, Option<image::Handle>),
}

impl App {
    /// Set the status line (shown in the panel header) with the given tone.
    pub fn info(&mut self, text: impl Into<String>) {
        self.ws.status = Some((text.into(), Tone::Info));
    }
    pub fn success(&mut self, text: impl Into<String>) {
        self.ws.status = Some((text.into(), Tone::Success));
    }
    pub fn error(&mut self, text: impl Into<String>) {
        self.ws.status = Some((text.into(), Tone::Error));
    }

    pub fn new(session: Option<Session>, settings: window::Settings) -> (Self, Task<Message>) {
        let (main_window, open) = window::open(settings);
        let home = rc_platform::home_dir();
        let left = std::env::current_dir().ok().or_else(|| home.clone());
        let right = home.clone().or_else(|| left.clone());
        // Nothing is read here: the tabs start empty and their folders are
        // listed on worker threads (`restore_tabs`), so the window shows at once.
        let restore = |state: Option<&SideState>, fallback: Option<PathBuf>| {
            let tabs: Vec<Panel> = state.map(|s| s.tabs.iter().map(TabState::panel).collect()).unwrap_or_default();
            if tabs.is_empty() {
                let path = fallback.unwrap_or_else(|| PathBuf::from(if cfg!(windows) { "C:\\" } else { "/" }));
                Side { tabs: vec![Panel::unlisted(path)], current: 0 }
            } else {
                let current = state.map_or(0, |s| s.current).min(tabs.len() - 1);
                Side { tabs, current }
            }
        };
        let (width, height) = session.as_ref().map_or((1280.0, 800.0), |s| (s.width, s.height));

        let ws = Workspace {
            sides: [
                restore(session.as_ref().map(|s| &s.left), left),
                restore(session.as_ref().map(|s| &s.right), right),
            ],
            active: session.as_ref().map_or(0, |s| if s.hide_left && s.hotlist_tree { 1 } else { s.active.min(1) }),
            status: None,
            id: main_window,
            window_width: width,
            window_height: height,
            last_click: None,
            last_tab_bar_click: None,
            dialog: None,
            dialog_focus: None,
            share_retry: None,
            tree: hotlist_tree::HotTree::new(
                session.as_ref().is_some_and(|s| s.hotlist_tree),
                session.as_ref().map_or(session::DEFAULT_TREE_WIDTH, |s| s.tree_width),
                session.as_ref().is_some_and(|s| s.hide_left),
            ),
            counts: Vec::new(),
            comparing: None,
            branching: None,
            path_edit: None,
            rename: None,
            quick_search: None,
            filter_edit: None,
            drag: None,
            sweep: None,
            list_h: Default::default(),
            dropped: Vec::new(),
            drop_right: false,
            mouse: Point::ORIGIN,
            split: session.as_ref().map_or(0.5, |s| s.split).clamp(0.0, 1.0),
            du_drag: None,
            split_drag: false,
            split_click: None,
            split_ghost: None,
            column_drag: None,
            column_click: None,
            hover: None,
            wheel_rest: 0.0,
            modifiers: keyboard::Modifiers::default(),
            focused: true,
            leaked_enter: false,
            thumbs: thumbs::Thumbs::default(),
            listings: HashMap::new(),
            git: Default::default(),
            git_gen: 0,
            restoring: HashSet::new(),
            nav: [None, None],
            screen: None,
            note_gen: 0,
            status_gen: 0,
            focus_new: None,
            term_drop: None,
            term_drop_keys: false,
            term_slide: None,
            term_drop_drag: false,
            focus_after_listing: Vec::new(),
            placement: session.as_ref().and_then(|s| s.window).map(Into::into),
            quick_view: None,
        };
        let mut app = Self {
            ws: workspace::Workspaces::new(ws),
            // Filled by `list_drives` on a worker thread.
            drives: Vec::new(),
            drive_labels: HashMap::new(),
            drive_icon_at: HashMap::new(),
            conflict_focus: None,
            hotlist: session.as_ref().map(|s| s.hotlist.clone()).unwrap_or_default(),
            recent_commands: session
                .as_ref()
                .map(|s| s.recent_commands.iter().filter_map(|id| Command::from_id(id)).collect())
                .unwrap_or_default(),
            jobs: Vec::new(),
            next_job_id: 1,
            undo: Vec::new(),
            undo_running: false,
            deferred: Vec::new(),
            // `config.toml` `[compare]` replaces these in `refresh_config`.
            compare_opts: session.as_ref().and_then(|s| s.compare).map(Into::into).unwrap_or_default(),
            compare_unsaved: session.as_ref().and_then(|s| s.compare),
            du_split: session.as_ref().map_or(disk_usage::DU_DEFAULT_SPLIT, |s| disk_usage::du_clamp_split(s.du_split)),
            columns: clamp_columns(session.as_ref().map_or(session::DEFAULT_COLUMNS, |s| s.columns)),
            icons: RefCell::new(HashMap::new()),
            icon_failed: RefCell::new(HashMap::new()),
            icon_retry: false,
            disk: RefCell::new(HashMap::new()),
            space_reading: RefCell::default(),
            next_listing: 0,
            git_missing: false,
            find_last: None,
            sync_chain: None,
            disk_usage_last: None,
            terms: Vec::new(),
            term_blink: term::Blink::default(),
            term_zoom: session.as_ref().map_or(0, |s| s.terminal_zoom),
            panel_zoom: session.as_ref().map_or(0, |s| s.panel_zoom.clamp(*view::PANEL_ZOOMS.start(), *view::PANEL_ZOOMS.end())),
            md_toc: session.as_ref().is_none_or(|s| !s.hide_markdown_toc),
            term_metrics: Default::default(),
            term_tabs: Vec::new(),
            next_term_id: 1,
            term_last: None,
            term_win: None,
            term_win_dropped: Vec::new(),
            raise_term_win: false,
            term_win_place: session.as_ref().and_then(|s| s.terminal_window).map(Into::into),
            term_detach_next: session.as_ref().is_some_and(|s| s.terminal_detached),
            tool_windows: HashMap::new(),
            tool_window: None,
            tool_places: session
                .as_ref()
                .map(|s| s.tool_windows.iter().map(|(k, w)| (k.clone(), (*w).into())).collect())
                .unwrap_or_default(),
            term_drop_h: session.as_ref().and_then(|s| s.terminal_drop).map_or(term::DROP_DEFAULT_H, term::drop_clamp_h),
            rename_opts: rc_core::rename::Options::default(),
            rename_undo: Vec::new(),
            config: crate::config::Config::default(),
            keymap: keymap::Keymap::default(),
            user_cmds: Vec::new(),
            user_keys: std::collections::HashMap::new(),
            config_notes: Vec::new(),
            config_stamp: None,
            archive_edits: archive_edit::ArchiveEdits::default(),
            update_notice: None,
            skipped_update: session.as_ref().and_then(|s| s.skipped_update.clone()),
            net: network::NetSearch::default(),
        };
        app.refresh_config();
        crate::startup::mark("config.toml read");
        app.tree_fix_cursor();
        // First start: hidden files as configured.
        if session.is_none() && app.config.show_hidden {
            for side in &mut app.ws.sides {
                for tab in &mut side.tabs {
                    tab.show_hidden = true;
                }
            }
        }
        let tabs = app.restore_tabs();
        // A tab restored on the Network list searches at once.
        let net_shown = (0..2).any(|side| vfs::is_network(&app.panel(side).path));
        let net = if net_shown { app.start_net_search() } else { Task::none() };
        // Placing the hidden window has to wait until it exists.
        let show = match app.ws.placement {
            Some(p) if hidden_until_placed(&session) => restore_window(main_window, p),
            _ => Task::none(),
        };
        // Drops of virtual files (a zip opened in Explorer, Outlook
        // attachments): the window's drop target has to exist first.
        let drops = window::run(main_window, |h| rc_platform::accept_virtual_drops(native_handle(h))).discard();
        let show = open.discard().chain(drops).chain(show);
        let check = app.startup_update_check();
        crate::startup::mark("App::new done");
        (app, Task::batch([show, tabs, list_drives(), check, net]))
    }

    pub fn theme(&self, _window: window::Id) -> Theme {
        theme::theme()
    }

    /// The view of window `window` (`main` runs iced as a daemon): the main
    /// window, or the detached terminal window.
    pub fn window_view(&self, window: window::Id) -> iced::Element<'_, Message> {
        if window == self.ws.id {
            self.view()
        } else if self.tool_windows.contains_key(&window) {
            self.tool_window_view(window)
        } else {
            self.term_window_view()
        }
    }

    pub fn subscription(&self) -> Subscription<Message> {
        let mut subs = vec![
            by_window(self.ws.id, event::listen_with(|event, status, window| match event {
                Event::Keyboard(keyboard::Event::KeyPressed { key, physical_key, modifiers, text, .. }) => {
                    Some((window, Message::Key(
                        key,
                        physical_key,
                        modifiers,
                        text.map(|t| t.to_string()),
                        status == event::Status::Captured,
                    )))
                }
                Event::Keyboard(keyboard::Event::KeyReleased { key, .. }) => Some((window, Message::KeyReleased(key))),
                Event::Window(window::Event::Focused) => Some((window, Message::WindowFocused)),
                Event::Window(window::Event::Unfocused) => Some((window, Message::WindowUnfocused)),
                Event::Keyboard(keyboard::Event::ModifiersChanged(m)) => Some((window, Message::Modifiers(m))),
                Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)) => {
                    Some((window, Message::MouseUp(false)))
                }
                Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Right)) => {
                    Some((window, Message::MouseUp(true)))
                }
                Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Back)) => {
                    Some((window, Message::Run(Command::HistoryBack)))
                }
                Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Forward)) => {
                    Some((window, Message::Run(Command::HistoryForward)))
                }
                Event::Window(window::Event::FileDropped(path)) => Some((window, Message::FileDropped(path))),
                Event::Window(window::Event::FileHovered(_)) => Some((window, Message::Hovered)),
                Event::Window(window::Event::FilesHoveredLeft) => Some((window, Message::HoverLeft)),
                _ => None,
            })),
            by_window(self.ws.id, window::resize_events().map(|(id, size)| (id, Message::Resized(size)))),
            by_window(self.ws.id, window::close_requests().map(|id| (id, Message::CloseRequested))),
            watch::drives().map(Message::DrivesChanged),
            watch::virtual_drops().map(Message::VirtualDropped),
        ];
        // Ctrl+wheel zooms images; the zoomed image's scrollable captures the
        // wheel, so listen globally instead of through the body's mouse_area.
        // (Viewers in windows of their own get theirs as `Message::Window`.)
        if self.any_viewer(viewer::Viewer::is_image) {
            subs.push(by_window(self.ws.id, event::listen_with(|event, _status, window| match event {
                Event::Mouse(mouse::Event::WheelScrolled { delta }) => {
                    Some((window, Message::Viewer(viewer::ViewerMsg::ZoomWheel(match delta {
                        mouse::ScrollDelta::Lines { y, .. } => y,
                        // Touchpads: ~120 px per notch-equivalent.
                        mouse::ScrollDelta::Pixels { y, .. } => y / 120.0,
                    }))))
                }
                _ => None,
            })));
        }
        // Every message makes iced rebuild `view()`, re-layout the whole UI and
        // redraw all windows (iced_winit `run_instance`: `update`, then
        // `build_user_interfaces`, then `request_redraw`), so a message per mouse
        // move is costly. Only listen while a drag may be starting or in
        // progress, or the viewer/tree shows a document (mouse selection).
        if self.ws.drag.is_some()
            || self.ws.sweep.is_some()
            || self.ws.split_drag
            || self.ws.du_drag.is_some()
            || self.ws.term_drop_drag
            || self.ws.column_drag.is_some()
            || self.any_viewer(viewer::Viewer::tracks_mouse)
            || self.tree_tracks_mouse()
        {
            subs.push(by_window(self.ws.id, event::listen_with(|event, _status, window| match event {
                Event::Mouse(mouse::Event::CursorMoved { position }) => Some((window, Message::MouseMoved(position))),
                _ => None,
            })));
        }
        // Viewer selections start on any left press over the body (seen
        // through `ViewerMsg::Pointer`). Kept as a window-wide subscription: it
        // also serves image panning and drags past the body's edges, and
        // iced 0.14's `rich_text` still captures presses on link spans (only
        // those, no longer on plain spans), which would hide them from a `mouse_area`.
        if self.any_viewer(|v| v.tracks_mouse() || v.md_presses()) {
            subs.push(by_window(self.ws.id, event::listen_with(|event, _status, window| match event {
                Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) => {
                    Some((window, Message::Viewer(viewer::ViewerMsg::Press)))
                }
                _ => None,
            })));
        }
        // Watch the folders the visible tabs show, to refresh them on change.
        // (Archives and a server's share list aren't watched.)
        let mut dirs: Vec<PathBuf> = (0..2)
            .map(|side| self.panel(side).path.clone())
            .filter(|p| !vfs::in_archive(p) && !vfs::is_net_listing(p))
            .collect();
        dirs.dedup();
        // And the settings folder, to apply `config.toml` edits right away.
        if let Some(config) = crate::config::dir().filter(|d| !dirs.contains(d) && d.is_dir()) {
            dirs.push(config);
        }
        subs.push(watch::folders(dirs).map(Message::FsChanged));
        // Each built-in terminal's output, shown or not.
        subs.extend(self.terms.iter().map(term::TermSession::events));
        // Their shells' folders and programs, for the tabs.
        subs.extend(term::poll_info(&self.terms));
        subs.extend(self.blink_ticks());
        subs.extend(self.slide_ticks());
        Subscription::batch(subs)
    }

    fn panel(&self, side: usize) -> &Panel {
        let s = &self.ws.sides[side];
        &s.tabs[s.current]
    }

    fn panel_mut(&mut self, side: usize) -> &mut Panel {
        let s = &mut self.ws.sides[side];
        &mut s.tabs[s.current]
    }

    // ---- update -----------------------------------------------------------

    pub fn update(&mut self, message: Message) -> Task<Message> {
        let task = self.update_inner(message);
        self.after_update(task)
    }

    fn update_inner(&mut self, message: Message) -> Task<Message> {
        let changed = match &message {
            Message::FsChanged(path) => Some(path.clone()),
            _ => None,
        };
        let mark = self.note_mark();
        let focused_term = self.focused_term();
        let status = self.ws.status.clone();
        let task = self.handle(message);
        // A new error in the status line goes to errors.log too.
        if let Some((text, Tone::Error)) = &self.ws.status {
            if self.ws.status != status {
                crate::error_log::record(text);
            }
        }
        if self.focused_term() != focused_term {
            self.sync_term_focus();
        }
        let task = self.note_after(mark, task);
        let thumbs = self.pump_thumbs();
        let git = self.git_check(changed.as_deref());
        let quick = self.quick_view_check();
        let icons = self.icon_retry_check();
        let space = self.space_check();
        if self.deferred.is_empty() {
            return Task::batch([task, thumbs, git, quick, icons, space]);
        }
        Task::batch([task, thumbs, git, quick, icons, space].into_iter().chain(self.deferred.drain(..)))
    }

    fn report(&mut self, result: io::Result<()>) {
        if let Err(e) = result {
            self.error(e.to_string());
        }
    }

    fn page_rows(&self) -> usize {
        let bar = if self.config.show_fkeys { 0.0 } else { FKEYS_H };
        let chrome = CHROME_H - bar + self.jobs.len() as f32 * JOB_ROW_H;
        ((self.ws.window_height - chrome) / self.row_h()).floor().max(1.0) as usize
    }

    /// Rows that fit in a panel's file list as last laid out (shorter than
    /// `page_rows` while a terminal shares the window), `page_rows` before
    /// that and for thumbnails (the list height isn't measured there).
    fn panel_rows(&self, side: usize) -> usize {
        match self.ws.list_h[side].get() {
            h if h > 0.0 && !self.panel(side).thumbnails => ((h / self.row_h()).floor() as usize).max(1),
            _ => self.page_rows(),
        }
    }
}

/// Runs `work` on a worker thread and waits up to `SYNC_LISTING_WAIT` for
/// it: its result if it was that quick (a local disk, as a rule), else a
/// future that delivers it (a server, a network share, a disk spinning up).
fn wait_briefly<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<Result<T, String>, impl std::future::Future<Output = Result<T, String>> + Send + 'static> {
    use std::sync::mpsc;
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(work());
    });
    let failed = || Err("listing thread failed".to_string());
    match rx.recv_timeout(SYNC_LISTING_WAIT) {
        Ok(result) => Ok(result),
        Err(mpsc::RecvTimeoutError::Disconnected) => Ok(failed()),
        Err(mpsc::RecvTimeoutError::Timeout) => Err(async move {
            // Hand the blocking receive to a thread of its own.
            let (tx, done) = iced::futures::channel::oneshot::channel();
            std::thread::spawn(move || {
                let _ = tx.send(rx.recv().unwrap_or_else(|_| failed()));
            });
            done.await.unwrap_or_else(|_| failed())
        }),
    }
}

/// The volume root of a local or network folder (or archive in one); `None`
/// on a remote server, the Network list and a server's share list.
fn space_root(path: &Path) -> Option<PathBuf> {
    if remote::split(path).is_some() || vfs::is_net_listing(path) || mtp::is_mtp(path) {
        return None;
    }
    path.ancestors().last().map(Path::to_path_buf)
}

/// Reads the free space of the volume or server holding `path` on a worker
/// thread (`Message::RemoteSpace`).
fn remote_space(path: &Path) -> Task<Message> {
    if let Some(root) = space_root(path) {
        return Task::perform(
            async move {
                let (tx, rx) = iced::futures::channel::oneshot::channel();
                let dir = root.clone();
                std::thread::spawn(move || {
                    let _ = tx.send(rc_platform::disk_space(&dir));
                });
                (root, rx.await.ok().flatten())
            },
            |(root, space)| Message::RemoteSpace(root, space),
        );
    }
    if let Some(key) = mtp::space_key(path) {
        let path = path.to_path_buf();
        return Task::perform(
            async move {
                let (tx, rx) = iced::futures::channel::oneshot::channel();
                std::thread::spawn(move || {
                    let _ = tx.send(mtp::free_space(&path));
                });
                rx.await.ok().flatten()
            },
            move |space| Message::RemoteSpace(key.clone(), space),
        );
    }
    let Some((key, _)) = remote::split(path) else { return Task::none() };
    let path = path.to_path_buf();
    Task::perform(
        async move {
            let (tx, rx) = iced::futures::channel::oneshot::channel();
            std::thread::spawn(move || {
                let _ = tx.send(remote::free_space(&path));
            });
            rx.await.ok().flatten()
        },
        move |space| Message::RemoteSpace(PathBuf::from(&key), space),
    )
}

type NameSet = std::collections::HashSet<std::ffi::OsString>;

/// The names of everything in `dir` (files and folders).
fn entry_names(dir: &Path) -> NameSet {
    let Ok(rd) = std::fs::read_dir(dir) else { return Default::default() };
    rd.flatten().map(|e| e.file_name()).collect()
}

/// The one name in `after` that is not in `before`; `None` if there are none or several.
fn single_new<'a>(before: &'a NameSet, after: &'a NameSet) -> Option<&'a std::ffi::OsString> {
    let mut new = after.difference(before);
    match (new.next(), new.next()) {
        (Some(one), None) => Some(one),
        _ => None,
    }
}

/// A folder's names from before a shell menu was shown, to find what its verb created.
#[derive(Debug, Clone)]
pub struct MenuSnap {
    /// The menu was the one of the empty space (New > ...), not of items.
    background: bool,
    folder: PathBuf,
    before: NameSet,
}

/// Waiting for the folder watcher to show the item a shell menu verb makes late.
struct FocusNew {
    side: usize,
    folder: PathBuf,
    before: NameSet,
    deadline: Instant,
    /// The cursor's entry when the verb ran: if it moved, the user took over.
    cursor: Option<String>,
}

fn is_modifier_key(key: Named) -> bool {
    matches!(
        key,
        Named::Shift
            | Named::Control
            | Named::Alt
            | Named::AltGraph
            | Named::Super
            | Named::Meta
            | Named::Hyper
            | Named::Fn
            | Named::FnLock
            | Named::CapsLock
            | Named::NumLock
            | Named::ScrollLock
            | Named::Symbol
            | Named::SymbolLock
    )
}

/// What a listing that is no folder is called in messages: the Network
/// list or a server's list of shares; `None` for folders.
fn net_listing_name(path: &Path) -> Option<&'static str> {
    if vfs::is_network(path) {
        Some("the Network list")
    } else {
        vfs::unc_server_only(path).map(|_| "a server's list of shares")
    }
}

/// Transfers involving archives, servers or phones that can't be done: into
/// a read-only archive, moving out of one, from a server or phone into an
/// archive, onto a device beside its storages, ... (Between servers and
/// phones is fine: each file goes through a temp file.)
fn archive_transfer_problem(is_move: bool, sources: &[PathBuf], target: &Path) -> Option<&'static str> {
    if vfs::unc_server_only(target).is_some() {
        return Some("Can't copy into a server's list of shares: open a share first");
    }
    if vfs::is_network(target) {
        return Some("Can't copy into the Network list: open a computer's share first");
    }
    // A whole share (from `\\server`): the root has no name to copy it as, and moving would empty it.
    if sources.iter().any(|p| vfs::unc_share_parent(p).is_some()) {
        return Some("Can't copy or move a whole share: open it and select its files");
    }
    // A computer (from the Network list).
    if sources.iter().any(|p| vfs::is_net_listing(p)) {
        return Some("Can't copy or move a computer: open one of its shares and select its files");
    }
    // Phones: inside a storage (the list, a device and storages stay).
    if mtp::is_list(target) {
        return Some("Can't copy into the device list: open a device and one of its storages first");
    }
    if mtp::is_device(target) {
        return Some("Can't copy onto a device itself: open one of its storages first");
    }
    if sources.iter().any(|p| mtp::is_list(p) || mtp::is_device(p)) {
        return Some("Can't copy a whole device: open it and select its folders or files");
    }
    if is_move && sources.iter().any(|p| mtp::is_storage(p)) {
        return Some("Can't move a phone's storage: copy it with F5, or open it and select what's inside");
    }
    if sources.iter().any(|p| mtp::is_mtp(p)) && !mtp::is_mtp(target) && vfs::split_archive(target).is_some() {
        return Some("Can't copy from a phone into an archive: copy to a local folder first");
    }
    let from_server = sources.iter().any(|p| remote::is_remote(p));
    match (from_server, remote::is_remote(target)) {
        (true, false) if vfs::in_archive(target) && !mtp::is_mtp(target) => {
            return Some("Can't copy from a server into an archive: copy to a folder first");
        }
        // (From a phone each file goes through a temp file.)
        (false, true) if sources.iter().any(|p| vfs::is_virtual(p) && !mtp::is_mtp(p)) => {
            return Some("Can't copy from an archive onto a server: copy out to a folder first");
        }
        _ => {}
    }
    let from = sources.iter().find_map(|p| vfs::split_archive(p).filter(|(_, inner)| !inner.as_os_str().is_empty()));
    let into = vfs::split_archive(target);
    match (&from, &into) {
        (_, Some((file, _))) if vfs::archive_writable(file) == Some(false) => {
            Some("Read-only archive (only zip, tar and gz archives can be changed)")
        }
        // Into another (writable) archive is fine: extracted, then packed.
        (Some((a, _)), _) if is_move && vfs::archive_writable(a) == Some(false) => {
            Some("This archive is read-only (only zip, tar and gz archives can be changed): copy out with F5 instead")
        }
        _ => None,
    }
}

/// True for files Windows mounts as a drive (iso, vhd, ...).
fn is_disk_image(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| matches!(ext.to_ascii_lowercase().as_str(), "iso" | "img" | "vhd" | "vhdx"))
}

/// Enter on a disk image: mount it (the shell "Mount" verb) on a worker
/// thread, then navigate to the new drive (`Message::Mounted`). The drive
/// letter shows up a moment after the verb returns, so the worker waits
/// (up to ~5 s) for a new root and reports it.
fn mount_disk_image(path: PathBuf, active: usize) -> Task<Message> {
    Task::perform(
        async move {
            let (tx, rx) = iced::futures::channel::oneshot::channel();
            std::thread::spawn(move || {
                let before = rc_platform::roots();
                let result = rc_platform::mount_disk_image(&path).map(|()| {
                    for _ in 0..50 {
                        let now = rc_platform::roots();
                        if let Some(new) = now.into_iter().find(|d| !before.contains(d)) {
                            return Some(new);
                        }
                        std::thread::sleep(std::time::Duration::from_millis(100));
                    }
                    None
                });
                let _ = tx.send(result);
            });
            rx.await.unwrap_or_else(|_| Err("mount thread failed".into()))
        },
        move |result| Message::Mounted { active, result },
    )
}

/// Enter on a file inside an archive: extracts it to a temp copy on a
/// worker thread, then opens that (`Message::Extracted`).
fn open_extracted(path: PathBuf) -> Task<Message> {
    Task::perform(
        async move {
            let (tx, rx) = iced::futures::channel::oneshot::channel();
            std::thread::spawn(move || {
                let _ = tx.send(vfs::extract_temp(&path).map_err(|e| format!("Can't extract {}: {e}", path.display())));
            });
            rx.await.unwrap_or_else(|_| Err("extract thread failed".into()))
        },
        Message::Extracted,
    )
}

/// Opens or runs a file, returning a status line describing what happened.
fn launch(path: &Path) -> io::Result<String> {
    rc_platform::open_default(path)?;
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    Ok(if rc_platform::is_executable(path) {
        format!("Launched {name}")
    } else {
        format!("Opened {name} with its default app")
    })
}

/// Value of an environment variable, looked up ignoring case.
fn env_var_any_case(name: &str) -> Option<String> {
    if let Some(value) = std::env::var_os(name) {
        return Some(value.to_string_lossy().into_owned());
    }
    std::env::vars_os()
        .find(|(key, _)| key.to_string_lossy().eq_ignore_ascii_case(name))
        .map(|(_, value)| value.to_string_lossy().into_owned())
}

/// Turns what the user typed in the path bar into a path: `%NAME%` is an
/// environment variable, `~` the home folder, `D:` the root of D:, relative
/// paths start at `base`.
fn resolve_typed_path(raw: &str, base: &Path) -> PathBuf {
    let expanded;
    if let Some(path) = mtp::normalize(Path::new(raw)) {
        return path;
    }
    let raw = if raw.contains('%') && !remote::is_remote(Path::new(raw)) {
        expanded = rc_core::fs::expand_env(raw, env_var_any_case);
        expanded.as_str()
    } else {
        raw
    };
    let mut path = match raw.strip_prefix('~') {
        Some(rest) => rc_platform::home_dir()
            .map(|h| h.join(rest.trim_start_matches(['/', '\\'])))
            .unwrap_or_else(|| PathBuf::from(raw)),
        None => PathBuf::from(raw),
    };
    // `\\server` alone is a relative path to Rust (no share = no UNC prefix).
    if let Some(server) = vfs::unc_server_only(&path) {
        return vfs::server_path(server);
    }
    if vfs::is_network(&path) {
        return vfs::network_path();
    }
    if raw.len() == 2 && raw.ends_with(':') {
        path.push(MAIN_SEPARATOR.to_string());
    }
    if path.is_relative() && !remote::is_remote(&path) {
        path = base.join(path);
    }
    path
}

/// Names of the sub-folders of `dir`, sorted case-insensitively.
/// Result of listing a navigation target (`App::start_nav`).
type Listing = Result<Listed, String>;

#[derive(Debug, Clone)]
pub struct Listed {
    /// Set when the target was a file: `entries` are its folder's.
    file: Option<String>,
    entries: Vec<Entry>,
}

/// Lists a navigation target (with hidden entries); runs on a worker
/// thread. With `file_ok`, a file lists its parent folder instead.
fn list_nav_target(path: &Path, file_ok: bool) -> Listing {
    match vfs::list(path, true) {
        Ok(entries) => Ok(Listed { file: None, entries }),
        Err(_) if file_ok && (path.is_file() || vfs::is_virtual(path)) => {
            let name = path.file_name().map(|n| n.to_string_lossy().into_owned());
            let parent = path.parent().ok_or("No parent folder")?;
            let entries = vfs::list(parent, true).map_err(|e| e.to_string())?;
            Ok(Listed { file: name, entries })
        }
        // A server's error ("Server not found: \\x") says it better.
        Err(e) if file_ok && e.kind() == io::ErrorKind::NotFound && vfs::unc_server_only(path).is_none() => {
            Err(format!("Path not found: {}", path.display()))
        }
        Err(e) => Err(e.to_string()),
    }
}

fn list_subfolders(dir: &Path) -> Vec<String> {
    if vfs::is_net_listing(dir) {
        let entries = vfs::list(dir, false).unwrap_or_default().into_iter().filter(|e| !e.is_parent());
        return entries.map(|e| e.name).collect();
    }
    let Ok(read) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut names: Vec<String> = read
        .flatten()
        .filter(|e| std::fs::metadata(e.path()).map(|m| m.is_dir()).unwrap_or(false))
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort_by_key(|n| n.to_lowercase());
    names
}

/// Resolves `.` and `..` without touching the disk (unlike canonicalize,
/// which on Windows produces `\\?\` paths).
fn normalize_lexically(path: &Path) -> PathBuf {
    if let Some(server) = vfs::unc_server_only(path) {
        return vfs::server_path(server);
    }
    if vfs::is_network(path) {
        return vfs::network_path();
    }
    if let Some(path) = mtp::normalize(path) {
        return path;
    }
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if out.file_name().is_some() {
                    out.pop();
                }
            }
            c => out.push(c),
        }
    }
    out
}

fn native_handle(window: &dyn window::Window) -> isize {
    match window.window_handle().map(|h| h.as_raw()) {
        Ok(raw_window_handle::RawWindowHandle::Win32(h)) => h.hwnd.get(),
        _ => 0,
    }
}

/// A task that yields `message` after `delay`, without blocking the UI.
fn delayed(delay: Duration, message: Message) -> Task<Message> {
    Task::perform(
        async move {
            let (tx, rx) = iced::futures::channel::oneshot::channel();
            std::thread::spawn(move || {
                std::thread::sleep(delay);
                let _ = tx.send(());
            });
            let _ = rx.await;
        },
        move |_| message.clone(),
    )
}

/// "file.txt" or "3 items".
fn describe(paths: &[PathBuf]) -> String {
    match paths {
        [one] => format!("'{}'", one.file_name().unwrap_or_default().to_string_lossy()),
        many => format!("{} items", many.len()),
    }
}

fn summarize(verb: &str, o: &Outcome) -> (String, Tone) {
    let mut msg = format!("{verb} {} item(s)", o.done_items);
    if o.done_bytes > 0 {
        msg.push_str(&format!(" ({})", rc_core::format::size(o.done_bytes)));
    }
    if o.skipped > 0 {
        msg.push_str(&format!(", skipped {}", o.skipped));
    }
    if o.cancelled {
        msg.push_str(" — cancelled");
    }
    match o.errors.first() {
        Some((path, err)) => {
            msg.push_str(&format!(" — {} error(s), first: {}: {err}", o.errors.len(), path.display()));
            (msg, Tone::Error)
        }
        None => (msg, if o.cancelled { Tone::Info } else { Tone::Success }),
    }
}

/// Lists a tab folder from the session (worker thread): the folder, or the
/// closest parent that still exists (an archive or a folder in one counts),
/// else the home folder, else the root.
fn read_restored(path: &Path) -> Result<(PathBuf, Vec<Entry>), String> {
    let root = PathBuf::from(if cfg!(windows) { "C:\\" } else { "/" });
    path.ancestors()
        .filter(|p| p.is_dir() || vfs::in_archive(p) || vfs::is_net_listing(p))
        .map(Path::to_path_buf)
        .chain(rc_platform::home_dir())
        .chain([root])
        .find_map(|p| vfs::list(&p, true).ok().map(|entries| (p, entries)))
        .ok_or_else(|| "no folder could be read".into())
}

/// The stock icon for a computer (`\\server`) or a share root
/// (`\\server\share`); `None` for anything else, folders inside shares too.
fn net_icon_kind(path: &Path) -> Option<rc_platform::StockIcon> {
    if vfs::unc_server_only(path).is_some() {
        Some(rc_platform::StockIcon::Server)
    } else {
        vfs::unc_share_parent(path).map(|_| rc_platform::StockIcon::Share)
    }
}

/// Icon cache key for a listed entry. Files with their own icon (programs,
/// shortcuts) are keyed by size and date as well: a file looked at while it
/// was still being written (a download in progress) shows the generic icon,
/// and that must not stick once the file is complete.
pub(super) fn entry_icon_key(entry: &Entry) -> String {
    let key = rc_platform::icon_key(&entry.path, entry.is_dir());
    if key.starts_with("file:") {
        format!("{key}|{}|{}", entry.size, entry.modified.map_or(0, |m| m.timestamp_millis()))
    } else {
        key
    }
}

/// Reads the drives' names on a worker thread (`Message::DriveLabels`); a
/// slow network drive only delays the tooltips.
fn read_drive_labels(drives: Vec<String>) -> Task<Message> {
    Task::perform(
        async {
            let (tx, rx) = iced::futures::channel::oneshot::channel();
            std::thread::spawn(move || {
                let labels = drives.into_iter().filter_map(|d| rc_platform::drive_label(&d).map(|l| (d, l))).collect();
                let _ = tx.send(labels);
            });
            rx.await.unwrap_or_default()
        },
        Message::DriveLabels,
    )
}

/// Reads the drive list on a worker thread (`Message::DrivesChanged`).
fn list_drives() -> Task<Message> {
    Task::perform(
        async {
            let (tx, rx) = iced::futures::channel::oneshot::channel();
            std::thread::spawn(move || {
                let _ = tx.send(rc_platform::roots());
            });
            rx.await.unwrap_or_default()
        },
        Message::DrivesChanged,
    )
}

/// The messages of `sub`: as they are from window `main`, wrapped in
/// `Message::Window` from the others. `listen_with` and `map` take only
/// non-capturing functions, so the id is passed in through `Subscription::with`.
fn by_window(main: window::Id, sub: Subscription<(window::Id, Message)>) -> Subscription<Message> {
    sub.with(main).map(|(main, (id, msg))| if id == main { msg } else { Message::Window(id, Box::new(msg)) })
}

/// Whether `main` creates the window hidden, for [`restore_window`] to move
/// it into place before it's first shown (no jump from the default spot).
pub fn hidden_until_placed(session: &Option<Session>) -> bool {
    cfg!(windows) && session.as_ref().is_some_and(|s| s.window.is_some())
}

/// Moves the (hidden) window to its saved place and shows it.
fn restore_window(id: window::Id, p: rc_platform::Placement) -> Task<Message> {
    window::run(id, move |h| {
        crate::startup::mark("window placed");
        rc_platform::restore_placement(native_handle(h), &p)
    })
    .discard()
    // Let winit know it's visible (and show it if placing failed).
    .chain(window::set_mode(id, window::Mode::Windowed))
}

/// Flips compare option `i`: 0 by content, 1 ignore date, 2 subfolders.
fn toggle_compare_option(opts: &mut CompareOptions, i: u8) {
    match i {
        0 => opts.by_content ^= true,
        1 => opts.ignore_date ^= true,
        _ => opts.subfolders ^= true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_new_needs_exactly_one() {
        let set = |names: &[&str]| -> NameSet { names.iter().map(|n| n.into()).collect() };
        let before = set(&["a", "b"]);
        assert_eq!(single_new(&before, &set(&["a", "b", "c"])).unwrap(), "c");
        assert_eq!(single_new(&before, &set(&["a", "b"])), None);
        assert_eq!(single_new(&before, &set(&["a", "b", "c", "d"])), None);
        assert_eq!(single_new(&before, &set(&["a", "c"])).unwrap(), "c");
    }

    #[test]
    fn missing_folder_falls_back_to_parent() {
        let gone = std::env::temp_dir().join("rc-no-such-folder").join("deeper");
        let (found, _) = read_restored(&gone).unwrap();
        assert_eq!(found, std::env::temp_dir());
    }

    #[cfg(windows)]
    #[test]
    fn computers_and_shares_get_stock_icons() {
        use rc_platform::StockIcon::{Server, Share};
        let kind = |s: &str| net_icon_kind(Path::new(s));
        assert_eq!(kind(r"\\nas"), Some(Server));
        assert_eq!(kind(r"\\nas\"), Some(Server));
        assert_eq!(kind(r"\\nas\data"), Some(Share));
        assert_eq!(kind(r"\\nas\C$\"), Some(Share));
        assert_eq!(kind(r"\\nas\data\photos"), None);
        assert_eq!(kind(r"C:\"), None);
        assert_eq!(kind("net:"), None);
        assert!(rc_platform::stock_icon(Server).is_some() && rc_platform::stock_icon(Share).is_some());
    }

    #[cfg(windows)]
    #[test]
    fn typed_server_paths_stay_unc() {
        let base = Path::new(r"C:\work");
        assert_eq!(resolve_typed_path(r"\\nas", base), PathBuf::from(r"\\nas"));
        assert_eq!(resolve_typed_path(r"\\nas\", base), PathBuf::from(r"\\nas"));
        assert_eq!(normalize_lexically(Path::new(r"\\nas")), PathBuf::from(r"\\nas"));
        assert_eq!(resolve_typed_path(r"\\nas\data", base), PathBuf::from(r"\\nas\data"));
        assert_eq!(resolve_typed_path("net:", base), vfs::network_path());
        assert_eq!(resolve_typed_path(r"NET:\", base), vfs::network_path());
        assert_eq!(normalize_lexically(Path::new(r"net:\")), vfs::network_path());
        // Nothing goes into the Network list, and no computer can be copied.
        let local_file = vec![PathBuf::from(r"C:\work\a.txt")];
        assert!(archive_transfer_problem(false, &local_file, &vfs::network_path()).is_some());
        assert!(archive_transfer_problem(false, &[PathBuf::from(r"\\nas")], base).is_some());
        assert_eq!(net_listing_name(&vfs::network_path()), Some("the Network list"));
        assert_eq!(net_listing_name(Path::new(r"\\nas")), Some("a server's list of shares"));
        assert_eq!(net_listing_name(Path::new(r"\\nas\data")), None);
        // Nothing can be copied into the share list, nor a whole share out of it.
        let local = vec![PathBuf::from(r"C:\work\a.txt")];
        assert!(archive_transfer_problem(false, &local, Path::new(r"\\nas")).is_some());
        assert!(archive_transfer_problem(true, &[PathBuf::from(r"\\nas\data")], base).is_some());
        assert!(archive_transfer_problem(false, &local, Path::new(r"\\nas\data\")).is_none());
    }

    #[test]
    fn transfers_between_servers_are_allowed() {
        let (a, b) = (remote::path_of("ftp://u@a", "/x/f"), remote::path_of("sftp://u@b", "/y"));
        for is_move in [false, true] {
            assert_eq!(archive_transfer_problem(is_move, std::slice::from_ref(&a), &b), None);
            let same = remote::path_of("ftp://u@a", "/z");
            assert_eq!(archive_transfer_problem(is_move, std::slice::from_ref(&a), &same), None);
        }
        assert_eq!(archive_transfer_problem(false, &[a], &std::env::temp_dir()), None);
    }

    #[test]
    fn phone_paths_typed_and_transfers() {
        let base = Path::new(r"C:\work");
        assert_eq!(resolve_typed_path("mtp:", base), mtp::list_path());
        assert_eq!(resolve_typed_path(r"MTP:\", base), mtp::list_path());
        assert_eq!(resolve_typed_path("mtp:/Pixel/Internal/", base), PathBuf::from(r"mtp:\Pixel\Internal"));
        assert_eq!(resolve_typed_path(r"mtp:\Pixel\Internal\..\%x%", base), PathBuf::from(r"mtp:\Pixel\%x%"));
        assert_eq!(normalize_lexically(Path::new(r"mtp:\Pixel\.\a\..")), PathBuf::from(r"mtp:\Pixel"));
        // Onto, off and on phones, inside a storage; no whole device, nothing
        // from a phone into an archive.
        let file = vec![PathBuf::from(r"mtp:\Pixel\Internal\a.jpg")];
        let local = vec![PathBuf::from(r"C:\work\a.txt")];
        let storage = vec![PathBuf::from(r"mtp:\Pixel\Internal")];
        let sftp = remote::path_of("sftp://u@h", "/x");
        // (An archive path is one through a file with an archive name.)
        let zip = std::env::temp_dir().join(format!("rc-phone-transfers-{}.zip", std::process::id()));
        std::fs::write(&zip, b"").unwrap();
        for is_move in [false, true] {
            assert_eq!(archive_transfer_problem(is_move, &file, base), None);
            assert_eq!(archive_transfer_problem(is_move, &local, Path::new(r"mtp:\Pixel\Internal")), None);
            assert_eq!(archive_transfer_problem(is_move, &file, Path::new(r"mtp:\Other\SD card\x")), None);
            assert_eq!(archive_transfer_problem(is_move, &file, &sftp), None);
            assert_eq!(archive_transfer_problem(is_move, std::slice::from_ref(&sftp), &storage[0]), None);
            assert!(archive_transfer_problem(is_move, &local, Path::new(r"mtp:\Pixel")).is_some());
            assert!(archive_transfer_problem(is_move, &local, &mtp::list_path()).is_some());
            assert!(archive_transfer_problem(is_move, &[PathBuf::from(r"mtp:\Pixel")], base).is_some());
            assert!(archive_transfer_problem(is_move, &file, &zip.join("in")).is_some());
        }
        let _ = std::fs::remove_file(&zip);
        assert_eq!(archive_transfer_problem(false, &storage, base), None);
        assert!(archive_transfer_problem(true, &storage, base).is_some());
        assert!(space_root(Path::new(r"mtp:\Pixel\Internal")).is_none());
    }
}

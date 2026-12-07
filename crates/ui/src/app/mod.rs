//! Application state and update logic. Drawing lives in [`view`].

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
use rc_core::{remote, vfs, Activated, Command, EntryKind, Nav, Panel, SortKey};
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
    /// Left and right side, each with its tabs.
    sides: [Side; 2],
    active: usize,
    drives: Vec<String>,
    /// Explorer's names of the drives ("Local Disk (C:)"), for the drive
    /// buttons' tooltips; read by `read_drive_labels`.
    drive_labels: HashMap<String, String>,
    /// When each drive's icon was last read again (`refresh_drive_icon`).
    drive_icon_at: HashMap<String, Instant>,
    status: Option<(String, Tone)>,
    /// The main window (file panels). `main` runs iced as a daemon, so
    /// `new` opens it; native calls needing an HWND go to this one.
    main_window: window::Id,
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
    /// Focused button of the overwrite question (`None` = none yet).
    conflict_focus: Option<usize>,
    /// Favourite folders (Ctrl+D), saved with the session.
    hotlist: Vec<crate::hotlist::HotItem>,
    /// The hotlist tree left of the panels (setting `hotlist_tree`).
    tree: hotlist_tree::HotTree,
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
    /// Folder size counts running (Space / Alt+Shift+Enter): the folder
    /// listed and the batch's cancel flag.
    counts: Vec<(PathBuf, Arc<AtomicBool>)>,
    /// Compare-folders options (Ctrl+Shift+F2), saved in `config.toml`
    /// `[compare]`.
    compare_opts: CompareOptions,
    /// Compare options that couldn't be written to `config.toml` (or moved
    /// there from an old session); saved with the session meanwhile.
    compare_unsaved: Option<crate::config::CompareState>,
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
    /// Share of the height the disk usage tool's list gets (Ctrl+Up / Ctrl+Down there).
    du_split: f32,
    /// The divider between the panels is being dragged.
    split_drag: bool,
    /// When the divider was last pressed (double click resets it).
    split_click: Option<Instant>,
    /// Window x of the line drawn where a dragged divider (panels or
    /// hotlist tree) would go; with the software renderer the size is
    /// only applied on release (see `theme::software`).
    split_ghost: Option<f32>,
    /// Widths of the Ext / Size / Modified columns, shared by all panels.
    columns: [f32; 3],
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
    /// Icon cache keyed by `rc_platform::icon_key`. Filled lazily from
    /// `view`, hence the RefCell.
    icons: RefCell<HashMap<String, Option<image::Handle>>>,
    /// Icon keys whose last read failed: when, and how many reads failed.
    /// Read again after [`ICON_RETRY`], up to [`ICON_TRIES`] times.
    icon_failed: RefCell<HashMap<String, (Instant, u8)>>,
    /// A `Message::IconRetry` is on its way.
    icon_retry: bool,
    /// Thumbnail view: decoded thumbnails, decodes running, grid sizes.
    thumbs: thumbs::Thumbs,
    /// Free/total space per volume root, refreshed every few seconds.
    disk: RefCell<HashMap<PathBuf, DiskEntry>>,
    /// Volumes whose free space space_check is reading (one read each).
    space_reading: RefCell<HashSet<PathBuf>>,
    /// Latest background listing requested per folder (`Message::Listed`).
    listings: HashMap<PathBuf, u64>,
    next_listing: u64,
    /// Git status per panel side (`git_status` setting), the request counter,
    /// and whether `git` turned out not to be installed.
    git: [git::GitSide; 2],
    git_gen: u64,
    git_missing: bool,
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
    /// The closed find tool (fields and results), kept for the next Ctrl+F.
    find_last: Option<find_files::FindFiles>,
    /// The jobs a confirmed folder synchronisation still has to start, and
    /// the id of the one running (`sync.rs`): they run one after another.
    sync_chain: Option<(u64, Vec<(Job, String)>)>,
    /// A shell menu verb that may still create an item (paste, extract):
    /// the cursor goes to it when the folder watcher's reload shows it.
    focus_new: Option<FocusNew>,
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
    /// The drop-down terminal (`DropTerminal`, `term_drop.rs`): the terminal
    /// it shows while it is down over the panels (also while sliding).
    term_drop: Option<u64>,
    /// The drop-down has the keys (else the panels under it do).
    term_drop_keys: bool,
    /// Its height, a share of the window's (session).
    term_drop_h: f32,
    /// The slide in progress: when it started, and whether it opens.
    term_slide: Option<(Instant, bool)>,
    /// The drop-down's bottom edge is being dragged.
    term_drop_drag: bool,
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
    /// (folder, name): put the cursor on `name` once a background listing
    /// of `folder` arrives (after a job on a server).
    focus_after_listing: Vec<(PathBuf, String)>,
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
    /// Window position from the last session or the last quit, saved with
    /// the session.
    placement: Option<rc_platform::Placement>,
    /// Files from zips open in the editor (F4), put back on save.
    archive_edits: archive_edit::ArchiveEdits,
    /// A newer release found by the startup check: the status-line notice
    /// (shown when there's no other status; a click opens the dialog).
    update_notice: Option<(String, crate::update::Release)>,
    /// Version the user chose to skip in the update dialog (session).
    skipped_update: Option<String>,
    /// Quick view: the other panel's area previews the cursor entry (not saved).
    quick_view: Option<quick_view::QuickView>,
    /// The computers of the Network list (`net:`) and the search running.
    net: network::NetSearch,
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
        self.status = Some((text.into(), Tone::Info));
    }
    pub fn success(&mut self, text: impl Into<String>) {
        self.status = Some((text.into(), Tone::Success));
    }
    pub fn error(&mut self, text: impl Into<String>) {
        self.status = Some((text.into(), Tone::Error));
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

        let mut app = Self {
            sides: [
                restore(session.as_ref().map(|s| &s.left), left),
                restore(session.as_ref().map(|s| &s.right), right),
            ],
            active: session.as_ref().map_or(0, |s| if s.hide_left && s.hotlist_tree { 1 } else { s.active.min(1) }),
            // Filled by `list_drives` on a worker thread.
            drives: Vec::new(),
            drive_labels: HashMap::new(),
            drive_icon_at: HashMap::new(),
            status: None,
            main_window,
            window_width: width,
            window_height: height,
            last_click: None,
            last_tab_bar_click: None,
            dialog: None,
            dialog_focus: None,
            share_retry: None,
            conflict_focus: None,
            hotlist: session.as_ref().map(|s| s.hotlist.clone()).unwrap_or_default(),
            tree: hotlist_tree::HotTree::new(
                session.as_ref().is_some_and(|s| s.hotlist_tree),
                session.as_ref().map_or(session::DEFAULT_TREE_WIDTH, |s| s.tree_width),
                session.as_ref().is_some_and(|s| s.hide_left),
            ),
            recent_commands: session
                .as_ref()
                .map(|s| s.recent_commands.iter().filter_map(|id| Command::from_id(id)).collect())
                .unwrap_or_default(),
            jobs: Vec::new(),
            next_job_id: 1,
            undo: Vec::new(),
            undo_running: false,
            deferred: Vec::new(),
            counts: Vec::new(),
            // `config.toml` `[compare]` replaces these in `refresh_config`.
            compare_opts: session.as_ref().and_then(|s| s.compare).map(Into::into).unwrap_or_default(),
            compare_unsaved: session.as_ref().and_then(|s| s.compare),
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
            du_split: session.as_ref().map_or(disk_usage::DU_DEFAULT_SPLIT, |s| disk_usage::du_clamp_split(s.du_split)),
            split_drag: false,
            split_click: None,
            split_ghost: None,
            columns: clamp_columns(session.as_ref().map_or(session::DEFAULT_COLUMNS, |s| s.columns)),
            column_drag: None,
            column_click: None,
            hover: None,
            wheel_rest: 0.0,
            modifiers: keyboard::Modifiers::default(),
            focused: true,
            leaked_enter: false,
            icons: RefCell::new(HashMap::new()),
            icon_failed: RefCell::new(HashMap::new()),
            icon_retry: false,
            thumbs: thumbs::Thumbs::default(),
            disk: RefCell::new(HashMap::new()),
            space_reading: RefCell::default(),
            listings: HashMap::new(),
            next_listing: 0,
            git: Default::default(),
            git_gen: 0,
            git_missing: false,
            restoring: HashSet::new(),
            nav: [None, None],
            screen: None,
            note_gen: 0,
            status_gen: 0,
            find_last: None,
            sync_chain: None,
            focus_new: None,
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
            term_drop: None,
            term_win: None,
            term_win_dropped: Vec::new(),
            raise_term_win: false,
            term_win_place: session.as_ref().and_then(|s| s.terminal_window).map(Into::into),
            term_detach_next: session.as_ref().is_some_and(|s| s.terminal_detached),
            term_drop_keys: false,
            term_drop_h: session.as_ref().and_then(|s| s.terminal_drop).map_or(term::DROP_DEFAULT_H, term::drop_clamp_h),
            term_slide: None,
            term_drop_drag: false,
            focus_after_listing: Vec::new(),
            rename_opts: rc_core::rename::Options::default(),
            rename_undo: Vec::new(),
            config: crate::config::Config::default(),
            keymap: keymap::Keymap::default(),
            user_cmds: Vec::new(),
            user_keys: std::collections::HashMap::new(),
            config_notes: Vec::new(),
            config_stamp: None,
            placement: session.as_ref().and_then(|s| s.window).map(Into::into),
            archive_edits: archive_edit::ArchiveEdits::default(),
            update_notice: None,
            skipped_update: session.as_ref().and_then(|s| s.skipped_update.clone()),
            quick_view: None,
            net: network::NetSearch::default(),
        };
        app.refresh_config();
        crate::startup::mark("config.toml read");
        app.tree_fix_cursor();
        // First start: hidden files as configured.
        if session.is_none() && app.config.show_hidden {
            for side in &mut app.sides {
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
        let show = match app.placement {
            Some(p) if hidden_until_placed(&session) => restore_window(main_window, p),
            _ => Task::none(),
        };
        let show = open.discard().chain(show);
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
        if window == self.main_window { self.view() } else { self.term_window_view() }
    }

    pub fn subscription(&self) -> Subscription<Message> {
        let mut subs = vec![
            by_window(self.main_window, event::listen_with(|event, status, window| match event {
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
            by_window(self.main_window, window::resize_events().map(|(id, size)| (id, Message::Resized(size)))),
            by_window(self.main_window, window::close_requests().map(|id| (id, Message::CloseRequested))),
            watch::drives().map(Message::DrivesChanged),
        ];
        // Ctrl+wheel zooms images; the zoomed image's scrollable captures the
        // wheel, so listen globally instead of through the body's mouse_area.
        if self.screen.viewer().is_some_and(|v| v.is_image()) {
            subs.push(event::listen_with(|event, _status, _window| match event {
                Event::Mouse(mouse::Event::WheelScrolled { delta }) => {
                    Some(Message::Viewer(viewer::ViewerMsg::ZoomWheel(match delta {
                        mouse::ScrollDelta::Lines { y, .. } => y,
                        // Touchpads: ~120 px per notch-equivalent.
                        mouse::ScrollDelta::Pixels { y, .. } => y / 120.0,
                    })))
                }
                _ => None,
            }));
        }
        // Every message makes iced rebuild `view()`, re-layout the whole UI and
        // redraw all windows (iced_winit `run_instance`: `update`, then
        // `build_user_interfaces`, then `request_redraw`), so a message per mouse
        // move is costly. Only listen while a drag may be starting or in
        // progress, or the viewer/tree shows a document (mouse selection).
        if self.drag.is_some()
            || self.sweep.is_some()
            || self.split_drag
            || self.term_drop_drag
            || self.column_drag.is_some()
            || self.viewer_tracks_mouse()
            || self.tree_tracks_mouse()
        {
            subs.push(event::listen_with(|event, _status, _window| match event {
                Event::Mouse(mouse::Event::CursorMoved { position }) => Some(Message::MouseMoved(position)),
                _ => None,
            }));
        }
        // Viewer selections start on any left press over the body (seen
        // through `ViewerMsg::Pointer`). Kept as a window-wide subscription: it
        // also serves image panning and drags past the body's edges, and
        // iced 0.14's `rich_text` still captures presses on link spans (only
        // those, no longer on plain spans), which would hide them from a `mouse_area`.
        if self.viewer_tracks_mouse() || self.viewer_md_presses() {
            subs.push(event::listen_with(|event, _status, _window| match event {
                Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) => {
                    Some(Message::Viewer(viewer::ViewerMsg::Press))
                }
                _ => None,
            }));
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
        let s = &self.sides[side];
        &s.tabs[s.current]
    }

    fn panel_mut(&mut self, side: usize) -> &mut Panel {
        let s = &mut self.sides[side];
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
        let status = self.status.clone();
        let task = self.handle(message);
        // A new error in the status line goes to errors.log too.
        if let Some((text, Tone::Error)) = &self.status {
            if self.status != status {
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

    fn handle(&mut self, message: Message) -> Task<Message> {
        if !self.counts.is_empty() {
            self.prune_counts();
        }
        // Grid layouts follow the last drawn size of each side.
        self.sync_grids();
        match message {
            Message::Thumb(key, handle) => self.thumb_done(key, handle),
            Message::Key(key, physical, mods, text, captured) => {
                return self.on_key_in(false, key, physical, mods, text, captured);
            }
            Message::Window(id, msg) => return self.window_event(id, *msg),
            Message::KeyReleased(key) => {
                if let keyboard::Key::Named(Named::Enter) = key {
                    self.leaked_enter = false;
                }
            }
            Message::WindowFocused => {
                self.focused = true;
                self.term_looked_at();
            }
            Message::WindowUnfocused => self.focused = false,
            Message::Modifiers(m) => self.modifiers = m,
            Message::Run(cmd) => return self.run(cmd),
            Message::Click(side, index) => {
                self.leave_edits();
                self.focus_panel(side);
                let (ctrl, shift) = (self.modifiers.control(), self.modifiers.shift());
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
                    self.drag = None;
                    self.last_click = None;
                    return Task::none();
                }
                let panel = self.panel_mut(side);
                // Explorer behaviour: a plain click drops the selection; on a
                // selected item that waits for the release, so the whole
                // selection can still be dragged.
                let on_selected = panel.click_at(index);
                self.drag = Some(Drag {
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
                    self.last_click,
                    Some((s, i, t)) if s == side && i == index && now - t < DOUBLE_CLICK
                );
                if double {
                    self.last_click = None;
                    self.drag = None;
                    return self.run(Command::Open);
                }
                self.last_click = Some((side, index, now));
            }
            Message::SweepPress(side, index) => return self.sweep_press(side, index),
            Message::SweepMove(side, y) => {
                if let Some(sweep) = self.sweep.as_mut().filter(|s| s.side == side) {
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
                self.drag = Some(Drag {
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
                        self.focus_new = Some(FocusNew { side, folder: s.folder, before: s.before, deadline, cursor });
                    }
                    self.reload_panels();
                }
                Err(e) => self.error(e),
            },
            Message::Hover(side, index) => {
                self.hover = Some((side, index));
                self.sweep_to(side, index);
            }
            // Only that row's hover: the next row's enter may come first.
            Message::HoverRowEnd(side, index) => {
                if self.hover == Some((side, index)) {
                    self.hover = None;
                }
            }
            Message::HoverEnd(side) => {
                if self.hover.is_some_and(|(s, _)| s == side) {
                    self.hover = None;
                }
            }
            Message::MouseMoved(position) => {
                self.mouse = position;
                if self.split_drag {
                    let old = self.split;
                    self.drag_split_to(position.x);
                    if theme::software() {
                        self.split_ghost = Some(self.split_x());
                        self.split = old;
                    } else {
                        self.sync_grids();
                    }
                }
                self.column_dragged(position.x);
                self.term_drop_dragged(position.y);
                self.tree_mouse_moved();
                let pan = self.viewer_mouse_moved();
                let sweep = self.sweep_moved(position);
                return Task::batch([pan, self.update_drag(), sweep]);
            }
            Message::SplitPress => {
                let now = Instant::now();
                if matches!(self.split_click, Some(t) if now - t < DOUBLE_CLICK) {
                    self.split_click = None;
                    self.split_drag = false;
                    self.split = 0.5;
                    self.sync_grids();
                } else {
                    self.split_click = Some(now);
                    self.split_drag = true;
                }
            }
            Message::ColumnPress(side, col) => {
                let now = Instant::now();
                if matches!(self.column_click, Some((c, t)) if c == col && now - t < DOUBLE_CLICK) {
                    self.column_click = None;
                    self.column_drag = None;
                    self.columns[col] = session::DEFAULT_COLUMNS[col];
                } else {
                    self.column_click = Some((col, now));
                    self.column_press(side, col);
                }
            }
            Message::MouseUp(right) => {
                if !right {
                    self.sweep = None;
                }
                if std::mem::take(&mut self.split_drag) && self.split_ghost.take().is_some() {
                    self.drag_split_to(self.mouse.x);
                    self.sync_grids();
                }
                self.column_drag = None;
                self.term_drop_drag = false;
                if !right {
                    self.viewer_release();
                    if self.tree_tracks_mouse() {
                        return self.tree_release();
                    }
                }
                return self.finish_drag(right);
            }
            Message::ClipboardSet(result, cut) => {
                self.status = Some(match result {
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
                let dropped_on_self = !self.dropped.is_empty() || matches!(self.dialog, Some(Dialog::Transfer { .. }));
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
                if self.dropped.is_empty() {
                    self.drop_right = rc_platform::right_button_down();
                }
            }
            Message::HoverLeft => self.drop_right = false,
            Message::FileDropped(path) => {
                self.dropped.push(path);
                // Several events arrive for one drop; ask for the position once.
                if self.dropped.len() == 1 {
                    return window::run(self.main_window, |h| rc_platform::cursor_in_window(native_handle(h)))
                        .map(Message::DropPosition);
                }
            }
            Message::DropPosition(position) => {
                let sources = std::mem::take(&mut self.dropped);
                // Take the flag: it belongs to this drop only.
                let drop_right = self.drop_right;
                self.drop_right = false;
                self.status = None;
                // A drop from another app leaves that app in front, which
                // can hide our drop menu or Copy dialog: come to the front
                // first (winit's focus gets past Windows' foreground lock).
                let focus = window::gain_focus(self.main_window);
                // On the terminal (whole window, or the drop-down down to its bottom edge).
                let on_drop = self.drop_bottom().is_some_and(|bottom| position.is_some_and(|(_, y)| y < bottom));
                if matches!(self.screen, Some(Screen::Term(_))) || on_drop {
                    self.term_drop(&sources);
                    return focus;
                }
                if position.is_some_and(|(x, _)| self.tree_visible() && x < self.panels_x()) {
                    return focus.chain(self.tree_drop_external(sources));
                }
                let side = position.map(|(x, _)| usize::from(x >= self.split_x())).unwrap_or(self.active);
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
            // Ctrl+wheel zooms the file lists (one step a notch).
            Message::Wheel(_, lines) if self.modifiers.control() => {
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
                if self.wheel_rest * step < 0.0 {
                    self.wheel_rest = 0.0;
                }
                let total = self.wheel_rest + step;
                let whole = total.trunc();
                self.wheel_rest = total - whole;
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
            Message::CloseRequested => return self.request_quit(),
            Message::Quit(placement) => {
                if placement.is_some() {
                    self.placement = placement;
                }
                self.archive_edits_flush();
                self.save_session();
                self.close_terms();
                return iced::exit();
            }
            // Minimising reports a zero size; keep the last real one.
            Message::Resized(size) if size.width > 0.0 && size.height > 0.0 => {
                self.window_width = size.width;
                self.window_height = size.height;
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
                let double = matches!(self.last_tab_bar_click, Some((s, t)) if s == side && now - t < DOUBLE_CLICK);
                self.last_tab_bar_click = (!double).then_some((side, now));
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
                self.path_edit = Some(PathEdit { side, text, suggestions: Vec::new(), selected: None, cache: None });
                return Task::batch([iced::widget::operation::focus(path_input_id()), iced::widget::operation::select_all(path_input_id())]);
            }
            Message::PathInput(value) => {
                if let Some(edit) = &mut self.path_edit {
                    edit.text = value;
                }
                return self.refresh_suggestions();
            }
            Message::Compared(token, diff) => {
                if self.comparing.as_ref().is_some_and(|(c, ..)| Arc::ptr_eq(c, &token)) {
                    let (_, left, right) = self.comparing.take().unwrap();
                    match diff {
                        Some(diff) if self.panel(0).path == left && self.panel(1).path == right => {
                            self.apply_compare(diff)
                        }
                        _ => self.info("Compare cancelled"),
                    }
                }
            }
            Message::CompareToggle(i) => {
                if let Some(Dialog::Compare { opts }) = &mut self.dialog {
                    toggle_compare_option(opts, i);
                }
            }
            Message::DirSize(dir, name, size) => {
                for panel in self.sides.iter_mut().flat_map(|s| s.tabs.iter_mut()).filter(|p| p.path == dir) {
                    panel.set_dir_size(&name, size);
                }
            }
            Message::Subfolders(dir, names) => {
                if let Some(edit) = &mut self.path_edit {
                    if edit.cache.as_ref().is_some_and(|(cached, _)| *cached == dir) {
                        edit.cache = Some((dir, Some(names)));
                        return self.refresh_suggestions();
                    }
                }
            }
            Message::PathSubmit => {
                let picked = self
                    .path_edit
                    .as_ref()
                    .and_then(|e| e.selected.and_then(|i| e.suggestions.get(i).cloned()));
                return match picked {
                    Some(path) => self.go_to_path(path),
                    None => self.submit_path(),
                };
            }
            Message::PathPick(path) => return self.go_to_path(path),
            Message::RenameInput(value) => {
                if let Some(rename) = &mut self.rename {
                    rename.text = value;
                }
            }
            Message::RenameSubmit => self.commit_rename(),
            Message::QuickSearchTimeout(seq) => {
                if self.quick_search.as_ref().is_some_and(|q| q.seq == seq) {
                    self.quick_search = None;
                }
            }
            Message::DialogComment(value) => {
                if let Some(Dialog::HotEdit { comment, .. }) = &mut self.dialog {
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
                ) = &mut self.dialog
                {
                    *input = value;
                } else if let Some(Dialog::HotEdit { name, .. }) = &mut self.dialog {
                    *name = value;
                }
            }
            Message::DialogSubmit => return self.submit_dialog(),
            Message::DialogEnter => return self.dialog_enter(),
            Message::DialogCancel => {
                self.dialog = None;
                self.dialog_focus = None;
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
            Message::Extracted(result) => {
                self.status = Some(match result.and_then(|p| launch(&p).map_err(|e| e.to_string())) {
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
                if let Some(h) = self.screen.help_mut() {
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
                let current = self.sides[side].current;
                let pending = self.nav[side].take_if(|p| p.seq == seq && p.tab == current);
                // Abandoned, superseded, or the history changed meanwhile.
                if let Some(p) = pending.filter(|p| self.panel(side).nav_target(&p.nav).as_ref() == Some(&p.path)) {
                    return self.finish_nav(side, p.nav, result);
                }
            }
        }
        Task::none()
    }

    /// Panel keys and mouse actions outside the keymap (`on_key`, mouse
    /// handling), for the F1 help. Keep in sync.
    const PANEL_KEYS: &'static [(&'static str, &'static str)] = &[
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

    /// A key press in the main window, or (`in_term_win`) in the detached
    /// terminal window.
    fn on_key_in(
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
        if !(if in_term_win { self.term_area_focused() } else { self.focused }) {
            if named == Some(Named::Enter) {
                self.leaked_enter = true;
            }
            return Task::none();
        }
        if named == Some(Named::Enter) && self.leaked_enter {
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
        if !captured && self.dialog.is_none() && (in_term_win || matches!(self.screen, None | Some(Screen::Term(_)))) {
            if let Some(cmd) = self.keymap.command_physical(&physical, mods) {
                // On some layouts (Slovenian: `¸`) the key is a dead key that
                // would otherwise change the next letter typed.
                rc_platform::clear_dead_key();
                return self.run(cmd);
            }
        }
        // A terminal's close question shows in the window it was asked in.
        let term_question = matches!(self.dialog, Some(Dialog::CloseTerm { .. })) && self.term_win.is_some();
        if in_term_win && !term_question {
            if self.dialog.is_some() || named.is_some_and(is_modifier_key) {
                return Task::none();
            }
            return self.term_key(&key, mods, text.as_deref());
        }
        if term_question && !in_term_win {
            return Task::none();
        }
        // The drop-down terminal with the keys gets them all (like the full-window one).
        if self.screen.is_none() && self.dialog.is_none() && self.drop_keys_term().is_some() {
            if named.is_some_and(is_modifier_key) {
                return Task::none();
            }
            return self.term_key(&key, mods, text.as_deref());
        }
        // (A dialog over a terminal or the disk usage tool gets the keys itself.)
        let dialog_over = self.dialog.is_some() && (self.screen.term().is_some() || self.screen.disk_usage().is_some());
        if self.screen.is_some() && !dialog_over && !in_term_win {
            if named.is_some_and(is_modifier_key) {
                return Task::none();
            }
            return match self.screen {
                Some(Screen::Help(_)) => self.help_key(named, &key, mods, text.as_deref()),
                Some(Screen::Settings(_)) => self.settings_key(named, &key, &physical, mods, text.as_deref(), captured),
                Some(Screen::MultiRename(_)) => self.multi_rename_key(named, &key, mods, captured),
                Some(Screen::Find(_)) => self.find_key(named, &key, mods, captured),
                Some(Screen::Sync(_)) => self.sync_key(named, &key, mods),
                Some(Screen::DiskUsage(_)) => self.disk_usage_key(named, &key, mods),
                Some(Screen::Connect(_)) => self.connect_key(named, &key, mods, captured),
                Some(Screen::FileDiff(_)) => {
                    self.file_diff_key(named, &key, mods);
                    Task::none()
                }
                // Keys the search box used must not act again: in a fast
                // burst its submit (closing the box) is handled before the
                // typed letters arrive here.
                Some(Screen::Viewer(_)) if captured && !escape => Task::none(),
                Some(Screen::Viewer(_)) => self.viewer_key(&key, mods, text.as_deref()),
                Some(Screen::Term(_)) => self.term_key(&key, mods, text.as_deref()),
                None => Task::none(),
            };
        }
        if let Some(Dialog::Hotlist(_) | Dialog::History { .. } | Dialog::Palette(_)) = self.dialog {
            if named.is_some_and(is_modifier_key) {
                return Task::none();
            }
            let task = match self.dialog {
                Some(Dialog::History { .. }) => self.history_key(named, text.as_deref()),
                Some(Dialog::Palette(_)) => self.palette_key(named, &key, mods, text.as_deref()),
                _ => self.hotlist_key(named, text.as_deref(), mods),
            };
            return Task::batch([task, self.popup_snap()]);
        }
        if let Some(Dialog::Update(_)) = self.dialog {
            if named.is_some_and(is_modifier_key) || captured {
                return Task::none();
            }
            return self.update_key(named, mods.shift());
        }
        if let Some(Dialog::ShareLogin(_)) = self.dialog {
            if named.is_some_and(is_modifier_key) {
                return Task::none();
            }
            return self.share_key(named, mods.shift(), captured);
        }
        if let Some(Dialog::Pack(_)) = self.dialog {
            if named.is_some_and(is_modifier_key) {
                return Task::none();
            }
            return self.pack_key(named, mods.shift(), captured);
        }
        if let Some(Dialog::Attrib(_)) = self.dialog {
            if named.is_some_and(is_modifier_key) {
                return Task::none();
            }
            return self.attrib_key(named, mods.shift(), captured);
        }
        if let Some(Dialog::Checksum(_)) = self.dialog {
            if named.is_some_and(is_modifier_key) || captured {
                return Task::none();
            }
            return self.checksum_key(named, mods.shift());
        }
        if let Some(Dialog::Compare { opts }) = &mut self.dialog {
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
        if self.dialog.is_some() {
            // Dialogs with a text box keep Left/Right for its cursor.
            let has_input =
                !matches!(self.dialog, Some(
                    Dialog::Delete { .. }
                        | Dialog::Compare { .. }
                        | Dialog::RemoveGroup { .. }
                        | Dialog::CloseTerm { .. }
                        | Dialog::QuitTerms
                        | Dialog::Undo { .. }
                ));
            if let (Some(Named::Tab), Some(Dialog::HotEdit { field, .. })) = (named, &mut self.dialog) {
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
            if let (Some(Named::ArrowUp | Named::ArrowDown), Some(Dialog::Split { input, .. })) = (named, &mut self.dialog) {
                // Up/Down step through the preset sizes.
                *input = split::step_preset(input, named == Some(Named::ArrowDown));
                return Task::none();
            }
            if escape {
                self.dialog = None;
                self.dialog_focus = None;
            } else if let Some(back) = back {
                self.dialog_focus = Some(button_focus::step(Some(self.dialog_focus.unwrap_or(1)), 2, back));
            } else if named == Some(Named::Enter) && !captured {
                return self.dialog_enter();
            }
            return Task::none();
        }
        if let Some(task) = self.tree_modal_key(named) {
            return task;
        }
        if let Some(rename) = &mut self.rename {
            if escape {
                self.rename = None;
            } else if self.keymap.command(&key, mods) == Some(Command::Rename) {
                // F2 / Shift+F6 again: stem → extension → whole name.
                return rename.select(rename.part.next(&rename.text, rename.is_dir));
            }
            return Task::none();
        }
        if self.path_edit.is_some() {
            return self.path_edit_key(named);
        }
        if escape && self.nav[self.active].is_some() {
            self.nav[self.active] = None;
            self.info("Cancelled");
            return Task::none();
        }
        if escape && self.drag.as_ref().is_some_and(|d| d.active) {
            self.drag = None;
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
        if self.filter_edit == Some(self.active) {
            let mut filter = self.panel(self.active).filter().to_owned();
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
                    self.filter_edit = None;
                    return self.set_filter(String::new());
                }
                // Moving the cursor keeps the filter box open.
                Some(
                    Named::ArrowUp | Named::ArrowDown | Named::PageUp | Named::PageDown | Named::Home | Named::End,
                ) if !mods.control() && !mods.alt() => {}
                _ => {
                    self.filter_edit = None;
                    // Ctrl+S again just closes the box, keeping the filter.
                    if self.keymap.command(&key, mods) == Some(Command::QuickFilter) {
                        return Task::none();
                    }
                }
            }
        } else if escape && !self.panel(self.active).filter().is_empty() {
            // Esc drops an active filter before it clears the selection.
            return self.set_filter(String::new());
        }

        let searching = self.quick_search.as_ref().is_some_and(|q| q.side == self.active);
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
                    self.quick_search = None;
                    return Task::none();
                }
                Some(Named::ArrowDown) => return self.quick_search_step(true),
                Some(Named::ArrowUp) => return self.quick_search_step(false),
                _ => self.quick_search = None,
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

    #[allow(clippy::unit_arg)] // `Ok(panel.move_cursor(..))` reads better here
    fn run(&mut self, cmd: Command) -> Task<Message> {
        use Command::*;
        self.status = None;
        self.quick_search = None;
        // With the tree focused, commands act on the last active panel as if
        // it had the focus; ones that need typing there move the focus.
        if self.tree_focused() && hotlist_tree::takes_focus(cmd) {
            self.tree.focused = false;
        }
        let rows = self.panel_rows(self.active);
        let page = rows.saturating_sub(1).max(1) as isize;
        let active = self.active;
        let other = 1 - active;
        if self.left_hidden() && matches!(cmd, CompareDirs | CompareDirsOptions | CompareFiles | SyncOtherPanel | SyncFolders) {
            self.info("The left panel is hidden: show it first (Show left button / command)");
            return Task::none();
        }

        // In archives: zips, tars and gz files can be changed (as jobs), others can't; nothing can
        // be edited in place. `bool` = allowed in a zip or tar.
        let refused = match cmd {
            // Files in archives are edited as temp copies (`archive_edit`).
            Edit | EditNew if remote::is_remote(&self.panel(active).path) => Some(("edit files", false)),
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
            View => return self.open_viewer(),
            QuickView => {
                self.toggle_quick_view();
                return Task::none();
            }
            MultiRename => return self.open_multi_rename(),
            CompareFiles => return self.open_file_diff(),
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
                if self.quick_view.is_some() {
                    if self.tree_visible() {
                        self.tree.focused = !self.tree.focused;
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
                if self.screen.is_some() || self.drop_keys_term().is_some() {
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
                self.dialog = Some(Dialog::Delete { paths, to_trash: cmd == Delete });
                self.dialog_focus = None;
                return Task::none();
            }
            NewTab => {
                let path = self.panel(active).path.clone();
                return self.open_tab(active, path, true);
            }
            CloseTab => return self.close_tab(active, self.sides[active].current),
            NextTab | PrevTab => {
                let s = &self.sides[active];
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
                let labels = read_drive_labels(self.drives.clone());
                let icons = self.read_drive_icons(self.drives.clone());
                // The Network list: search the network again.
                let net = if vfs::is_network(&path) { self.start_net_search() } else { Task::none() };
                return Task::batch([self.list_in_background(path.clone()), remote_space(&path), labels, icons, net]);
            }
            Network => return self.open_network(active),
            QuickFilter => {
                if self.filter_edit == Some(active) {
                    self.filter_edit = None;
                } else {
                    self.leave_edits();
                    self.filter_edit = Some(active);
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
                self.dialog = Some(Dialog::Compare { opts: self.compare_opts });
                self.dialog_focus = None;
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
            if let Some((cancel, ..)) = self.comparing.take() {
                cancel.store(true, Ordering::Relaxed);
                self.info("Compare cancelled");
            }
            if let Some(b) = self.branching.take() {
                b.stop();
                self.info("Listing cancelled");
            }
            self.cancel_counts();
        }
        let extend = self.modifiers.shift();
        let panel = self.panel_mut(active);

        // Enter on a file: open it (or mount a disk image). Handled before
        // the shared panel work below because mounting needs &mut self for
        // the drive bar and navigation.
        if cmd == Open {
            if let Activated::File(path) = panel.activate() {
                // Markdown (setting): the viewer, rendered, like F3 (also in
                // archives and on servers, where the viewer reads the file itself).
                if self.config.markdown_in_viewer && markdown::is_markdown(&path) {
                    return self.open_viewer();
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

    fn target_paths(&self, side: usize) -> Vec<PathBuf> {
        self.panel(side).targets().into_iter().map(|e| e.path.clone()).collect()
    }

    /// Ends an in-place rename (keeping the new name), path editing and
    /// quick search — e.g. when the user clicks elsewhere.
    fn leave_edits(&mut self) {
        self.path_edit = None;
        self.quick_search = None;
        self.filter_edit = None;
        if self.rename.is_some() {
            self.commit_rename();
        }
        self.tree_leave_naming();
    }

    // ---- tabs -------------------------------------------------------------

    fn open_tab(&mut self, side: usize, path: PathBuf, switch: bool) -> Task<Message> {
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
        self.nav[side] = None;
        let panel = self.panel(side).clone();
        let same = panel.path == path;
        let s = &mut self.sides[side];
        s.tabs.insert(s.current + 1, panel);
        s.current += 1;
        self.active = side;
        if same { self.list_in_background(path) } else { self.start_nav(side, Nav::to(path)) }
    }

    /// Adds a tab on `path` right after the current one of `side`, which
    /// stays shown (the new tab's history starts from it).
    fn add_background_tab(&mut self, side: usize, path: PathBuf, result: Result<Vec<Entry>, String>) {
        match result {
            Ok(entries) => {
                let mut panel = self.panel(side).clone();
                if panel.path == path {
                    panel.apply_listing(entries);
                } else {
                    panel.arrive(&Nav::to(path), entries);
                }
                let s = &mut self.sides[side];
                s.tabs.insert(s.current + 1, panel);
            }
            Err(e) => self.error(e),
        }
    }

    fn close_tab(&mut self, side: usize, index: usize) -> Task<Message> {
        let s = &mut self.sides[side];
        if s.tabs.len() <= 1 || index >= s.tabs.len() {
            return Task::none();
        }
        s.tabs.remove(index);
        if s.current > index || s.current >= s.tabs.len() {
            s.current = s.current.saturating_sub(1);
        }
        self.nav[side] = None;
        let path = self.panel(side).path.clone();
        self.list_in_background(path)
    }

    fn select_tab(&mut self, side: usize, index: usize) -> Task<Message> {
        if index >= self.sides[side].tabs.len() {
            return Task::none();
        }
        self.sides[side].current = index;
        self.nav[side] = None;
        self.after_change();
        // Tabs in the background may be stale.
        let path = self.panel(side).path.clone();
        self.list_in_background(path)
    }

    // ---- quick search -----------------------------------------------------

    fn quick_search_type(&mut self, typed: &str) -> Task<Message> {
        let side = self.active;
        let mut text = match &self.quick_search {
            Some(q) if q.side == side => q.text.clone(),
            _ => String::new(),
        };
        text.push_str(typed);
        let panel = self.panel(side);
        // Stay on the current entry if it still matches.
        let Some(index) = panel.find_prefix(&text, panel.cursor, true) else {
            // No match: ignore the key but keep the box open.
            return match &self.quick_search {
                Some(q) => self.quick_search_timer(q.seq),
                None => Task::none(),
            };
        };
        let seq = self.quick_search.as_ref().map_or(0, |q| q.seq + 1);
        self.quick_search = Some(QuickSearch { side, text, seq });
        self.jump_to(side, index);
        self.quick_search_timer(seq)
    }

    fn quick_search_back(&mut self) -> Task<Message> {
        let Some(q) = &mut self.quick_search else { return Task::none() };
        q.text.pop();
        q.seq += 1;
        let (side, text, seq) = (q.side, q.text.clone(), q.seq);
        if text.is_empty() {
            self.quick_search = None;
            return Task::none();
        }
        if let Some(index) = self.panel(side).find_prefix(&text, 0, true) {
            self.jump_to(side, index);
        }
        self.quick_search_timer(seq)
    }

    fn quick_search_step(&mut self, forward: bool) -> Task<Message> {
        let Some(q) = &mut self.quick_search else { return Task::none() };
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
    fn set_filter(&mut self, filter: String) -> Task<Message> {
        let rows = self.panel_rows(self.active);
        let panel = self.panel_mut(self.active);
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

    fn start_rename(&mut self) -> Task<Message> {
        let side = self.active;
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
        self.path_edit = None;
        self.rename = Some(rename);
        // Focus the input, then select the stem.
        iced::widget::operation::focus(rename_input_id()).chain(select)
    }

    fn commit_rename(&mut self) {
        let Some(InlineRename { side, src, text, .. }) = self.rename.take() else { return };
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

    fn path_edit_key(&mut self, named: Option<Named>) -> Task<Message> {
        let Some(edit) = &mut self.path_edit else { return Task::none() };
        let count = edit.suggestions.len();
        match named {
            Some(Named::Escape) => self.path_edit = None,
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
    fn refresh_suggestions(&mut self) -> Task<Message> {
        let Some(side) = self.path_edit.as_ref().map(|e| e.side) else { return Task::none() };
        let base = self.panel(side).path.clone();
        let Some(edit) = &mut self.path_edit else { return Task::none() };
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

    fn submit_path(&mut self) -> Task<Message> {
        let Some(edit) = self.path_edit.as_ref() else { return Task::none() };
        let raw = edit.text.trim().trim_matches('"').to_string();
        if raw.is_empty() {
            self.path_edit = None;
            return Task::none();
        }
        let path = resolve_typed_path(&raw, &self.panel(edit.side).path);
        self.go_to_path(path)
    }

    /// Navigates the edited side to `path`: a folder, or a file to focus.
    fn go_to_path(&mut self, path: PathBuf) -> Task<Message> {
        let Some(edit) = self.path_edit.take() else { return Task::none() };
        self.start_nav_to(edit.side, Nav::to(normalize_lexically(&path)), true)
    }

    // ---- dialogs ----------------------------------------------------------

    fn open_transfer(&mut self, is_move: bool, sources: Vec<PathBuf>, target: &Path) -> Task<Message> {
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
        let base = self.panel(self.active).path.clone();
        self.open_dialog(Dialog::Transfer { is_move, sources, base, input })
    }

    fn open_dialog(&mut self, dialog: Dialog) -> Task<Message> {
        self.leave_edits();
        self.dialog = Some(dialog);
        self.dialog_focus = None;
        Task::batch([iced::widget::operation::focus(dialog_input_id()), iced::widget::operation::select_all(dialog_input_id())])
    }

    /// Enter: the focused button (Cancel or the default one).
    fn dialog_enter(&mut self) -> Task<Message> {
        if self.dialog_focus == Some(0) {
            self.dialog = None;
            self.dialog_focus = None;
            return Task::none();
        }
        self.submit_dialog()
    }

    fn submit_dialog(&mut self) -> Task<Message> {
        self.dialog_focus = None;
        let Some(dialog) = self.dialog.take() else { return Task::none() };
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
                let dir = self.panel(self.active).path.clone();
                if vfs::in_archive(&dir) {
                    let first = Path::new(name).components().next().map(|c| c.as_os_str().to_string_lossy().into_owned());
                    let task = self.start_job(Job::MakeDir(dir.join(name)), format!("Creating folder {name}"));
                    if let (Some(job), Some(first)) = (self.jobs.last_mut(), first) {
                        job.focus = Some((self.active, first));
                    }
                    return task;
                }
                let made = rc_core::undo::missing_dirs(&dir.join(name));
                let panel = self.panel_mut(self.active);
                let result = std::fs::create_dir_all(panel.path.join(name)).and_then(|_| panel.reload());
                if result.is_ok() {
                    self.push_undo(rc_core::undo::UndoStep::made_dirs(made));
                }
                let panel = self.panel_mut(self.active);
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
                let path = self.panel(self.active).path.join(name);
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
                    let panel = self.panel_mut(self.active);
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
                    self.dialog = Some(Dialog::Password { archive, input: String::new(), retry });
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
                self.dialog = Some(Dialog::Hotlist(menu));
                return self.hotlist_pick(selected);
            }
            Dialog::History { selected } => return self.history_pick(selected),
            Dialog::Palette(palette) => {
                let selected = palette.selected;
                self.dialog = Some(Dialog::Palette(palette));
                return self.palette_pick(selected);
            }
            Dialog::RemoveGroup { path, .. } => self.tree_remove_now(&path),
            Dialog::CloseTerm { ids, .. } => self.close_term_now(&ids),
            Dialog::QuitTerms => return self.quit(),
            Dialog::Undo { .. } => return self.run_undo(),
            Dialog::HotEdit { path, name, comment, back, .. } => {
                if let Some(item) = crate::hotlist::get_mut(&mut self.hotlist, &path) {
                    item.set_note(&name, &comment);
                    self.save_session();
                }
                if let Some((at, selected)) = back {
                    self.dialog = Some(Dialog::Hotlist(hotlist::HotlistMenu { at, selected, ..Default::default() }));
                }
            }
            // Its buttons send their own messages.
            Dialog::Update(d) => self.dialog = Some(Dialog::Update(d)),
            Dialog::Checksum(d) => self.dialog = Some(Dialog::Checksum(d)),
            Dialog::Attrib(d) => self.dialog = Some(Dialog::Attrib(d)),
            Dialog::ShareLogin(d) => self.dialog = Some(Dialog::ShareLogin(d)),
            Dialog::Pack(d) => self.dialog = Some(Dialog::Pack(d)),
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

    // ---- drag & drop ------------------------------------------------------

    fn update_drag(&mut self) -> Task<Message> {
        let mouse = self.mouse;
        let (width, height) = (self.window_width, self.window_height);
        let Some(drag) = &mut self.drag else { return Task::none() };

        if drag.active {
            // Leaving the window hands the drag over to Windows, so it can
            // be dropped on Explorer, the desktop or another app.
            let outside = mouse.x < 0.0 || mouse.y < 0.0 || mouse.x > width || mouse.y > height;
            if outside {
                if let Some(drag) = self.drag.take() {
                    self.hover = None;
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
        match &mut self.drag {
            Some(drag) if !sources.is_empty() => {
                drag.sources = sources;
                drag.active = true;
            }
            _ => self.drag = None, // e.g. dragging ".."
        }
        Task::none()
    }

    /// Left press outside a row's name. Shift picks a range as on the name;
    /// otherwise the drag that follows selects the rows it passes over
    /// (with Ctrl: on top of the selection, deselecting if the row was
    /// selected). A plain click moves the cursor; a double click opens.
    fn sweep_press(&mut self, side: usize, index: usize) -> Task<Message> {
        let (ctrl, shift) = (self.modifiers.control(), self.modifiers.shift());
        if shift {
            return self.handle(Message::Click(side, index));
        }
        self.leave_edits();
        self.focus_panel(side);
        self.drag = None;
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
        self.sweep =
            Some(Sweep { side, start: index, base, select, applied: ctrl, top: None, local_y: None, edge: 0.0, ticking: false });
        if ctrl {
            self.last_click = None;
            return Task::none();
        }
        let now = Instant::now();
        if matches!(self.last_click, Some((s, i, t)) if s == side && i == index && now - t < DOUBLE_CLICK) {
            self.last_click = None;
            self.sweep = None;
            return self.run(Command::Open);
        }
        self.last_click = Some((side, index, now));
        Task::none()
    }

    /// The mouse entered row `index` of `side` during a sweep.
    fn sweep_to(&mut self, side: usize, index: usize) {
        let Some(mut sweep) = self.sweep.take() else { return };
        if sweep.side == side && (sweep.applied || index != sweep.start) {
            sweep.applied = true;
            self.last_click = None;
            self.panel_mut(side).sweep_to(sweep.start, index, &sweep.base, sweep.select);
        }
        self.sweep = Some(sweep);
    }

    /// Window mouse move during a sweep: inside the list it sweeps to the
    /// row under the mouse (rows are recycled while scrolling, so their own
    /// enter events miss some); above or below it, auto-scroll starts.
    fn sweep_moved(&mut self, position: Point) -> Task<Message> {
        let Some(sweep) = self.sweep.as_mut() else { return Task::none() };
        if let Some(y) = sweep.local_y.take() {
            sweep.top = Some(position.y - y);
        }
        let (side, Some(top)) = (sweep.side, sweep.top) else { return Task::none() };
        let bottom = top + self.list_h[side].get();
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
        match self.sweep.as_mut() {
            Some(sweep) if sweep.edge != 0.0 && !sweep.ticking => {
                sweep.ticking = true;
                delayed(SWEEP_TICK, Message::SweepTick)
            }
            _ => Task::none(),
        }
    }

    /// Auto-scroll step: sweeps one row further (more the farther the mouse
    /// is past the edge) and keeps the cursor in view.
    fn sweep_tick(&mut self) -> Task<Message> {
        let Some(sweep) = self.sweep.as_mut() else { return Task::none() };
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

    fn finish_drag(&mut self, right: bool) -> Task<Message> {
        if self.drag.as_ref().is_none_or(|d| d.right != right) {
            return Task::none();
        }
        let Some(drag) = self.drag.take() else { return Task::none() };
        // Before `hover` is cleared: it names the folder row under the mouse.
        let target = self.drop_target(&drag);
        self.hover = None;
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
        self.open_transfer(self.modifiers.shift(), drag.sources, &target)
    }

    /// Right-button drop: our own small menu (Copy here / Move here / More
    /// options / Cancel). Copy and Move use the app's transfer dialog and job.
    fn right_drop(&self, drop: RightDrop) -> Task<Message> {
        window::run(self.main_window, |handle| rc_platform::drop_choice(native_handle(handle)))
            .map(move |choice| Message::RightDropPicked(Box::new(drop.clone()), choice))
    }

    /// "More options": let the shell show its drop menu for the target
    /// folder. `(folder, items)` is the drop's data object: from inside our
    /// window `shell_items` picks it; an outside drop hands over its own.
    fn drop_menu(&self, side: usize, folder: PathBuf, items: Vec<PathBuf>, target: PathBuf) -> Task<Message> {
        window::run(self.main_window, move |handle| {
            rc_platform::drop_menu(native_handle(handle), &folder, &items, &target)
        })
            .map(move |result| Message::DropMenuDone(side, result))
    }

    /// Ctrl+C / Ctrl+X: puts the active panel's targets on the system
    /// clipboard. Files in archives are copied as their temp copies; they
    /// (and files on servers) can't be cut.
    fn clip_files(&mut self, cut: bool) -> Task<Message> {
        let side = self.active;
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
        window::run(self.main_window, move |handle| {
            rc_platform::set_clipboard_files(native_handle(handle), &items, cut)
        })
            .map(move |result| Message::ClipboardSet(result.map(|()| n), cut))
    }

    /// Ctrl+V: copies (or, if they were cut, moves) the files on the system
    /// clipboard into the active panel, through the usual transfer dialog.
    fn paste_files(&mut self) -> Task<Message> {
        let target = self.panel(self.active).path.clone();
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
            return self.start_job(Job::PasteVirtual { target }, title);
        };
        self.open_transfer(cut, sources, &target)
    }

    fn drag_out(&self, side: usize, folder: PathBuf, items: Vec<PathBuf>) -> Task<Message> {
        window::run(self.main_window, move |handle| {
            rc_platform::drag_out(native_handle(handle), &folder, &items)
        })
            .map(move |result| Message::DragOutDone(side, result))
    }

    /// Side the mouse is over (0 = left, 1 = right; left also over the
    /// hotlist tree, see `tree_under_mouse`).
    fn side_under_mouse(&self) -> usize {
        usize::from(self.mouse.x >= self.split_x())
    }

    /// The mouse is over the hotlist tree (or its divider).
    pub(super) fn tree_under_mouse(&self) -> bool {
        self.tree_visible() && self.mouse.x < self.panels_x()
    }

    /// Panel `side` has the keyboard focus (not the hotlist tree).
    pub(super) fn panel_focused(&self, side: usize) -> bool {
        side == self.active && !self.tree_focused()
    }

    /// Gives panel `side` the focus (taking it from the hotlist tree).
    pub(super) fn focus_panel(&mut self, side: usize) {
        self.active = if self.left_hidden() { 1 } else { side };
        self.tree.focused = false;
    }

    /// Tab: the other panel, or with the hotlist tree shown the next of
    /// tree, left, right (Shift+Tab: backwards).
    fn switch_focus(&mut self) {
        if !self.tree_visible() {
            self.focus_panel(1 - self.active);
            return;
        }
        if self.left_hidden() {
            // Only tree and right panel.
            if self.tree_focused() {
                self.focus_panel(1);
            } else {
                self.tree.focused = true;
            }
            return;
        }
        // 0 = tree, 1 = left, 2 = right.
        let at = if self.tree_focused() { 0 } else { self.active + 1 };
        let step = if self.modifiers.shift() { 2 } else { 1 };
        match (at + step) % 3 {
            0 => self.tree.focused = true,
            n => self.focus_panel(n - 1),
        }
    }

    /// Where a drop at the current mouse position would go: the folder row
    /// under the mouse, else the other panel's folder. `None` means "no
    /// valid target" (e.g. back onto the same panel).
    fn drop_target(&self, drag: &Drag) -> Option<PathBuf> {
        if self.tree_under_mouse() || self.mouse_over_drop() {
            return None;
        }
        let side = self.side_under_mouse();
        let panel = self.panel(side);
        if let Some((hover_side, index)) = self.hover {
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

    fn context_menu(&mut self, side: usize, background: bool) -> Task<Message> {
        if background && remote::is_remote(&self.panel(side).path) {
            self.info("No context menu on a server");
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
        self.focus_new = None;
        let in_archive = items.iter().any(|p| vfs::is_virtual(p));
        let Some((folder, items)) = self.shell_items_extracted(side, items) else { return Task::none() };
        let extended = self.modifiers.shift();
        let before = if in_archive { Default::default() } else { entry_names(&folder) };
        // (Items from an archive are temp copies: nothing to follow there.)
        let snap = (!in_archive).then(|| MenuSnap { background, folder: folder.clone(), before: before.clone() });

        window::run(self.main_window, move |handle| {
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
    fn drive_context_menu(&mut self, side: usize, drive: String) -> Task<Message> {
        const THIS_PC: &str = "::{20D04FE0-3AEA-1069-A2D8-08002B30309D}";
        let folder = PathBuf::from(THIS_PC);
        let items = vec![PathBuf::from(drive)];
        let extended = self.modifiers.shift();

        window::run(self.main_window, move |handle| {
            rc_platform::show_context_menu(native_handle(handle), &folder, &items, extended, None)
        })
            .map(move |result| Message::ContextDone(side, result, None, None))
    }

    // ---- jobs -------------------------------------------------------------

    fn start_job(&mut self, job: Job, title: String) -> Task<Message> {
        self.start_job_with(job, title, false)
    }

    /// [`App::start_job`]; with `overwrite` the job replaces existing files
    /// without asking (synchronising: the confirmed plan decides) and
    /// leaves the panels' selections alone.
    fn start_job_with(&mut self, job: Job, title: String, overwrite: bool) -> Task<Message> {
        let id = self.next_job_id;
        self.next_job_id += 1;
        let done_verb = job.done_verb();

        let (tx, rx) = iced::futures::channel::mpsc::unbounded();
        let handle = ops::spawn_with(job, overwrite, move |event| {
            let _ = tx.unbounded_send(event);
        });
        self.jobs.push(RunningJob {
            id,
            title,
            done_verb,
            source_side: (!overwrite).then_some(self.active),
            handle,
            progress: Progress::default(),
            conflict: None,
            started: Instant::now(),
            focus: None,
        });
        Task::run(rx, move |event| Message::Job(id, event))
    }

    fn on_job_event(&mut self, id: u64, event: JobEvent) -> Task<Message> {
        match event {
            JobEvent::Progress(progress) => {
                if let Some(job) = self.job(id) {
                    job.progress = progress;
                }
            }
            JobEvent::Conflict(conflict) => {
                self.conflict_focus = None;
                if let Some(job) = self.job(id) {
                    job.conflict = Some(conflict);
                }
            }
            JobEvent::Finished(outcome) => {
                let Some(pos) = self.jobs.iter().position(|j| j.id == id) else { return Task::none() };
                let job = self.jobs.remove(pos);
                let mut outcome = outcome;
                self.push_undo(outcome.undo.take());
                if let Some(side) = job.source_side.filter(|_| outcome.errors.is_empty() && !outcome.cancelled && outcome.skipped == 0) {
                    self.panel_mut(side).deselect_all();
                }
                self.read_space_again();
                self.reload_panels();
                if let Some((side, name)) = job.focus.filter(|_| outcome.errors.is_empty()) {
                    self.focus_after_reload(side, &name);
                }
                self.status = Some(summarize(job.done_verb, &outcome));
                let task = self.archive_edit_job_done(id, &outcome);
                let du = self.du_job_done(id, self.status.clone());
                let next = self.sync_job_done(id, &outcome);
                self.after_change();
                return Task::batch([task, du, next]);
            }
        }
        Task::none()
    }

    fn job(&mut self, id: u64) -> Option<&mut RunningJob> {
        self.jobs.iter_mut().find(|j| j.id == id)
    }

    // ---- helpers ----------------------------------------------------------

    /// If `side` shows an archive (or a folder in one) where `what` can't be
    /// done, says so and returns true. `zip_ok`: it can be done in an archive
    /// that can be changed (rar is read-only).
    fn refuse_in_archive(&mut self, side: usize, what: &str, zip_ok: bool) -> bool {
        if let Some(place) = net_listing_name(&self.panel(side).path) {
            self.info(format!("Can't {what} in {place}: open a share first"));
            return true;
        }
        if remote::is_remote(&self.panel(side).path) {
            if !zip_ok {
                self.info(format!("Can't {what} on a server: copy the files to a local folder first"));
            }
            return !zip_ok;
        }
        let Some(writable) = vfs::archive_writable(&self.panel(side).path) else { return false };
        if zip_ok && writable {
            return false;
        }
        let msg = match zip_ok {
            true => format!("Read-only archive (only zip, 7z, tar and gz archives can be changed): can't {what} here"),
            false => format!("Can't {what} inside archives"),
        };
        self.info(msg);
        true
    }

    /// Asks for the password of the archive `path` is in (or is).
    fn ask_password(&mut self, path: PathBuf, retry: Option<usize>) -> Task<Message> {
        let archive = vfs::split_archive(&path).map_or(path, |(file, _)| file);
        self.open_dialog(Dialog::Password { archive, input: String::new(), retry })
    }

    /// Alt+F9: asks where to unpack the selected archives (the other
    /// panel's folder).
    fn open_unpack(&mut self) -> Task<Message> {
        let archives: Vec<PathBuf> = self
            .panel(self.active)
            .targets()
            .into_iter()
            .filter(|e| e.kind == EntryKind::File && vfs::is_archive_name(&e.name))
            .map(|e| e.path.clone())
            .collect();
        if archives.is_empty() {
            self.info("Select archives (zip, 7z, rar, tar, ...) to unpack");
            return Task::none();
        }
        if archives.iter().any(|a| remote::is_remote(a)) {
            self.info("Can't unpack on a server: copy the archive to a local folder first");
            return Task::none();
        }
        let target = self.panel(1 - self.active).path.clone();
        if vfs::in_archive(&target) {
            self.info("Can't unpack into an archive or onto a server");
            return Task::none();
        }
        let mut input = target.display().to_string();
        if !input.ends_with(MAIN_SEPARATOR) {
            input.push(MAIN_SEPARATOR);
        }
        let base = self.panel(self.active).path.clone();
        self.open_dialog(Dialog::Unpack { archives, base, input })
    }

    /// Re-reads the visible tab on both sides after something changed. Each
    /// folder is listed on a worker thread; one that answers within
    /// `SYNC_LISTING_WAIT` (a local disk, as a rule) is shown at once, a slow
    /// one (a server, a network share, a USB disk waking up) arrives later as
    /// `Message::Listed`. Put the cursor on a new item with `focus_after_reload`.
    fn reload_panels(&mut self) {
        for side in 0..2 {
            let path = self.panel(side).path.clone();
            if self.panel(side).results().is_some() {
                let _ = self.panel_mut(side).reload();
                continue;
            }
            if side == 1 && self.panel(0).path == path && self.panel(0).results().is_none() {
                continue; // listed for the left side, which updates both
            }
            if remote::is_remote(&path) {
                let task = self.list_in_background(path);
                self.deferred.push(task);
                continue;
            }
            self.list_briefly(path);
        }
    }

    /// Lists `path` on a worker thread and waits up to `SYNC_LISTING_WAIT`:
    /// in time, every tab showing it is updated now; otherwise when the
    /// listing arrives (`Message::Listed`).
    fn list_briefly(&mut self, path: PathBuf) {
        self.next_listing += 1;
        let seq = self.next_listing;
        self.listings.insert(path.clone(), seq);
        let dir = path.clone();
        match wait_briefly(move || vfs::list(&dir, true).map_err(|e| e.to_string())) {
            Ok(result) => self.apply_listing(path, seq, result),
            Err(later) => {
                let task = Task::perform(later, move |result| Message::Listed(path.clone(), seq, result));
                self.deferred.push(task);
            }
        }
    }

    /// Puts the cursor of `side` on `name` after `reload_panels`: now if its
    /// folder is listed, else once the listing arrives.
    pub(super) fn focus_after_reload(&mut self, side: usize, name: &str) {
        let path = self.panel(side).path.clone();
        if self.listings.contains_key(&path) {
            self.focus_after_listing.retain(|(p, _)| *p != path);
            self.focus_after_listing.push((path, name.to_string()));
        } else {
            self.panel_mut(side).focus(name);
        }
    }

    /// The folder of `side` can't be listed any more: it may be gone, so walk
    /// up to something that exists (on a worker: the disk may be slow).
    fn folder_unreadable(&mut self, side: usize, error: String) {
        self.nav[side] = None;
        // On a server: a vanished folder goes up there; a lost connection
        // just says so.
        let path = self.panel(side).path.clone();
        if remote::is_remote(&path) {
            let gone = !error.contains("Not connected") && !error.contains("timed out") && !error.contains("in time");
            match self.panel(side).parent_nav().filter(|_| gone) {
                Some(nav) => {
                    let task = self.start_nav(side, nav);
                    self.deferred.push(task);
                }
                None => self.error(error),
            }
            return;
        }
        // A network folder whose server doesn't answer: just say so (walking
        // up would leave the share).
        let gone = ["(os error 2)", "(os error 3)"].iter().any(|code| error.contains(code));
        if rc_platform::is_network_path(&path) && !gone {
            self.error(error);
            return;
        }
        // Walk up as a restored tab does: the folder, else its closest
        // parent that can be listed.
        if !self.restoring.insert(path.clone()) {
            return;
        }
        let task = Task::perform(
            async move {
                let (tx, rx) = iced::futures::channel::oneshot::channel();
                let dir = path.clone();
                std::thread::spawn(move || {
                    let _ = tx.send(read_restored(&dir));
                });
                let result = rx.await.unwrap_or_else(|_| Err("listing thread failed".into()));
                (path, result)
            },
            |(path, result)| Message::Restored(path, result),
        );
        self.deferred.push(task);
    }

    /// Shift+F2: selects, in both panels, the entries missing from the other
    /// side or newer there (`rc_core::compare`, with `compare_opts`). With
    /// options that read the disk it runs on a worker (Esc cancels).
    fn compare_dirs(&mut self) -> Task<Message> {
        if (0..2).any(|side| self.panel(side).results().is_some()) {
            self.info("Can't compare search results");
            return Task::none();
        }
        if self.panel(0).path == self.panel(1).path {
            self.info("Both panels show the same folder");
            return Task::none();
        }
        if let Some((cancel, ..)) = self.comparing.take() {
            cancel.store(true, Ordering::Relaxed);
        }
        let opts = CompareOptions { show_hidden: self.panel(0).show_hidden && self.panel(1).show_hidden, ..self.compare_opts };
        if opts.reads_disk() && (0..2).any(|side| vfs::in_archive(&self.panel(side).path)) {
            let msg = "Compare by content or with subfolders doesn't work in archives yet";
            self.info(msg);
            return Task::none();
        }
        if !opts.reads_disk() {
            let never = AtomicBool::new(false);
            let diff = rc_core::compare::compare_with(&self.panel(0).entries, &self.panel(1).entries, opts, &never);
            self.apply_compare(diff.unwrap_or_default());
            return Task::none();
        }
        let (left, right) = (self.panel(0).entries.clone(), self.panel(1).entries.clone());
        let cancel = Arc::new(AtomicBool::new(false));
        self.comparing = Some((cancel.clone(), self.panel(0).path.clone(), self.panel(1).path.clone()));
        self.info("Comparing\u{2026} (Esc cancels)");
        let (tx, rx) = iced::futures::channel::oneshot::channel();
        std::thread::spawn(move || {
            let diff = rc_core::compare::compare_with(&left, &right, opts, &cancel);
            let _ = tx.send((cancel, diff));
        });
        Task::perform(rx, |r| match r {
            Ok((token, diff)) => Message::Compared(token, diff),
            Err(_) => Message::Compared(Arc::new(AtomicBool::new(true)), None),
        })
    }

    /// Selects a compare result in both panels and reports it.
    fn apply_compare(&mut self, diff: Differences) {
        let msg = if diff.is_empty() {
            ("Folders are identical".to_string(), Tone::Success)
        } else {
            (format!("Differences: {} left, {} right", diff.left.len(), diff.right.len()), Tone::Info)
        };
        self.panel_mut(0).set_selection(diff.left);
        self.panel_mut(1).set_selection(diff.right);
        self.status = Some(msg);
    }

    /// Counts the sizes of folders `names` of `side`'s folder on a worker
    /// thread, one `Message::DirSize` each. Folders already counted (or
    /// being counted) are skipped.
    fn count_dirs(&mut self, side: usize, names: Vec<String>) -> Task<Message> {
        // Computers have no size to count.
        if vfs::is_network(&self.panel(side).path) {
            return Task::none();
        }
        let panel = self.panel_mut(side);
        let names: Vec<String> = names.into_iter().filter(|n| panel.start_dir_size(n)).collect();
        if names.is_empty() {
            return Task::none();
        }
        let dir = panel.path.clone();
        let cancel = Arc::new(AtomicBool::new(false));
        self.counts.push((dir.clone(), cancel.clone()));
        let (tx, rx) = iced::futures::channel::mpsc::unbounded();
        std::thread::spawn(move || {
            for name in names {
                let path = dir.join(&name);
                let size = if vfs::is_virtual(&path) {
                    // Inside an archive: sum the sizes from its index.
                    vfs::open(&path).and_then(|v| v.walk(&path)).map_or(0, |items| items.iter().map(|e| e.size).sum())
                } else {
                    rc_core::fs::dir_size(&path, &cancel)
                };
                if cancel.load(Ordering::Relaxed) || tx.unbounded_send((dir.clone(), name, size)).is_err() {
                    break;
                }
            }
        });
        Task::run(rx, |(dir, name, size)| Message::DirSize(dir, name, size))
    }

    /// Stops counts whose folder no panel shows any more and forgets
    /// finished ones (their thread dropped its flag).
    fn prune_counts(&mut self) {
        let shown: Vec<&Path> = self.sides.iter().flat_map(|s| s.tabs.iter()).map(|p| p.path.as_path()).collect();
        self.counts.retain(|(dir, cancel)| {
            let keep = Arc::strong_count(cancel) > 1 && shown.contains(&dir.as_path());
            if !keep {
                cancel.store(true, Ordering::Relaxed);
            }
            keep
        });
    }

    /// Esc: stops all folder size counts.
    fn cancel_counts(&mut self) {
        for (_, cancel) in self.counts.drain(..) {
            cancel.store(true, Ordering::Relaxed);
        }
        for panel in self.sides.iter_mut().flat_map(|s| s.tabs.iter_mut()) {
            panel.drop_pending_dir_sizes();
        }
    }

    /// Lists `path` on a worker thread; the result updates every visible tab
    /// still showing it (`Message::Listed`).
    fn list_in_background(&mut self, path: PathBuf) -> Task<Message> {
        self.next_listing += 1;
        let seq = self.next_listing;
        self.listings.insert(path.clone(), seq);
        Task::perform(
            async move {
                let (tx, rx) = iced::futures::channel::oneshot::channel();
                let dir = path.clone();
                std::thread::spawn(move || {
                    let _ = tx.send(vfs::list(&dir, true).map_err(|e| e.to_string()));
                });
                let result = rx.await.unwrap_or_else(|_| Err("listing thread failed".into()));
                (path, result)
            },
            move |(path, result)| Message::Listed(path, seq, result),
        )
    }

    /// Changes the folder of `side`. The target is listed on a worker
    /// thread; if that takes longer than `SYNC_LISTING_WAIT` the panel keeps
    /// showing the old folder (path bar says "reading") until
    /// `Message::Navigated` arrives. Esc or another navigation abandons it.
    fn start_nav(&mut self, side: usize, nav: Nav) -> Task<Message> {
        self.start_nav_to(side, nav, false)
    }

    /// `start_nav`; with `file_ok` a target that is a file opens its folder
    /// with the cursor on it.
    fn start_nav_to(&mut self, side: usize, nav: Nav, file_ok: bool) -> Task<Message> {
        use std::sync::mpsc;
        self.nav[side] = None;
        let Some(path) = self.panel(side).nav_target(&nav) else { return Task::none() };
        self.next_listing += 1;
        let seq = self.next_listing;
        let (tx, rx) = mpsc::channel();
        let dir = path.clone();
        std::thread::spawn(move || {
            let _ = tx.send(list_nav_target(&dir, file_ok));
        });
        let failed = || Err("listing thread failed".to_string());
        match rx.recv_timeout(SYNC_LISTING_WAIT) {
            Ok(result) => self.finish_nav(side, nav, result),
            Err(mpsc::RecvTimeoutError::Disconnected) => self.finish_nav(side, nav, failed()),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                self.nav[side] = Some(PendingNav { seq, tab: self.sides[side].current, nav, path });
                Task::perform(
                    async move {
                        // Hand the blocking receive to a thread of its own.
                        let (tx, done) = iced::futures::channel::oneshot::channel();
                        std::thread::spawn(move || {
                            let _ = tx.send(rx.recv().unwrap_or_else(|_| failed()));
                        });
                        done.await.unwrap_or_else(|_| failed())
                    },
                    move |result| Message::Navigated(side, seq, result),
                )
            }
        }
    }

    fn finish_nav(&mut self, side: usize, nav: Nav, result: Listing) -> Task<Message> {
        // A share that wants a login: ask for it.
        if result.as_ref().is_err_and(|e| share_login::is_logon_error(e)) {
            let target = self.panel(side).nav_target(&nav);
            if let Some(task) = target.and_then(|t| self.ask_share_login(side, &t)) {
                return task;
            }
        }
        // A found computer not reachable by name: try its address.
        if let Err(e) = &result {
            let target = self.panel(side).nav_target(&nav);
            if let Some(task) = target.and_then(|t| self.net_retry_by_address(side, &t, e)) {
                return task;
            }
        }
        match result {
            Ok(Listed { file: Some(name), entries }) => {
                // The target was a file: show its folder, cursor on it.
                let panel = self.panel_mut(side);
                if let Some(parent) = panel.nav_target(&nav).as_deref().and_then(Path::parent) {
                    let nav = Nav::To { path: parent.to_path_buf(), focus: Some(name) };
                    panel.arrive(&nav, entries);
                }
                self.after_change();
                Task::none()
            }
            Ok(Listed { file: None, entries }) => {
                self.share_retry = None;
                let was_network = vfs::is_network(&self.panel(side).path);
                self.panel_mut(side).arrive(&nav, entries);
                self.after_change();
                if !was_network && vfs::is_network(&self.panel(side).path) {
                    return self.net_arrived();
                }
                // Entering an encrypted archive asks for its password.
                let path = self.panel(side).path.clone();
                if self.dialog.is_none() && vfs::needs_password(&path) {
                    return self.ask_password(path, None);
                }
                Task::batch([remote_space(&path), self.refresh_drive_icon(&path)])
            }
            Err(e) if e.contains(vfs::PASSWORD_REQUIRED) && self.dialog.is_none() => {
                match self.panel(side).nav_target(&nav) {
                    Some(target) => self.ask_password(target, Some(side)),
                    None => {
                        self.error(e);
                        Task::none()
                    }
                }
            }
            // A vanished history folder: try the one before it.
            Err(_) if self.panel_mut(side).forget_target(&nav) => self.start_nav(side, nav),
            Err(e) => {
                self.error(e);
                Task::none()
            }
        }
    }

    /// Target of the navigation `side` is waiting for, if any.
    pub(super) fn pending_nav(&self, side: usize) -> Option<&Path> {
        self.nav[side].as_ref().map(|p| p.path.as_path())
    }

    fn apply_listing(&mut self, path: PathBuf, seq: u64, result: Result<Vec<Entry>, String>) {
        // A newer listing of this folder is on its way.
        if self.listings.get(&path) != Some(&seq) {
            return;
        }
        self.listings.remove(&path);
        for side in 0..2 {
            if self.panel(side).path != path {
                continue;
            }
            match &result {
                Ok(entries) => self.panel_mut(side).apply_listing(entries.clone()),
                Err(e) => self.folder_unreadable(side, e.clone()),
            }
        }
        if result.is_ok() {
            self.focus_new_item(&path);
            let wanted: Vec<String> = self
                .focus_after_listing
                .iter()
                .filter(|(p, _)| *p == path)
                .map(|(_, n)| n.clone())
                .collect();
            for name in wanted {
                for side in 0..2 {
                    if self.panel(side).path == path {
                        self.panel_mut(side).focus(&name);
                    }
                }
            }
        }
        self.focus_after_listing.retain(|(p, _)| *p != path);
        self.after_change();
    }

    /// After a reload of `path`: if a shell menu verb was waiting to show
    /// its new item there, puts the cursor on it (exactly one new item and
    /// the cursor not moved by the user meanwhile). The wait ends after one
    /// new item, several, a moved cursor, another folder or the deadline.
    fn focus_new_item(&mut self, path: &Path) {
        let Some(wait) = &self.focus_new else { return };
        let panel = self.panel(wait.side);
        if panel.path != wait.folder || Instant::now() > wait.deadline {
            self.focus_new = None;
            return;
        }
        if wait.folder != path {
            return;
        }
        let after: NameSet = panel.entries.iter().filter(|e| e.name != "..").map(|e| e.name.clone().into()).collect();
        if after.difference(&wait.before).next().is_none() {
            return; // nothing yet: the verb may still be working
        }
        let new = single_new(&wait.before, &after).map(|n| n.to_string_lossy().into_owned());
        let unmoved = panel.current().map(|e| &e.name) == wait.cursor.as_ref();
        let side = wait.side;
        self.focus_new = None;
        if let (Some(name), true) = (new, unmoved) {
            self.panel_mut(side).focus(&name);
        }
    }

    /// Lists every tab's folder on worker threads, the visible tabs first;
    /// each answer is a `Message::Restored`. Tabs on the same folder share
    /// one listing.
    fn restore_tabs(&mut self) -> Task<Message> {
        let visible = (0..2).map(|side| self.panel(side).path.clone());
        let all = self.sides.iter().flat_map(|s| s.tabs.iter().map(|t| t.path.clone()));
        let paths: Vec<PathBuf> = visible.chain(all).collect();
        let mut tasks = Vec::new();
        for path in paths {
            if !self.restoring.insert(path.clone()) {
                continue;
            }
            tasks.push(Task::perform(
                async move {
                    let (tx, rx) = iced::futures::channel::oneshot::channel();
                    let dir = path.clone();
                    std::thread::spawn(move || {
                        let _ = tx.send(read_restored(&dir));
                    });
                    let result = rx.await.unwrap_or_else(|_| Err("listing thread failed".into()));
                    (path, result)
                },
                |(path, result)| Message::Restored(path, result),
            ));
        }
        Task::batch(tasks)
    }

    /// Fills the tabs still on `path` (the user may have moved on) with its
    /// listing; a folder that is gone gives way to its closest parent.
    fn tab_restored(&mut self, path: PathBuf, result: Result<(PathBuf, Vec<Entry>), String>) {
        if !self.restoring.remove(&path) {
            return;
        }
        crate::startup::mark(&format!("tab listed: {}", path.display()));
        match result {
            Ok((found, entries)) => {
                for tab in self.sides.iter_mut().flat_map(|s| s.tabs.iter_mut()).filter(|t| t.path == path) {
                    tab.path = found.clone();
                    tab.apply_listing(entries.clone());
                }
            }
            Err(e) => self.error(format!("{}: {e}", path.display())),
        }
        self.after_change();
    }

    /// Whether the visible tab of `side` waits for its startup listing.
    pub(super) fn restoring(&self, side: usize) -> bool {
        self.restoring.contains(&self.panel(side).path)
    }

    fn session(&self) -> Session {
        let side = |s: &Side| SideState { current: s.current, tabs: s.tabs.iter().map(TabState::from_panel).collect() };
        Session {
            width: self.window_width,
            height: self.window_height,
            active: self.active,
            left: side(&self.sides[0]),
            right: side(&self.sides[1]),
            hotlist: self.hotlist.clone(),
            hotlist_tree: self.tree.shown,
            hide_left: self.tree.hide_left,
            tree_width: self.tree.width,
            compare: self.compare_unsaved,
            recent_commands: self.recent_commands.iter().map(|c| c.id().to_owned()).collect(),
            skipped_update: self.skipped_update.clone(),
            terminal_zoom: self.term_zoom,
            terminal_drop: (self.term_drop_h != term::DROP_DEFAULT_H).then_some(self.term_drop_h),
            terminal_window: self.term_win_place.map(Into::into),
            terminal_detached: self.term_win.is_some() || self.term_detach_next,
            panel_zoom: self.panel_zoom,
            hide_markdown_toc: !self.md_toc,
            split: self.split,
            du_split: self.du_split,
            columns: self.columns,
            window: self.placement.map(Into::into),
            editor: String::new(),
        }
    }

    /// Re-reads `config.toml` if it changed since the last read and applies
    /// it (key bindings, colours). A broken file keeps the previous settings
    /// and reports the error.
    fn refresh_config(&mut self) {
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
    fn reload_config(&mut self) -> Result<(), String> {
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
    fn edit_file(&mut self, path: &Path, name: &str) {
        self.refresh_config();
        self.status = Some(match crate::editor::launch(&self.config.editor, path) {
            Ok(_) => (format!("Editing {name}"), Tone::Success),
            Err(e) => (format!("Can't start the editor: {e}"), Tone::Error),
        });
    }

    /// Ctrl+F9: an external terminal in the active panel's folder (the nearest real one
    /// above an archive or server location).
    fn open_terminal(&mut self) {
        self.refresh_config();
        let dir = self.panel(self.active).path.ancestors().find(|p| !vfs::is_virtual(p) && p.is_dir()).map(Path::to_owned);
        self.status = Some(match dir {
            None => ("No folder on disk here to open a terminal in".into(), Tone::Error),
            Some(dir) => match crate::terminal::launch(&self.config.terminal, &dir) {
                Ok(()) => (format!("Terminal opened in {}", dir.display()), Tone::Success),
                Err(e) => (format!("Can't start the terminal: {e}"), Tone::Error),
            },
        });
    }

    /// Writes `compare_opts` to `config.toml` `[compare]`; when that fails
    /// they're kept in the session instead.
    fn save_compare(&mut self) -> Result<(), String> {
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

    fn save_session(&self) {
        if let Err(e) = session::save(&self.session()) {
            eprintln!("could not save session: {e}");
        }
    }

    /// Reads the window position, then saves the session and exits
    /// (`Message::Quit`).
    fn quit(&self) -> Task<Message> {
        self.net.cancel();
        let main = window::run(self.main_window, |h| rc_platform::window_placement(native_handle(h))).map(Message::Quit);
        // The detached terminal window's place first, for the session.
        match &self.term_win {
            Some(w) => self.read_term_win_place(w.id).chain(main),
            None => main,
        }
    }

    /// After a folder on drive `path` listed: reads that drive's icon again
    /// (at most every 10 s), so a network drive that was offline when its
    /// icon was first read stops showing the red cross once it's back.
    fn refresh_drive_icon(&mut self, path: &Path) -> Task<Message> {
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
    fn read_drive_icons(&mut self, drives: Vec<String>) -> Task<Message> {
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

    fn after_change(&mut self) {
        let rows = [self.panel_rows(0), self.panel_rows(1)];
        for (side, rows) in self.sides.iter_mut().zip(rows) {
            side.tabs[side.current].ensure_visible(rows);
        }
    }

    fn report(&mut self, result: io::Result<()>) {
        if let Err(e) = result {
            self.error(e.to_string());
        }
    }

    fn page_rows(&self) -> usize {
        let bar = if self.config.show_fkeys { 0.0 } else { FKEYS_H };
        let chrome = CHROME_H - bar + self.jobs.len() as f32 * JOB_ROW_H;
        ((self.window_height - chrome) / self.row_h()).floor().max(1.0) as usize
    }

    /// Rows that fit in a panel's file list as last laid out (shorter than
    /// `page_rows` while a terminal shares the window), `page_rows` before
    /// that and for thumbnails (the list height isn't measured there).
    fn panel_rows(&self, side: usize) -> usize {
        match self.list_h[side].get() {
            h if h > 0.0 && !self.panel(side).thumbnails => ((h / self.row_h()).floor() as usize).max(1),
            _ => self.page_rows(),
        }
    }

    /// System icon for a path, cached.
    fn icon(&self, path: &Path, is_dir: bool) -> Option<image::Handle> {
        if let Some(icon) = self.net_icon(path) {
            return icon;
        }
        self.icon_by_key(rc_platform::icon_key(path, is_dir), path, is_dir)
    }

    /// System icon for a listed entry, cached; a program's own icon is
    /// read again once the file changes (see [`entry_icon_key`]).
    pub(super) fn entry_icon(&self, entry: &Entry) -> Option<image::Handle> {
        if let Some(icon) = Some(entry).filter(|e| !e.is_parent()).and_then(|e| self.net_icon(&e.path)) {
            return icon;
        }
        self.icon_by_key(entry_icon_key(entry), &entry.path, entry.is_dir())
    }

    /// The icon of the Network list (the globe), a computer (`\\server`) or a
    /// share root (`\\server\share`), cached; `None` for other paths. Shell
    /// stock icons: asking the shell about the share itself would reach out
    /// to the server on the UI thread.
    fn net_icon(&self, path: &Path) -> Option<Option<image::Handle>> {
        if vfs::is_network(path) {
            return Some(Some(network::globe_icon()));
        }
        let kind = net_icon_kind(path)?;
        let key = format!("stock:{kind:?}");
        if let Some(handle) = self.icons.borrow().get(&key) {
            return Some(handle.clone());
        }
        let handle =
            rc_platform::stock_icon(kind).map(|icon| image::Handle::from_rgba(icon.width, icon.height, icon.rgba));
        self.icons.borrow_mut().insert(key, handle.clone());
        Some(handle)
    }

    fn icon_by_key(&self, key: String, path: &Path, is_dir: bool) -> Option<image::Handle> {
        if let Some(handle) = self.icons.borrow().get(&key) {
            return handle.clone();
        }
        // A drive's icon may ask the drive (a server, a disk spinning up):
        // only the worker reads it (`read_drive_icons`), never the drawing.
        if key.starts_with("drive:") {
            return None;
        }
        // A failed read isn't final (the shell can fail while busy, e.g. at
        // startup): retry it on a later render, but not on every one.
        let tries = match self.icon_failed.borrow().get(&key) {
            Some(&(at, tries)) if tries >= ICON_TRIES || at.elapsed() < ICON_RETRY => return None,
            Some(&(_, tries)) => tries,
            None => 0,
        };
        let handle = rc_platform::file_icon(path, is_dir)
            .map(|icon| image::Handle::from_rgba(icon.width, icon.height, icon.rgba));
        if handle.is_some() {
            self.icon_failed.borrow_mut().remove(&key);
            self.icons.borrow_mut().insert(key, handle.clone());
        } else {
            self.icon_failed.borrow_mut().insert(key, (Instant::now(), tries + 1));
        }
        handle
    }

    /// Schedules a re-render while failed icon reads have tries left (and
    /// were tried lately: an icon scrolled out of view isn't read again).
    fn icon_retry_check(&mut self) -> Task<Message> {
        let pending = |&(at, tries): &(Instant, u8)| tries < ICON_TRIES && at.elapsed() < ICON_RETRY * 4;
        if self.icon_retry || !self.icon_failed.borrow().values().any(pending) {
            return Task::none();
        }
        self.icon_retry = true;
        delayed(ICON_RETRY, Message::IconRetry)
    }

    /// (free, total) for the volume holding `path`: only what `remote_space`
    /// last read (asking the disk here would stall drawing while a server,
    /// a network share or a sleeping disk answers). `space_check` keeps the
    /// visible panels' values fresh.
    fn disk_space(&self, path: &Path) -> Option<(u64, u64)> {
        let key = match remote::split(path) {
            Some((key, _)) => PathBuf::from(key),
            None => space_root(path)?,
        };
        self.disk.borrow().get(&key).and_then(|(_, space)| *space)
    }

    /// After each update: reads the free space of the visible panels'
    /// volumes again once it is a few seconds old.
    fn space_check(&self) -> Task<Message> {
        Task::batch((0..2).map(|side| self.space_if_stale(&self.panel(side).path)))
    }

    /// `remote_space` for a local or network folder whose free space is
    /// older than a few seconds (or was never read).
    fn space_if_stale(&self, path: &Path) -> Task<Message> {
        let Some(root) = space_root(path) else { return Task::none() };
        if self.disk.borrow().get(&root).is_some_and(|(at, _)| at.elapsed() < Duration::from_secs(5)) {
            return Task::none();
        }
        // One read at a time: a drive that doesn't answer gets no pile of
        // waiting threads.
        if !self.space_reading.borrow_mut().insert(root) {
            return Task::none();
        }
        remote_space(path)
    }

    /// After something changed the disks: reads the free space of both
    /// panels' volumes (or servers) again, keeping the old values shown
    /// until the new ones arrive.
    pub(super) fn read_space_again(&mut self) {
        for side in 0..2 {
            let task = remote_space(&self.panel(side).path);
            self.deferred.push(task);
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
    if remote::split(path).is_some() || vfs::is_net_listing(path) {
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

/// Transfers involving archives or servers that can't be done: into a
/// read-only archive, moving out of one, from a server into an archive, ...
/// (Between servers is fine: each file goes through a temp file.)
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
    let from_server = sources.iter().any(|p| remote::is_remote(p));
    match (from_server, remote::is_remote(target)) {
        (true, false) if vfs::in_archive(target) => {
            return Some("Can't copy from a server into an archive: copy to a folder first");
        }
        (false, true) if sources.iter().any(|p| vfs::is_virtual(p)) => {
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
}

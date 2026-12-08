//! Built-in terminal: a shell in a ConPTY, drawn over the whole window
//! like the other full-window tools (F9), or in the drop-down over the
//! panels (the key left of 1; `term_drop.rs`). `alacritty_terminal` parses the output
//! into a grid on its own I/O thread (`EventLoop`); we draw that grid
//! (`Grid` widget) and turn key presses into the bytes a terminal sends.
//!
//! Terminals live in `App::terms`, apart from the screen: `Screen::Term(id)`
//! (whole window) or `App::term_drop` (drop-down) only says which one is
//! shown, so a hidden terminal keeps running. The tabs along the top are
//! `App::term_tabs`: each shows one or more terminals in split panes
//! (`pane_grid`); the shown id names the tab, with that pane focused. Each
//! has its own event subscription keyed by its id (`TermSession::events`),
//! running whether or not it is shown. The keys of the terminal commands
//! (`term_key`'s list) stay ours; all others go to the shell. When the shell
//! exits, its terminal is removed.

#[path = "term_drop.rs"]
mod drop;
#[path = "term_window.rs"]
mod detached;
#[path = "term_session.rs"]
mod session;
#[path = "term_grid.rs"]
mod grid;
#[path = "term_tab.rs"]
mod tab;
#[cfg(test)]
#[path = "term_tests.rs"]
mod tests_mod;
pub(super) use detached::TermWindow;
pub(super) use grid::*;
pub(super) use session::*;
pub(super) use tab::*;
pub(super) use drop::{clamp_h as drop_clamp_h, DEFAULT_H as DROP_DEFAULT_H};

use super::*;
use super::term_activity::{raise, wants_cue, Activity, Attention, Check, TitleCue};
use super::term_glyphs::{self, Piece};
use super::term_links::{Link, LinkTarget, Scan};
use super::term_osc::{Cue, OscScan};
use crate::theme::{filled, hspace, sized_space, HintOwned};
use alacritty_terminal::event::{Event as TermEvent, EventListener, OnResize, WindowSize};
use alacritty_terminal::event_loop::{EventLoop, EventLoopSender, Msg, State};
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Boundary, Column as GridColumn, Direction, Line, Point as GridPoint, Side};
use alacritty_terminal::selection::{Selection, SelectionRange, SelectionType};
use alacritty_terminal::sync::FairMutex;
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::color::Colors as TermColors;
use alacritty_terminal::term::search::RegexSearch;
use alacritty_terminal::term::test::TermSize;
use alacritty_terminal::term::{Config as TermConfig, Term, TermMode};
use alacritty_terminal::tty::{self, ChildEvent, EventedPty, EventedReadWrite, Pty, Shell};
use alacritty_terminal::vte::ansi::{Color as AnsiColor, CursorShape, CursorStyle, NamedColor, Rgb};
use iced::advanced::layout::{self, Layout};
use iced::advanced::text::Renderer as _;
use iced::advanced::widget::{Tree, Widget};
use iced::advanced::{renderer, Clipboard, Renderer as _, Shell as IcedShell};
use iced::alignment;
use iced::font::{Style as FontStyle, Weight};
use iced::widget::text::{LineHeight, Shaping, Wrapping};
use iced::widget::{button, column, container, mouse_area, pane_grid, row, text, tooltip, Row};
use iced::{Background, Color, Element, Font, Length, Pixels, Rectangle};
use polling::{Event as PollEvent, PollMode, Poller};
use std::sync::mpsc as std_mpsc;
use std::sync::Mutex;
use std::thread::JoinHandle;

/// Space around the grid.
const PAD: f32 = 6.0;
/// Height of the line under the grid (how to switch, how to get back).
const FOOTER_H: f32 = 26.0;
/// Gap between split panes, and the extra width around it that grabs the
/// line to resize them.
const PANE_GAP: f32 = 3.0;
const PANE_GRAB: f32 = 5.0;
/// Characters a terminal tab's label is cut to (it is clipped too).
const LABEL_CHARS: usize = 18;
/// How often `poll_info` looks at the shells.
const POLL: Duration = Duration::from_secs(1);
/// Scrollback lines kept per terminal.
const HISTORY: usize = 10_000;
/// Redraws happen at most this often (output arriving faster is coalesced).
const FRAME: Duration = Duration::from_millis(16);
/// Half a blink cycle of the cursor and blinking text.
const BLINK: Duration = Duration::from_millis(530);

/// A terminal's scrollback find bar.
#[derive(Debug, Default)]
struct Find {
    text: String,
    /// The text isn't in the scrollback.
    missing: bool,
}

/// `text` as a regex that matches it literally.
fn regex_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if "\\.+*?()|[]{}^$#&-~".contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// Looks for `text` in the grid and its history: `older` `None` from the
/// current match (the selection; the bottom of the grid without one)
/// including it, else the next match older (`Some(true)`) or newer than it.
/// The match becomes the selection and is scrolled into view; the search
/// wraps around. False: no match.
fn search<T: EventListener>(term: &mut Term<T>, text: &str, older: Option<bool>) -> bool {
    let Ok(mut regex) = RegexSearch::new(&regex_escape(text)) else { return false };
    let current = term.selection.as_ref().and_then(|s| s.to_range(term)).map(|r| r.start);
    let bottom = GridPoint::new(Line(term.screen_lines() as i32 - 1), term.last_column());
    let (origin, direction) = match (current, older) {
        (None, _) => (bottom, Direction::Left),
        (Some(start), None) => (start, Direction::Left),
        (Some(start), Some(true)) => (start.sub(term, Boundary::None, 1), Direction::Left),
        (Some(start), Some(false)) => (start.add(term, Boundary::None, 1), Direction::Right),
    };
    let Some(m) = term.search_next(&mut regex, origin, direction, Side::Left, None) else { return false };
    let mut selection = Selection::new(SelectionType::Simple, *m.start(), Side::Left);
    selection.update(*m.end(), Side::Right);
    term.selection = Some(selection);
    term.scroll_to_point(*m.start());
    true
}

fn find_input_id() -> iced::widget::Id {
    iced::widget::Id::new("terminal-find")
}

/// The blink cycle shared by the terminals.
#[derive(Debug)]
pub(super) struct Blink {
    /// In the "off" half.
    off: bool,
    /// The last key typed: the cursor stays on for `BLINK` after it.
    input: Instant,
}

impl Default for Blink {
    fn default() -> Self {
        Blink { off: false, input: Instant::now() }
    }
}

/// Line height of the grid at font size `size`: 18 at 14, in proportion.
fn line_height(size: f32) -> f32 {
    (size * 18.0 / 14.0).round()
}

/// The advance of "0" and the baseline (from the top of the line) of `font` at
/// font size `size` and line height `cell_h`.
fn measure(font: Font, size: f32, cell_h: f32) -> (f32, f32) {
    use iced::advanced::text::Paragraph as _;
    const N: usize = 100;
    let sample = "0".repeat(N);
    let paragraph = iced::advanced::graphics::text::Paragraph::with_text(iced::advanced::Text {
        content: sample.as_str(),
        bounds: Size::INFINITE,
        size: Pixels(size),
        line_height: LineHeight::Absolute(Pixels(cell_h)),
        font,
        align_x: iced::advanced::text::Alignment::Left,
        align_y: alignment::Vertical::Top,
        shaping: Shaping::Basic,
        wrapping: Wrapping::None,
    });
    let baseline = paragraph.buffer().layout_runs().next().map_or(0.0, |run| run.line_y);
    (paragraph.min_width() / N as f32, baseline)
}

/// The terminal's default font, shipped with the program (static faces, SIL
/// OFL, see `assets/fonts/OFL.txt`): the system's Cascadia Code / Mono are
/// variable fonts cosmic-text only sees at weight 400, so they have no bold.
pub(super) const BUNDLED_FONT: Font = Font::with_name("Cascadia Mono");

const BUNDLED_FACES: [&[u8]; 4] = [
    include_bytes!("../../assets/fonts/CascadiaMono-Regular.ttf"),
    include_bytes!("../../assets/fonts/CascadiaMono-Bold.ttf"),
    include_bytes!("../../assets/fonts/CascadiaMono-Italic.ttf"),
    include_bytes!("../../assets/fonts/CascadiaMono-BoldItalic.ttf"),
];

/// Adds the bundled faces to iced's font system (once; before anything is
/// shaped). An installed Cascadia Mono (the variable one Windows ships) is
/// dropped from it first: it has the same family name and weight 400, and
/// cosmic-text would pick it for regular text and ours for bold, two
/// versions that needn't share their metrics.
pub fn load_fonts() {
    use iced::advanced::graphics::text::cosmic_text::fontdb::Source;
    use iced::advanced::graphics::text::font_system;
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let mut fonts = font_system().write().unwrap_or_else(|e| e.into_inner());
        let Font { family: iced::font::Family::Name(family), .. } = BUNDLED_FONT else { unreachable!() };
        let db = fonts.raw().db_mut();
        let installed: Vec<_> = db
            .faces()
            .filter(|f| !matches!(f.source, Source::Binary(_)) && f.families.iter().any(|(n, _)| n == family))
            .map(|f| f.id)
            .collect();
        for id in installed {
            db.remove_face(id);
        }
        for face in BUNDLED_FACES {
            fonts.load_font(std::borrow::Cow::Borrowed(face));
        }
    });
}

/// `terminal_font` as a font: empty = `BUNDLED_FONT`. iced wants a
/// `'static` family name, so each name is leaked once.
pub(super) fn font_named(name: &str) -> Font {
    static NAMES: Mutex<Vec<&'static str>> = Mutex::new(Vec::new());
    let name = name.trim();
    if name.is_empty() {
        return BUNDLED_FONT;
    }
    let mut names = NAMES.lock().unwrap_or_else(|e| e.into_inner());
    let name = match names.iter().find(|n| **n == name) {
        Some(n) => *n,
        None => {
            let n: &'static str = Box::leak(name.to_owned().into_boxed_str());
            names.push(n);
            n
        }
    };
    Font::with_name(name)
}

/// How far the second copy of synthetic bold text is drawn to the right.
const BOLD_OFFSET: f32 = 0.6;

/// What the grid is drawn with: the font size, the cell measured from the
/// font at that size, and the face of each style (`style_font`). Measured
/// when the font or size changes (`App::term_metrics`).
#[derive(Debug, Clone, Copy)]
pub(super) struct Metrics {
    size: f32,
    /// Width of a cell: the advance of a monospace character.
    cell_w: f32,
    /// Line height.
    cell_h: f32,
    /// By `bold | italic << 1`.
    styles: [(Font, bool); 4],
}

impl Metrics {
    /// Measures `font` at font size `size`.
    pub(super) fn new(font: Font, size: f32) -> Metrics {
        let cell_h = line_height(size);
        let regular = measure(font, size, cell_h);
        let cell_w = if regular.0.is_finite() && regular.0 > 1.0 { regular.0 } else { (size * 0.6).max(2.0) };
        // A bold or italic face is only used when it has the regular face's
        // advance and baseline: a font can resolve the styles to other
        // families (`Font::MONOSPACE` on Windows is Cascadia Code, a variable
        // font cosmic-text sees only at weight 400, so bold and italic come
        // from Consolas, narrower and with another baseline), which would put
        // the text off the cell grid. Then bold is synthetic and italic is
        // drawn upright. `BUNDLED_FONT` has all four faces.
        let face = |bold: bool, italic: bool| Font {
            weight: if bold { Weight::Bold } else { Weight::Normal },
            style: if italic { FontStyle::Italic } else { FontStyle::Normal },
            ..font
        };
        let fits = |font: Font| {
            let (w, baseline) = measure(font, size, cell_h);
            (w - regular.0).abs() < 0.05 && (baseline - regular.1).abs() < 0.5
        };
        let italic_fits = fits(face(false, true));
        let pick = |bold: bool, italic: bool| {
            if (bold || italic) && fits(face(bold, italic)) {
                (face(bold, italic), false)
            } else if italic && italic_fits {
                (face(false, true), bold)
            } else {
                (font, bold)
            }
        };
        let styles = [pick(false, false), pick(true, false), pick(false, true), pick(true, true)];
        Metrics { size, cell_w, cell_h, styles }
    }

    /// The font a style is drawn with, and whether to embolden it by drawing
    /// it twice (`BOLD_OFFSET` apart).
    fn style_font(&self, bold: bool, italic: bool) -> (Font, bool) {
        self.styles[bold as usize | (italic as usize) << 1]
    }

    /// Columns and lines that fit in an area of `size` pixels (the grid widget).
    fn grid_size(&self, size: Size) -> (usize, usize) {
        let cols = ((size.width - 2.0 * PAD - crate::scrollbar::WIDTH) / self.cell_w).floor().max(2.0) as usize;
        let lines = ((size.height - 2.0 * PAD) / self.cell_h).floor().max(1.0) as usize;
        (cols.min(u16::MAX as usize), lines.min(u16::MAX as usize))
    }

    /// Whether an area of `size` pixels holds at least the smallest grid (two
    /// columns, one line). Smaller ones (a minimized window lays everything out
    /// at 0x0) aren't sent to the shell: shrinking the ConPTY to 2x1 and back
    /// can lose or hard-wrap its output.
    fn fits_grid(&self, size: Size) -> bool {
        size.width - 2.0 * PAD - crate::scrollbar::WIDTH >= 2.0 * self.cell_w && size.height - 2.0 * PAD >= self.cell_h
    }

    fn window_size(&self, cols: usize, lines: usize) -> WindowSize {
        WindowSize {
            num_lines: lines as u16,
            num_cols: cols as u16,
            cell_width: self.cell_w.round() as u16,
            cell_height: self.cell_h as u16,
        }
    }

    /// Thickness of underlines: 1 px at the default size, in proportion.
    fn line_thickness(&self) -> f32 {
        (self.cell_h / 18.0).round().max(1.0)
    }

    /// The pixel rectangle of `cells` cells at (line, col); edges rounded so
    /// neighbouring fills meet without seams.
    fn cell_rect(&self, origin: Point, line: u16, col: u16, cells: u16) -> Rectangle {
        let cw = self.cell_w;
        let x0 = (origin.x + col as f32 * cw).round();
        let x1 = (origin.x + (col + cells) as f32 * cw).round();
        let y = (origin.y + line as f32 * self.cell_h).round();
        Rectangle { x: x0, y, width: x1 - x0, height: self.cell_h }
    }

    /// The cell under `at` (relative to the widget): line, column, right half.
    /// Outside the grid it is the nearest cell.
    fn cell_at(&self, at: Point, cols: usize, lines: usize) -> (u16, u16, bool) {
        let (x, y) = (at.x - PAD, at.y - PAD);
        let col = (x / self.cell_w).floor();
        let right = col >= cols as f32 || (x / self.cell_w).fract() >= 0.5;
        let col = col.clamp(0.0, cols.saturating_sub(1) as f32) as u16;
        let line = (y / self.cell_h).floor().clamp(0.0, lines.saturating_sub(1) as f32) as u16;
        (line, col, right && x >= 0.0)
    }
}

/// The zoom (font size steps from the configured size `base`) after `step`
/// (+1 / -1; `None` = back to `base`), the size kept within
/// `config::TERMINAL_FONT_SIZES`.
fn zoom_after(base: u32, zoom: i32, step: Option<i32>) -> i32 {
    match step {
        None => 0,
        Some(step) => zoomed_size(base, zoomed_size(base, zoom) as i32 - base as i32 + step) as i32 - base as i32,
    }
}

/// The font size at `zoom` steps from `base`.
fn zoomed_size(base: u32, zoom: i32) -> u32 {
    let range = crate::config::TERMINAL_FONT_SIZES;
    (base as i32).saturating_add(zoom).clamp(*range.start() as i32, *range.end() as i32) as u32
}

#[derive(Debug, Clone)]
pub enum TermMsg {
    /// An event from terminal `id`'s I/O thread.
    Event(u64, TermEvent),
    /// The grid widget of terminal `id` has room for (columns, lines).
    Resize(u64, usize, usize),
    /// A tab: show terminal `id` where terminals show now; `None`: hide
    /// the terminal (back to the panels).
    Show(Option<u64>),
    /// The tabs' "+".
    New,
    /// Close the tab that holds terminal `id` (all its split panes).
    Close(u64),
    /// The tabs' button that switches between the drop-down (`false`) and
    /// the whole window (`true`).
    Full(bool),
    /// A press in the drop-down terminal (`true`) or in the panels under it
    /// (`false`): that side gets the keys.
    DropFocus(bool),
    /// A press on the drop-down's bottom edge: dragging it sets the height.
    DropEdge,
    /// A frame while the drop-down slides.
    SlideTick,
    /// A split between terminal panes was dragged.
    PaneResize(pane_grid::ResizeEvent),
    /// What `poll_info` found out about terminal `id`'s shell (sent on change).
    Info(u64, ShellInfo),
    /// The mouse in terminal `id`'s grid.
    Mouse(u64, Mouse),
    /// The scrollbar of terminal `id` was moved: the history line at the top.
    ScrollTo(u64, f32),
    /// The clipboard text to paste into terminal `id` (`None`: no text).
    Paste(u64, Option<String>),
    /// Type terminal `id`'s pending script line now, if no prompt was seen
    /// in time (`SCRIPT_WAIT`).
    SendPending(u64),
    /// Whether terminal `id`'s busy title went steady (`Activity::check`).
    IdleCheck(u64),
    /// The find bar's text of terminal `id` changed.
    FindInput(u64, String),
    /// The blink cycle's next half (`blink_ticks`).
    Blink,
    /// Ctrl+click on a link in a grid (`term_links`).
    OpenLink(LinkTarget),
    /// Ctrl+wheel in terminal `id`'s grid: font size steps (`zoom_term`).
    Zoom(u64, i32),
    /// The tabs' button that moves the terminals into a window of their
    /// own or back (`DetachTerminal`).
    Detach,
    /// Files were dropped on the detached terminal window (`window_event`).
    WindowDrop,
    /// Where the detached terminal window is (read before it closes).
    WindowPlaced(Option<rc_platform::Placement>),
}

/// What the mouse did in the grid; cells are viewport positions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mouse {
    /// A button pressed over the grid. Left: `clicks` 1 (character
    /// selection), 2 (word) or 3 (line); `right`: the press was on the right
    /// half of the cell. `mods`: the keyboard modifiers held. The session
    /// decides whether it goes to the program (`reports_mouse`) or is ours:
    /// left selects, right copies the selection (Shift: as one line,
    /// `join_lines`) or pastes.
    Down { button: Btn, line: u16, col: u16, right: bool, clicks: u8, mods: keyboard::Modifiers },
    /// Moved to another cell with a button down.
    Drag { line: u16, col: u16, right: bool, mods: keyboard::Modifiers },
    /// A button pressed in the grid was released.
    Up { button: Btn, line: u16, col: u16, mods: keyboard::Modifiers },
    /// Moved to another cell with no button down; only sent while the
    /// program asked for all motion (`Frame::hover`).
    Hover { line: u16, col: u16, mods: keyboard::Modifiers },
    /// Wheel: lines, positive scrolls back into the history; the cell
    /// under the mouse.
    Wheel { lines: i32, line: u16, col: u16, mods: keyboard::Modifiers },
}

/// A mouse button of the grid; `code` is its number in mouse reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Btn {
    Left,
    Middle,
    Right,
}

impl Btn {
    fn code(self) -> u8 {
        match self {
            Btn::Left => 0,
            Btn::Middle => 1,
            Btn::Right => 2,
        }
    }
}

/// What a mouse action on the grid leaves to the app.
#[derive(Debug, Clone, PartialEq, Eq)]
enum MouseOutcome {
    None,
    /// Copy this text (right click on a selection).
    Copy(String),
    /// Paste the clipboard (right click with no selection).
    Paste,
}

/// A terminal shell's folder (`None`: not known, keep the last one) and the
/// program it runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellInfo {
    dir: Option<PathBuf>,
    program: Option<String>,
}


fn folder_title(dir: &Path) -> String {
    dir.file_name().map_or_else(|| dir.display().to_string(), |n| n.to_string_lossy().into_owned())
}

/// A tab's label: the folder's name, then the program the shell runs
/// (`Documents · ping`), in at most `max` characters. The folder is cut
/// first, so the program stays readable.
fn term_label(dir: &Path, program: Option<&str>, max: usize) -> String {
    let folder = folder_title(dir);
    match program {
        None => cut(&folder, max),
        Some(program) => {
            let program = cut(program, (max / 2).max(4));
            let room = max.saturating_sub(program.chars().count() + 3).max(4);
            format!("{} \u{b7} {program}", cut(&folder, room))
        }
    }
}

/// `s` in at most `max` characters, with an ellipsis when cut.
fn cut(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_owned();
    }
    let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
    out.push('\u{2026}');
    out
}

/// `RC_TERM_DEBUG` is set: OSC title changes and bells are logged to
/// stderr (to see what a program sends when the attention cue misbehaves).
/// Seconds since the first debug line, to tell when signals came.
fn debug_secs() -> f64 {
    static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_secs_f64()
}

fn term_debug() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("RC_TERM_DEBUG").is_some())
}

/// Whether a title a program set says something: not empty and not an exe
/// path (what cmd and PowerShell set: `C:\...\powershell.exe`, or cmd's
/// `C:\WINDOWS\system32\cmd.exe - ping`).
fn meaningful_title(title: &str) -> bool {
    let t = title.trim();
    !t.is_empty() && !t.to_ascii_lowercase().contains(".exe")
}

/// The footer's hints for switching terminals, from the keys of the previous/next/new terminal commands
/// (`Ctrl+Shift+Up/Down` switch, `Ctrl+Shift+T` new).
fn switch_hints(prev: Option<String>, next: Option<String>, new: Option<String>) -> Vec<HintOwned> {
    let switch = match (prev, next) {
        (Some(prev), Some(next)) => {
            // Shared modifiers once: Ctrl+Shift+Up/Down.
            Some(match (prev.rsplit_once('+'), next.rsplit_once('+')) {
                (Some((a, up)), Some((b, down))) if a == b => HintOwned::new([format!("{a}+{up}/{down}")], "switch"),
                _ => HintOwned::new([prev, next], "switch"),
            })
        }
        (Some(key), None) => Some(HintOwned::new([key], "previous")),
        (None, Some(key)) => Some(HintOwned::new([key], "next")),
        (None, None) => None,
    };
    let new = new.map(|key| HintOwned::new([key], "new"));
    match (switch, new) {
        (Some(s), Some(n)) => vec![s, n],
        (Some(s), None) => vec![s],
        (None, Some(n)) => vec![HintOwned::new(Vec::<String>::new(), "Tabs: switch"), n],
        (None, None) => vec![HintOwned::new(Vec::<String>::new(), "The tabs at the top switch terminals")],
    }
}

/// `keys` for the four arrow directions (Left, Right, Up, Down) of one
/// command family: `Alt+Shift+arrows` when they share their modifiers, else
/// the keys there are.
fn arrow_keys(keys: [Option<String>; 4]) -> Vec<String> {
    let parts: Vec<Option<(&str, &str)>> = keys.iter().map(|k| k.as_deref().and_then(|k| k.rsplit_once('+'))).collect();
    if let [Some((m, "Left")), Some((m2, "Right")), Some((m3, "Up")), Some((m4, "Down"))] = parts[..] {
        if m == m2 && m == m3 && m == m4 {
            return vec![format!("{m}+arrows")];
        }
    }
    keys.into_iter().flatten().collect()
}

/// What the terminal footer's "(?)" lists: the keys of the terminal
/// commands (`key`: a command's first key) and the terminal's own keys.
fn term_key_tip(key: &dyn Fn(Command) -> Option<String>) -> Vec<HintOwned> {
    let mut tip = vec![HintOwned::new(Vec::<String>::new(), "Terminals")];
    let add = |tip: &mut Vec<HintOwned>, keys: Vec<String>, action: &str| {
        if !keys.is_empty() {
            tip.push(HintOwned::new(keys, action));
        }
    };
    add(&mut tip, key(Command::DropTerminal).into_iter().collect(), "slide down / up over the panels");
    add(&mut tip, key(Command::InternalTerminal).into_iter().collect(), "the whole window");
    add(&mut tip, key(Command::ToggleTerminal).into_iter().collect(), "back to the panels");
    add(&mut tip, [Command::NextTab, Command::PrevTab].into_iter().filter_map(key).collect(), "next / previous terminal");
    let switch = switch_hints(key(Command::PrevTerminal), key(Command::NextTerminal), None);
    if let Some(h) = switch.into_iter().find(|h| !h.keys.is_empty()) {
        add(&mut tip, h.keys, "next / previous terminal");
    }
    add(&mut tip, key(Command::NewTerminal).into_iter().collect(), "new terminal");
    add(&mut tip, key(Command::CloseTerminal).into_iter().collect(), "close the terminal");
    add(&mut tip, key(Command::TerminalFolderToPanel).into_iter().collect(), "its folder in the active panel");
    add(&mut tip, key(Command::SendFolderToTerminal).into_iter().collect(), "the active panel's folder here");
    add(&mut tip, key(Command::Configuration).into_iter().collect(), "settings (Esc comes back here)");
    let zoom = [Command::TerminalZoomIn, Command::TerminalZoomOut, Command::TerminalZoomReset];
    add(&mut tip, zoom.into_iter().filter_map(key).collect(), "bigger / smaller / normal text");
    tip.push(HintOwned::new(["Ctrl+wheel".to_string()], "bigger / smaller text"));
    tip.push(HintOwned::new(Vec::<String>::new(), "Split panes"));
    add(&mut tip, key(Command::SplitTerminalRight).into_iter().collect(), "split: new shell to the right");
    add(&mut tip, key(Command::SplitTerminalDown).into_iter().collect(), "split: new shell below");
    let dirs = |l, r, u, d| arrow_keys([key(l), key(r), key(u), key(d)]);
    use Command as C;
    add(
        &mut tip,
        dirs(C::FocusTerminalLeft, C::FocusTerminalRight, C::FocusTerminalUp, C::FocusTerminalDown),
        "focus the pane in that direction",
    );
    add(
        &mut tip,
        dirs(C::MoveTerminalLeft, C::MoveTerminalRight, C::MoveTerminalUp, C::MoveTerminalDown),
        "move the pane (swap, or to that edge)",
    );
    add(&mut tip, key(Command::ZoomTerminalPane).into_iter().collect(), "zoom the pane / all panes");
    let fixed = |keys: &[&str], action: &str| HintOwned::new(keys.iter().map(|k| k.to_string()), action);
    tip.extend([
        HintOwned::new(Vec::<String>::new(), "Scrollback"),
        fixed(&["Ctrl+Shift+F"], "find text in the scrollback"),
        fixed(&["Enter", "Up"], "find: older match"),
        fixed(&["Shift+Enter", "Down"], "find: newer match"),
        fixed(&["Esc"], "find: close"),
        fixed(&["Shift+PgUp", "Shift+PgDn"], "scroll a page"),
        fixed(&["Shift+Home", "Shift+End"], "top / bottom"),
        fixed(&["Shift+wheel"], "scroll (also in programs that use the mouse)"),
        HintOwned::new(Vec::<String>::new(), "Clipboard"),
        fixed(&["Ctrl+Shift+C", "Ctrl+Ins"], "copy the selection"),
        fixed(&["Ctrl+Shift+J"], "copy as one line"),
        fixed(&["Ctrl+Shift+V", "Shift+Ins"], "paste"),
        fixed(&["Shift+Right-click"], "copy as one line, or paste"),
        HintOwned::new(Vec::<String>::new(), "Links"),
        fixed(&["Ctrl+click"], "open a web address; show a file or folder in the panel"),
    ]);
    tip
}

/// `switch_hints` as one line of text (`Ctrl+Shift+Up/Down: switch \u{b7} Ctrl+Shift+T: new`).
#[cfg(test)]
fn switch_tip(prev: Option<String>, next: Option<String>, new: Option<String>) -> String {
    let part = |h: HintOwned| if h.keys.is_empty() { h.action } else { format!("{}: {}", h.keys.join(" / "), h.action) };
    switch_hints(prev, next, new).into_iter().map(part).collect::<Vec<_>>().join(" \u{b7} ")
}

/// The folder a shell's default prompt shows, from the text of the line up
/// to the cursor: `PS C:\Users>` (PowerShell) or `C:\Users>` (cmd).
/// PowerShell doesn't change its process's current folder on `cd`, so this
/// is how its folder is known.
fn parse_prompt(line: &str) -> Option<PathBuf> {
    let s = line.trim_end().strip_suffix('>')?.trim_end_matches('>');
    let s = s.strip_prefix("PS ").unwrap_or(s).trim();
    // PowerShell shows UNC folders with the provider's name.
    let s = s.strip_prefix(r"Microsoft.PowerShell.Core\FileSystem::").unwrap_or(s);
    let b = s.as_bytes();
    let drive = b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'\\';
    let unc = s.len() > 2 && s.starts_with(r"\\");
    (drive || unc).then(|| PathBuf::from(s))
}

/// `parse_prompt` of the cursor's line (with the lines it wrapped from).
fn prompt_dir(term: &Term<Proxy>) -> Option<PathBuf> {
    use alacritty_terminal::index::{Column as Col, Line};
    let grid = term.grid();
    let cols = grid.columns();
    let text = |line: Line, end: usize| -> String {
        let row = &grid[line];
        (0..end.min(cols))
            .map(|c| &row[Col(c)])
            .filter(|cell| !cell.flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER))
            .map(|cell| cell.c)
            .collect()
    };
    let cursor = grid.cursor.point;
    let mut line = cursor.line;
    let mut s = text(line, cursor.column.0);
    for _ in 0..8 {
        let prev: Line = line - 1;
        if prev < grid.topmost_line() || cols == 0 || !grid[prev][Col(cols - 1)].flags.contains(Flags::WRAPLINE) {
            break;
        }
        s.insert_str(0, &text(prev, cols));
        line = prev;
    }
    parse_prompt(&s)
}

/// Looks at every terminal's shell once per `POLL` (off the UI thread): the
/// folder it is in and the program it runs, sent as `TermMsg::Info` when
/// they change. Restarts when the set of terminals changes; none while no
/// terminal runs.
impl App {
    /// Ticks of the blink cycle while the focused terminal's cursor blinks
    /// (`terminal_cursor_blink`, and the program didn't ask for a steady one).
    pub(super) fn blink_ticks(&self) -> Option<Subscription<Message>> {
        let id = self.keys_term()?;
        if !self.term_area_focused() {
            return None;
        }
        let frame = &self.term(id)?.frame;
        if !(self.config.terminal_cursor_blink && frame.cursor_blinks && frame.cursor.is_some()) {
            return None;
        }
        Some(Subscription::run_with("terminal-blink", |_| {
            iced::stream::channel(1, |mut output: iced::futures::channel::mpsc::Sender<Message>| async move {
                std::thread::spawn(move || loop {
                    std::thread::sleep(BLINK);
                    if let Err(e) = output.try_send(Message::Term(TermMsg::Blink)) {
                        if e.is_disconnected() {
                            return;
                        }
                    }
                });
                std::future::pending::<()>().await
            })
        }))
    }
}

pub(super) fn poll_info(terms: &[TermSession]) -> Option<Subscription<Message>> {
    let shells: Vec<Polled> =
        terms.iter().filter_map(|t| Some((t.id, t.pid?, t.term.clone(), t.dir.clone()))).collect();
    if shells.is_empty() {
        return None;
    }
    let key: Vec<(u64, u32)> = shells.iter().map(|s| (s.0, s.1)).collect();
    Some(Subscription::run_with(Keyed { key: ("terminal-info", key), value: shells }, |keyed| {
        let shells = keyed.value.clone();
        iced::stream::channel(8, move |output| async move {
            std::thread::spawn(move || poll(shells, output));
            std::future::pending::<()>().await
        })
    }))
}

/// Data for `Subscription::run_with` whose identity is only `key`: `value`
/// (what the stream needs, e.g. `Arc`s) isn't hashed, like the stream of the
/// old `run_with_id(key, stream)`.
struct Keyed<K, V> {
    key: K,
    value: V,
}

impl<K: std::hash::Hash, V> std::hash::Hash for Keyed<K, V> {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.key.hash(state);
    }
}

/// A polled shell: terminal id, process id, its grid, last known folder.
type Polled = (u64, u32, Arc<FairMutex<Term<Proxy>>>, PathBuf);

fn poll(shells: Vec<Polled>, mut output: iced::futures::channel::mpsc::Sender<Message>) {
    // Per shell: the process's own current folder seen last (a change means
    // the shell changed it: cmd's `cd`), and what was sent last.
    let mut seen: Vec<(Option<PathBuf>, ShellInfo)> = shells
        .iter()
        .map(|(_, pid, _, dir)| (rc_platform::process_cwd(*pid), ShellInfo { dir: Some(dir.clone()), program: None }))
        .collect();
    loop {
        for ((id, pid, term, _), (peb, sent)) in shells.iter().zip(seen.iter_mut()) {
            let program = rc_platform::foreground_child(*pid);
            let mut dir = sent.dir.clone();
            let now = rc_platform::process_cwd(*pid);
            if now.is_some() && now != *peb {
                dir.clone_from(&now);
                *peb = now;
            }
            // At the prompt (nothing running), what it shows wins.
            if program.is_none() {
                let shown = prompt_dir(&term.lock());
                if let Some(shown) = shown.filter(|d| d.is_dir()) {
                    dir = Some(shown);
                }
            }
            let info = ShellInfo { dir, program };
            if info != *sent && output.try_send(Message::Term(TermMsg::Info(*id, info.clone()))).is_ok() {
                *sent = info;
            }
        }
        if output.is_closed() {
            return;
        }
        std::thread::sleep(POLL);
    }
}


impl App {
    pub(super) const TERM_KEYS: &'static [(&'static str, &'static str)] = &[
        ("Backquote, the key left of 1 (cm_DropTerminal)", "Slides the terminal down over the panels, or up again (it keeps running); from the whole window, the same terminal in the drop-down. Bound by its place, so it works on every keyboard layout; Shift+it still types its character. Drag the drop-down's bottom edge to set its height; a click in the panels under it gives them the keys, a click in it gives them back. While it is up, the status line has a numbered badge per terminal, coloured when one finished a command (green) or waits for input (amber)"),
        ("F9 (cm_InternalTerminal)", "The terminal in the whole window"),
        ("Ctrl+Shift+F9 (cm_ToggleTerminal)", "Back to the panels from the whole window; the terminal keeps running (F9 shows it again)"),
        ("Ctrl+Shift+Down/Up (cm_NextTerminal, cm_PrevTerminal)", "Next/previous terminal tab; from the panels, the drop-down"),
        ("Ctrl+Tab, Ctrl+Shift+Tab (cm_NextTab, cm_PrevTab)", "Next/previous terminal tab (in the panels they switch panel tabs)"),
        ("Ctrl+Shift+T (cm_NewTerminal)", "Another terminal in the active panel's folder (the + of the tabs)"),
        ("Ctrl+Shift+W (cm_CloseTerminal)", "End the focused terminal and close it (middle-click or x on its tab closes the tab with all its split panes)"),
        ("Ctrl+Shift+E, Ctrl+Shift+O (cm_SplitTerminalRight, cm_SplitTerminalDown)", "Split: another shell to the right of / below the focused one, in its folder; drag the line between panes to resize"),
        ("Alt+Shift+arrows (cm_FocusTerminalLeft/Right/Up/Down)", "Move the keyboard focus to the split pane in that direction (or click a pane)"),
        ("Ctrl+Alt+Shift+arrows (cm_MoveTerminalLeft/Right/Up/Down)", "Rearrange split panes: the focused pane swaps places with the one in that direction, or, with none there, moves to that edge (side by side becomes stacked and back)"),
        ("Ctrl+Shift+Z (cm_ZoomTerminalPane)", "Show the focused split pane alone, or all panes again"),
        ("Ctrl++ / Ctrl+- or Ctrl+wheel, Ctrl+0 (cm_TerminalZoomIn, cm_TerminalZoomOut, cm_TerminalZoomReset)", "Bigger / smaller text in this terminal, or back to the terminal_font_size setting (new terminals start at the last zoom, also after a restart; the font is the terminal_font setting)"),
        ("F10 (cm_Configuration)", "Settings; closing them comes back to the terminal (F10 doesn't reach programs in the terminal; bind cm_Configuration to another key in [keys] if one needs it)"),
        ("cm_TerminalFolderToPanel (no key by default)", "Active panel goes to the terminal's current folder and the panels are shown"),
        ("Ctrl+Shift+Enter (cm_SendFolderToTerminal)", "This terminal goes to the folder selected in the active panel; from the panels it goes to the last used terminal"),
        ("Ctrl+Shift+F", "Find text in the scrollback: typing finds the newest match, Enter / Up the next older one, Shift+Enter / Down the next newer one (wraps around); the match is selected (Ctrl+Shift+C copies it). Case-insensitive unless the text has capitals; Esc closes"),
        ("Ctrl+Shift+C or Ctrl+Insert", "Copy the selected text (select with the mouse: drag, double-click a word, triple-click a line)"),
        ("Ctrl+Shift+J", "Copy the selected text as one line: line breaks and the indentation after them removed (paths, URLs, commands a program wrapped)"),
        ("Right-click", "Copies the selection and clears it; with no selection pastes the clipboard (also in programs that track the mouse)"),
        ("Shift+Right-click", "Copies the selection as one line (like Ctrl+Shift+J) and clears it; with no selection pastes"),
        ("Ctrl+Shift+V or Shift+Insert", "Paste the clipboard (bracketed when the program asks for it); a picture is sent as Alt+V, which attaches it in Claude Code; right-click too"),
        ("Mouse wheel, Shift+PgUp/PgDn, Shift+Home/End", "Scroll the history (programs that use the mouse get wheel events, other full-screen programs arrow keys); typing jumps back to the bottom"),
        ("Mouse in programs that use it", "Programs that track the mouse (Claude Code, vim with mouse=a, htop, ...) get the clicks (except right-click), drags and wheel instead; hold Shift to select, or scroll the history with Shift+wheel as usual"),
        ("Every other key", "Goes to the shell (Esc, Tab, Ctrl+C, arrows, F1-F12, ...)"),
        ("exit", "Ends the shell and closes the terminal"),
    ];

    fn term(&self, id: u64) -> Option<&TermSession> {
        self.terms.iter().find(|t| t.id == id)
    }

    fn term_mut(&mut self, id: u64) -> Option<&mut TermSession> {
        self.terms.iter_mut().find(|t| t.id == id)
    }

    /// Redraws the shown terminals with the current colours (hidden ones
    /// rebuild when shown).
    pub(super) fn refresh_terms(&mut self) {
        for t in &mut self.terms {
            if t.visible.load(Ordering::Acquire) {
                t.refresh();
            }
        }
    }

    /// The grid metrics of the terminal font at `zoom` steps from
    /// `terminal_font_size`, measured on first use of that size.
    fn term_metrics_at(&self, zoom: i32) -> Metrics {
        let size = zoomed_size(self.config.terminal_font_size(), zoom);
        let mut cache = self.term_metrics.borrow_mut();
        if let Some(&(_, m)) = cache.iter().find(|(s, _)| *s == size) {
            return m;
        }
        let m = Metrics::new(font_named(&self.config.terminal_font), size as f32);
        cache.push((size, m));
        m
    }

    /// Terminal `id`'s grid metrics (at its own zoom).
    pub(super) fn term_metrics(&self, id: u64) -> Metrics {
        self.term_metrics_at(self.term(id).map_or(self.term_zoom, |t| t.zoom))
    }

    /// `TerminalZoomIn/Out/Reset`: one font size step bigger or smaller
    /// (`step`), or back to `terminal_font_size` (`None`), in terminal `id`
    /// (the one with the keys when `None`). New terminals start at the zoom
    /// set last. The grid gets its new size on the next frame (like after a
    /// window resize) and resizes its shell.
    pub(super) fn zoom_term(&mut self, id: Option<u64>, step: Option<i32>) -> Task<Message> {
        let Some(id) = id.or_else(|| self.keys_term()) else {
            self.info("Zooming works in the built-in terminal (F9)");
            return Task::none();
        };
        let base = self.config.terminal_font_size();
        if let Some(t) = self.term_mut(id) {
            t.zoom = zoom_after(base, t.zoom, step);
            self.term_zoom = t.zoom;
        }
        Task::none()
    }

    /// The window width the panels share.
    pub(super) fn area_width(&self) -> f32 {
        self.ws.window_width
    }

    /// F9: shows the terminal used last in the whole window (the drop-down's
    /// if it is down), starting one in the active panel's folder if none is
    /// running (`NewTerminal` always starts another).
    pub(super) fn open_term(&mut self) -> Task<Message> {
        self.leave_edits();
        let last = self
            .shown_term()
            .or(self.term_last)
            .filter(|&id| self.term(id).is_some())
            .or(self.terms.first().map(|t| t.id));
        match last {
            Some(id) => {
                self.show_term(id);
                Task::none()
            }
            None => {
                let task = self.new_term();
                // A new one shows in the drop-down from the panels: move it up.
                if let Some(id) = self.shown_term() {
                    self.show_term(id);
                }
                task
            }
        }
    }

    /// Starts a shell in the active panel's folder and shows it.
    pub(super) fn new_term(&mut self) -> Task<Message> {
        self.leave_edits();
        self.refresh_config();
        let dir = self.panel(self.ws.active).path.clone();
        if vfs::in_archive(&dir) {
            let place = if remote::is_remote(&dir) {
                "on a server"
            } else if rc_core::mtp::is_mtp(&dir) {
                "on a phone"
            } else {
                "inside an archive"
            };
            self.error(format!("The built-in terminal only opens in local folders, not {place}"));
            return Task::none();
        }
        if !dir.is_dir() {
            self.error(format!("Can't open a terminal in {}: not a folder", dir.display()));
            return Task::none();
        }
        let shell = self.config.builtin_shell();
        self.start_term(&dir, &shell);
        Task::none()
    }

    /// `SplitTerminalRight/Down`: another shell beside or below the focused
    /// terminal, in its folder, in the same tab.
    pub(super) fn split_term(&mut self, axis: pane_grid::Axis) -> Task<Message> {
        let Some(id) = self.keys_term() else {
            self.info("Splitting works in the built-in terminal (F9)");
            return Task::none();
        };
        self.refresh_config();
        let Some(dir) = self.term(id).map(|t| t.dir.clone()) else { return Task::none() };
        if !dir.is_dir() {
            self.error(format!("Can't open a terminal in {}: not a folder", dir.display()));
            return Task::none();
        }
        let shell = self.config.builtin_shell();
        self.spawn_term(&dir, &shell, Some(axis));
        Task::none()
    }

    /// Starts `shell` in `dir` as a new terminal (a new tab) and
    /// shows it; its id, or `None` (with an error) if it didn't start.
    fn start_term(&mut self, dir: &Path, shell: &str) -> Option<u64> {
        self.spawn_term(dir, shell, None)
    }

    /// `start_term`; with `split`, in a new pane split off the focused one.
    fn spawn_term(&mut self, dir: &Path, shell: &str, split: Option<pane_grid::Axis>) -> Option<u64> {
        let id = self.next_term_id;
        self.next_term_id += 1;
        // The grid widget reports the size it really gets on the next frame.
        let m = self.term_metrics_at(self.term_zoom);
        let (cols, lines) = m.grid_size(self.term_area());
        match TermSession::spawn(id, shell, dir, &m, cols, lines) {
            Ok(mut session) => {
                session.zoom = self.term_zoom;
                self.terms.push(session);
                let tab = self.shown_tab();
                let added = split.zip(tab).and_then(|(axis, tab)| {
                    let t = &mut self.term_tabs[tab];
                    t.panes.restore();
                    let (pane, _) = t.panes.split(axis, t.focus, id)?;
                    t.focus = pane;
                    Some(())
                });
                match added {
                    // Same entry: `show_term` only makes the entry's terminals visible when it changes.
                    Some(()) => {
                        if let Some(t) = self.term_mut(id) {
                            t.set_visible(true);
                        }
                    }
                    None => self.term_tabs.push(TermTab::new(id)),
                }
                self.show_in_place(id);
                Some(id)
            }
            Err(e) => {
                self.error(format!("Can't start the shell \"{shell}\": {e}"));
                None
            }
        }
    }

    /// Enter on a script (setting `run_scripts_in_terminal`) or the context
    /// menu's "Run in terminal": a new terminal in the script's folder,
    /// which types the line that runs it once the shell's prompt is up and
    /// stays open afterwards. Only for local files.
    pub(super) fn run_script(&mut self, path: &Path) -> Task<Message> {
        self.leave_edits();
        self.refresh_config();
        let Some((kind, dir, name)) = self.script_parts(path) else { return Task::none() };
        let (shell, line) = script_run(&self.config.builtin_shell(), kind, &dir, &name);
        let Some(id) = self.start_term(&dir, &shell) else { return Task::none() };
        if let Some(t) = self.term_mut(id) {
            t.pending = Some(line);
        }
        delayed(SCRIPT_WAIT, Message::Term(TermMsg::SendPending(id)))
    }

    /// A user command with `terminal = true`: a new terminal in `dir` that
    /// types `line` once the shell's prompt is up (like `run_script`).
    pub(super) fn run_line_in_term(&mut self, dir: &Path, line: String) -> Task<Message> {
        self.leave_edits();
        self.refresh_config();
        let shell = self.config.builtin_shell();
        let Some(id) = self.start_term(dir, &shell) else { return Task::none() };
        if let Some(t) = self.term_mut(id) {
            t.pending = Some(line);
        }
        delayed(SCRIPT_WAIT, Message::Term(TermMsg::SendPending(id)))
    }

    /// The context menu's "Run in external terminal": a new console window
    /// in the script's folder that runs it and stays open.
    pub(super) fn run_script_external(&mut self, path: &Path) {
        let Some((kind, dir, name)) = self.script_parts(path) else { return };
        let (program, args) = external_script_command(kind, &dir, &name);
        match rc_platform::spawn_console(program, &args, &dir) {
            Ok(()) => self.success(format!("Running {name} in a new console window")),
            Err(e) => self.error(format!("Can't start {program}: {e}")),
        }
    }

    /// Kind, folder and file name of a local script (else an error).
    fn script_parts(&mut self, path: &Path) -> Option<(Script, PathBuf, String)> {
        if vfs::is_virtual(path) {
            self.error("Scripts only run from local folders: copy it to one first (F5)");
            return None;
        }
        let parts = script_kind(path).zip(path.parent().filter(|d| d.is_dir())).zip(path.file_name());
        match parts {
            Some(((kind, dir), name)) => Some((kind, dir.to_owned(), name.to_string_lossy().into_owned())),
            None => {
                self.error(format!("Not a script that can run in a terminal: {}", path.display()));
                None
            }
        }
    }

    /// The tab holding terminal `id`.
    fn tab_of(&self, id: u64) -> Option<usize> {
        self.term_tabs.iter().position(|t| t.pane(id).is_some())
    }

    /// The tab shown (in the whole window or the drop-down).
    fn shown_tab(&self) -> Option<usize> {
        self.shown_term().and_then(|id| self.tab_of(id))
    }

    /// The focused terminal of each tab, in tab order.
    fn tab_order(&self) -> Vec<u64> {
        self.term_tabs.iter().map(TermTab::focused).collect()
    }

    /// The terminal that has the focus (it gets the keys and the window has
    /// the focus), if any.
    pub(super) fn focused_term(&self) -> Option<u64> {
        self.keys_term().filter(|_| self.term_area_focused())
    }

    /// Reports the focus to every terminal whose program asked for reports
    /// (`report_focus`); after `focused_term` changed.
    pub(super) fn sync_term_focus(&mut self) {
        let focused = self.focused_term();
        for t in &mut self.terms {
            t.report_focus(focused == Some(t.id));
        }
    }

    /// The terminals on screen (the cues are for the others): not while
    /// another tool covers the drop-down, nor while it slides up.
    fn drawn_terms(&self) -> Vec<u64> {
        let looking = match self.ws.screen {
            _ if self.term_win.is_some() => true,
            Some(Screen::Term(_)) => true,
            None => !self.drop_closing(),
            _ => false,
        };
        self.shown_tab().filter(|_| looking).map(|t| self.term_tabs[t].drawn()).unwrap_or_default()
    }

    /// Makes the terminals of the shown tab visible (their frames are kept
    /// up to date) and the others not; the drawn ones are looked at.
    pub(super) fn sync_term_visible(&mut self) {
        let tab = self.shown_tab();
        let ids = tab.map(|t| self.term_tabs[t].ids()).unwrap_or_default();
        let drawn = self.drawn_terms();
        for t in &mut self.terms {
            let on = ids.contains(&t.id);
            if on != t.is_visible() {
                t.set_visible(on);
            }
            if drawn.contains(&t.id) {
                t.attention = None;
            }
        }
        self.sync_term_focus();
    }

    /// Shows or hides the terminals of entry `tab`; shown ones are looked at.
    fn set_tab_visible(&mut self, tab: usize, on: bool) {
        let Some(t) = self.term_tabs.get(tab) else { return };
        let (ids, drawn) = (t.ids(), t.drawn());
        for id in ids {
            if let Some(t) = self.term_mut(id) {
                t.set_visible(on);
                if on && drawn.contains(&id) {
                    t.attention = None;
                }
            }
        }
    }

    /// Focuses terminal `id` in its tab and makes it the one used last.
    fn focus_term(&mut self, id: u64) -> bool {
        let Some(tab) = self.tab_of(id) else { return false };
        let t = &mut self.term_tabs[tab];
        if let Some(pane) = t.pane(id) {
            t.focus = pane;
        }
        if let Some(t) = self.term_mut(id) {
            t.attention = None;
        }
        self.term_last = Some(id);
        true
    }

    /// Shows the tab holding terminal `id` in the whole window, with `id`
    /// focused (the drop-down goes up at once).
    pub(super) fn show_term(&mut self, id: u64) {
        if self.term_win.is_some() {
            self.show_detached(id);
            return;
        }
        if !self.focus_term(id) {
            return;
        }
        self.ws.term_drop = None;
        self.ws.term_slide = None;
        self.ws.term_drop_keys = false;
        self.ws.screen = Some(Screen::Term(id));
        self.sync_term_visible();
    }

    /// Shows terminal `id` where terminals show now: in the whole window
    /// while it shows one (or another tool), else in the drop-down.
    pub(super) fn show_in_place(&mut self, id: u64) {
        match self.ws.screen {
            _ if self.term_win.is_some() => self.show_detached(id),
            None => self.show_drop(id, true),
            _ => self.show_term(id),
        }
    }

    /// `FocusTerminalLeft/Right/Up/Down`: the split pane next to the focused
    /// one gets the keys (a zoomed pane is shown with the others again).
    pub(super) fn focus_term_pane(&mut self, direction: pane_grid::Direction) {
        let Some(tab) = self.shown_tab() else { return };
        let t = &mut self.term_tabs[tab];
        let Some(next) = t.panes.adjacent(t.focus, direction) else { return };
        let Some(&id) = t.panes.get(next) else { return };
        if t.panes.maximized().is_some() {
            t.panes.restore();
            self.set_tab_visible(tab, true);
        }
        self.show_in_place(id);
    }

    /// `MoveTerminalLeft/Right/Up/Down`: see `TermTab::move_focused` (a
    /// zoomed pane is shown with the others again).
    pub(super) fn move_term_pane(&mut self, direction: pane_grid::Direction) {
        let Some(tab) = self.shown_tab() else { return };
        let t = &mut self.term_tabs[tab];
        if t.panes.len() < 2 {
            return;
        }
        if t.panes.maximized().is_some() {
            t.panes.restore();
            self.set_tab_visible(tab, true);
        }
        // The focused terminal keeps the keys; pane sizes follow when drawn.
        self.term_tabs[tab].move_focused(direction);
    }

    /// `ZoomTerminalPane`: the focused pane alone, or all panes again.
    pub(super) fn zoom_term_pane(&mut self) {
        let Some(tab) = self.shown_tab() else { return };
        let t = &mut self.term_tabs[tab];
        if t.panes.maximized().is_some() {
            t.panes.restore();
            // The other panes' frames weren't kept up to date meanwhile.
            self.set_tab_visible(tab, true);
        } else if t.panes.len() > 1 {
            t.panes.maximize(t.focus);
        }
    }

    /// The window got the focus: the terminals on screen are looked at again.
    pub(super) fn term_looked_at(&mut self) {
        for id in self.drawn_terms() {
            if let Some(t) = self.term_mut(id) {
                t.attention = None;
            }
        }
    }

    /// `ToggleTerminal`: the panels from the whole-window terminal, else
    /// like F9.
    pub(super) fn toggle_term(&mut self) -> Task<Message> {
        // Detached: between the two windows.
        if self.term_win.as_ref().is_some_and(|w| w.focused) {
            return self.focus_main();
        }
        if self.ws.screen.term().is_some() {
            self.hide_term();
            return Task::none();
        }
        self.open_term()
    }

    /// Back to the panels from the whole-window terminal; it keeps running.
    pub(super) fn hide_term(&mut self) {
        if self.ws.screen.term().is_some() {
            self.ws.screen = None;
        }
        self.sync_term_visible();
    }

    /// Back to the panels from wherever the terminal shows.
    fn hide_any_term(&mut self) {
        match self.ws.screen {
            Some(Screen::Term(_)) => self.hide_term(),
            None => self.hide_drop(),
            _ => {}
        }
    }

    /// Ctrl+Tab / Ctrl+Shift+Tab in a terminal: the next/previous tab,
    /// around (nothing with fewer than two tabs).
    fn cycle_among_terms(&mut self, delta: isize) {
        let Some(current) = self.shown_term() else { return };
        if let Some(id) = next_terminal(&self.tab_order(), current, delta) {
            self.show_in_place(id);
        }
    }

    /// `NextTerminal` / `PrevTerminal`: the next/previous tab where
    /// terminals show; from the panels, the drop-down with the one used last.
    pub(super) fn cycle_term(&mut self, delta: isize) {
        if self.term_tabs.is_empty() || !matches!(self.ws.screen, None | Some(Screen::Term(_))) {
            return;
        }
        self.leave_edits();
        if self.shown_term().is_some() && !self.drop_closing() {
            self.cycle_among_terms(delta);
            return;
        }
        let last = self.term_last.filter(|&id| self.term(id).is_some()).or(self.terms.first().map(|t| t.id));
        if let Some(id) = last {
            self.show_drop(id, true);
        }
    }

    /// `CloseTerminal`: ends the focused terminal (its split pane closes).
    pub(super) fn close_shown_term(&mut self) {
        if let Some(id) = self.keys_term() {
            self.request_close_terms(vec![id]);
        }
    }

    /// A tab's x or middle-click: ends every terminal of the tab holding `id`.
    fn request_close_tab(&mut self, id: u64) {
        if let Some(tab) = self.tab_of(id) {
            let ids = self.term_tabs[tab].ids();
            self.request_close_terms(ids);
        }
    }

    /// Closes terminals `ids`, asking first when a program runs in one (not
    /// for the idle shell).
    fn request_close_terms(&mut self, ids: Vec<u64>) {
        let running: Vec<String> = ids
            .iter()
            .filter_map(|&id| self.term(id))
            .filter(|t| close_needs_confirm(t.program.as_deref()))
            .filter_map(|t| t.program.clone())
            .collect();
        if running.is_empty() {
            self.close_term_now(&ids);
        } else {
            self.ws.dialog_focus = None;
            self.ws.dialog = Some(Dialog::CloseTerm { ids, program: running.join(", ") });
        }
    }

    /// The window is closing (or Quit): asks first while terminals run.
    pub(super) fn request_quit(&mut self) -> Task<Message> {
        let asking = matches!(self.ws.dialog, Some(Dialog::QuitTerms));
        if quit_question(self.terms.len()).is_some() && !asking {
            self.ws.dialog_focus = None;
            self.ws.dialog = Some(Dialog::QuitTerms);
            return Task::none();
        }
        self.quit()
    }

    /// `TerminalFolderToPanel`: the active panel goes to the folder of the
    /// shown (or last used) terminal; back to the panels.
    pub(super) fn term_folder_to_panel(&mut self) -> Task<Message> {
        let id = self.shown_term().or(self.term_last);
        let Some(dir) = id.and_then(|id| self.term(id)).map(|t| t.dir.clone()) else {
            self.info("No built-in terminal is open");
            return Task::none();
        };
        self.hide_any_term();
        let side = self.ws.active;
        self.start_nav_to(side, Nav::to(dir), true)
    }

    /// Ctrl+click on a link in a terminal: a web address opens in the
    /// browser, a folder in the active panel, a file is selected in its
    /// folder's panel; a file with a line opens in the editor at that line
    /// when the editor takes one (`editor::launch_at_line`). Nothing is run.
    fn open_term_link(&mut self, target: LinkTarget) -> Task<Message> {
        let path = match target {
            LinkTarget::Url(url) => {
                match rc_platform::open_url(&url) {
                    Ok(()) => self.info(format!("Opened {url}")),
                    Err(e) => self.error(format!("Can't open {url}: {e}")),
                }
                return Task::none();
            }
            LinkTarget::Path { path, line: Some(line) } if path.is_file() => {
                self.refresh_config();
                let name = path.file_name().map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned());
                match crate::editor::launch_at_line(&self.config.editor, &path, line) {
                    Some(Ok(_)) => {
                        self.info(format!("Editing {name} at line {line}"));
                        return Task::none();
                    }
                    Some(Err(e)) => {
                        self.error(format!("Can't start the editor: {e}"));
                        return Task::none();
                    }
                    // The editor takes no line: select the file instead.
                    None => path,
                }
            }
            LinkTarget::Path { path, .. } => path,
        };
        self.hide_term();
        self.start_nav_to(self.ws.active, Nav::to(path), true)
    }

    /// `SendFolderToTerminal`: types `cd <folder>` into the focused terminal
    /// (from the panels: the one used last), or starts one there when none
    /// runs. The folder is the one under the cursor, else the panel's.
    pub(super) fn send_folder_to_terminal(&mut self) -> Task<Message> {
        let dir = {
            let panel = self.panel(self.ws.active);
            match panel.current().filter(|entry| entry.is_dir()) {
                Some(entry) => entry.path.clone(),
                None => panel.path.clone(),
            }
        };
        if vfs::in_archive(&dir) {
            let place = if remote::is_remote(&dir) {
                "on a server"
            } else if rc_core::mtp::is_mtp(&dir) {
                "on a phone"
            } else {
                "inside an archive"
            };
            self.error(format!("The built-in terminal only opens in local folders, not {place}"));
            return Task::none();
        }
        if !dir.is_dir() {
            self.error(format!("Can't change to {}: not a folder", dir.display()));
            return Task::none();
        }
        let target = self.shown_term().or_else(|| self.term_last.filter(|&id| self.term(id).is_some()));
        let Some(id) = target else {
            self.refresh_config();
            let shell = self.config.builtin_shell();
            self.start_term(&dir, &shell);
            return Task::none();
        };
        let (family, refusal) = {
            let Some(t) = self.term(id) else { return Task::none() };
            let refusal = if let Some(program) = &t.program {
                Some(format!(
                    "Can't change the terminal's folder while {program} runs; end it, or open a new terminal here (Ctrl+Shift+T)"
                ))
            } else if t.alt_screen() {
                Some("Can't change the terminal's folder while a full-screen program runs; end it first".to_owned())
            } else if t.pending.is_some() {
                Some("Can't change the terminal's folder while a line for it is still waiting to be typed".to_owned())
            } else {
                None
            };
            (t.family, refusal)
        };
        if let Some(text) = refusal {
            self.error(text);
            return Task::none();
        }
        let line = cd_line(family, &dir);
        if let Some(t) = self.term_mut(id) {
            t.write(format!("{line}\r").into_bytes());
            t.dir = dir.clone();
        }
        self.info(format!("cd {}", dir.display()));
        Task::none()
    }

    /// Files dropped on a shown terminal: their paths go to the focused pane
    /// as a paste, like other terminals do (programs like Claude Code take
    /// dropped images and files this way).
    pub(super) fn term_drop(&mut self, sources: &[PathBuf]) {
        let Some(id) = self.shown_term() else { return };
        if let Some(t) = self.term(id) {
            t.paste(&drop_text(sources));
        }
    }

    /// The text of the quit question (for the dialog).
    pub(super) fn quit_text(&self) -> String {
        quit_question(self.terms.len()).unwrap_or_else(|| "Quit?".to_owned())
    }

    /// The dialog's OK: ends terminals `ids` (those that still exist).
    pub(super) fn close_term_now(&mut self, ids: &[u64]) {
        for &id in ids {
            if self.term(id).is_some() {
                self.close_term(id);
            }
        }
    }

    /// Ends terminal `id` (dropping it stops its shell). Its pane closes and
    /// a neighbouring pane gets the focus; when it was the tab's last
    /// terminal the tab goes, and if it was shown the tab before it is
    /// shown (the next one for the first), or the panels when none is left.
    fn close_term(&mut self, id: u64) {
        let tab = self.tab_of(id);
        let was_shown = self.shown_term() == Some(id);
        let tab_shown = tab.is_some() && self.shown_tab() == tab;
        self.terms.retain(|t| t.id != id);
        let Some(tab) = tab else { return };
        let t = &mut self.term_tabs[tab];
        if t.panes.len() > 1 {
            if let Some((_, sibling)) = t.pane(id).and_then(|pane| t.panes.close(pane)) {
                if t.panes.get(t.focus).is_none() {
                    t.focus = sibling;
                }
            }
            let next = t.focused();
            if self.term_last == Some(id) {
                self.term_last = Some(next);
            }
            if was_shown {
                self.show_shown_again(next);
            }
            return;
        }
        // Its only terminal: the tab goes.
        let fallback = fallback_after_close(&self.tab_order(), id);
        self.term_tabs.remove(tab);
        if self.term_last == Some(id) {
            self.term_last = fallback;
        }
        if tab_shown {
            match fallback {
                Some(next) => self.show_shown_again(next),
                None => {
                    if self.ws.screen.term().is_some() {
                        self.ws.screen = None;
                    }
                    self.ws.term_drop = None;
                    self.ws.term_slide = None;
                    self.ws.term_drop_keys = false;
                    self.sync_term_visible();
                }
            }
        }
    }

    /// Shows `id` where the closed terminal was shown (whole window or drop-down).
    fn show_shown_again(&mut self, id: u64) {
        if self.ws.screen.term().is_some() || self.term_win.is_some() {
            self.show_term(id);
        } else if self.ws.term_drop.is_some() {
            self.show_drop(id, false);
        }
    }

    /// Ends every terminal (at quit): no shell is left running.
    pub(super) fn close_terms(&mut self) {
        if self.ws.screen.term().is_some() {
            self.ws.screen = None;
        }
        self.ws.term_drop = None;
        self.ws.term_slide = None;
        // Ask all to stop first, so they wind down together.
        for t in &self.terms {
            let _ = t.chan.send(Msg::Shutdown);
        }
        self.terms.clear();
        self.term_tabs.clear();
    }

    pub(super) fn term_update(&mut self, msg: TermMsg) -> Task<Message> {
        let drawn = self.drawn_terms();
        let has_focus = self.focused_term();
        // Whether a cue for terminal `id` is wanted (the user doesn't look at it).
        let focused = self.term_area_focused();
        let cue = |id: u64| wants_cue(drawn.contains(&id), focused);
        // Flash the taskbar button (a new cue while the window isn't focused).
        let flash_on = self.config.terminal_bell_flash;
        let mut flash = false;
        match msg {
            TermMsg::Show(Some(id)) => {
                self.leave_edits();
                self.show_in_place(id);
            }
            TermMsg::Show(None) if self.term_win.is_some() => return self.focus_main(),
            TermMsg::Show(None) => self.hide_any_term(),
            TermMsg::Detach => return self.toggle_detach(),
            TermMsg::WindowDrop => return self.window_drop(),
            TermMsg::WindowPlaced(place) => {
                if place.is_some() {
                    self.term_win_place = place;
                }
            }
            TermMsg::New => return self.new_term(),
            TermMsg::Full(true) => {
                if let Some(id) = self.shown_term() {
                    self.show_term(id);
                }
            }
            TermMsg::Full(false) => return self.toggle_drop(),
            TermMsg::DropFocus(on) => self.drop_focus(on),
            TermMsg::DropEdge => self.ws.term_drop_drag = true,
            TermMsg::SlideTick => self.slide_tick(),
            TermMsg::Close(id) => self.request_close_tab(id),
            TermMsg::PaneResize(pane_grid::ResizeEvent { split, ratio }) => {
                if let Some(tab) = self.shown_tab() {
                    self.term_tabs[tab].panes.resize(split, ratio);
                }
            }
            TermMsg::Mouse(id, mouse) => {
                // A press in another split pane gives it the keys.
                if matches!(mouse, Mouse::Down { .. }) && self.keys_term() != Some(id) {
                    self.show_in_place(id);
                }
                let Some(t) = self.term_mut(id) else { return Task::none() };
                match t.mouse(mouse) {
                    MouseOutcome::None => {}
                    MouseOutcome::Copy(text) => return iced::clipboard::write(text),
                    MouseOutcome::Paste => {
                        return iced::clipboard::read().map(move |text| Message::Term(TermMsg::Paste(id, text)));
                    }
                }
            }
            TermMsg::ScrollTo(id, top) => {
                if let Some(t) = self.term_mut(id) {
                    let history = t.frame.history;
                    let offset = history.saturating_sub(top.round().max(0.0) as usize);
                    let delta = offset as i32 - t.frame.offset as i32;
                    if delta != 0 {
                        t.scroll(Scroll::Delta(delta));
                    }
                }
            }
            TermMsg::Paste(id, text) => {
                let Some(t) = self.term(id) else { return Task::none() };
                match text.filter(|t| !t.is_empty()) {
                    Some(text) => t.paste(&text),
                    // A picture and no text: send Alt+V, Claude Code's
                    // (Windows) key for attaching the clipboard image.
                    None if rc_platform::clipboard_has_image() => t.write(IMAGE_PASTE.to_vec()),
                    None => {}
                }
            }
            TermMsg::SendPending(id) => {
                if let Some(t) = self.term_mut(id) {
                    t.send_pending();
                }
            }
            TermMsg::Info(id, info) => {
                let cue = cue(id);
                if let Some(t) = self.term_mut(id) {
                    if let Some(dir) = info.dir {
                        t.dir = dir;
                    }
                    if let Some(a) = t.activity.program(info.program.is_some(), Instant::now()).filter(|_| cue) {
                        flash = t.cue(a, focused, flash_on);
                    }
                    t.program = info.program;
                }
            }
            TermMsg::FindInput(id, text) => {
                if let Some(t) = self.term_mut(id) {
                    if let Some(find) = &mut t.find {
                        find.text = text;
                    }
                    t.find(None);
                }
            }
            TermMsg::OpenLink(target) => return self.open_term_link(target),
            TermMsg::Zoom(id, step) => return self.zoom_term(Some(id), Some(step)),
            TermMsg::Blink => {
                let typing = self.term_blink.input.elapsed() < BLINK;
                self.term_blink.off = !self.term_blink.off && !typing;
            }
            TermMsg::IdleCheck(id) => {
                let cue = cue(id);
                let Some(t) = self.term_mut(id) else { return Task::none() };
                match t.activity.check(Instant::now()) {
                    Check::Stop => {}
                    Check::Again(wait) => return delayed(wait, Message::Term(TermMsg::IdleCheck(id))),
                    Check::Idle => {
                        if term_debug() {
                            eprintln!("{:8.3} [term {id}] title steady: waiting", debug_secs());
                        }
                        if cue {
                            flash = t.cue(Attention::Waiting, focused, flash_on);
                        }
                    }
                }
            }
            // Not while the drop-down slides or its edge is dragged (the
            // shell would redraw on every frame): the grid asks again after.
            TermMsg::Resize(..) if self.ws.term_slide.is_some() || self.ws.term_drop_drag => {}
            TermMsg::Resize(id, cols, lines) => {
                let m = self.term_metrics(id);
                if let Some(t) = self.term_mut(id) {
                    t.resize(&m, cols, lines);
                    t.refresh();
                }
            }
            TermMsg::Event(id, event) => {
                let cue = cue(id);
                let m = self.term_metrics(id);
                let Some(t) = self.term_mut(id) else { return Task::none() };
                match event {
                    // (A late one for a terminal just hidden is dropped: showing
                    // it rebuilds the frame anyway.)
                    TermEvent::Wakeup => {
                        // A script waits for the shell's prompt.
                        if t.pending.is_some() && prompt_dir(&t.term.lock()).is_some() {
                            t.send_pending();
                        }
                        if drawn.contains(&id) {
                            t.refresh();
                        }
                        // The program may just have asked for focus reports.
                        t.report_focus(has_focus == Some(id));
                    }
                    TermEvent::Title(title) => {
                        if term_debug() {
                            eprintln!("{:8.3} [term {id}] title {title:?}", debug_secs());
                        }
                        let check = t.activity.title(&title, Instant::now());
                        t.osc_title = meaningful_title(&title).then_some(title);
                        match check {
                            TitleCue::Check(wait) => return delayed(wait, Message::Term(TermMsg::IdleCheck(id))),
                            TitleCue::Waiting => {
                                if term_debug() {
                                    eprintln!("{:8.3} [term {id}] title says: waiting", debug_secs());
                                }
                                if cue {
                                    flash = t.cue(Attention::Waiting, focused, flash_on);
                                }
                            }
                            TitleCue::Nothing => {}
                        }
                    }
                    TermEvent::ResetTitle => {
                        if term_debug() {
                            eprintln!("{:8.3} [term {id}] title reset", debug_secs());
                        }
                        t.osc_title = None;
                        if let TitleCue::Check(wait) = t.activity.title("", Instant::now()) {
                            return delayed(wait, Message::Term(TermMsg::IdleCheck(id)));
                        }
                    }
                    TermEvent::Bell => {
                        if term_debug() {
                            eprintln!("{:8.3} [term {id}] bell", debug_secs());
                        }
                        if cue {
                            flash = t.cue(Attention::Waiting, focused, flash_on);
                        }
                    }
                    // Answers to queries (cursor position, device attributes...):
                    // a program waits for them.
                    TermEvent::PtyWrite(text) => {
                        let _ = t.chan.send(Msg::Input(text.into_bytes().into()));
                    }
                    TermEvent::ColorRequest(index, format) => {
                        let pal = Palette::from_theme();
                        let color = t.term.lock().colors()[index].unwrap_or_else(|| to_rgb(pal.color(index)));
                        let _ = t.chan.send(Msg::Input(format(color).into_bytes().into()));
                    }
                    TermEvent::TextAreaSizeRequest(format) => {
                        let size = {
                            let term = t.term.lock();
                            m.window_size(term.columns(), term.screen_lines())
                        };
                        let _ = t.chan.send(Msg::Input(format(size).into_bytes().into()));
                    }
                    TermEvent::ClipboardStore(_, text) => return iced::clipboard::write(text),
                    TermEvent::ChildExit(status) => t.exit_code = status.code(),
                    TermEvent::Exit => {
                        let code = t.exit_code;
                        self.close_term(id);
                        match code {
                            Some(0) | None => self.info("The terminal's shell has exited"),
                            Some(code) => self.info(format!("The terminal's shell has exited (exit code {code})")),
                        }
                    }
                    // Pasting the clipboard on a program's request is left out
                    // on purpose; the rest needs nothing here.
                    TermEvent::ClipboardLoad(..)
                    | TermEvent::MouseCursorDirty
                    | TermEvent::CursorBlinkingChange => {}
                }
            }
        }
        if flash {
            return iced::window::run(self.term_area_window(), |h| rc_platform::flash_taskbar(super::native_handle(h)))
                .discard();
        }
        Task::none()
    }

    /// Every key goes to the shell except the keys of the terminal commands
    /// (back to the panels, next/previous entry, new, close): what the keymap
    /// binds them to.
    pub(super) fn term_key(
        &mut self,
        key: &keyboard::Key,
        mods: keyboard::Modifiers,
        text: Option<&str>,
    ) -> Task<Message> {
        let Some(id) = self.keys_term() else { return Task::none() };
        // The cursor shows while typing.
        self.term_blink = Blink::default();
        let reserved = [
            Command::ToggleTerminal,
            Command::InternalTerminal,
            Command::DropTerminal,
            Command::NewTerminal,
            Command::NextTerminal,
            Command::PrevTerminal,
            Command::CloseTerminal,
            Command::TerminalFolderToPanel,
            Command::SendFolderToTerminal,
            Command::SplitTerminalRight,
            Command::SplitTerminalDown,
            Command::FocusTerminalLeft,
            Command::FocusTerminalRight,
            Command::FocusTerminalUp,
            Command::FocusTerminalDown,
            Command::MoveTerminalLeft,
            Command::MoveTerminalRight,
            Command::MoveTerminalUp,
            Command::MoveTerminalDown,
            Command::ZoomTerminalPane,
            Command::TerminalZoomIn,
            Command::TerminalZoomOut,
            Command::TerminalZoomReset,
            Command::DetachTerminal,
            Command::NextTab,
            Command::PrevTab,
            // Settings (F10); closing them comes back here.
            Command::Configuration,
        ];
        if let Some(cmd) = self.keymap.command(key, mods).filter(|c| reserved.contains(c)) {
            match cmd {
                // Panel tabs in the panels, terminals here.
                Command::NextTab => self.cycle_among_terms(1),
                Command::PrevTab => self.cycle_among_terms(-1),
                _ => return self.run(cmd),
            }
            return Task::none();
        }
        let Some(t) = self.term(id) else { return Task::none() };
        let named = match key {
            keyboard::Key::Named(n) => Some(*n),
            _ => None,
        };
        let letter = |l: &str| matches!(key, keyboard::Key::Character(c) if c.eq_ignore_ascii_case(l));
        let (ctrl, alt, shift) = (mods.control(), mods.alt(), mods.shift());
        if ctrl && shift && !alt && letter("f") {
            if let Some(t) = self.term_mut(id) {
                t.find.get_or_insert_with(Find::default);
            }
            return Task::batch([iced::widget::operation::focus(find_input_id()), iced::widget::operation::select_all(find_input_id())]);
        }
        if t.find.is_some() {
            let step = match named {
                Some(Named::Escape) => {
                    if let Some(t) = self.term_mut(id) {
                        t.find = None;
                    }
                    return Task::none();
                }
                Some(Named::Enter) => Some(!shift),
                Some(Named::F3) => Some(!shift),
                Some(Named::ArrowUp) => Some(true),
                Some(Named::ArrowDown) => Some(false),
                _ => None,
            };
            if let Some(older) = step {
                if let Some(t) = self.term_mut(id) {
                    t.find(Some(older));
                }
                return Task::none();
            }
            let Some(t) = self.term(id) else { return Task::none() };
            let copy = (ctrl && shift && !alt && letter("c")) || (ctrl && !shift && !alt && named == Some(Named::Insert));
            if copy {
                return t.selected_text(false).map_or_else(Task::none, iced::clipboard::write);
            }
            // The rest is the find box's (typing) or nobody's.
            return Task::none();
        }
        // Keys the terminal keeps for itself (TERM_KEYS): copy, paste, scrolling.
        let copy = (ctrl && shift && !alt && letter("c")) || (ctrl && !shift && !alt && named == Some(Named::Insert));
        let copy_one_line = ctrl && shift && !alt && letter("j");
        if copy || copy_one_line {
            return match t.selected_text(copy_one_line) {
                Some(text) => iced::clipboard::write(text),
                None => Task::none(),
            };
        }
        if (ctrl && shift && !alt && letter("v")) || (shift && !ctrl && !alt && named == Some(Named::Insert)) {
            return iced::clipboard::read().map(move |text| Message::Term(TermMsg::Paste(id, text)));
        }
        if shift && !ctrl && !alt && !t.alt_screen() {
            let scroll = match named {
                Some(Named::PageUp) => Some(Scroll::PageUp),
                Some(Named::PageDown) => Some(Scroll::PageDown),
                Some(Named::Home) => Some(Scroll::Top),
                Some(Named::End) => Some(Scroll::Bottom),
                _ => None,
            };
            if let Some(scroll) = scroll {
                if let Some(t) = self.term_mut(id) {
                    t.scroll(scroll);
                }
                return Task::none();
            }
        }
        let Some(t) = self.term(id) else { return Task::none() };
        if let Some(bytes) = key_bytes(key, mods, text, t.app_cursor()) {
            t.write(bytes);
        }
        Task::none()
    }

    /// The whole-window terminal: the tabs and terminal `id`'s tab.
    pub(super) fn term_view(&self, id: u64) -> Element<'_, Message> {
        column![self.term_tabs_view(true), self.term_body(id)].into()
    }

    /// The panes of the tab holding terminal `id` (focused), its find bar.
    fn term_body(&self, id: u64) -> Element<'_, Message> {
        let colors = theme::c();
        let Some(t) = self.term(id) else { return sized_space(Length::Fill, Length::Fill).into() };
        let Some(tab) = self.tab_of(id).map(|i| &self.term_tabs[i]) else {
            return sized_space(Length::Fill, Length::Fill).into();
        };
        let bindings = self.keymap.bindings();
        let back = keymap::Keymap::keys_for(&bindings, Command::ToggleTerminal).first().map(|k| k.to_string());
        // The terminal area's width, less the footer's padding and spacing.
        let total = self.term_area().width - 20.0 - 12.0;
        // The keys are in the tabs' "(?)"; a footer only points out a missing way back.
        let footer = back.is_none().then(|| {
            row![
                hspace(Length::Fill),
                text("Bind cm_ToggleTerminal to a key to get back to the panels")
                    .size(12)
                    .color(colors.muted)
                    .wrapping(Wrapping::None),
            ]
            .padding([2, 10])
            .align_y(iced::Alignment::Center)
            .height(Length::Fixed(FOOTER_H))
        });
        let split = tab.panes.len() > 1;
        let focus = tab.focus;
        let panes = pane_grid(&tab.panes, move |pane, &tid, zoomed| {
            // Split: a frame around each pane, in the accent colour for the focused one.
            let frame = (split && !zoomed).then_some(pane == focus);
            pane_grid::Content::new(self.term_pane(tid, pane == focus, frame))
        })
        .spacing(PANE_GAP)
        .on_resize(PANE_GRAB, |e| Message::Term(TermMsg::PaneResize(e)));
        let mut body = column![panes];
        if let Some(find) = &t.find {
            let status: Element<'_, Message> = if find.missing {
                text("not found").size(12).color(colors.error).into()
            } else {
                theme::key_hints_row::<Message>(
                    &[
                        HintOwned::new(["Enter"], "older"),
                        HintOwned::new(["Shift+Enter"], "newer"),
                        HintOwned::new(["Esc"], "close"),
                    ],
                    total - 320.0,
                )
            };
            body = body.push(
                container(
                    row![
                        text("Find:").size(13),
                        text_input("text in the scrollback", &find.text)
                            .id(find_input_id())
                            .on_input(move |s| Message::Term(TermMsg::FindInput(id, s)))
                            .padding(4)
                            .size(13)
                            .width(Length::Fixed(260.0))
                            .style(theme::input),
                        status,
                    ]
                    .spacing(8)
                    .align_y(iced::Alignment::Center),
                )
                .padding([3, 10])
                .width(Length::Fill)
                .style(filled(colors.header)),
            );
        }
        container(body.push(footer))
            .width(Length::Fill)
            .height(Length::Fill)
            .style(filled(t.frame.bg))
            .into()
    }

    /// Terminal `id`'s grid and scrollbar in its pane; `focus`: it gets the
    /// keys; `frame`: drawn framed (split panes), in the accent colour if `true`.
    fn term_pane(&self, id: u64, focus: bool, frame: Option<bool>) -> Element<'_, Message> {
        let Some(t) = self.term(id) else { return sized_space(Length::Fill, Length::Fill).into() };
        // An unfocused pane draws its cursor hollow, like an unfocused window.
        let focused = self.term_area_focused() && focus;
        let cursor_off = self.term_blink.off && focused && t.frame.cursor_blinks && self.config.terminal_cursor_blink;
        let grid = Element::new(Grid { id, frame: &t.frame, focused, cursor_off, metrics: self.term_metrics(id) });
        // The bar's position is the history line at the top of the view.
        let (history, offset, lines) = (t.frame.history, t.frame.offset, t.frame.lines);
        let grid = crate::scrollbar::attach(
            grid,
            history.saturating_sub(offset) as f32,
            lines as f32,
            (history + lines) as f32,
            move |top| Message::Term(TermMsg::ScrollTo(id, top)),
        );
        let c = theme::c();
        let bg = t.frame.bg;
        let border = match frame {
            Some(true) => c.accent,
            Some(false) => c.border,
            None => Color::TRANSPARENT,
        };
        container(grid)
            .width(Length::Fill)
            .height(Length::Fill)
            .padding(if frame.is_some() { 1 } else { 0 })
            .style(move |_| container::Style {
                background: Some(Background::Color(bg)),
                border: iced::Border { color: border, width: 1.0, radius: 0.0.into() },
                ..container::Style::default()
            })
            .into()
    }
}

/// Entry `index` of `count` moved by `delta`, around.
fn cycle(index: usize, count: usize, delta: isize) -> usize {
    (index as isize + delta).rem_euclid(count.max(1) as isize) as usize
}

/// The terminal after (`delta` 1) or before (-1) `current` in `order`, around;
/// `None` when there is no other terminal.
fn next_terminal(order: &[u64], current: u64, delta: isize) -> Option<u64> {
    if order.len() < 2 {
        return None;
    }
    let pos = order.iter().position(|&id| id == current)?;
    Some(order[cycle(pos, order.len(), delta)])
}

/// The terminal to show when `closed` of `order` ends: the one before it,
/// the next one when it was the first, `None` when it was the only one.
fn fallback_after_close(order: &[u64], closed: u64) -> Option<u64> {
    let pos = order.iter().position(|&id| id == closed)?;
    match pos.checked_sub(1) {
        Some(i) => Some(order[i]),
        None => order.get(1).copied(),
    }
}

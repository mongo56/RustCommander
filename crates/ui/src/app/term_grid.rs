//! The terminal's drawing: `Palette` and colour helpers, `Frame`, `Run`,
//! `Cursor`, the selection helpers, the `Grid` widget and its `GridState`.
//!
//! A child module of `term.rs` (its private parts are used here).

use super::*;


/// The colours a terminal draws with: 16 ANSI colours (light or dark set,
/// picked by the theme's background), and the theme's text and background.
#[derive(Debug, Clone, Copy)]
pub(super) struct Palette {
    pub(super) ansi: [Color; 16],
    pub(super) fg: Color,
    pub(super) bg: Color,
    pub(super) cursor: Color,
    /// Bold text in one of the 8 normal colours uses the bright one
    /// (`terminal_bold_is_bright`).
    pub(super) bold_bright: bool,
}

/// `terminal_bold_is_bright` from `config.toml` (`set_bold_bright`).
static BOLD_BRIGHT: AtomicBool = AtomicBool::new(false);

/// Sets `terminal_bold_is_bright`; shown terminals redraw with `App::refresh_terms`.
pub(in super::super) fn set_bold_bright(on: bool) {
    BOLD_BRIGHT.store(on, Ordering::Relaxed);
}

/// What bold text in `color` is drawn with when bold is bright: the 8 normal
/// ANSI colours (named or indexed 0-7) become their bright variants.
pub(super) fn bold_color(color: AnsiColor) -> AnsiColor {
    match color {
        AnsiColor::Named(n) if (NamedColor::Black as usize..=NamedColor::White as usize).contains(&(n as usize)) => {
            AnsiColor::Named(n.to_bright())
        }
        AnsiColor::Indexed(i) if i < 8 => AnsiColor::Indexed(i + 8),
        c => c,
    }
}

use theme::{TERM_DARK_ANSI as DARK_ANSI, TERM_LIGHT_ANSI as LIGHT_ANSI};

pub(super) fn hex(v: u32) -> Color {
    Color::from_rgb8((v >> 16) as u8, (v >> 8) as u8, v as u8)
}

fn luminance(c: Color) -> f32 {
    0.2126 * c.r + 0.7152 * c.g + 0.0722 * c.b
}

/// `a` moved towards `b` by `t` (0..1).
fn mix(a: Color, b: Color, t: f32) -> Color {
    Color { r: a.r + (b.r - a.r) * t, g: a.g + (b.g - a.g) * t, b: a.b + (b.b - a.b) * t, a: 1.0 }
}

fn from_rgb(c: Rgb) -> Color {
    Color::from_rgb8(c.r, c.g, c.b)
}

pub(super) fn to_rgb(c: Color) -> Rgb {
    let [r, g, b, _] = c.into_rgba8();
    Rgb { r, g, b }
}

impl Palette {
    pub(super) fn new(bg: Color, fg: Color) -> Palette {
        let set = if luminance(bg) > 0.5 { LIGHT_ANSI } else { DARK_ANSI };
        Palette { ansi: set.map(hex), fg, bg, cursor: fg, bold_bright: false }
    }

    pub(super) fn from_theme() -> Palette {
        Palette { bold_bright: BOLD_BRIGHT.load(Ordering::Relaxed), ..Palette::theme_base().with(&theme::term()) }
    }

    /// The theme's colours without `[terminal_colors]`: its text, file list
    /// background and ANSI set (`Preset::ansi`).
    fn theme_base() -> Palette {
        let c = theme::c();
        Palette { ansi: theme::term_ansi().map(hex), ..Palette::new(c.panel, c.text) }
    }

    /// With the `[terminal_colors]` overrides: a background override that
    /// turns dark into light (or back) brings the generic set for it, then
    /// single colours replace its entries.
    pub(super) fn with(self, o: &theme::TermColors) -> Palette {
        let fg = o[16].unwrap_or(self.fg);
        let bg = o[17].unwrap_or(self.bg);
        let flipped = (luminance(bg) > 0.5) != (luminance(self.bg) > 0.5);
        let mut pal = if flipped { Palette::new(bg, fg) } else { Palette { bg, fg, ..self } };
        for (slot, color) in pal.ansi.iter_mut().zip(o) {
            if let Some(color) = color {
                *slot = *color;
            }
        }
        pal.cursor = o[18].unwrap_or(fg);
        pal
    }

    /// Colour `index` (0-255 the indexed colours, 256 and up `NamedColor`s)
    /// without the terminal's overrides.
    pub(super) fn color(&self, index: usize) -> Color {
        const CUBE: [u8; 6] = [0, 95, 135, 175, 215, 255];
        let dim = |c: Color| mix(c, self.bg, 0.35);
        match index {
            0..=15 => self.ansi[index],
            16..=231 => {
                let i = index - 16;
                Color::from_rgb8(CUBE[i / 36], CUBE[i / 6 % 6], CUBE[i % 6])
            }
            232..=255 => {
                let v = 8 + 10 * (index - 232) as u8;
                Color::from_rgb8(v, v, v)
            }
            _ => match index {
                i if i == NamedColor::Background as usize => self.bg,
                i if i == NamedColor::Cursor as usize => self.cursor,
                i if i == NamedColor::DimForeground as usize => dim(self.fg),
                i if (NamedColor::DimBlack as usize..=NamedColor::DimWhite as usize).contains(&i) => {
                    dim(self.ansi[i - NamedColor::DimBlack as usize])
                }
                // Foreground, BrightForeground.
                _ => self.fg,
            },
        }
    }

    /// `color` with the terminal's overrides (OSC 4/10/11) applied.
    pub(super) fn resolve(&self, color: AnsiColor, overrides: &TermColors) -> Color {
        let index = match color {
            AnsiColor::Spec(rgb) => return from_rgb(rgb),
            AnsiColor::Named(n) => n as usize,
            AnsiColor::Indexed(i) => i as usize,
        };
        overrides[index].map_or_else(|| self.color(index), from_rgb)
    }
}

/// Colour `j` of `theme::TERM_NAMES` the built-in terminal draws with now;
/// `default`: what it would be without its own `[terminal_colors]` entry.
pub(in super::super) fn term_color(j: usize, default: bool) -> Color {
    let mut o = theme::term();
    if default {
        o[j] = None;
    }
    let pal = Palette::theme_base().with(&o);
    match j {
        0..=15 => pal.ansi[j],
        16 => pal.fg,
        17 => pal.bg,
        _ => pal.cursor,
    }
}

/// What the grid widget draws, built from the terminal under its lock
/// (the lock is not held while drawing). Coordinates are in cells.
#[derive(Debug, Default)]
pub(super) struct Frame {
    cols: usize,
    pub(super) lines: usize,
    pub(super) bg: Color,
    /// Cell backgrounds that differ from `bg`: (line, column, cells, colour).
    pub(super) fills: Vec<(u16, u16, u16, Color)>,
    pub(super) runs: Vec<Run>,
    /// Block elements and box drawing lines, drawn as shapes rather than
    /// text (`term_glyphs`): (line, column, character, colour).
    pub(super) shapes: Vec<(u16, u16, char, Color)>,
    pub(super) cursor: Option<Cursor>,
    /// Selected cells: (line, column, cells), drawn over the text.
    selection: Vec<(u16, u16, u16)>,
    /// Lines of history, and how many the view is scrolled back.
    pub(super) history: usize,
    pub(super) offset: usize,
    /// The program asked for every mouse move (1003): the grid reports
    /// moves with no button down too (`Mouse::Hover`).
    hover: bool,
    /// The cursor blinks: the default, unless the program asked for a
    /// steady one (DECSCUSR, DECRST 12).
    pub(super) cursor_blinks: bool,
    /// OSC 8 links and the addresses and paths in the text (`term_links`).
    pub(super) links: Vec<Link>,
}

/// How a run is underlined.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Underline {
    Single,
    Double,
    Curly,
    Dotted,
    Dashed,
}

impl Underline {
    fn of(flags: Flags) -> Option<Underline> {
        if flags.contains(Flags::UNDERCURL) {
            Some(Underline::Curly)
        } else if flags.contains(Flags::DOTTED_UNDERLINE) {
            Some(Underline::Dotted)
        } else if flags.contains(Flags::DASHED_UNDERLINE) {
            Some(Underline::Dashed)
        } else if flags.contains(Flags::DOUBLE_UNDERLINE) {
            Some(Underline::Double)
        } else if flags.contains(Flags::UNDERLINE) {
            Some(Underline::Single)
        } else {
            None
        }
    }
}

/// The rectangles of an underline across x0..x1 (whole pixels) of a cell row
/// of height `ch` starting at `y`, `t` thick. Patterns are phased from `ox`
/// (the left edge of column 0), so neighbouring runs continue them.
pub(super) fn underline_rects(kind: Underline, x0: f32, x1: f32, ox: f32, y: f32, ch: f32, t: f32) -> Vec<Rectangle> {
    // A rectangle `t` high whose top edge is `up` above the cell's bottom.
    let rect = |x: f32, w: f32, up: f32| Rectangle { x, y: y + ch - up, width: w, height: t };
    let mut out = Vec::new();
    match kind {
        Underline::Single => out.push(rect(x0, x1 - x0, 2.0 * t)),
        Underline::Double => {
            out.push(rect(x0, x1 - x0, 4.0 * t));
            out.push(rect(x0, x1 - x0, 2.0 * t));
        }
        Underline::Dotted | Underline::Dashed | Underline::Curly => {
            // One piece per `t` of width; the pattern repeats every 2 (dots),
            // 4 (dashes: 2 on, 2 off, and the wave) pieces.
            let mut x = x0;
            while x < x1 {
                let i = ((x - ox) / t).floor() as i64;
                let w = t.min(x1 - x);
                match kind {
                    Underline::Dotted if i.rem_euclid(2) == 0 => out.push(rect(x, w, 2.0 * t)),
                    Underline::Dashed if i.rem_euclid(4) < 2 => out.push(rect(x, w, 2.0 * t)),
                    Underline::Curly => {
                        let lift = [0.0, 1.0, 2.0, 1.0][i.rem_euclid(4) as usize];
                        out.push(rect(x, w, (2.0 + lift) * t));
                    }
                    _ => {}
                }
                x += t;
            }
        }
    }
    out
}

/// Text of one style on one line, starting at a cell.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Run {
    line: u16,
    pub(super) col: u16,
    /// Cells covered (wide characters take two).
    pub(super) cells: u16,
    pub(super) text: String,
    pub(super) color: Color,
    pub(super) bold: bool,
    pub(super) italic: bool,
    /// Style and colour of the underline (SGR 4, 21, 4:x and 58).
    pub(super) underline: Option<(Underline, Color)>,
    strike: bool,
    /// Needs full shaping (characters outside the simple ranges).
    pub(super) complex: bool,
}


#[derive(Debug, Clone)]
pub(super) struct Cursor {
    line: u16,
    col: u16,
    cells: u16,
    shape: CursorShape,
    color: Color,
    /// The character under a block cursor, drawn in the background colour.
    pub(super) text: Option<Run>,
}

/// Characters drawn in runs with the rest of their line: ones the monospace
/// font has at cell width (ASCII, Latin, Greek, Cyrillic, box drawing,
/// blocks). Others get a run of their own, placed at their cell, so a
/// fallback font's different width can't shift the rest of the line.
fn simple_char(c: char) -> bool {
    matches!(c as u32, 0x20..=0x7e | 0xa0..=0x24f | 0x370..=0x4ff | 0x2010..=0x2027 | 0x2500..=0x259f)
}

/// A line whose last cell is this goes on in the next one: alacritty marked
/// it wrapped, or it ends in a character (ConPTY often re-sends a soft-wrapped
/// line as a hard break, see `selection_text`), not box drawing.
fn wraps_on(flags: Flags, c: char) -> bool {
    flags.intersects(Flags::WRAPLINE | Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
        || (!flags.contains(Flags::HIDDEN) && !c.is_whitespace() && !matches!(c as u32, 0x2500..=0x259f))
}

/// The cells of the viewport inside `range`, a run per line.
/// The selected text, like `Term::selection_to_string`, but a line that ends
/// in a character in its last column is joined to the next one without a
/// line break: ConPTY often re-sends a soft-wrapped line as a hard break, so
/// alacritty never marks it wrapped (`Flags::WRAPLINE`). Box drawing at the
/// edge (rules across the window) still ends the line.
pub(super) fn selection_text<T>(term: &Term<T>) -> Option<String> {
    let selection = term.selection.as_ref()?;
    let text = term.selection_to_string()?;
    if selection.ty == SelectionType::Block {
        return Some(text);
    }
    let range = selection.to_range(term)?;
    let last = term.last_column();
    // The line ends `selection_to_string` turned into "\n", in order: every
    // selected line but the last that isn't marked wrapped.
    let mut join = (range.start.line.0..range.end.line.0).filter_map(|line| {
        let row = &term.grid()[Line(line)];
        let cell = &row[last];
        if cell.flags.contains(Flags::WRAPLINE) {
            return None;
        }
        let edge = cell.flags.contains(Flags::WIDE_CHAR_SPACER)
            || (!cell.c.is_whitespace() && !matches!(cell.c as u32, 0x2500..=0x259f));
        Some(edge)
    });
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if c == '\n' && join.next() == Some(true) {
            continue;
        }
        out.push(c);
    }
    Some(out)
}

/// Text as one line, for paths, URLs and commands a program wrapped itself
/// (with its own indentation): each line break goes, with the whitespace
/// around it.
pub(super) fn join_lines(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for (i, line) in text.lines().enumerate() {
        out.push_str(if i == 0 { line.trim_end() } else { line.trim() });
    }
    out.trim().to_owned()
}

pub(super) fn selection_cells(range: &SelectionRange, offset: usize, cols: usize, lines: usize) -> Vec<(u16, u16, u16)> {
    let mut cells = Vec::new();
    for view in 0..lines {
        let line = Line(view as i32 - offset as i32);
        if line < range.start.line || line > range.end.line {
            continue;
        }
        let (from, to) = if range.is_block {
            (range.start.column.0, range.end.column.0)
        } else {
            (
                if line == range.start.line { range.start.column.0 } else { 0 },
                if line == range.end.line { range.end.column.0 } else { cols.saturating_sub(1) },
            )
        };
        if to >= from {
            cells.push((view as u16, from as u16, (to - from + 1) as u16));
        }
    }
    cells
}

impl Frame {
    pub(super) fn build(term: &Term<Proxy>, pal: &Palette) -> Frame {
        let content = term.renderable_content();
        let offset = content.display_offset as i32;
        let overrides = content.colors;
        let mut frame = Frame {
            cols: term.columns(),
            lines: term.screen_lines(),
            bg: pal.resolve(AnsiColor::Named(NamedColor::Background), overrides),
            selection: content
                .selection
                .map(|r| selection_cells(&r, content.display_offset, term.columns(), term.screen_lines()))
                .unwrap_or_default(),
            history: term.history_size(),
            offset: content.display_offset,
            hover: term.mode().contains(TermMode::MOUSE_MOTION),
            cursor_blinks: term.cursor_style().blinking,
            ..Frame::default()
        };
        let cursor_point = content.cursor.point;
        let cursor_shape = content.cursor.shape;
        let mut cursor_cell = None;
        // The open run and the spaces seen after it (added once more text
        // of its style follows).
        let mut open: Option<Run> = None;
        let mut spaces = 0u16;
        let mut scan = Scan::new(frame.lines);
        let last_col = frame.cols.saturating_sub(1);
        for item in content.display_iter {
            let flags = item.flags;
            let line = (item.point.line.0 + offset) as u16;
            let col = item.point.column.0 as u16;
            if item.point.column.0 == last_col && wraps_on(flags, item.c) {
                scan.joins(line);
            }
            if flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER) {
                continue;
            }
            let cells = if flags.contains(Flags::WIDE_CHAR) { 2 } else { 1 };
            let bright = pal.bold_bright && flags.contains(Flags::BOLD) && !flags.contains(Flags::DIM);
            let mut fg = pal.resolve(if bright { bold_color(item.fg) } else { item.fg }, overrides);
            let mut bg = pal.resolve(item.bg, overrides);
            if flags.contains(Flags::INVERSE) {
                std::mem::swap(&mut fg, &mut bg);
            }
            if flags.contains(Flags::DIM) {
                fg = mix(fg, bg, 0.35);
            }
            if bg != frame.bg {
                match frame.fills.last_mut() {
                    Some((l, c, n, color)) if *l == line && *c + *n == col && *color == bg => *n += cells,
                    _ => frame.fills.push((line, col, cells, bg)),
                }
            }
            let blank = flags.contains(Flags::HIDDEN) || item.c == ' ' || item.c == '\t';
            let zerowidth = item.zerowidth().filter(|z| !z.is_empty());
            let hyperlink = item.hyperlink();
            let link = hyperlink.as_ref().map(|h| (h.id(), h.uri()));
            let extra = zerowidth.filter(|_| !blank).unwrap_or(&[]);
            scan.cell(line, col, cells, if blank { ' ' } else { item.c }, extra, link);
            let style = (
                fg,
                flags.contains(Flags::BOLD),
                flags.contains(Flags::ITALIC),
                Underline::of(flags).map(|u| {
                    let color = item.underline_color().map_or(fg, |c| pal.resolve(c, overrides));
                    (u, color)
                }),
                flags.contains(Flags::STRIKEOUT),
            );
            let new_run = |text: String, complex: bool| Run {
                line,
                col,
                cells,
                text,
                color: style.0,
                bold: style.1,
                italic: style.2,
                underline: style.3,
                strike: style.4,
                complex,
            };
            let glyph = || {
                let mut g = String::new();
                if !blank {
                    g.push(item.c);
                    g.extend(zerowidth.into_iter().flatten());
                }
                g
            };
            let simple = cells == 1 && zerowidth.is_none() && simple_char(item.c);
            if item.point == cursor_point {
                cursor_cell = Some(new_run(glyph(), !simple));
            }
            if !blank && simple && term_glyphs::drawn(item.c) {
                frame.shapes.push((line, col, item.c, fg));
                continue;
            }
            if blank {
                // A space: part of the open run if text of its style follows.
                if open.as_ref().is_some_and(|o| o.line == line) {
                    spaces += 1;
                }
                continue;
            }
            // Strings are only allocated per run, not per cell.
            if let Some(o) = &mut open {
                let same = o.line == line
                    && !o.complex
                    && simple
                    && o.col + o.cells + spaces == col
                    && (o.color, o.bold, o.italic, o.underline, o.strike) == style;
                if same {
                    o.text.extend(std::iter::repeat_n(' ', spaces as usize));
                    o.text.push(item.c);
                    o.cells += spaces + 1;
                    spaces = 0;
                    continue;
                }
            }
            frame.runs.extend(open.take());
            spaces = 0;
            open = Some(new_run(glyph(), !simple));
        }
        frame.runs.extend(open);
        frame.links = scan.finish();

        let in_view = cursor_point.line.0 + offset;
        if cursor_shape != CursorShape::Hidden && (0..frame.lines as i32).contains(&in_view) {
            let cell = cursor_cell;
            let color = pal.resolve(AnsiColor::Named(NamedColor::Cursor), overrides);
            let text = cell
                .as_ref()
                .filter(|r| !r.text.is_empty() && cursor_shape == CursorShape::Block)
                .map(|r| Run {
                    color: frame.bg,
                    underline: r.underline.map(|(u, _)| (u, frame.bg)),
                    ..r.clone()
                });
            frame.cursor = Some(Cursor {
                line: in_view as u16,
                col: cursor_point.column.0 as u16,
                cells: cell.map_or(1, |r| r.cells),
                shape: cursor_shape,
                color,
                text,
            });
        }
        frame
    }

    /// The link that covers cell (line, col) of the viewport.
    pub(super) fn link_at(&self, line: u16, col: u16) -> Option<&Link> {
        self.links.iter().find(|l| l.covers(line, col))
    }
}

/// Draws a `Frame` and reports the size that fits (`TermMsg::Resize`).
pub(super) struct Grid<'a> {
    pub(super) id: u64,
    pub(super) frame: &'a Frame,
    /// The window has focus (else the cursor is drawn hollow).
    pub(super) focused: bool,
    /// The cursor is left out (blinking, in its "off" half).
    pub(super) cursor_off: bool,
    pub(super) metrics: Metrics,
}

impl Grid<'_> {
    fn draw_run(&self, renderer: &mut iced::Renderer, run: &Run, origin: Point, clip: Rectangle) {
        let m = &self.metrics;
        let (cw, ch) = (m.cell_w, m.cell_h);
        let x = origin.x + run.col as f32 * cw;
        let y = origin.y + run.line as f32 * ch;
        let (font, synthetic_bold) = m.style_font(run.bold, run.italic);
        let text = || iced::advanced::Text {
            content: run.text.clone(),
            bounds: Size::new((run.cells + 1) as f32 * cw, ch),
            size: Pixels(m.size),
            line_height: LineHeight::Absolute(Pixels(ch)),
            font,
            align_x: iced::advanced::text::Alignment::Left,
            align_y: alignment::Vertical::Top,
            shaping: if run.complex { Shaping::Advanced } else { Shaping::Basic },
            wrapping: Wrapping::None,
        };
        renderer.fill_text(text(), Point::new(x, y), run.color, clip);
        if synthetic_bold {
            renderer.fill_text(text(), Point::new(x + BOLD_OFFSET, y), run.color, clip);
        }
        let width = run.cells as f32 * cw;
        if let Some((kind, color)) = run.underline {
            let cell = m.cell_rect(origin, run.line, run.col, run.cells);
            let t = m.line_thickness();
            for r in underline_rects(kind, cell.x, cell.x + cell.width, origin.x.round(), cell.y, ch, t) {
                fill(renderer, r, color);
            }
        }
        if run.strike {
            fill(renderer, Rectangle { x, y: y + (ch / 2.0).round(), width, height: 1.0 }, run.color);
        }
    }

    /// The link under the mouse while Ctrl is held (and no button is).
    fn hovered_link(&self, state: &GridState, cursor: mouse::Cursor, bounds: Rectangle) -> Option<&Link> {
        if !state.mods.control() || state.held.is_some() {
            return None;
        }
        let at = cursor.position_in(bounds)?;
        let (x, y) = (at.x - PAD, at.y - PAD);
        if x < 0.0 || y < 0.0 {
            return None;
        }
        let (col, line) = ((x / self.metrics.cell_w) as usize, (y / self.metrics.cell_h) as usize);
        if col >= self.frame.cols || line >= self.frame.lines {
            return None;
        }
        self.frame.link_at(line as u16, col as u16)
    }
}

pub(super) fn fill(renderer: &mut iced::Renderer, bounds: Rectangle, color: Color) {
    renderer.fill_quad(renderer::Quad { bounds, ..renderer::Quad::default() }, Background::Color(color));
}

/// Draws a block element or box drawing line (`term_glyphs::drawn`) in
/// `cell`, a `cell_rect`.
fn draw_shape(m: &Metrics, renderer: &mut iced::Renderer, cell: Rectangle, c: char, color: Color) {
    // Light lines: about the font's stroke.
    let t = (m.cell_w / 8.0).round().max(1.0);
    term_glyphs::pieces(c, cell, t, &mut |piece| match piece {
        Piece::Rect(r, alpha) => fill(renderer, r, Color { a: color.a * alpha, ..color }),
    });
}

/// Mouse state of the grid widget.
#[derive(Debug, Default)]
struct GridState {
    /// The button pressed in the grid and still down (its moves are drags).
    held: Option<Btn>,
    /// The last drag or hover position sent, to send changes only.
    last: Option<(u16, u16, bool)>,
    /// The last left press: when, where, and in a row how many.
    click: Option<(Instant, u16, u16, u8)>,
    /// Pixels of wheel movement not yet worth a line.
    wheel: f32,
    /// The keyboard modifiers held (Shift+click bypasses mouse reporting,
    /// Shift+right-click copies as one line).
    mods: keyboard::Modifiers,
}

/// Longest time between presses of a double or triple click.
const MULTI_CLICK: Duration = Duration::from_millis(500);

impl Widget<Message, Theme, iced::Renderer> for Grid<'_> {
    fn tag(&self) -> iced::advanced::widget::tree::Tag {
        iced::advanced::widget::tree::Tag::of::<GridState>()
    }

    fn state(&self) -> iced::advanced::widget::tree::State {
        iced::advanced::widget::tree::State::new(GridState::default())
    }

    fn size(&self) -> Size<Length> {
        Size::new(Length::Fill, Length::Fill)
    }

    fn layout(&mut self, _tree: &mut Tree, _renderer: &iced::Renderer, limits: &layout::Limits) -> layout::Node {
        layout::atomic(limits, Length::Fill, Length::Fill)
    }

    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _viewport: &Rectangle,
        _renderer: &iced::Renderer,
    ) -> mouse::Interaction {
        let bounds = layout.bounds();
        if self.hovered_link(tree.state.downcast_ref::<GridState>(), cursor, bounds).is_some() {
            mouse::Interaction::Pointer
        } else if cursor.is_over(bounds) {
            mouse::Interaction::Text
        } else {
            mouse::Interaction::None
        }
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _renderer: &iced::Renderer,
        _clipboard: &mut dyn Clipboard,
        shell: &mut IcedShell<'_, Message>,
        _viewport: &Rectangle,
    ) {
        // Checked before every frame, so a window resize resizes the grid.
        if let Event::Window(window::Event::RedrawRequested(_)) = event {
            if !self.metrics.fits_grid(layout.bounds().size()) {
                return;
            }
            let (cols, lines) = self.metrics.grid_size(layout.bounds().size());
            if (cols, lines) != (self.frame.cols, self.frame.lines) {
                shell.publish(Message::Term(TermMsg::Resize(self.id, cols, lines)));
            }
            return;
        }
        let state = tree.state.downcast_mut::<GridState>();
        if let Event::Keyboard(keyboard::Event::ModifiersChanged(mods)) = event {
            if mods.control() != state.mods.control() {
                // Ctrl shows or hides the link under the mouse.
                shell.request_redraw();
            }
            state.mods = *mods;
            return;
        }
        let bounds = layout.bounds();
        // The link under the mouse (drawn underlined while Ctrl is held) follows it.
        if let Event::Mouse(mouse::Event::CursorMoved { .. } | mouse::Event::CursorLeft | mouse::Event::CursorEntered) =
            event
        {
            if state.mods.control() {
                shell.request_redraw();
            }
        }
        // Ctrl+click on a link opens it; the program doesn't get the click.
        if let Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) = event {
            if let Some(link) = self.hovered_link(state, cursor, bounds) {
                shell.publish(Message::Term(TermMsg::OpenLink(link.target.clone())));
                shell.capture_event();
                return;
            }
        }
        let (cols, lines) = (self.frame.cols, self.frame.lines);
        let mods = state.mods;
        let m = self.metrics;
        let cell_at = |at: Point, cols: usize, lines: usize| m.cell_at(at, cols, lines);
        let mut send = |m: Mouse| shell.publish(Message::Term(TermMsg::Mouse(self.id, m)));
        let button = |b: mouse::Button| match b {
            mouse::Button::Left => Some(Btn::Left),
            mouse::Button::Middle => Some(Btn::Middle),
            mouse::Button::Right => Some(Btn::Right),
            _ => None,
        };
        let captured = match *event {
            Event::Mouse(mouse::Event::ButtonPressed(b)) => {
                let Some(b) = button(b) else { return };
                let Some(at) = cursor.position_in(bounds) else { return };
                // The rim belongs to the line between split panes (dragging it resizes them).
                let rim = PANE_GRAB / 2.0;
                if at.x < rim || at.y < rim || at.x > bounds.width - rim || at.y > bounds.height - rim {
                    return;
                }
                if state.held.is_some() {
                    // A second button while one is down: ignored.
                    shell.capture_event();
                    return;
                }
                let (line, col, right) = cell_at(at, cols, lines);
                let mut clicks = 1;
                if b == Btn::Left {
                    let now = Instant::now();
                    clicks = match state.click {
                        Some((when, l, c, n)) if (l, c) == (line, col) && now.duration_since(when) < MULTI_CLICK => {
                            n % 3 + 1
                        }
                        _ => 1,
                    };
                    state.click = Some((now, line, col, clicks));
                }
                state.held = Some(b);
                state.last = Some((line, col, right));
                send(Mouse::Down { button: b, line, col, right, clicks, mods });
                true
            }
            Event::Mouse(mouse::Event::CursorMoved { position }) if state.held.is_some() => {
                let at = Point::new(position.x - bounds.x, position.y - bounds.y);
                let (line, col, right) = cell_at(at, cols, lines);
                if state.last != Some((line, col, right)) {
                    state.last = Some((line, col, right));
                    send(Mouse::Drag { line, col, right, mods });
                }
                true
            }
            Event::Mouse(mouse::Event::CursorMoved { .. }) if self.frame.hover => {
                let Some(at) = cursor.position_in(bounds) else { return };
                let (line, col, _) = cell_at(at, cols, lines);
                if state.last != Some((line, col, false)) {
                    state.last = Some((line, col, false));
                    send(Mouse::Hover { line, col, mods });
                }
                false
            }
            Event::Mouse(mouse::Event::ButtonReleased(b)) if state.held.is_some() && button(b) == state.held => {
                let Some(b) = state.held.take() else { return };
                let at = cursor.position().map(|p| Point::new(p.x - bounds.x, p.y - bounds.y)).unwrap_or(Point::ORIGIN);
                let (line, col, _) = cell_at(at, cols, lines);
                send(Mouse::Up { button: b, line, col, mods });
                true
            }
            Event::Mouse(mouse::Event::WheelScrolled { delta }) if cursor.is_over(bounds) => {
                let amount = match delta {
                    mouse::ScrollDelta::Lines { y, .. } => (y * 3.0).round() as i32,
                    mouse::ScrollDelta::Pixels { y, .. } => {
                        state.wheel += y / m.cell_h;
                        let whole = state.wheel.trunc();
                        state.wheel -= whole;
                        whole as i32
                    }
                };
                // Ctrl+wheel zooms (like Windows Terminal), even when the
                // program tracks the mouse.
                if mods.control() && !mods.shift() && !mods.alt() {
                    if amount != 0 {
                        let step = match delta {
                            mouse::ScrollDelta::Lines { y, .. } => y.round() as i32,
                            mouse::ScrollDelta::Pixels { .. } => amount,
                        };
                        shell.publish(Message::Term(TermMsg::Zoom(self.id, step)));
                    }
                    shell.capture_event();
                    return;
                }
                if amount != 0 {
                    let at = cursor.position_in(bounds).unwrap_or(Point::ORIGIN);
                    let (line, col, _) = cell_at(at, cols, lines);
                    send(Mouse::Wheel { lines: amount, line, col, mods });
                }
                true
            }
            _ => false,
        };
        if captured {
            shell.capture_event();
        }
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut iced::Renderer,
        _theme: &Theme,
        _style: &renderer::Style,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _viewport: &Rectangle,
    ) {
        let bounds = layout.bounds();
        let f = self.frame;
        fill(renderer, bounds, f.bg);
        let origin = Point::new(bounds.x + PAD, bounds.y + PAD);
        let m = &self.metrics;
        let cell_rect = |line, col, cells| m.cell_rect(origin, line, col, cells);
        for &(line, col, cells, color) in &f.fills {
            fill(renderer, cell_rect(line, col, cells), color);
        }
        for run in &f.runs {
            self.draw_run(renderer, run, origin, bounds);
        }
        for &(line, col, c, color) in &f.shapes {
            draw_shape(m, renderer, cell_rect(line, col, 1), c, color);
        }
        if let Some(link) = self.hovered_link(tree.state.downcast_ref::<GridState>(), cursor, bounds) {
            let color = theme::c().accent;
            for &(line, col, cells) in &link.spans {
                let r = cell_rect(line, col, cells);
                fill(renderer, Rectangle { y: r.y + r.height - 2.0, height: 1.0, ..r }, color);
            }
        }
        if !f.selection.is_empty() {
            let color = Color { a: 0.4, ..theme::c().accent };
            for &(line, col, cells) in &f.selection {
                fill(renderer, cell_rect(line, col, cells), color);
            }
        }
        let Some(c) = f.cursor.as_ref().filter(|_| !self.cursor_off) else { return };
        let r = cell_rect(c.line, c.col, c.cells);
        match c.shape {
            CursorShape::Block if self.focused => {
                fill(renderer, r, c.color);
                if let Some(run) = &c.text {
                    let mut chars = run.text.chars();
                    match (chars.next(), chars.next()) {
                        (Some(ch), None) if !run.complex && term_glyphs::drawn(ch) => draw_shape(m, renderer, r, ch, run.color),
                        _ => self.draw_run(renderer, run, origin, bounds),
                    }
                }
            }
            CursorShape::Underline => fill(renderer, Rectangle { y: r.y + r.height - 2.0, height: 2.0, ..r }, c.color),
            CursorShape::Beam => fill(renderer, Rectangle { width: 2.0, ..r }, c.color),
            // Hollow: an unfocused window, or asked for.
            _ => renderer.fill_quad(
                renderer::Quad {
                    bounds: r,
                    border: iced::Border { color: c.color, width: 1.0, radius: 0.0.into() },
                    ..renderer::Quad::default()
                },
                Background::Color(Color::TRANSPARENT),
            ),
        }
    }
}

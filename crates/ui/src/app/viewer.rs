//! Built-in file viewer (F3, TC's Lister): text with optional word wrap,
//! hex dump, images. Fills the whole window while open; N/P step through
//! the files of the panel it was opened from.

use super::*;
use crate::theme::filled;
use iced::widget::text::{Span, Wrapping};
use iced::widget::operation;
use iced::widget::scrollable::{self, AbsoluteOffset, Direction, RelativeOffset};
use iced::{Point, Size};
use super::markdown;
use iced::widget::{center, column, container, lazy, mouse_area, responsive, rich_text, row, text, Column};
use iced::{Alignment, ContentFit, Element, Font, Length};
use rc_core::viewer::{self, Document, Hit, Mode, Part, Selection, COPY_LIMIT, HEX_WIDTH, WINDOW};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

pub(super) const LINE_H: f32 = 18.0;
const FONT_SIZE: f32 = 13.0;
/// Width of a monospace character at `FONT_SIZE`, measured once with the
/// font the system resolves `Font::MONOSPACE` to (Cascadia Mono, Consolas,
/// Courier New … differ), so columns and mouse positions match the text.
pub(super) fn char_w() -> f32 {
    use iced::advanced::text::Paragraph as _;
    static W: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
    *W.get_or_init(|| {
        const N: usize = 100;
        let sample = "0".repeat(N);
        let paragraph = iced::advanced::graphics::text::Paragraph::with_text(iced::advanced::Text {
            content: sample.as_str(),
            bounds: Size::INFINITE,
            size: iced::Pixels(FONT_SIZE),
            line_height: iced::widget::text::LineHeight::Absolute(iced::Pixels(LINE_H)),
            font: Font::MONOSPACE,
            align_x: iced::advanced::text::Alignment::Left,
            align_y: iced::alignment::Vertical::Top,
            shaping: iced::widget::text::Shaping::Basic,
            wrapping: Wrapping::None,
        });
        let w = paragraph.min_width() / N as f32;
        if w.is_finite() && w > 1.0 { w } else { 7.8 }
    })
}
/// Left padding of the text area.
const TEXT_PAD: f32 = 12.0;
/// Columns a wrapped line is laid out to at most.
const WRAP_MAX: usize = 20_000;
/// Header, footer and their padding around the text area.
const VIEWER_CHROME_H: f32 = 64.0;
const SEARCH_H: f32 = 40.0;
/// Columns Left/Right scroll by.
const H_STEP: usize = 4;
/// Images are scaled down to fit this many pixels per side (GPU texture limit).
const MAX_IMAGE_SIDE: u32 = 8192;
/// Zoom factor per +/- press, and the zoom range.
const ZOOM_STEP: f32 = 1.25;
const ZOOM_MIN: f32 = 0.05;
const ZOOM_MAX: f32 = 32.0;
/// Room the image scrollbars take at the view's right and bottom edges
/// (a press there doesn't start a pan).
const IMAGE_BAR: f32 = scrollbar::WIDTH + 2.0;
/// Longest prefix of a line measured when clamping horizontal scroll.
const MEASURE_MAX: usize = 100_000;

/// Which image `viewer_step_image` goes to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    Prev,
    Next,
    First,
    Last,
}

/// The file's extension names an image format (`load_sync` tries to decode it).
pub(super) fn is_image_name(path: &Path) -> bool {
    ::image::ImageFormat::from_path(path).is_ok()
}

/// Names of the viewer's widgets that tasks address (`Viewer::widget_id`).
const IMAGE_SCROLL: &str = "viewer-image";
const MARKDOWN_SCROLL: &str = "viewer-markdown";
const SEARCH_INPUT: &str = "viewer-search";

/// Pixels Up/Down scroll the rendered Markdown by.
const MD_STEP: f32 = 40.0;


/// A match found in a large file: the window holding it, the match in
/// that window, and whether the search wrapped around.
pub type Found = (Arc<Document>, Hit, bool);

/// The parsed Markdown file, if it is rendered.
pub type Rendered = Option<Arc<markdown::Doc>>;

/// What a file was loaded as.
#[derive(Debug, Clone)]
pub enum Loaded {
    Doc(Arc<Document>),
    Image { handle: image::Handle, width: u32, height: u32 },
}

#[derive(Debug, Clone)]
pub enum ViewerMsg {
    Loaded(u64, Result<Loaded, String>, Rendered),
    /// Search result in a large file: the window holding the match, the
    /// match, and whether the search wrapped around.
    Found(u64, Result<Option<Found>, String>, Arc<AtomicBool>),
    Wheel(f32),
    /// Viewer scrollbar: the row (whole file) or byte (large file) to show at the top.
    Seek(f32),
    /// The zoomed image was scrolled (offset in pixels).
    Panned(AbsoluteOffset),
    /// Pointer moved over (or left) the viewer body.
    Pointer(Option<Point>),
    /// Wheel anywhere while an image is shown (zooms when Ctrl is held).
    ZoomWheel(f32),
    Search(String),
    Find,
    /// The find box's "Match case" checkbox.
    ToggleCase,
    /// Left button pressed while the viewer shows a document (starts a selection over the body).
    Press,
    /// A link in rendered Markdown was clicked (its target).
    Link(String),
    /// The pointer entered / left a block (leaf) of rendered Markdown.
    MdEnter(usize),
    MdExit(usize),
    /// The left button went down on the text of rendered Markdown, at a
    /// place; `true`: on the gutter left of the block (selects it whole).
    /// Comes before the `Press` of the same click.
    MdTextPress(markdown::Pos, bool),
    /// While the left button is down, the pointer is over another place of the text.
    MdTextDrag(markdown::Pos),
    /// A drag selection at the top or bottom edge of the view scrolls on (for the tick number).
    MdAutoScroll(u64),
    /// The copy button of a code block or quote (leaves `a..b`) was clicked.
    MdCopyBlock(usize, usize),
    /// The copied mark of the button fades (for the copy number).
    MdCopiedOff(u64),
    /// Where the current find match's block of rendered Markdown is (for the load `seq`).
    MdLocated(u64, Option<markdown::Located>),
    /// The rendered Markdown was scrolled or laid out again.
    MdScrolled(scrollable::Viewport),
    /// An entry of the contents sidebar was clicked (its index).
    MdToc(usize),
    /// Ctrl+T or the sidebar's button: collapse / expand the contents sidebar.
    MdTocToggle,
    /// Where the sidebar's headings are (for the load `seq`), and the entry
    /// to scroll to then, if one was clicked.
    MdTocTops(u64, Option<usize>, Option<markdown::Tops>),
    /// Where the heading a link points at is (for the load `seq`): its leaf
    /// and its top (as `Tops` of that one heading).
    MdAnchorTop(u64, usize, Option<markdown::Tops>),
}

/// A left press in rendered Markdown: the range of `unit` it was on (the
/// text it selects, which a drag extends from), and whether it keeps the
/// selection on release (it dragged, or selected a word or block; a plain
/// click clears it).
#[derive(Debug, Clone, Copy)]
struct MdPress {
    anchor: Option<(markdown::Pos, markdown::Pos)>,
    unit: markdown::Unit,
    dragged: bool,
}

/// Height of the bands at the top and bottom of the rendered Markdown
/// where a selection drag scrolls the view, and how often it does.
const MD_EDGE: f32 = 28.0;
const MD_EDGE_TICK: Duration = Duration::from_millis(40);

/// Selection and find state of the rendered Markdown view; reset per file.
#[derive(Debug, Default)]
struct MdState {
    /// The selection: anchor and head, either way round (empty when equal).
    sel: Option<(markdown::Pos, markdown::Pos)>,
    /// The block under the pointer.
    hover: Option<usize>,
    press: Option<MdPress>,
    /// The text place a left press is on (from `MdTextPress`), until its `Press`.
    pressed_at: Option<(markdown::Pos, bool)>,
    /// The last click, for double and triple clicks.
    click: Option<iced::advanced::mouse::Click>,
    /// During a selection drag at an edge of the view: the scroll direction
    /// and speed (pixels per tick, up < 0), and the number of the pending tick.
    edge: f32,
    edge_tick: Option<u64>,
    edge_gen: u64,
    /// All matches of `found` (query, case sensitivity), and the current one.
    hits: Vec<markdown::Hit>,
    found: Option<(String, bool)>,
    hit: Option<usize>,
    /// Bumped when `hits` change (part of the view's cache key).
    generation: u64,
    /// First leaf of the block copied by its button (shown as a check), and a counter for its timer.
    copied: Option<usize>,
    copy_gen: u64,
    /// A copy button took the left press that is about to reach `viewer_press`.
    skip_press: bool,
    /// Scroll offset of the view (pixels), for the sidebar's current entry.
    offset: f32,
    /// Where the sidebar's headings are, for the layout they were measured
    /// in; and the content size (width, height) a measuring runs for.
    tops: Option<markdown::Tops>,
    measuring: Option<(f32, f32)>,
    /// The sidebar entry last jumped to and the offset it scrolled to.
    jumped: Option<(usize, f32)>,
    /// A link to a heading of another file: its fragment, until the file is loaded.
    anchor: Option<String>,
    /// The leaf of a heading a link jumps to, until its place is measured.
    goto: Option<usize>,
}

#[derive(Debug)]
enum Content {
    Loading,
    Failed(String),
    Loaded(Loaded),
}

#[derive(Debug)]
pub(super) struct Viewer {
    /// Files N/P step through, and the one shown.
    files: Vec<PathBuf>,
    index: usize,
    /// Panel the viewer was opened from; gets the cursor on close.
    side: usize,
    /// Bumped per load so a late result for another file is dropped.
    seq: u64,
    content: Content,
    mode: Mode,
    /// Parsed Markdown of the shown file, and whether it is shown rendered
    /// (key 5) instead of `mode`.
    md: Rendered,
    rendered: bool,
    mds: MdState,
    wrap: bool,
    /// First row shown, and the first column when not wrapping.
    top: usize,
    left: usize,
    /// Text of the open search box.
    search: Option<String>,
    query: String,
    case: bool,
    hit: Option<Hit>,
    note: Option<(String, Tone)>,
    /// Image scale; `None` fits the window (never enlarging).
    zoom: Option<f32>,
    /// Scroll position of a zoomed image, in pixels.
    offset: AbsoluteOffset,
    /// Mouse pointer over the image area (relative to it); zoom anchor.
    pointer: Option<Point>,
    /// Stops the running search of a large file.
    cancel: Arc<AtomicBool>,
    /// A large-file search runs ("Searching for …" stays until it ends).
    searching: bool,
    /// Mouse selection, by file offsets; `selecting` while the left button drags it.
    sel: Option<Selection>,
    selecting: bool,
    /// Window position of the pointer while the left button drags (pans) a
    /// zoomed image.
    pan: Option<Point>,
    /// Window position of the body's top-left corner (from pointer moves),
    /// to place the pointer while a selection drag leaves the body.
    origin: Point,
    /// The window of its own it shows in (`DetachViewer`); `None`: the main window.
    pub(super) window: Option<window::Id>,
}

impl Viewer {
    /// The id of widget `name` in this viewer's window. iced runs widget
    /// operations (scroll, focus) in every window, so a detached viewer's
    /// widgets get ids of their own.
    fn widget_id(&self, name: &'static str) -> iced::widget::Id {
        match self.window {
            None => iced::widget::Id::new(name),
            Some(w) => iced::widget::Id::from(format!("{name}-{w}")),
        }
    }

    fn path(&self) -> &Path {
        &self.files[self.index]
    }

    /// Where the shown file's bytes are read from: the file itself, or the
    /// temp copy of a file inside an archive (made by `load_sync`).
    fn source(&self) -> PathBuf {
        rc_core::vfs::temp_path(self.path())
    }

    fn doc_arc(&self) -> Option<Arc<Document>> {
        match &self.content {
            Content::Loaded(Loaded::Doc(doc)) => Some(doc.clone()),
            _ => None,
        }
    }

    pub(super) fn is_image(&self) -> bool {
        self.image_size().is_some()
    }

    fn image_size(&self) -> Option<(u32, u32)> {
        match &self.content {
            Content::Loaded(Loaded::Image { width, height, .. }) => Some((*width, *height)),
            _ => None,
        }
    }

    fn doc(&self) -> Option<&Document> {
        match &self.content {
            Content::Loaded(Loaded::Doc(doc)) => Some(doc),
            _ => None,
        }
    }

    /// Opens the find box's text for typing over.
    fn focus_search(&self) -> Task<Message> {
        let id = self.widget_id(SEARCH_INPUT);
        Task::batch([operation::focus(id.clone()), operation::select_all(id)])
    }

    /// The shown file's name (for a window title).
    pub(super) fn file_name(&self) -> String {
        self.path().file_name().map_or_else(|| self.path().display().to_string(), |n| n.to_string_lossy().into_owned())
    }

    /// Scrolls its new widgets (after a move into another window) to where
    /// the old ones were: rendered Markdown, a zoomed image.
    pub(super) fn restore_scroll(&self) -> Task<Message> {
        if self.rendered {
            operation::scroll_to(self.widget_id(MARKDOWN_SCROLL), AbsoluteOffset { x: 0.0, y: self.mds.offset })
        } else if self.zoom.is_some() {
            operation::scroll_to(self.widget_id(IMAGE_SCROLL), self.offset)
        } else {
            Task::none()
        }
    }

    /// It wants window-wide pointer moves and left presses: a document is
    /// shown (to learn the body's position for selection drags past its
    /// edges), or a zoomed image (drag panning).
    pub(super) fn tracks_mouse(&self) -> bool {
        (self.doc().is_some() && !self.rendered) || (self.is_image() && self.zoom.is_some())
    }

    /// It wants window-wide left presses for selecting blocks of rendered
    /// Markdown (pointer moves come from the body's `mouse_area`).
    pub(super) fn md_presses(&self) -> bool {
        self.rendered && self.md.is_some()
    }

    /// Stops a running search, if any.
    pub(super) fn cancel_search(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        self.searching = false;
    }

    /// The cursor is the file shown and its top row. The note of a running large-file search stays.
    pub(super) fn note_state(&mut self) -> NoteState<'_> {
        NoteState { cursor: (self.index, self.top), pending: self.searching, note: &mut self.note }
    }

    /// Replaces the window of a large file with one whose text starts at
    /// or after `want`; the row holding file offset `keep` becomes the top
    /// row and the hit carries over.
    fn load_window(&mut self, want: u64, keep: u64) {
        let Some(old) = self.doc_arc() else { return };
        match Document::open_window(&self.source(), want, Some(old.encoding)) {
            Ok(doc) => {
                let hit = self.hit.and_then(|h| move_hit(&old, &doc, h));
                self.top = doc.row_of(self.mode, keep);
                self.hit = hit;
                self.content = Content::Loaded(Loaded::Doc(Arc::new(doc)));
            }
            Err(e) => self.note = Some((format!("Can't read: {e}"), Tone::Error)),
        }
    }
}

/// `hit` of `from` as a hit in `to`, if that window holds it.
fn move_hit(from: &Document, to: &Document, hit: Hit) -> Option<Hit> {
    match hit.mode {
        Mode::Text => {
            let (a, b) = (from.byte_of(hit.start), from.byte_of(hit.end));
            let (start, end) = to.text_span();
            (a >= start && b <= end).then(|| Hit { start: to.text_of(a), end: to.text_of(b), ..hit })
        }
        Mode::Hex => {
            let (a, b) = (from.base() + hit.start as u64, from.base() + hit.end as u64);
            (a >= to.base() && b <= to.end())
                .then(|| Hit { start: (a - to.base()) as usize, end: (b - to.base()) as usize, ..hit })
        }
    }
}

/// Reads `path` on a worker thread: as an image if the extension names an
/// image format and it decodes, otherwise as text/binary.
fn load(path: PathBuf, seq: u64) -> Task<Message> {
    Task::perform(
        async move {
            let (tx, rx) = iced::futures::channel::oneshot::channel();
            std::thread::spawn(move || {
                let result = load_sync(&path);
                let md = match &result {
                    Ok(Loaded::Doc(doc)) if renders_markdown(&path, doc) => Some(Arc::new(markdown::parse_doc(doc.text()))),
                    _ => None,
                };
                let _ = tx.send((result, md));
            });
            rx.await.unwrap_or_else(|_| (Err("viewer thread failed".into()), None))
        },
        move |(result, md)| Message::Viewer(ViewerMsg::Loaded(seq, result, md)),
    )
}

/// `doc` (read from `path`) is a Markdown file small enough to render.
pub(super) fn renders_markdown(path: &Path, doc: &Document) -> bool {
    markdown::is_markdown(path) && !doc.binary && doc.is_whole() && doc.size <= markdown::MD_LIMIT
}

fn load_sync(path: &Path) -> Result<Loaded, String> {
    // A file inside an archive is viewed from a temp copy.
    let local = rc_core::vfs::extract_temp(path).map_err(|e| e.to_string())?;
    let path = local.as_path();
    if is_image_name(path) {
        if let Some(img) = decode_image(path, MAX_IMAGE_SIDE) {
            return Ok(img);
        }
    }
    Document::open(path).map(|d| Loaded::Doc(Arc::new(d))).map_err(|e| e.to_string())
}

/// The image file `path` decoded, scaled down to at most `max_side`
/// pixels per side; `None` if it doesn't decode.
pub(super) fn decode_image(path: &Path, max_side: u32) -> Option<Loaded> {
    let img = ::image::open(path).ok()?;
    let img = if img.width() > max_side || img.height() > max_side {
        img.resize(max_side, max_side, ::image::imageops::FilterType::Triangle)
    } else {
        img
    };
    let rgba = img.into_rgba8();
    let (width, height) = rgba.dimensions();
    let handle = image::Handle::from_rgba(width, height, rgba.into_raw());
    Some(Loaded::Image { handle, width, height })
}

impl App {
    pub(super) fn viewer_update(&mut self, msg: ViewerMsg) -> Task<Message> {
        match msg {
            ViewerMsg::Loaded(seq, result, md) => return self.viewer_loaded(seq, result, md),
            ViewerMsg::Found(seq, result, cancel) => self.viewer_found(seq, result, &cancel),
            ViewerMsg::Wheel(lines) => self.viewer_wheel(lines),
            ViewerMsg::Seek(at) => self.viewer_seek(at),
            ViewerMsg::Panned(offset) => self.viewer_panned(offset),
            ViewerMsg::Pointer(at) => return self.viewer_pointer(at),
            ViewerMsg::ZoomWheel(lines) => return self.viewer_zoom_wheel(lines),
            ViewerMsg::Search(text) => self.viewer_search_input(text),
            ViewerMsg::Find => return self.viewer_submit(),
            ViewerMsg::ToggleCase => {
                if let Some(v) = self.ws.screen.viewer_mut() {
                    v.note = Some((toggle_case(v), Tone::Info));
                    // The click took the focus from the find box: give it back.
                    let focus = operation::focus(v.widget_id(SEARCH_INPUT));
                    return if v.rendered { Task::batch([focus, self.viewer_md_locate()]) } else { focus };
                }
            }
            ViewerMsg::Press => self.viewer_press(),
            ViewerMsg::Link(target) => return self.viewer_link(&target),
            ViewerMsg::MdEnter(leaf) => self.viewer_md_enter(leaf),
            ViewerMsg::MdTextPress(pos, gutter) => {
                if let Some(v) = self.ws.screen.viewer_mut() {
                    v.mds.pressed_at = Some((pos, gutter));
                }
            }
            ViewerMsg::MdTextDrag(pos) => self.viewer_md_drag(pos),
            ViewerMsg::MdAutoScroll(n) => return self.viewer_md_edge_tick(n),
            ViewerMsg::MdExit(leaf) => {
                if let Some(v) = self.ws.screen.viewer_mut().filter(|v| v.mds.hover == Some(leaf)) {
                    v.mds.hover = None;
                }
            }
            ViewerMsg::MdCopyBlock(a, b) => return self.viewer_md_copy_block(a, b),
            ViewerMsg::MdCopiedOff(n) => {
                if let Some(v) = self.ws.screen.viewer_mut().filter(|v| v.mds.copy_gen == n) {
                    v.mds.copied = None;
                }
            }
            ViewerMsg::MdLocated(seq, at) => return self.viewer_md_located(seq, at),
            ViewerMsg::MdScrolled(viewport) => return self.viewer_md_scrolled(viewport),
            ViewerMsg::MdToc(k) => return self.viewer_md_measure(Some(k)),
            ViewerMsg::MdTocToggle => self.viewer_toc_toggle(),
            ViewerMsg::MdTocTops(seq, jump, tops) => return self.viewer_md_tops(seq, jump, tops),
            ViewerMsg::MdAnchorTop(seq, leaf, tops) => return self.viewer_md_anchor_top(seq, leaf, tops),
        }
        Task::none()
    }

    /// Opens the viewer on the cursor file of the active panel.
    pub(super) fn open_viewer(&mut self) -> Task<Message> {
        let side = self.ws.active;
        let panel = self.panel(side);
        let Some(current) = panel.current().filter(|e| e.kind == EntryKind::File) else {
            return Task::none();
        };
        let files: Vec<PathBuf> =
            panel.entries.iter().filter(|e| e.kind == EntryKind::File).map(|e| e.path.clone()).collect();
        let index = files.iter().position(|p| *p == current.path).unwrap_or(0);
        self.leave_edits();
        self.ws.screen = Some(Screen::Viewer(Box::new(Viewer {
            files,
            index,
            side,
            seq: 0,
            content: Content::Loading,
            mode: Mode::Text,
            md: None,
            rendered: false,
            mds: MdState::default(),
            wrap: false,
            top: 0,
            left: 0,
            search: None,
            query: String::new(),
            case: false,
            hit: None,
            note: None,
            zoom: None,
            offset: AbsoluteOffset { x: 0.0, y: 0.0 },
            pointer: None,
            cancel: Arc::new(AtomicBool::new(false)),
            searching: false,
            sel: None,
            selecting: false,
            pan: None,
            origin: Point::ORIGIN,
            window: None,
        })));
        self.viewer_show(index)
    }

    fn viewer_show(&mut self, index: usize) -> Task<Message> {
        self.next_listing += 1;
        let seq = self.next_listing;
        let Some(v) = self.ws.screen.viewer_mut() else { return Task::none() };
        v.cancel_search();
        v.index = index;
        v.seq = seq;
        v.content = Content::Loading;
        v.md = None;
        v.rendered = false;
        v.mds = MdState::default();
        v.top = 0;
        v.left = 0;
        v.hit = None;
        v.sel = None;
        v.selecting = false;
        v.pan = None;
        v.note = None;
        v.zoom = None;
        v.offset = AbsoluteOffset { x: 0.0, y: 0.0 };
        load(v.path().to_path_buf(), seq)
    }

    fn viewer_loaded(&mut self, seq: u64, result: Result<Loaded, String>, md: Rendered) -> Task<Message> {
        let Some(v) = self.ws.screen.viewer_mut().filter(|v| v.seq == seq) else { return Task::none() };
        match result {
            Ok(loaded) => {
                if let Loaded::Doc(doc) = &loaded {
                    v.mode = doc.default_mode();
                    if md.is_none() && !doc.binary && markdown::is_markdown(v.path()) {
                        v.note = Some(("Markdown file over 2 MB: shown as text".into(), Tone::Info));
                    }
                }
                v.content = Content::Loaded(loaded);
            }
            Err(e) => v.content = Content::Failed(e),
        }
        // Markdown files open rendered.
        v.rendered = md.is_some();
        v.md = md;
        let anchor = v.mds.anchor.take();
        if v.rendered {
            let snap = operation::snap_to(v.widget_id(MARKDOWN_SCROLL), RelativeOffset::START);
            return match anchor {
                // A link to a heading of this file: jump there (after the view is laid out).
                Some(fragment) => snap.chain(self.viewer_md_anchor(&fragment)),
                None => snap,
            };
        }
        Task::none()
    }

    /// Key 5: the rendered view of a Markdown file.
    fn viewer_markdown(&mut self) {
        let Some(v) = self.ws.screen.viewer_mut() else { return };
        if v.md.is_some() {
            v.rendered = true;
            v.sel = None;
            v.selecting = false;
            v.hit = None;
        } else if v.doc().is_some_and(|d| !d.binary) && markdown::is_markdown(v.path()) {
            v.note = Some(("Markdown file over 2 MB: only the text view".into(), Tone::Info));
        }
    }

    /// Keys of the rendered Markdown view (find box closed); `None` leaves
    /// the key to the text view's handling (opening the find box, files,
    /// modes, closing).
    fn viewer_markdown_key(
        &mut self,
        named: Option<Named>,
        ch: Option<&str>,
        mods: keyboard::Modifiers,
    ) -> Option<Task<Message>> {
        let page = (self.viewer_body_size().height - MD_STEP).max(MD_STEP);
        let v = self.ws.screen.viewer_mut()?;
        let ctrl = mods.control();
        let typed = ch.filter(|_| !ctrl && !mods.alt());
        let by = |dy: f32| operation::scroll_by(v.widget_id(MARKDOWN_SCROLL), AbsoluteOffset { x: 0.0, y: dy });
        Some(match (named, typed) {
            _ if ctrl && (ch == Some("c") || named == Some(Named::Insert)) => self.viewer_md_copy(),
            _ if ctrl && ch == Some("t") => {
                self.viewer_toc_toggle();
                Task::none()
            }
            _ if ctrl && ch == Some("a") => {
                if let Some(all) = v.md.as_ref().and_then(|md| markdown::all_range(&md.leaves)) {
                    v.mds.sel = Some(all);
                    v.mds.press = None;
                }
                Task::none()
            }
            // Esc drops a selection before it closes.
            (Some(Named::Escape), _) if v.mds.sel.is_some() => {
                v.mds.sel = None;
                Task::none()
            }
            (Some(Named::F3), _) => self.viewer_find(!mods.shift()),
            (_, Some("c")) => {
                v.note = Some((toggle_case(v), Tone::Info));
                return Some(self.viewer_md_locate());
            }
            (Some(Named::ArrowDown), _) => by(MD_STEP),
            (Some(Named::ArrowUp), _) => by(-MD_STEP),
            (Some(Named::PageDown), _) => by(page),
            (Some(Named::PageUp), _) => by(-page),
            (Some(Named::Home), _) => operation::snap_to(v.widget_id(MARKDOWN_SCROLL), RelativeOffset::START),
            (Some(Named::End), _) => operation::snap_to(v.widget_id(MARKDOWN_SCROLL), RelativeOffset::END),
            (Some(Named::ArrowLeft | Named::ArrowRight), _) => Task::none(),
            _ => return None,
        })
    }

    /// The pointer entered block `leaf` of rendered Markdown (its copy button shows).
    fn viewer_md_enter(&mut self, leaf: usize) {
        if let Some(v) = self.ws.screen.viewer_mut() {
            v.mds.hover = Some(leaf);
        }
    }

    /// During a press in rendered Markdown the pointer reached text place
    /// `pos`: leaving the pressed place makes it a drag, which selects from
    /// the press to there (by the press's unit: characters, words or blocks).
    fn viewer_md_drag(&mut self, pos: markdown::Pos) {
        let Some(v) = self.ws.screen.viewer_mut() else { return };
        let Some(md) = v.md.as_ref() else { return };
        let m = &mut v.mds;
        let Some(press) = m.press.as_mut() else { return };
        // A press off the text begins the selection where the drag reaches it.
        let unit = press.unit;
        let anchor = *press.anchor.get_or_insert_with(|| markdown::unit_range(&md.leaves, unit, pos));
        if !press.dragged && unit == markdown::Unit::Char && pos == anchor.0 {
            return;
        }
        press.dragged = true;
        m.sel = Some(markdown::drag_range(&md.leaves, unit, anchor, pos));
    }

    /// The next tick of scrolling at an edge during a selection drag.
    fn viewer_md_edge_tick(&mut self, n: u64) -> Task<Message> {
        let Some(v) = self.ws.screen.viewer_mut() else { return Task::none() };
        let id = v.widget_id(MARKDOWN_SCROLL);
        let m = &mut v.mds;
        if m.edge_tick != Some(n) {
            return Task::none();
        }
        m.edge_tick = None;
        if m.edge == 0.0 || !m.press.is_some_and(|p| p.dragged) {
            return Task::none();
        }
        let by = operation::scroll_by(id, AbsoluteOffset { x: 0.0, y: m.edge });
        Task::batch([by, md_edge_schedule(m)])
    }

    /// F3 / Shift+F3 (and Enter in the find box) in rendered Markdown:
    /// marks all matches and moves to the next / previous one, wrapping.
    fn viewer_md_find(&mut self, forward: bool) -> Task<Message> {
        let Some(v) = self.ws.screen.viewer_mut() else { return Task::none() };
        if v.mds.found != Some((v.query.clone(), v.case)) {
            md_search(v);
        }
        let n = v.mds.hits.len();
        if n == 0 {
            v.note = Some((format!("\"{}\" not found", v.query), Tone::Error));
            return Task::none();
        }
        let (k, wrapped) = match v.mds.hit {
            None => (if forward { 0 } else { n - 1 }, false),
            Some(i) if forward => if i + 1 < n { (i + 1, false) } else { (0, true) },
            Some(i) => if i > 0 { (i - 1, false) } else { (n - 1, true) },
        };
        v.mds.hit = Some(k);
        let wrapped = if wrapped { " (wrapped around)" } else { "" };
        v.note = Some((format!("\"{}\": {} of {n}{wrapped}", v.query, k + 1), Tone::Info));
        self.viewer_md_locate()
    }

    /// Scrolls the current match of rendered Markdown into view (after the
    /// view has drawn it: `locate` finds its block, `MdLocated` scrolls).
    fn viewer_md_locate(&self) -> Task<Message> {
        let Some(v) = self.ws.screen.viewer().filter(|v| v.mds.hit.is_some()) else { return Task::none() };
        let seq = v.seq;
        markdown::locate(v.widget_id(MARKDOWN_SCROLL)).map(move |at| Message::Viewer(ViewerMsg::MdLocated(seq, at)))
    }

    fn viewer_md_located(&mut self, seq: u64, at: Option<markdown::Located>) -> Task<Message> {
        let Some(v) = self.ws.screen.viewer().filter(|v| v.seq == seq && v.rendered) else { return Task::none() };
        let (Some(at), Some(md), Some(hit)) = (at, &v.md, v.mds.hit.and_then(|k| v.mds.hits.get(k))) else {
            return Task::none();
        };
        match markdown::scroll_target(at, markdown::hit_depth(&md.leaves, *hit)) {
            Some(y) => operation::scroll_to(v.widget_id(MARKDOWN_SCROLL), AbsoluteOffset { x: 0.0, y }),
            None => Task::none(),
        }
    }

    /// Width the contents sidebar (open or collapsed) takes at the left of
    /// the body; 0 when not shown.
    fn viewer_toc_width(&self, v: &Viewer) -> f32 {
        match &v.md {
            Some(md) if v.rendered && md.has_toc() => if self.md_toc { markdown::TOC_W } else { markdown::TOC_STRIP },
            _ => 0.0,
        }
    }

    /// Ctrl+T, or the sidebar's button: collapses / expands the contents
    /// sidebar (remembered in the session).
    fn viewer_toc_toggle(&mut self) {
        let Some(v) = self.ws.screen.viewer_mut() else { return };
        if !v.md.as_ref().is_some_and(|md| md.has_toc()) {
            v.note = Some(("No contents: the file has fewer than two headings".into(), Tone::Info));
            return;
        }
        self.md_toc = !self.md_toc;
    }

    /// The rendered Markdown scrolled, or its layout changed: keeps the
    /// offset, and measures the headings again for a new layout.
    fn viewer_md_scrolled(&mut self, viewport: scrollable::Viewport) -> Task<Message> {
        let open = self.md_toc;
        let Some(v) = self.ws.screen.viewer_mut() else { return Task::none() };
        v.mds.offset = viewport.absolute_offset().y;
        let size = viewport.content_bounds().size();
        let m = &v.mds;
        let stale = !m.tops.as_ref().is_some_and(|t| t.fits(size.width, size.height));
        // A heading a link jumps to that wasn't found yet: try again now it is laid out.
        if let Some(leaf) = m.goto {
            return self.viewer_md_goto(leaf);
        }
        if open && stale && m.measuring != Some((size.width, size.height)) {
            v.mds.measuring = Some((size.width, size.height));
            return self.viewer_md_measure(None);
        }
        Task::none()
    }

    /// Measures where the sidebar's headings are (after the view has drawn
    /// them), then scrolls to entry `jump` if given.
    fn viewer_md_measure(&self, jump: Option<usize>) -> Task<Message> {
        let Some(v) = self.ws.screen.viewer() else { return Task::none() };
        let Some(md) = v.md.as_ref().filter(|md| v.rendered && md.has_toc()) else { return Task::none() };
        let seq = v.seq;
        let leaves: Vec<usize> = md.toc.iter().map(|e| e.leaf).collect();
        markdown::heading_tops(v.widget_id(MARKDOWN_SCROLL), &leaves)
            .map(move |tops| Message::Viewer(ViewerMsg::MdTocTops(seq, jump, tops)))
    }

    /// A link to the heading `#fragment` (`%xx` decoded) of the rendered
    /// Markdown shown: scrolls to it, or says it isn't there.
    fn viewer_md_anchor(&mut self, fragment: &str) -> Task<Message> {
        let Some(v) = self.ws.screen.viewer_mut() else { return Task::none() };
        let Some(md) = v.md.as_ref().filter(|_| v.rendered) else { return Task::none() };
        match md.anchor_leaf(fragment) {
            Some(leaf) => self.viewer_md_goto(leaf),
            None => {
                v.note = Some((format!("Heading not found: #{fragment}"), Tone::Info));
                Task::none()
            }
        }
    }

    /// Scrolls the rendered Markdown to the heading that is leaf `leaf`:
    /// as a click on its sidebar entry if it has one, else to its measured top.
    fn viewer_md_goto(&mut self, leaf: usize) -> Task<Message> {
        let Some(v) = self.ws.screen.viewer_mut() else { return Task::none() };
        let Some(md) = v.md.clone().filter(|_| v.rendered) else { return Task::none() };
        v.mds.goto = Some(leaf);
        if let Some(k) = md.toc.iter().position(|e| e.leaf == leaf).filter(|_| md.has_toc()) {
            return self.viewer_md_measure(Some(k));
        }
        let seq = v.seq;
        markdown::heading_tops(v.widget_id(MARKDOWN_SCROLL), &[leaf])
            .map(move |tops| Message::Viewer(ViewerMsg::MdAnchorTop(seq, leaf, tops)))
    }

    fn viewer_md_anchor_top(&mut self, seq: u64, leaf: usize, tops: Option<markdown::Tops>) -> Task<Message> {
        let Some(v) = self.ws.screen.viewer_mut().filter(|v| v.seq == seq && v.rendered) else { return Task::none() };
        let Some(y) = tops.as_ref().and_then(|t| markdown::toc_jump(t, 0)) else { return Task::none() };
        if v.mds.goto == Some(leaf) {
            v.mds.goto = None;
        }
        operation::scroll_to(v.widget_id(MARKDOWN_SCROLL), AbsoluteOffset { x: 0.0, y })
    }

    fn viewer_md_tops(&mut self, seq: u64, jump: Option<usize>, tops: Option<markdown::Tops>) -> Task<Message> {
        let Some(v) = self.ws.screen.viewer_mut().filter(|v| v.seq == seq && v.rendered) else { return Task::none() };
        v.mds.measuring = None;
        let Some(tops) = tops else { return Task::none() };
        let target = jump.and_then(|k| Some((k, markdown::toc_jump(&tops, k)?)));
        if let Some(md) = v.md.as_ref().filter(|_| target.is_some()) {
            // The heading a link jumps to is reached.
            if v.mds.goto.is_some_and(|leaf| jump.and_then(|k| md.toc.get(k)).is_some_and(|e| e.leaf == leaf)) {
                v.mds.goto = None;
            }
        }
        v.mds.tops = Some(tops);
        match target {
            Some((k, y)) => {
                v.mds.jumped = Some((k, y));
                operation::scroll_to(v.widget_id(MARKDOWN_SCROLL), AbsoluteOffset { x: 0.0, y })
            }
            None => Task::none(),
        }
    }

    /// Ctrl+C / Ctrl+Insert in rendered Markdown: the selected text as plain text.
    fn viewer_md_copy(&mut self) -> Task<Message> {
        let Some(v) = self.ws.screen.viewer_mut() else { return Task::none() };
        let Some(md) = v.md.clone() else { return Task::none() };
        let text = v.mds.sel.map(|(a, b)| markdown::copy_range(&md.leaves, a, b)).unwrap_or_default();
        if text.is_empty() {
            v.note = Some(("Nothing selected: drag over the text with the mouse or press Ctrl+A".into(), Tone::Info));
            return Task::none();
        }
        let n = text.chars().count();
        v.note = Some((format!("Copied {n} character{}", if n == 1 { "" } else { "s" }), Tone::Info));
        iced::clipboard::write(text)
    }

    /// The copy button of a code block or quote: copies the block's text.
    fn viewer_md_copy_block(&mut self, a: usize, b: usize) -> Task<Message> {
        let Some(v) = self.ws.screen.viewer_mut() else { return Task::none() };
        let Some(md) = v.md.clone() else { return Task::none() };
        let Some(leaves) = md.leaves.get(a..b.min(md.leaves.len())).filter(|l| !l.is_empty()) else {
            return Task::none();
        };
        let code = matches!(leaves[0].kind, markdown::Kind::Code);
        v.note = Some((format!("Copied {}", if code { "code block" } else { "quote" }), Tone::Info));
        // The press that clicked the button must not start a selection.
        v.mds.skip_press = true;
        v.mds.copied = Some(a);
        v.mds.copy_gen += 1;
        let n = v.mds.copy_gen;
        let copy = iced::clipboard::write(markdown::copy_text(leaves));
        Task::batch([copy, delayed(Duration::from_millis(1500), Message::Viewer(ViewerMsg::MdCopiedOff(n)))])
    }

    /// A clicked Markdown link: web links open in the browser, relative
    /// links to other Markdown files open in the viewer.
    fn viewer_link(&mut self, target: &str) -> Task<Message> {
        let Some(v) = self.ws.screen.viewer_mut() else { return Task::none() };
        let lower = target.to_ascii_lowercase();
        if lower.starts_with("http://") || lower.starts_with("https://") {
            v.note = Some(match rc_platform::open_default(Path::new(target)) {
                Ok(()) => (format!("Opened {target}"), Tone::Info),
                Err(e) => (format!("Can't open {target}: {e}"), Tone::Error),
            });
            return Task::none();
        }
        let fragment = link_fragment(target);
        // `#heading` (or `?query#heading`): a place in this file; a bare `#` does nothing.
        if target.split(['#', '?']).next().unwrap_or("").is_empty() {
            return match fragment {
                Some(f) => self.viewer_md_anchor(&f),
                None if target.contains('#') => Task::none(),
                None => {
                    v.note = Some((format!("Link not followed: {target}"), Tone::Info));
                    Task::none()
                }
            };
        }
        let Some(path) = link_path(v.path(), target) else {
            v.note = Some((format!("Link not followed: {target}"), Tone::Info));
            return Task::none();
        };
        if !markdown::is_markdown(&path) || !path.is_file() {
            v.note = Some((format!("Only links to other Markdown files open here: {target}"), Tone::Info));
            return Task::none();
        }
        // A heading of the file shown: no need to load it again.
        if path == v.path() && v.rendered {
            return match fragment {
                Some(f) => self.viewer_md_anchor(&f),
                None => Task::none(),
            };
        }
        let index = match v.files.iter().position(|p| *p == path) {
            Some(i) => i,
            None => {
                v.files.insert(v.index + 1, path);
                v.index + 1
            }
        };
        let task = self.viewer_show(index);
        // Jumped to once the file is loaded (`viewer_loaded`).
        if let Some(v) = self.ws.screen.viewer_mut() {
            v.mds.anchor = fragment;
        }
        task
    }

    pub(super) fn close_viewer(&mut self) {
        let Some(mut v) = self.ws.screen.take_viewer() else { return };
        v.cancel_search();
        // A viewer in a window of its own leaves the panels alone.
        if v.window.is_some() {
            return;
        }
        // Leave the panel cursor on the file viewed last.
        let path = v.path();
        let panel = self.panel_mut(v.side);
        // (By path: search results name entries by their relative path.)
        if let Some(name) = panel.entries.iter().find(|e| e.path == path).map(|e| e.name.clone()) {
            panel.focus(&name);
        }
        let rows = self.panel_rows(v.side);
        self.panel_mut(v.side).ensure_visible(rows);
    }

    /// The size of the window viewer `v` shows in: the main window, or its
    /// own (`tool_window.rs`).
    fn viewer_window(&self, v: &Viewer) -> Size {
        self.tool_window_size(v.window).unwrap_or(Size::new(self.ws.window_width, self.ws.window_height))
    }

    /// Text rows that fit in the viewer.
    fn viewer_rows(&self) -> usize {
        let Some(v) = self.ws.screen.viewer() else { return 1 };
        let search = if v.search.is_some() { SEARCH_H } else { 0.0 };
        ((self.viewer_window(v).height - VIEWER_CHROME_H - search) / LINE_H).floor().max(1.0) as usize
    }

    fn viewer_cols(&self) -> usize {
        self.ws.screen.viewer().map_or(10, |v| self.cols_of(v))
    }

    /// Text columns that fit in viewer `v`.
    fn cols_of(&self, v: &Viewer) -> usize {
        ((self.viewer_window(v).width - 24.0) / char_w()).floor().max(10.0) as usize
    }

    fn viewer_scroll(&mut self, delta: isize) {
        let rows = self.viewer_rows();
        let Some(v) = self.ws.screen.viewer_mut() else { return };
        let total = v.doc().map_or(0, |d| d.rows(v.mode));
        let max = total.saturating_sub(if v.wrap { 1 } else { rows });
        v.top = v.top.saturating_add_signed(delta).min(max);
        self.viewer_slide();
    }

    /// In a large file, moves the window along when the view nears its
    /// edge, centring it on the top row.
    fn viewer_slide(&mut self) {
        let rows = self.viewer_rows();
        let Some(v) = self.ws.screen.viewer_mut() else { return };
        let Some(doc) = v.doc_arc() else { return };
        let margin = rows * 2;
        let near_start = v.top < margin && doc.has_before();
        let near_end = v.top + rows + margin > doc.rows(v.mode) && doc.has_after();
        if near_start || near_end {
            let keep = doc.row_byte(v.mode, v.top);
            v.load_window(keep.saturating_sub(WINDOW / 2), keep);
        }
    }

    /// Home / End: the first or last rows of the file.
    fn viewer_home_end(&mut self, end: bool) {
        let Some(v) = self.ws.screen.viewer_mut() else { return };
        let Some(doc) = v.doc_arc() else { return };
        v.left = 0;
        if end {
            if doc.has_after() {
                let want = doc.size.saturating_sub(WINDOW - 64 * 1024);
                v.load_window(want, want);
            }
            self.viewer_scroll(isize::MAX);
        } else {
            if doc.has_before() {
                v.load_window(0, 0);
            }
            v.top = 0;
        }
    }

    /// Furthest `left` that still shows the end of the longest visible line.
    fn viewer_max_left(&self) -> usize {
        let Some(v) = self.ws.screen.viewer() else { return 0 };
        let Some(doc) = v.doc() else { return 0 };
        if v.mode != Mode::Text || v.wrap {
            return 0;
        }
        let end = (v.top + self.viewer_rows()).min(doc.rows(v.mode));
        let longest = (v.top..end)
            .map(|i| viewer::display_line(doc.line(i), 0, MEASURE_MAX).chars().count())
            .max()
            .unwrap_or(0);
        (longest + 1).saturating_sub(self.viewer_cols())
    }

    /// Scale that fits an image of `size` into the viewer, never enlarging.
    fn viewer_fit_scale(&self, v: &Viewer, (w, h): (u32, u32)) -> f32 {
        let window = self.viewer_window(v);
        let avail_w = (window.width - 16.0).max(1.0);
        let avail_h = (window.height - VIEWER_CHROME_H - 16.0).max(1.0);
        (avail_w / w.max(1) as f32).min(avail_h / h.max(1) as f32).min(1.0)
    }

    /// Keys of `viewer_key` / `viewer_image_key`, for the F1 help. Keep in sync.
    pub(super) const VIEWER_KEYS: &'static [(&'static str, &'static str)] = &[
        ("Esc, Q", "Close the viewer (Esc first closes the find box, then clears a selection)"),
        ("Up, Down, PgUp, PgDn", "Scroll"),
        ("Home, End", "Start / end of the file"),
        ("Left, Right", "Scroll sideways (wrap off)"),
        ("N, Space", "Next file in the panel"),
        ("P, Backspace", "Previous file in the panel"),
        ("1", "Text mode (images: actual size)"),
        ("3", "Hex mode"),
        ("5", "Markdown files: rendered view (the default for .md; 1 shows the source)"),
        ("W", "Wrap long lines on / off"),
        ("F7, F, /, Ctrl+F", "Find text (rendered Markdown: marks all matches in place)"),
        ("F3, Shift+F3", "Find next / previous"),
        ("C", "Case-sensitive find on / off"),
        ("D", "Move the viewer into a window of its own (several can be open; Esc there closes it)"),
        ("Mouse drag, Shift+click", "Select text (hex mode: in the hex or the character column; rendered Markdown: double-click a word, triple-click or click left of a block for the whole block)"),
        ("Ctrl+C, Ctrl+Insert", "Copy the selection (hex column as hex digits; at most 16 MB; rendered Markdown: as plain text)"),
        ("Ctrl+A", "Select the whole file"),
        ("Ctrl+T", "Rendered Markdown: show / hide the contents sidebar (headings; click one to go there)"),
        ("+, -, Ctrl+wheel", "Zoom an image in / out"),
        ("0, *", "Fit the image to the window"),
        ("Mouse drag", "Pan a zoomed image"),
        ("Left/Up/PgUp, Right/Down/PgDn", "Images: previous / next image in the panel"),
        ("Home, End", "Images: first / last image in the panel"),
    ];

    /// Image-only keys: zoom, and stepping through the panel's images.
    /// `None` when the key is not one of them, or no image is shown (or
    /// loading).
    fn viewer_image_key(&mut self, named: Option<Named>, typed: Option<&str>) -> Option<Task<Message>> {
        let v = self.ws.screen.viewer()?;
        let loading_image = matches!(v.content, Content::Loading) && is_image_name(v.path());
        if !v.is_image() && !loading_image {
            return None;
        }
        Some(match (named, typed) {
            (_, Some("+" | "=")) => self.viewer_set_zoom(|z| Some(z * ZOOM_STEP)),
            (_, Some("-")) => self.viewer_set_zoom(|z| Some(z / ZOOM_STEP)),
            (_, Some("0" | "*")) => self.viewer_set_zoom(|_| None),
            (_, Some("1")) => self.viewer_set_zoom(|_| Some(1.0)),
            (Some(Named::ArrowLeft | Named::ArrowUp | Named::PageUp), _) => self.viewer_step_image(Step::Prev),
            (Some(Named::ArrowRight | Named::ArrowDown | Named::PageDown), _) => self.viewer_step_image(Step::Next),
            (Some(Named::Home), _) => self.viewer_step_image(Step::First),
            (Some(Named::End), _) => self.viewer_step_image(Step::Last),
            _ => return None,
        })
    }

    /// Shows another image file of the viewer's list (files named as
    /// images; one that doesn't decode opens as text). N/P step through
    /// all files instead.
    fn viewer_step_image(&mut self, step: Step) -> Task<Message> {
        let Some(v) = self.ws.screen.viewer_mut() else { return Task::none() };
        let (i, n) = (v.index, v.files.len());
        let mut range: Box<dyn Iterator<Item = usize>> = match step {
            Step::Prev => Box::new((0..i).rev()),
            Step::Next => Box::new(i + 1..n),
            Step::First => Box::new(0..n),
            Step::Last => Box::new((0..n).rev()),
        };
        let found = range.find(|&k| is_image_name(&v.files[k]));
        match found {
            Some(index) if index != i => self.viewer_show(index),
            Some(_) => Task::none(),
            None => {
                let msg = if step == Step::Prev { "No previous image in the panel" } else { "No next image in the panel" };
                v.note = Some((msg.into(), Tone::Info));
                Task::none()
            }
        }
    }

    fn viewer_panned(&mut self, offset: AbsoluteOffset) {
        // Ctrl+wheel zooms; the image scrollable also scrolls on that wheel
        // event, which `viewer_set_zoom` overrides with its own offset.
        if self.ws.modifiers.control() {
            return;
        }
        if let Some(v) = self.ws.screen.viewer_mut() {
            v.offset = offset;
        }
    }

    fn viewer_pointer(&mut self, at: Option<Point>) -> Task<Message> {
        let height = self.viewer_body_size().height;
        let Some(v) = self.ws.screen.viewer_mut() else { return Task::none() };
        v.pointer = at;
        // Rendered Markdown: a selection drag near the top or bottom edge
        // scrolls the view (faster nearer the edge) while it stays there.
        if v.rendered {
            let m = &mut v.mds;
            let dragging = m.press.is_some_and(|p| p.dragged);
            m.edge = match at.filter(|_| dragging) {
                Some(p) if p.y < MD_EDGE => -md_edge_speed(MD_EDGE - p.y.max(0.0)),
                Some(p) if p.y > height - MD_EDGE => md_edge_speed(p.y.min(height) - (height - MD_EDGE)),
                _ => 0.0,
            };
            if m.edge != 0.0 && m.edge_tick.is_none() {
                return md_edge_schedule(m);
            }
            return Task::none();
        }
        if let Some(p) = at.filter(|_| v.selecting) {
            self.viewer_drag_to(p);
        }
        Task::none()
    }

    /// A zoomed image larger than the view on some axis, so dragging pans it.
    fn viewer_can_pan(&self) -> bool {
        self.ws.screen.viewer().is_some_and(|v| self.can_pan(v))
    }

    fn can_pan(&self, v: &Viewer) -> bool {
        let (Some((w, h)), Some(zoom)) = (v.image_size(), v.zoom) else { return false };
        let view = self.body_size(v);
        w as f32 * zoom > view.width || h as f32 * zoom > view.height
    }

    /// A window-wide pointer move (`self.ws.mouse`): pans a dragged image; over
    /// the body it fixes the body's origin; outside it, it carries a
    /// selection drag on.
    pub(super) fn viewer_mouse_moved(&mut self) -> Task<Message> {
        let mouse = self.ws.mouse;
        let Some(v) = self.ws.screen.viewer_mut() else { return Task::none() };
        if let Some(last) = v.pan {
            v.pan = Some(mouse);
            // The scrollable clamps, and reports the offset it ends up at
            // through `ViewerMsg::Panned`.
            let by = AbsoluteOffset { x: last.x - mouse.x, y: last.y - mouse.y };
            return operation::scroll_by(v.widget_id(IMAGE_SCROLL), by);
        }
        match v.pointer {
            Some(p) => v.origin = Point::new(mouse.x - p.x, mouse.y - p.y),
            None if v.selecting => {
                let p = Point::new(mouse.x - v.origin.x, mouse.y - v.origin.y);
                self.viewer_drag_to(p);
            }
            None => {}
        }
        Task::none()
    }

    /// Left button pressed (anywhere; acts over the body): starts a
    /// selection there, or with Shift extends the current one; on a zoomed
    /// image, starts panning it.
    fn viewer_press(&mut self) {
        let shift = self.ws.modifiers.shift();
        let can_pan = self.viewer_can_pan();
        let view = self.viewer_body_size();
        let mouse = self.ws.mouse;
        let toc = self.ws.screen.viewer().map_or(0.0, |v| self.viewer_toc_width(v));
        let Some(v) = self.ws.screen.viewer_mut() else { return };
        if v.rendered && v.md.is_some() {
            // Not over the body, on the contents sidebar or on the scrollbar.
            let pressed_at = v.mds.pressed_at.take();
            let Some(p) = v.pointer.filter(|p| p.x >= toc && p.x < view.width - IMAGE_BAR) else { return };
            let Some(md) = v.md.as_ref() else { return };
            let m = &mut v.mds;
            if std::mem::take(&mut m.skip_press) {
                return;
            }
            let click = iced::advanced::mouse::Click::new(p, mouse::Button::Left, m.click);
            m.click = Some(click);
            use markdown::Unit;
            match (shift, pressed_at) {
                // Shift+click extends the selection from its anchor (or
                // selects from the press place).
                (true, Some((head, _))) => {
                    let anchor = m.sel.map_or(head, |s| s.0);
                    m.sel = Some((anchor, head));
                    m.press = Some(MdPress { anchor: Some((anchor, anchor)), unit: Unit::Char, dragged: true });
                }
                // Shift+click off the text keeps the selection.
                (true, None) => {}
                (false, Some((pos, gutter))) => {
                    let unit = match click.kind() {
                        _ if gutter => Unit::Block,
                        iced::advanced::mouse::click::Kind::Single => Unit::Char,
                        iced::advanced::mouse::click::Kind::Double => Unit::Word,
                        iced::advanced::mouse::click::Kind::Triple => Unit::Block,
                    };
                    let range = markdown::unit_range(&md.leaves, unit, pos);
                    // A word or block is selected at once (and kept on release).
                    let keep = unit != Unit::Char;
                    if keep {
                        m.sel = Some(range);
                    }
                    m.press = Some(MdPress { anchor: Some(range), unit, dragged: keep });
                }
                (false, None) => m.press = Some(MdPress { anchor: None, unit: Unit::Char, dragged: false }),
            }
            v.note = None;
            return;
        }
        if v.is_image() {
            // Not over the body, or on its scrollbars.
            let on_image = v.pointer.is_some_and(|p| p.x < view.width - IMAGE_BAR && p.y < view.height - IMAGE_BAR);
            if can_pan && on_image {
                v.pan = Some(mouse);
            }
            return;
        }
        // Not over the body, or on the scrollbar in its right padding.
        let Some(p) = v.pointer.filter(|p| p.x < view.width - TEXT_PAD) else { return };
        let keep = v.sel.filter(|_| shift);
        let Some((part, at)) = self.viewer_pos_at(p, keep.map(|s| s.part)) else { return };
        let Some(v) = self.ws.screen.viewer_mut() else { return };
        v.sel = Some(match keep {
            Some(s) => Selection { head: at, ..s },
            None => Selection::new(part, at),
        });
        v.selecting = true;
        v.note = None;
    }

    /// Left button released anywhere: the drag ends; a plain click leaves no selection.
    pub(super) fn viewer_release(&mut self) {
        if let Some(v) = self.ws.screen.viewer_mut() {
            v.mds.skip_press = false;
            // A plain click in rendered Markdown clears the selection (a
            // link under it opens through its own message).
            if v.mds.press.take().is_some_and(|p| !p.dragged) || v.mds.sel.is_some_and(|(a, b)| a == b) {
                v.mds.sel = None;
            }
            v.mds.edge = 0.0;
            v.selecting = false;
            v.pan = None;
            if v.sel.is_some_and(|s| s.is_empty()) {
                v.sel = None;
            }
        }
    }

    /// Moves the selection's head to body position `p`; above or below the
    /// body it first scrolls a row that way.
    fn viewer_drag_to(&mut self, p: Point) {
        let height = self.viewer_body_size().height;
        let Some(part) = self.ws.screen.viewer().filter(|v| v.selecting).and_then(|v| v.sel).map(|s| s.part) else {
            return;
        };
        if p.y < 0.0 {
            self.viewer_scroll(-1);
        } else if p.y >= height {
            self.viewer_scroll(1);
        }
        let p = Point::new(p.x, p.y.clamp(0.0, (height - 1.0).max(0.0)));
        let Some((_, at)) = self.viewer_pos_at(p, Some(part)) else { return };
        if let Some(s) = self.ws.screen.viewer_mut().and_then(|v| v.sel.as_mut()) {
            s.head = at;
        }
    }

    /// File offset at body position `p` (and the part of a hex row it is
    /// in, unless `part` fixes it): the character boundary nearest to it.
    fn viewer_pos_at(&self, p: Point, part: Option<Part>) -> Option<(Part, u64)> {
        let v = self.ws.screen.viewer()?;
        let doc = v.doc()?;
        let x = (p.x - TEXT_PAD) / char_w();
        let r = (p.y / LINE_H).floor().max(0.0) as usize;
        match v.mode {
            Mode::Text => {
                let rows = text_rows(doc, v, self.viewer_cols(), r + 1);
                // Below the last line: the end of the text.
                let Some(row) = rows.get(r) else { return Some((Part::Text, doc.byte_of(usize::MAX))) };
                let mut col = row.col + x.round().max(0.0) as usize;
                if !row.last {
                    col = col.min(row.col + row.shown.chars().count());
                }
                let t = doc.line_start(row.line) + viewer::offset_at_column(doc.line(row.line), col);
                Some((Part::Text, doc.byte_of(t)))
            }
            Mode::Hex => {
                let row = v.top + r;
                if row >= doc.rows(Mode::Hex) {
                    return Some((part.unwrap_or(Part::Hex), doc.end()));
                }
                let off = doc.row_byte(Mode::Hex, row);
                let len = (doc.end() - off).min(HEX_WIDTH as u64) as usize;
                let part = part.unwrap_or_else(|| viewer::hex_part(off, x));
                Some((part, off + viewer::hex_boundary(part, off, len, x) as u64))
            }
        }
    }

    /// Ctrl+A: the whole file (copying takes at most `COPY_LIMIT` of it).
    fn viewer_select_all(&mut self) {
        let Some(v) = self.ws.screen.viewer_mut() else { return };
        let Some(size) = v.doc().map(|d| d.size) else { return };
        let part = if v.mode == Mode::Text { Part::Text } else { Part::Hex };
        v.sel = Some(Selection { part, anchor: 0, head: size });
        v.note = (size > COPY_LIMIT).then(|| {
            let limit = rc_core::format::size(COPY_LIMIT);
            (format!("Selected all; Ctrl+C copies the first {limit} (copy limit)"), Tone::Info)
        });
    }

    /// Ctrl+C / Ctrl+Insert: the selection to the clipboard, at most
    /// `COPY_LIMIT` bytes of it (read from the file when outside the window).
    fn viewer_copy(&mut self) -> Task<Message> {
        let Some(v) = self.ws.screen.viewer_mut() else { return Task::none() };
        let Some(doc) = v.doc_arc() else { return Task::none() };
        let Some(sel) = v.sel.filter(|s| !s.is_empty()) else {
            v.note = Some(("Nothing selected: drag with the mouse or press Ctrl+A".into(), Tone::Info));
            return Task::none();
        };
        let (start, end) = sel.range();
        let end = end.min(doc.size);
        let cut = end.min(start + COPY_LIMIT);
        let bytes = match doc.slice(start, cut) {
            Some(b) => std::borrow::Cow::Borrowed(b),
            None => match viewer::read_range(&v.source(), start, cut) {
                Ok(b) => std::borrow::Cow::Owned(b),
                Err(e) => {
                    v.note = Some((format!("Can't read: {e}"), Tone::Error));
                    return Task::none();
                }
            },
        };
        let text = viewer::selection_text(sel.part, start, &bytes, doc.encoding);
        let size = rc_core::format::size;
        let how = match sel.part {
            Part::Text => "",
            Part::Hex => " as hex",
            Part::Ascii => " as characters",
        };
        v.note = Some((
            if cut < end {
                format!("Copied the first {} of {} selected{how} (copy limit)", size(cut - start), size(end - start))
            } else {
                format!("Copied {}{how}", size(cut - start))
            },
            Tone::Info,
        ));
        iced::clipboard::write(text)
    }

    /// Ctrl+wheel over an image: one zoom step per notch, around the pointer.
    fn viewer_zoom_wheel(&mut self, notches: f32) -> Task<Message> {
        if !self.ws.modifiers.control() || notches == 0.0 {
            return Task::none();
        }
        let anchor = self.ws.screen.viewer().and_then(|v| v.pointer);
        self.viewer_zoom_at(anchor, |z| Some(z * ZOOM_STEP.powf(notches)))
    }

    /// Sets the image zoom from the current scale, keeping the view centre in place.
    fn viewer_set_zoom(&mut self, zoom: impl FnOnce(f32) -> Option<f32>) -> Task<Message> {
        self.viewer_zoom_at(None, zoom)
    }

    /// Sets the image zoom from the current scale (the fit scale when
    /// fitted); `None` = fit. The image point under `anchor` (view
    /// coordinates; `None` = the view centre) stays where it is.
    /// No-op unless an image is shown.
    fn viewer_zoom_at(&mut self, anchor: Option<Point>, zoom: impl FnOnce(f32) -> Option<f32>) -> Task<Message> {
        let Some(v) = self.ws.screen.viewer() else { return Task::none() };
        let Some((w, h)) = v.image_size() else { return Task::none() };
        let fit = self.viewer_fit_scale(v, (w, h));
        let view = self.body_size(v);
        let Some(v) = self.ws.screen.viewer_mut() else { return Task::none() };
        let old = v.zoom.unwrap_or(fit);
        // In fit mode nothing is scrolled.
        let offset = if v.zoom.is_some() { v.offset } else { AbsoluteOffset { x: 0.0, y: 0.0 } };
        v.zoom = zoom(old).map(|z| z.clamp(ZOOM_MIN, ZOOM_MAX));
        let Some(new) = v.zoom else { return Task::none() };
        let p = anchor.unwrap_or(Point::new(view.width / 2.0, view.height / 2.0));
        v.offset = AbsoluteOffset {
            x: zoom_offset(w as f32, view.width, old, new, offset.x, p.x),
            y: zoom_offset(h as f32, view.height, old, new, offset.y, p.y),
        };
        operation::scroll_to(v.widget_id(IMAGE_SCROLL), v.offset)
    }

    /// Size of the area between the header and the footer / find box.
    fn viewer_body_size(&self) -> Size {
        self.ws.screen.viewer().map_or(Size::new(1.0, 1.0), |v| self.body_size(v))
    }

    fn body_size(&self, v: &Viewer) -> Size {
        let search = if v.search.is_some() { SEARCH_H } else { 0.0 };
        let window = self.viewer_window(v);
        Size::new(window.width.max(1.0), (window.height - VIEWER_CHROME_H - search).max(1.0))
    }

    /// Scrollbar: `at` is a row of a whole file, else a byte of the file;
    /// infinite = the end.
    fn viewer_seek(&mut self, at: f32) {
        let Some(v) = self.ws.screen.viewer_mut() else { return };
        let Some(doc) = v.doc_arc() else { return };
        if at.is_infinite() {
            // Like End, keeping the horizontal scroll.
            if doc.has_after() {
                let want = doc.size.saturating_sub(WINDOW - 64 * 1024);
                v.load_window(want, want);
            }
            return self.viewer_scroll(isize::MAX);
        }
        if doc.is_whole() {
            v.top = at.round() as usize;
        } else {
            let byte = (at.max(0.0) as u64).min(doc.size);
            if (doc.base()..doc.end()).contains(&byte) {
                v.top = doc.row_of(v.mode, byte);
            } else {
                v.load_window(byte.saturating_sub(WINDOW / 2), byte);
            }
        }
        // Clamps to the last page and slides the window near its edges.
        self.viewer_scroll(0);
    }

    fn viewer_wheel(&mut self, lines: f32) {
        // The rendered view scrolls itself.
        if self.ws.screen.viewer().is_some_and(|v| v.rendered) {
            return;
        }
        self.viewer_scroll((-lines * 3.0).round() as isize);
    }

    pub(super) fn viewer_key(&mut self, key: &keyboard::Key, mods: keyboard::Modifiers, text: Option<&str>) -> Task<Message> {
        let named = match key {
            keyboard::Key::Named(n) => Some(*n),
            _ => None,
        };
        let rows = self.viewer_rows() as isize;
        let ctrl = mods.control();
        // `key` is the key without Shift; "/" is Shift+7 on many layouts, so it comes from the typed text.
        let ch = match key {
            keyboard::Key::Character(_) if text == Some("/") && !ctrl => Some("/".to_owned()),
            keyboard::Key::Character(c) => Some(c.to_lowercase()),
            _ => None,
        };
        if self.ws.screen.viewer().is_some_and(|v| v.rendered && v.search.is_none()) {
            if let Some(task) = self.viewer_markdown_key(named, ch.as_deref(), mods) {
                return task;
            }
        }
        let Some(v) = self.ws.screen.viewer_mut() else { return Task::none() };

        if v.search.is_some() {
            match named {
                Some(Named::Escape) => v.search = None,
                Some(Named::F3) => return self.viewer_find(!mods.shift()),
                _ => {}
            }
            return Task::none();
        }

        if ctrl && (ch.as_deref() == Some("c") || named == Some(Named::Insert)) {
            return self.viewer_copy();
        }
        if ctrl && ch.as_deref() == Some("a") {
            self.viewer_select_all();
            return Task::none();
        }
        if ctrl && ch.as_deref() == Some("f") {
            v.search = Some(v.query.clone());
            return v.focus_search();
        }
        let typed = ch.filter(|_| !ctrl && !mods.alt());
        if let Some(task) = self.viewer_image_key(named, typed.as_deref()) {
            return task;
        }
        let max_left = self.viewer_max_left();
        let Some(v) = self.ws.screen.viewer_mut() else { return Task::none() };
        match (named, typed.as_deref()) {
            // Esc drops a selection before it closes.
            (Some(Named::Escape), _) if v.sel.is_some() => v.sel = None,
            (Some(Named::Escape), _) | (_, Some("q")) => self.close_viewer(),
            (_, Some("d")) if v.window.is_none() => return self.detach_viewer(),
            (Some(Named::ArrowDown), _) => self.viewer_scroll(1),
            (Some(Named::ArrowUp), _) => self.viewer_scroll(-1),
            (Some(Named::PageDown), _) => self.viewer_scroll(rows),
            (Some(Named::PageUp), _) => self.viewer_scroll(-rows),
            (Some(Named::Home), _) => self.viewer_home_end(false),
            (Some(Named::End), _) => self.viewer_home_end(true),
            (Some(Named::ArrowRight), _) if !v.wrap => v.left = (v.left + H_STEP).min(max_left.max(v.left)),
            (Some(Named::ArrowLeft), _) if !v.wrap => v.left = v.left.saturating_sub(H_STEP),
            (Some(Named::Space), _) | (_, Some("n")) => {
                if v.index + 1 < v.files.len() {
                    let next = v.index + 1;
                    return self.viewer_show(next);
                }
            }
            (Some(Named::Backspace), _) | (_, Some("p")) => {
                if v.index > 0 {
                    let prev = v.index - 1;
                    return self.viewer_show(prev);
                }
            }
            (_, Some("1")) => {
                v.rendered = false;
                self.viewer_mode(Mode::Text);
            }
            (_, Some("3")) => {
                v.rendered = false;
                self.viewer_mode(Mode::Hex);
            }
            (_, Some("5")) => self.viewer_markdown(),
            (_, Some("w")) => {
                v.wrap = !v.wrap;
                v.left = 0;
            }
            (_, Some("c")) => v.note = Some((toggle_case(v), Tone::Info)),
            (Some(Named::F7), _) | (_, Some("f" | "/")) => {
                v.search = Some(v.query.clone());
                return v.focus_search();
            }
            (Some(Named::F3), _) => return self.viewer_find(!mods.shift()),
            _ => {}
        }
        Task::none()
    }

    fn viewer_mode(&mut self, mode: Mode) {
        let Some(v) = self.ws.screen.viewer_mut() else { return };
        let Some(doc) = v.doc() else { return };
        if v.mode == mode {
            return;
        }
        // Keep roughly the same place in the file.
        v.top = doc.row_of(mode, doc.row_byte(v.mode, v.top));
        v.mode = mode;
        // The selection covers the same bytes in the other mode.
        if let Some(s) = &mut v.sel {
            s.part = if mode == Mode::Text { Part::Text } else { Part::Hex };
        }
        v.left = 0;
        v.hit = None;
    }

    fn viewer_search_input(&mut self, text: String) {
        if let Some(v) = self.ws.screen.viewer_mut() {
            v.search = Some(text);
        }
    }

    /// Enter in the search box: remember the query, close the box, find.
    fn viewer_submit(&mut self) -> Task<Message> {
        if let Some(v) = self.ws.screen.viewer_mut() {
            if let Some(q) = v.search.take() {
                if q != v.query {
                    v.hit = None;
                }
                v.query = q;
            }
        }
        self.viewer_find(true)
    }

    /// Finds the next (or previous) match of the last query, wrapping
    /// around the file once.
    fn viewer_find(&mut self, forward: bool) -> Task<Message> {
        let (rows, cols) = (self.viewer_rows(), self.viewer_cols());
        let Some(v) = self.ws.screen.viewer_mut() else { return Task::none() };
        if v.query.is_empty() {
            v.search = Some(String::new());
            return operation::focus(v.widget_id(SEARCH_INPUT));
        }
        if v.rendered && v.md.is_some() {
            return self.viewer_md_find(forward);
        }
        let Some(doc) = v.doc_arc() else { return Task::none() };
        if !doc.is_whole() {
            return self.viewer_find_in_file(doc, forward);
        }
        let row_start = |row: usize| match v.mode {
            Mode::Text => doc.line_start(row),
            Mode::Hex => row * HEX_WIDTH,
        };
        let from = match v.hit.filter(|h| h.mode == v.mode) {
            Some(h) if forward => h.start + 1,
            Some(h) => h.start,
            None => row_start(v.top),
        };
        let mut wrapped = false;
        let hit = doc.find(v.mode, &v.query, from, v.case, forward).or_else(|| {
            wrapped = true;
            doc.find(v.mode, &v.query, if forward { 0 } else { usize::MAX }, v.case, forward)
        });
        let Some(hit) = hit else {
            v.note = Some((format!("\"{}\" not found", v.query), Tone::Error));
            return Task::none();
        };
        self.viewer_show_hit(hit, wrapped, (rows, cols));
        Task::none()
    }

    /// Searches a large file on a worker thread, window by window.
    fn viewer_find_in_file(&mut self, doc: Arc<Document>, forward: bool) -> Task<Message> {
        let Some(v) = self.ws.screen.viewer_mut() else { return Task::none() };
        let from = match v.hit.filter(|h| h.mode == v.mode) {
            Some(h) => match h.mode {
                Mode::Text => doc.byte_of(if forward { h.start + 1 } else { h.start }),
                Mode::Hex => doc.base() + h.start as u64 + u64::from(forward),
            },
            None => doc.row_byte(v.mode, v.top),
        };
        v.cancel_search();
        let cancel = Arc::new(AtomicBool::new(false));
        v.cancel = cancel.clone();
        v.searching = true;
        let token = cancel.clone();
        v.note = Some((format!("Searching for \"{}\"…", v.query), Tone::Info));
        let (path, encoding, mode, query, case, size, seq) =
            (v.source(), doc.encoding, v.mode, v.query.clone(), v.case, doc.size, v.seq);
        Task::perform(
            async move {
                let (tx, rx) = iced::futures::channel::oneshot::channel();
                std::thread::spawn(move || {
                    let find = |from| viewer::find_in_file(&path, encoding, mode, &query, from, case, forward, &cancel);
                    let result = find(from).and_then(|found| match found {
                        Some((doc, hit)) => Ok(Some((Arc::new(doc), hit, false))),
                        None if cancel.load(Ordering::Relaxed) => Ok(None),
                        None => Ok(find(if forward { 0 } else { size })?.map(|(doc, hit)| (Arc::new(doc), hit, true))),
                    });
                    let _ = tx.send(result.map_err(|e| e.to_string()));
                });
                rx.await.unwrap_or_else(|_| Err("search thread failed".into()))
            },
            move |result| Message::Viewer(ViewerMsg::Found(seq, result, token.clone())),
        )
    }

    /// Result of a large-file search; `search` tells it from older ones.
    fn viewer_found(&mut self, seq: u64, result: Result<Option<Found>, String>, search: &Arc<AtomicBool>) {
        let dims = (self.viewer_rows(), self.viewer_cols());
        let Some(v) = self.ws.screen.viewer_mut().filter(|v| v.seq == seq) else { return };
        if !Arc::ptr_eq(&v.cancel, search) || search.load(Ordering::Relaxed) {
            return;
        }
        v.searching = false;
        match result {
            Ok(Some((doc, hit, wrapped))) => {
                v.content = Content::Loaded(Loaded::Doc(doc));
                v.mode = hit.mode;
                self.viewer_show_hit(hit, wrapped, dims);
            }
            Ok(None) => v.note = Some((format!("\"{}\" not found", v.query), Tone::Error)),
            Err(e) => v.note = Some((format!("Search failed: {e}"), Tone::Error)),
        }
    }

    /// Scrolls `hit` (in the current document) into view and marks it.
    fn viewer_show_hit(&mut self, hit: Hit, wrapped: bool, (rows, cols): (usize, usize)) {
        let Some(v) = self.ws.screen.viewer_mut() else { return };
        let Some(doc) = v.doc_arc() else { return };
        let row = match v.mode {
            Mode::Text => doc.line_of(hit.start),
            Mode::Hex => hit.start / HEX_WIDTH,
        };
        if row < v.top || row >= v.top + rows {
            v.top = row.saturating_sub(rows / 3);
        }
        if v.mode == Mode::Text && !v.wrap {
            let line = doc.line(row);
            let col = viewer::column_of(line, hit.start - doc.line_start(row));
            if col < v.left || col + v.query.chars().count() > v.left + cols {
                v.left = col.saturating_sub(8);
            }
        }
        v.hit = Some(hit);
        v.note = wrapped.then(|| ("Search wrapped around".to_string(), Tone::Info));
    }

    pub(super) fn viewer_view<'a>(&'a self, v: &'a Viewer) -> Element<'a, Message> {
        let name = v.file_name();
        let mut info = vec![format!("{} / {}", v.index + 1, v.files.len())];
        match &v.content {
            Content::Loaded(Loaded::Doc(doc)) if v.rendered => {
                info.push(rc_core::format::size(doc.size));
                info.push("Markdown".into());
                if let Some((a, b)) = v.mds.sel.filter(|(a, b)| a != b) {
                    let n = a.leaf.abs_diff(b.leaf) + 1;
                    info.push(if n > 1 { format!("{n} blocks selected") } else { "Text selected".to_string() });
                }
            }
            Content::Loaded(Loaded::Doc(doc)) => {
                info.push(rc_core::format::size(doc.size));
                info.push(match v.mode {
                    Mode::Text => format!("Text · {}", doc.encoding.label()),
                    Mode::Hex => "Hex".into(),
                });
                if v.wrap && v.mode == Mode::Text {
                    info.push("Wrap".into());
                }
                if let Some((a, b)) = v.sel.filter(|s| !s.is_empty()).map(|s| s.range()) {
                    info.push(format!("{} selected", rc_core::format::size(b.min(doc.size) - a.min(doc.size))));
                }
                if !doc.is_whole() && doc.size > 0 {
                    let at = doc.row_byte(v.mode, v.top);
                    info.push(format!("{}%", at * 100 / doc.size));
                }
            }
            Content::Loaded(Loaded::Image { width, height, .. }) => {
                info.push(format!("{width} × {height}"));
                let scale = v.zoom.unwrap_or_else(|| self.viewer_fit_scale(v, (*width, *height)));
                let pct = format!("{:.0}%", scale * 100.0);
                info.push(if v.zoom.is_none() { format!("Fit {pct}") } else { pct });
            }
            _ => {}
        }
        let mut top = row![
            text(name).size(14).wrapping(Wrapping::None),
            crate::theme::hspace(Length::Fill),
            text(info.join("   ")).size(12).color(theme::c().muted).wrapping(Wrapping::None),
        ]
        .spacing(16)
        .align_y(Alignment::Center);
        // Over the panels: a button that moves it into a window of its own (D).
        if v.window.is_none() {
            let detach = iced::widget::button(text("Window").size(12).wrapping(Wrapping::None))
                .on_press(Message::Run(Command::DetachViewer))
                .padding([0, 8])
                .style(theme::flat);
            let tip = "Move the viewer to a window of its own (D)".to_owned();
            top = top.push(Self::tipped_text(detach.into(), tip, iced::widget::tooltip::Position::Bottom));
        }
        let header = container(top)
        .padding([6, 12])
        .clip(true)
        .style(filled(theme::c().header));

        let body: Element<'a, Message> = match &v.content {
            Content::Loading => center(text("Loading…").size(13).color(theme::c().muted)).into(),
            Content::Failed(e) => center(text(format!("Can't open: {e}")).size(13).color(theme::c().error)).into(),
            Content::Loaded(Loaded::Image { handle, width, height }) => match v.zoom {
                None => center(
                    image(handle.clone()).content_fit(ContentFit::ScaleDown).filter_method(image::FilterMethod::Linear),
                )
                .padding(8)
                .into(),
                Some(zoom) => {
                    zoomed_image(handle, *width as f32 * zoom, *height as f32 * zoom, zoom, v.widget_id(IMAGE_SCROLL))
                }
            },
            Content::Loaded(Loaded::Doc(_)) if v.rendered && v.md.is_some() => markdown_body(v, self.md_toc),
            Content::Loaded(Loaded::Doc(doc)) => self.text_body(v, doc),
        };
        let mut body = mouse_area(container(body).width(Length::Fill).height(Length::Fill).style(filled(theme::c().panel)));
        if v.pan.is_some() {
            body = body.interaction(mouse::Interaction::Grabbing);
        } else if self.can_pan(v) {
            body = body.interaction(mouse::Interaction::Grab);
        }
        let body = body
            .on_move(|at| Message::Viewer(ViewerMsg::Pointer(Some(at))))
            .on_exit(Message::Viewer(ViewerMsg::Pointer(None)))
            .on_scroll(|delta| {
                Message::Viewer(ViewerMsg::Wheel(match delta {
                    mouse::ScrollDelta::Lines { y, .. } => y,
                    mouse::ScrollDelta::Pixels { y, .. } => y / LINE_H / 3.0,
                }))
            });

        let mut page = column![header, body];
        if let Some(query) = &v.search {
            page = page.push(
                container(
                    row![
                        text("Find:").size(13),
                        text_input("text to find", query)
                            .id(v.widget_id(SEARCH_INPUT))
                            .on_input(|text| Message::Viewer(ViewerMsg::Search(text)))
                            .on_submit(Message::Viewer(ViewerMsg::Find))
                            .padding(5)
                            .size(13)
                            .style(theme::input),
                        iced::widget::checkbox(v.case).label("Match case")
                            .on_toggle(|_| Message::Viewer(ViewerMsg::ToggleCase))
                            .size(14)
                            .text_size(12),
                        text("Enter / F3: next \u{b7} Shift+F3: previous \u{b7} Esc: close")
                            .size(12)
                            .color(theme::c().muted),
                    ]
                    .spacing(8)
                    .align_y(Alignment::Center),
                )
                .padding([4, 12])
                .height(SEARCH_H)
                .style(filled(theme::c().header)),
            );
        }
        const IMAGE: &[theme::Hint] = &[
            (&["Esc"], "close"),
            (&["\u{2190}", "\u{2192}"], "prev/next image"),
            (&["N", "P"], "next/prev file"),
            (&["+", "-", "Ctrl+wheel"], "zoom"),
            (&["0"], "fit"),
            (&["1"], "actual size"),
            (&[], "drag to pan"),
        ];
        const RENDERED: &[theme::Hint] = &[
            (&["Esc"], "close"),
            (&["N", "P"], "next/prev file"),
            (&["1"], "source"),
            (&["3"], "hex"),
            (&["F7"], "find"),
            (&["F3", "Shift+F3"], "next/prev"),
            (&["C"], "match case"),
            (&[], "drag select"),
            (&[], "triple-click block"),
            (&["Ctrl+C"], "copy"),
            (&["Ctrl+T"], "contents"),
            (&[], "click a link to open it"),
        ];
        const MARKDOWN: &[theme::Hint] = &[
            (&["Esc"], "close"),
            (&["N", "P"], "next/prev file"),
            (&["1"], "text"),
            (&["3"], "hex"),
            (&["5"], "Markdown"),
            (&["W"], "wrap"),
            (&["F7"], "find"),
            (&["F3", "Shift+F3"], "next/prev"),
            (&["C"], "match case"),
            (&[], "drag select"),
            (&["Ctrl+C"], "copy"),
        ];
        const PLAIN: &[theme::Hint] = &[
            (&["Esc"], "close"),
            (&["N", "P"], "next/prev file"),
            (&["1"], "text"),
            (&["3"], "hex"),
            (&["W"], "wrap"),
            (&["F7"], "find"),
            (&["F3", "Shift+F3"], "next/prev"),
            (&["C"], "match case"),
            (&[], "drag select"),
            (&["Ctrl+C"], "copy"),
        ];
        let help = if v.image_size().is_some() {
            IMAGE
        } else if v.rendered {
            RENDERED
        } else if v.md.is_some() {
            MARKDOWN
        } else {
            PLAIN
        };
        let footer: Element<'a, Message> = match &v.note {
            Some((msg, tone)) => text(msg.as_str())
                .size(12)
                .color(if *tone == Tone::Error { theme::c().error } else { theme::c().text })
                .into(),
            None => theme::key_hints_row(help, self.viewer_window(v).width - 24.0),
        };
        page = page.push(container(footer).padding([4, 12]).width(Length::Fill).clip(true).style(filled(theme::c().header)));
        container(page).width(Length::Fill).height(Length::Fill).style(filled(theme::c().bg)).into()
    }

    fn text_body<'a>(&'a self, v: &'a Viewer, doc: &'a Document) -> Element<'a, Message> {
        let cols = self.cols_of(v);
        self.responsive(move |size| {
            let rows = (size.height / LINE_H).ceil() as usize;
            let sel = v.sel.filter(|s| !s.is_empty()).map(|s| s.range());
            let lines: Vec<Element<'a, Message>> = match v.mode {
                Mode::Text => {
                    // The selection as text offsets of this window (clamped to it).
                    let sel = sel.map(|(a, b)| (doc.text_of(a), doc.text_of(b)));
                    text_rows(doc, v, cols, rows)
                        .into_iter()
                        .map(|r| {
                            let len = r.shown.chars().count();
                            // Line columns to this row's columns; a wrapped row
                            // that isn't the line's last ends at its text.
                            let clip = |(a, b): (usize, usize)| {
                                let (a, b) = (a.saturating_sub(r.col), b.saturating_sub(r.col));
                                let b = if r.last { b } else { b.min(len) };
                                (a < b).then_some((a, b))
                            };
                            let line = doc.line(r.line);
                            let hits: Vec<_> = v
                                .hit
                                .filter(|h| h.mode == Mode::Text && doc.line_of(h.start) == r.line)
                                .and_then(|h| {
                                    let start = doc.line_start(r.line);
                                    clip((viewer::column_of(line, h.start - start), viewer::column_of(line, h.end - start)))
                                })
                                .into_iter()
                                .collect();
                            let sel: Vec<_> =
                                sel.and_then(|(a, b)| doc.selected_cols(r.line, a, b)).and_then(clip).into_iter().collect();
                            row_text(r.shown, &sel, &hits)
                        })
                        .collect()
                }
                Mode::Hex => {
                    let end = (v.top + rows).min(doc.rows(v.mode));
                    (v.top..end)
                        .map(|i| {
                            let off = doc.row_byte(Mode::Hex, i);
                            let len = (doc.end() - off).min(HEX_WIDTH as u64);
                            // File offsets `a..b` as byte indexes of this row.
                            let spans = |(a, b): (u64, u64)| {
                                let (a, b) = (a.clamp(off, off + len) - off, b.clamp(off, off + len) - off);
                                viewer::hex_spans(off, a as usize, b as usize)
                            };
                            let hits = v
                                .hit
                                .filter(|h| h.mode == Mode::Hex)
                                .map(|h| spans((doc.base() + h.start as u64, doc.base() + h.end as u64)))
                                .unwrap_or_default();
                            let sel = sel.map(spans).unwrap_or_default();
                            row_text(doc.hex_row(i), &sel, &hits)
                        })
                        .collect()
                }
            };
            let lines = container(Column::with_children(lines).width(Length::Fill))
                .padding([0, 12])
                .width(Length::Fill)
                .height(Length::Fill)
                .clip(true);
            // Whole files scroll by rows; in a large file's window the bar
            // stands for bytes of the whole file (see `viewer_seek`).
            let full = (size.height / LINE_H).floor().max(1.0);
            let (offset, visible, total) = if doc.is_whole() {
                (v.top as f32, full, doc.rows(v.mode) as f32)
            } else {
                let per_row = (doc.end() - doc.base()) as f32 / doc.rows(v.mode).max(1) as f32;
                (doc.row_byte(v.mode, v.top) as f32, per_row * full, doc.size as f32)
            };
            // The bar's end is the file's end (the visible bytes are only estimated).
            let end = total - visible;
            scrollbar::attach(lines, offset, visible, total, move |at| {
                Message::Viewer(ViewerMsg::Seek(if at >= end { f32::INFINITY } else { at }))
            })
        })
        .into()
    }
}

/// The rendered Markdown of `v`, scrolling vertically, with the contents
/// sidebar (`toc`: open, else collapsed to a strip) when it has headings.
/// The widgets are built again only when the file, theme, block selection
/// or find matches change, not on every redraw; the sidebar's when its
/// current entry does.
fn markdown_body(v: &Viewer, toc: bool) -> Element<'_, Message> {
    let Some(md) = &v.md else { return crate::theme::sized_space(Length::Fill, Length::Fill).into() };
    let m = &v.mds;
    // Rebuilt only when what it shows changes: not on pointer moves.
    let sel = m.sel.map(|(a, b)| (a.min(b), a.max(b))).filter(|(a, b)| a != b);
    let hover = markdown::copy_hover(&md.copyable, m.hover);
    let key = (v.seq, Arc::as_ptr(md) as usize, markdown::theme_key(), sel, m.generation, m.hit, hover, m.copied);
    let marks = markdown::Marks { sel, select: true, hits: &m.hits, current: m.hit, hover, copied: m.copied };
    let body = scrollable::Scrollable::new(crate::scroll_layer::scrolled(lazy(key, move |_| markdown::view(&md.blocks, marks)).into()))
        .id(v.widget_id(MARKDOWN_SCROLL))
        .direction(Direction::Vertical(scrollbar::bar()))
        .style(scrollbar::style)
        .auto_scroll(true)
        .on_scroll(|viewport| Message::Viewer(ViewerMsg::MdScrolled(viewport)))
        .width(Length::Fill)
        .height(Length::Fill);
    if !md.has_toc() {
        return body.into();
    }
    let current = m.tops.as_ref().filter(|_| toc).and_then(|t| markdown::toc_current(&t.tops, m.offset, m.jumped));
    let key = (Arc::as_ptr(md) as usize, markdown::theme_key(), toc, current);
    let side = lazy(key, move |_| markdown::toc_view(&md.toc, current, toc));
    row![side, body].height(Length::Fill).into()
}

/// Finds all matches of the query in the rendered Markdown of `v` (none current yet).
/// Flips case-sensitive search; in rendered Markdown the matches on show
/// follow the new setting. Returns the note to show.
fn toggle_case(v: &mut Viewer) -> String {
    v.case = !v.case;
    let mut note = format!("Case-sensitive search {}", if v.case { "on" } else { "off" });
    if v.rendered && v.mds.found.is_some() {
        let at = v.mds.hit.and_then(|k| v.mds.hits.get(k)).map(|h| (h.leaf, h.piece, h.start));
        md_search(v);
        let hits = &v.mds.hits;
        let next = at.map(|at| hits.partition_point(|h| (h.leaf, h.piece, h.start) < at));
        v.mds.hit = next.filter(|&k| k < hits.len());
        note += &format!(" · {} match{}", hits.len(), if hits.len() == 1 { "" } else { "es" });
    }
    note
}

/// Scroll speed (pixels per tick) of a selection drag `depth` pixels into an edge band.
fn md_edge_speed(depth: f32) -> f32 {
    4.0 + depth.clamp(0.0, MD_EDGE) * 1.2
}

/// Schedules the next tick of scrolling at an edge.
fn md_edge_schedule(m: &mut MdState) -> Task<Message> {
    m.edge_gen += 1;
    let n = m.edge_gen;
    m.edge_tick = Some(n);
    delayed(MD_EDGE_TICK, Message::Viewer(ViewerMsg::MdAutoScroll(n)))
}

fn md_search(v: &mut Viewer) {
    let Some(md) = &v.md else { return };
    v.mds.hits = markdown::find(&md.leaves, &v.query, v.case);
    v.mds.found = Some((v.query.clone(), v.case));
    v.mds.hit = None;
    v.mds.generation += 1;
}

/// The file a relative link `target` in the file `from` points at
/// (`#anchor` and `?query` dropped, `%xx` decoded, `..` resolved); `None`
/// for links with a scheme or to a place in the same file.
fn link_path(from: &Path, target: &str) -> Option<PathBuf> {
    let target = target.split(['#', '?']).next().unwrap_or("");
    // A scheme (mailto:, ftp:, ...), but not a drive letter.
    let scheme = target.find(':').is_some_and(|i| i > 1);
    if target.is_empty() || scheme {
        return None;
    }
    let target = percent_decode(target);
    let mut path = PathBuf::new();
    for part in from.parent()?.join(&target).components() {
        match part {
            std::path::Component::ParentDir => {
                path.pop();
            }
            std::path::Component::CurDir => {}
            other => path.push(other),
        }
    }
    Some(path)
}

/// The heading a link `target` points at: its `#fragment`, `%xx` decoded
/// (`None` for none or an empty one).
fn link_fragment(target: &str) -> Option<String> {
    let (_, fragment) = target.split_once('#')?;
    Some(percent_decode(fragment)).filter(|f| !f.is_empty())
}

/// `%xx` escapes decoded (invalid ones kept as they are).
fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = |b: u8| (b as char).to_digit(16);
        match (bytes[i], bytes.get(i + 1).copied().and_then(hex), bytes.get(i + 2).copied().and_then(hex)) {
            (b'%', Some(a), Some(b)) => {
                out.push((a * 16 + b) as u8);
                i += 3;
            }
            (b, _, _) => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// An image drawn at `w` x `h` pixels, centred when smaller than the view
/// and scrollable both ways when larger.
fn zoomed_image<'a>(
    handle: &'a image::Handle,
    w: f32,
    h: f32,
    zoom: f32,
    id: iced::widget::Id,
) -> Element<'a, Message> {
    let filter = if zoom >= 2.0 { image::FilterMethod::Nearest } else { image::FilterMethod::Linear };
    responsive(move |size| {
        let picture = image(handle.clone()).width(w).height(h).content_fit(ContentFit::Fill).filter_method(filter);
        scrollable::Scrollable::new(container(picture).center_x(w.max(size.width)).center_y(h.max(size.height)))
            .id(id.clone())
            .direction(Direction::Both { vertical: scrollbar::bar(), horizontal: scrollbar::bar() })
            .style(scrollbar::style)
            .on_scroll(|viewport| Message::Viewer(ViewerMsg::Panned(viewport.absolute_offset())))
            .width(Length::Fill)
            .height(Length::Fill)
            .into()
    })
    .into()
}

/// A screen row of the text view: display text of line `line` from
/// display column `col`; `last` = it ends that line (not wrapped on).
struct TextRow {
    line: usize,
    col: usize,
    shown: String,
    last: bool,
}

/// The first `max` screen rows of the text view from row `v.top`: one per
/// line scrolled by `v.left`, or each line word-wrapped at `cols` columns.
/// Drawing and mouse hit-testing both use it, so they agree.
fn text_rows(doc: &Document, v: &Viewer, cols: usize, max: usize) -> Vec<TextRow> {
    let mut out = Vec::new();
    let mut i = v.top;
    while out.len() < max && i < doc.rows(Mode::Text) {
        let line = doc.line(i);
        if v.wrap {
            let full: Vec<char> = viewer::display_line(line, 0, WRAP_MAX).chars().collect();
            let points = viewer::wrap_points(&full.iter().collect::<String>(), cols);
            for (k, &p) in points.iter().enumerate() {
                let end = points.get(k + 1).copied().unwrap_or(full.len());
                let last = k + 1 == points.len();
                out.push(TextRow { line: i, col: p, shown: full[p..end].iter().collect(), last });
                if out.len() >= max {
                    break;
                }
            }
        } else {
            out.push(TextRow { line: i, col: v.left, shown: viewer::display_line(line, v.left, cols), last: true });
        }
        i += 1;
    }
    out
}

/// A monospace viewer row: plain text, or spans when parts are selected or
/// find hits.
pub(super) fn row_text<'a>(shown: String, sel: &[(usize, usize)], hits: &[(usize, usize)]) -> Element<'a, Message> {
    if sel.is_empty() && hits.is_empty() {
        text(if shown.is_empty() { " ".to_string() } else { shown })
            .font(Font::MONOSPACE)
            .size(FONT_SIZE)
            .line_height(iced::Pixels(LINE_H))
            .wrapping(Wrapping::None)
            .into()
    } else {
        rich_text(highlight(&shown, sel, hits))
            .font(Font::MONOSPACE)
            .size(FONT_SIZE)
            .line_height(iced::Pixels(LINE_H))
            .wrapping(Wrapping::None)
            .into()
    }
}

/// Splits `s` into spans: character ranges in `sel` drawn as selected, in
/// `hits` as find hits (on top). A selection reaching past the text (a
/// line break) shows as one selected blank.
fn highlight<'a>(s: &str, sel: &[(usize, usize)], hits: &[(usize, usize)]) -> Vec<Span<'a, Message, Font>> {
    let mut chars: Vec<char> = s.chars().collect();
    if sel.iter().any(|&(_, b)| b > chars.len()) {
        chars.push(' ');
    }
    let mut class = vec![0u8; chars.len()];
    for (marks, c) in [(sel, 1), (hits, 2)] {
        for &(a, b) in marks {
            class[a.min(chars.len())..b.min(chars.len())].fill(c);
        }
    }
    let colors = theme::c();
    let mut spans = Vec::new();
    let mut pos = 0;
    while pos < chars.len() {
        let end = (pos..chars.len()).find(|&k| class[k] != class[pos]).unwrap_or(chars.len());
        let span = Span::new(chars[pos..end].iter().collect::<String>());
        spans.push(match class[pos] {
            1 => span.background(colors.cursor),
            2 => span.color(colors.bg).background(colors.selected),
            _ => span,
        });
        pos = end;
    }
    if spans.is_empty() {
        spans.push(Span::new(" "));
    }
    spans
}

/// New scroll offset along one axis when an image `size` pixels long, shown
/// in a view `view` long (centred when smaller), goes from scale `old` to
/// `new`, keeping the image point under view position `p` in place.
fn zoom_offset(size: f32, view: f32, old: f32, new: f32, offset: f32, p: f32) -> f32 {
    let lead = |scale: f32| ((view - size * scale) / 2.0).max(0.0);
    let content = |scale: f32| (size * scale).max(view);
    let u = ((offset + p - lead(old)) / old).clamp(0.0, size);
    (u * new + lead(new) - p).clamp(0.0, content(new) - view)
}

#[cfg(test)]
mod tests {
    use super::{link_fragment, link_path, percent_decode, zoom_offset};
    use std::path::{Path, PathBuf};

    #[test]
    fn markdown_link_paths() {
        let from = Path::new(r"C:\docs\guide\README.md");
        assert_eq!(link_path(from, "other.md"), Some(PathBuf::from(r"C:\docs\guide\other.md")));
        assert_eq!(link_path(from, "../up/My%20File.md#part"), Some(PathBuf::from(r"C:\docs\up\My File.md")));
        assert_eq!(link_path(from, "./a/b.md?x=1"), Some(PathBuf::from(r"C:\docs\guide\a\b.md")));
        assert_eq!(link_path(from, "#section"), None);
        assert_eq!(link_path(from, "mailto:me@x.org"), None);
        assert_eq!(percent_decode("100%"), "100%");
        assert_eq!(link_path(from, "other.md#1-can-the-hex"), Some(PathBuf::from(r"C:\docs\guide\other.md")));
    }

    #[test]
    fn markdown_link_fragments() {
        assert_eq!(link_fragment("#section").as_deref(), Some("section"));
        assert_eq!(link_fragment("other.md#part-2").as_deref(), Some("part-2"));
        assert_eq!(link_fragment("a.md?x=1#frag").as_deref(), Some("frag"));
        assert_eq!(link_fragment("#%C3%BCber-uns").as_deref(), Some("über-uns"));
        assert_eq!(link_fragment("#"), None);
        assert_eq!(link_fragment("other.md"), None);
    }

    #[test]
    fn zoom_keeps_point_under_pointer() {
        // 1000 px image, 500 px view, 1x -> 2x with the pointer at 100 px and
        // offset 200: image point 300 must stay at view position 100.
        let o = zoom_offset(1000.0, 500.0, 1.0, 2.0, 200.0, 100.0);
        assert_eq!(o, 500.0);
    }

    #[test]
    fn zoom_from_centred_small_image() {
        // 100 px image in a 500 px view sits at 200..300; pointer at its
        // centre (250) zoomed 10x: image centre (50 -> 500) under 250.
        let o = zoom_offset(100.0, 500.0, 1.0, 10.0, 0.0, 250.0);
        assert_eq!(o, 250.0);
    }

    #[test]
    fn zoom_clamps_to_content() {
        assert_eq!(zoom_offset(1000.0, 500.0, 1.0, 2.0, 0.0, 0.0), 0.0);
        assert_eq!(zoom_offset(1000.0, 500.0, 1.0, 2.0, 500.0, 500.0), 1500.0);
        // Zooming out below the view size: nothing to scroll.
        assert_eq!(zoom_offset(1000.0, 500.0, 1.0, 0.25, 500.0, 250.0), 0.0);
    }
}

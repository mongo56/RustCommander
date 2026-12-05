//! Rendered Markdown for the viewer (key 5, the default for .md files):
//! `parse` turns the text into a small list of blocks once per load, `view`
//! builds the widgets in a MarkText-like reading column. No HTML rendering
//! (raw HTML shows as text), no images (alt text only), no math.

use super::md_text::MdText;
use super::viewer::ViewerMsg;
use super::Message;
use crate::theme::{self, filled, hspace, sized_space, vspace, Colors};
use iced::advanced::layout::{self, Layout};
use iced::advanced::widget::{self, tree, Tree, Widget};
use iced::advanced::{overlay, renderer, Clipboard, Shell};
use iced::alignment::Horizontal;
use iced::font::{Style as FontStyle, Weight};
use iced::widget::text::{LineHeight, Span, Wrapping};
use iced::widget::{column, container, mouse_area, row, stack, text, Column, Row};
use iced::{Border, Element, Font, Length, Padding, Rectangle};
use pulldown_cmark::{Alignment, Event, Options, Parser, Tag, TagEnd};
use std::cell::Cell;
use std::hash::{Hash, Hasher};
use std::iter::Peekable;
use std::path::Path;

/// Larger Markdown files open in Text mode (rendering huge docs is slow).
pub(super) const MD_LIMIT: u64 = 2 << 20;
/// Width of the reading column.
const MAX_W: f32 = 800.0;
const BODY_SIZE: f32 = 15.0;
const CODE_SIZE: f32 = 13.0;
const BODY: Font = Font::with_name("Segoe UI");

/// A `.md` / `.markdown` file (any case).
pub(super) fn is_markdown(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("md") || e.eq_ignore_ascii_case("markdown"))
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Style {
    pub bold: bool,
    pub italic: bool,
    pub strike: bool,
    pub code: bool,
    /// Alt text of an image.
    pub image: bool,
}

/// A run of text in one style; `link` is the target it opens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Inline {
    pub text: String,
    pub style: Style,
    pub link: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    /// A task list item: done or not.
    pub task: Option<bool>,
    pub blocks: Vec<Block>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Block {
    /// Level 1-6.
    Heading(u8, Vec<Inline>),
    Paragraph(Vec<Inline>),
    /// A fenced or indented code block.
    Code(String),
    /// Raw HTML, shown as text.
    Html(String),
    Quote(Vec<Block>),
    /// `start` is the first number of a numbered list.
    List { start: Option<u64>, items: Vec<Item> },
    Table { align: Vec<Horizontal>, head: Vec<Vec<Inline>>, rows: Vec<Vec<Vec<Inline>>> },
    Rule,
}

/// Parses Markdown (CommonMark with tables, task lists, strikethrough).
pub(super) fn parse(src: &str) -> Vec<Block> {
    let options = Options::ENABLE_TABLES | Options::ENABLE_TASKLISTS | Options::ENABLE_STRIKETHROUGH;
    let mut md = Md { ev: Parser::new_ext(src, options).peekable(), nest: Nest::default(), links: Vec::new(), alts: Vec::new(), task: None };
    let mut out = Vec::new();
    md.blocks(&mut out);
    out
}

/// Open inline tags.
#[derive(Default)]
struct Nest {
    bold: u32,
    italic: u32,
    strike: u32,
    image: u32,
}

struct Md<'a> {
    ev: Peekable<Parser<'a>>,
    nest: Nest,
    /// Targets of the open links.
    links: Vec<String>,
    /// Text length where each open image's alt text starts.
    alts: Vec<usize>,
    /// Task marker of the list item being read.
    task: Option<bool>,
}

fn is_inline(event: &Event) -> bool {
    match event {
        Event::Start(tag) => matches!(
            tag,
            Tag::Emphasis | Tag::Strong | Tag::Strikethrough | Tag::Superscript | Tag::Subscript | Tag::Link { .. } | Tag::Image { .. }
        ),
        Event::End(tag) => matches!(
            tag,
            TagEnd::Emphasis | TagEnd::Strong | TagEnd::Strikethrough | TagEnd::Superscript | TagEnd::Subscript | TagEnd::Link | TagEnd::Image
        ),
        Event::Text(_)
        | Event::Code(_)
        | Event::InlineHtml(_)
        | Event::InlineMath(_)
        | Event::SoftBreak
        | Event::HardBreak
        | Event::FootnoteReference(_)
        | Event::TaskListMarker(_) => true,
        _ => false,
    }
}

impl Md<'_> {
    /// Blocks up to the end of the enclosing container (consumed) or of the text.
    fn blocks(&mut self, out: &mut Vec<Block>) {
        while let Some(event) = self.ev.peek() {
            if is_inline(event) {
                // Text right inside a container: a tight list item.
                let spans = self.inlines();
                if !spans.is_empty() {
                    out.push(Block::Paragraph(spans));
                }
                continue;
            }
            let Some(event) = self.ev.next() else { break };
            match event {
                Event::End(_) => return,
                Event::Start(Tag::Paragraph) => {
                    let spans = self.inlines();
                    self.skip_end();
                    if !spans.is_empty() {
                        out.push(Block::Paragraph(spans));
                    }
                }
                Event::Start(Tag::Heading { level, .. }) => {
                    let spans = self.inlines();
                    self.skip_end();
                    out.push(Block::Heading(level as u8, spans));
                }
                Event::Start(Tag::BlockQuote(_)) => {
                    let mut inner = Vec::new();
                    self.blocks(&mut inner);
                    out.push(Block::Quote(inner));
                }
                Event::Start(Tag::CodeBlock(_)) => out.push(Block::Code(self.raw())),
                Event::Start(Tag::HtmlBlock) => out.push(Block::Html(self.raw())),
                Event::Start(Tag::MetadataBlock(_)) => {
                    self.raw();
                }
                Event::Start(Tag::List(start)) => {
                    let items = self.items();
                    out.push(Block::List { start, items });
                }
                Event::Start(Tag::Table(align)) => out.push(self.table(align)),
                // Other containers (footnote definitions, ...): their blocks.
                Event::Start(_) => self.blocks(out),
                Event::Rule => out.push(Block::Rule),
                Event::Html(t) | Event::DisplayMath(t) => out.push(Block::Html(t.trim_end().to_string())),
                _ => {}
            }
        }
    }

    /// Skips to the end of the current block (its End consumed).
    fn skip_end(&mut self) {
        for event in self.ev.by_ref() {
            if matches!(event, Event::End(_)) {
                break;
            }
        }
    }

    /// The text of a code or HTML block, up to its end.
    fn raw(&mut self) -> String {
        let mut s = String::new();
        for event in self.ev.by_ref() {
            match event {
                Event::End(_) => break,
                Event::Text(t) | Event::Html(t) => s.push_str(&t),
                _ => {}
            }
        }
        s.truncate(s.trim_end_matches(['\n', '\r']).len());
        s
    }

    fn items(&mut self) -> Vec<Item> {
        let mut items = Vec::new();
        while let Some(event) = self.ev.next() {
            match event {
                Event::Start(Tag::Item) => {
                    // An outer item's marker survives the nested list.
                    let outer = self.task.take();
                    let mut blocks = Vec::new();
                    self.blocks(&mut blocks);
                    let task = std::mem::replace(&mut self.task, outer);
                    items.push(Item { task, blocks });
                }
                _ => break,
            }
        }
        items
    }

    fn table(&mut self, align: Vec<Alignment>) -> Block {
        let (mut head, mut rows, mut row) = (Vec::new(), Vec::new(), Vec::new());
        while let Some(event) = self.ev.next() {
            match event {
                Event::Start(Tag::TableCell) => {
                    let cell = self.inlines();
                    self.skip_end();
                    row.push(cell);
                }
                Event::End(TagEnd::TableHead) => head = std::mem::take(&mut row),
                Event::End(TagEnd::TableRow) => rows.push(std::mem::take(&mut row)),
                Event::End(TagEnd::Table) => break,
                _ => {}
            }
        }
        let align = align
            .into_iter()
            .map(|a| match a {
                Alignment::Center => Horizontal::Center,
                Alignment::Right => Horizontal::Right,
                Alignment::None | Alignment::Left => Horizontal::Left,
            })
            .collect();
        Block::Table { align, head, rows }
    }

    fn style(&self) -> Style {
        let n = &self.nest;
        Style { bold: n.bold > 0, italic: n.italic > 0, strike: n.strike > 0, code: false, image: n.image > 0 }
    }

    /// Adds text in the current style, merged into the last run if it has the same style.
    fn push(&self, out: &mut Vec<Inline>, text: &str, style: Style) {
        let link = self.links.last().cloned();
        match out.last_mut() {
            Some(last) if last.style == style && last.link == link => last.text.push_str(text),
            _ if text.is_empty() => {}
            _ => out.push(Inline { text: text.to_string(), style, link }),
        }
    }

    /// Inline content up to the first event that isn't inline (not consumed).
    fn inlines(&mut self) -> Vec<Inline> {
        let mut out = Vec::new();
        while self.ev.peek().is_some_and(is_inline) {
            let Some(event) = self.ev.next() else { break };
            let style = self.style();
            match event {
                Event::Text(t) | Event::InlineHtml(t) | Event::InlineMath(t) => self.push(&mut out, &t, style),
                Event::Code(t) => self.push(&mut out, &t, Style { code: true, ..style }),
                Event::SoftBreak => self.push(&mut out, " ", style),
                Event::HardBreak => self.push(&mut out, "\n", style),
                Event::FootnoteReference(name) => self.push(&mut out, &format!("[^{name}]"), style),
                Event::TaskListMarker(done) => self.task = Some(done),
                Event::Start(Tag::Strong) => self.nest.bold += 1,
                Event::End(TagEnd::Strong) => self.nest.bold = self.nest.bold.saturating_sub(1),
                Event::Start(Tag::Emphasis) => self.nest.italic += 1,
                Event::End(TagEnd::Emphasis) => self.nest.italic = self.nest.italic.saturating_sub(1),
                Event::Start(Tag::Strikethrough) => self.nest.strike += 1,
                Event::End(TagEnd::Strikethrough) => self.nest.strike = self.nest.strike.saturating_sub(1),
                Event::Start(Tag::Link { dest_url, .. }) => self.links.push(dest_url.to_string()),
                Event::End(TagEnd::Link) => {
                    self.links.pop();
                }
                Event::Start(Tag::Image { .. }) => {
                    self.nest.image += 1;
                    self.alts.push(out.iter().map(|i: &Inline| i.text.len()).sum());
                }
                Event::End(TagEnd::Image) => {
                    let start = self.alts.pop().unwrap_or(0);
                    if out.iter().map(|i| i.text.len()).sum::<usize>() == start {
                        self.push(&mut out, "image", style);
                    }
                    self.nest.image = self.nest.image.saturating_sub(1);
                }
                _ => {}
            }
        }
        out
    }
}

/// What a selectable leaf of the rendered view is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Text,
    /// Code or raw HTML: copied verbatim.
    Code,
    /// A table row: one piece per cell, copied tab-separated.
    Row,
}

/// A selectable block of the rendered view, in document order: a paragraph
/// (also in a list item or quote), heading, code or HTML block, or table row.
/// Find searches it and copy writes it out.
#[derive(Debug, Clone, PartialEq)]
pub struct Leaf {
    pub kind: Kind,
    /// Plain text of each separately drawn part: the cells of a table row, else one.
    pub pieces: Vec<String>,
    /// Put before the text when copied: list indentation and marker.
    pub prefix: String,
    /// The leaves of one list (with its nested lists) or table share it.
    pub group: Option<usize>,
}

/// A parsed Markdown file: its blocks and their selectable leaves.
#[derive(Debug)]
pub struct Doc {
    pub blocks: Vec<Block>,
    pub leaves: Vec<Leaf>,
    /// Leaf ranges (start, end exclusive) of the blocks with a copy button: code blocks and quotes.
    pub copyable: Vec<(usize, usize)>,
    /// The headings of levels 1-3, in document order (the contents sidebar).
    pub toc: Vec<TocEntry>,
    /// Every heading's link anchor (GitHub's `slug` of its text, made unique)
    /// and its leaf, in document order.
    pub anchors: Vec<(String, usize)>,
}

/// A heading listed in the contents sidebar.
#[derive(Debug, Clone, PartialEq)]
pub struct TocEntry {
    /// 1-3.
    pub level: u8,
    pub text: String,
    /// Its leaf (an index of `Doc::leaves`).
    pub leaf: usize,
}

/// Deepest heading level the contents sidebar lists.
const TOC_LEVELS: u8 = 3;

/// The sidebar is shown for documents with at least this many listed headings.
pub(super) const TOC_MIN: usize = 2;

pub(super) fn parse_doc(src: &str) -> Doc {
    let blocks = parse(src);
    let flat = flatten(&blocks);
    Doc { blocks, leaves: flat.out, copyable: flat.ranges, toc: flat.toc, anchors: flat.anchors }
}

impl Doc {
    /// Whether the contents sidebar is shown (when it is enabled).
    pub(super) fn has_toc(&self) -> bool {
        self.toc.len() >= TOC_MIN
    }

    /// The leaf of the heading a link fragment (`%xx` already decoded)
    /// names, compared without regard to case. Failing an exact match, runs
    /// of `-` count as one: other generators slug "B: Path" as `b--path`.
    pub(super) fn anchor_leaf(&self, fragment: &str) -> Option<usize> {
        let want = fragment.to_lowercase();
        let loose = |s: &str| s.split('-').filter(|p| !p.is_empty()).collect::<Vec<_>>().join("-");
        let exact = self.anchors.iter().find(|(a, _)| *a == want);
        exact.or_else(|| self.anchors.iter().find(|(a, _)| loose(a) == loose(&want))).map(|&(_, leaf)| leaf)
    }
}

/// GitHub's anchor for a heading with the plain text `text`: lower case,
/// spaces to `-`, punctuation and symbols other than `-` and `_` dropped
/// (letters and digits of any script kept).
pub(super) fn slug(text: &str) -> String {
    text.trim()
        .to_lowercase()
        .chars()
        .filter_map(|c| match c {
            '-' | '_' => Some(c),
            c if c.is_whitespace() => Some('-'),
            // Combining marks (decomposed accents) belong to their letter.
            c if c.is_alphanumeric() || ('\u{300}'..='\u{36f}').contains(&c) => Some(c),
            _ => None,
        })
        .collect()
}

/// `slug` made unique among `seen` (GitHub: `-1`, `-2`, ... for repeats), and added to it.
fn unique_slug(text: &str, seen: &mut std::collections::HashSet<String>) -> String {
    let base = slug(text);
    let mut out = base.clone();
    let mut n = 0;
    while seen.contains(&out) {
        n += 1;
        out = format!("{base}-{n}");
    }
    seen.insert(out.clone());
    out
}

fn plain(inlines: &[Inline]) -> String {
    inlines.iter().map(|i| i.text.as_str()).collect()
}

/// Byte length of `plain(inlines)`.
fn text_len(inlines: &[Inline]) -> usize {
    inlines.iter().map(|i| i.text.len()).sum()
}

#[derive(Default)]
struct Flat {
    out: Vec<Leaf>,
    /// Leaf ranges of code blocks and quotes.
    ranges: Vec<(usize, usize)>,
    groups: usize,
    /// List marker for the next leaf (the first of a list item).
    marker: Option<String>,
    /// Headings of levels 1-3.
    toc: Vec<TocEntry>,
    /// Every heading's anchor and leaf, and the anchors given so far.
    anchors: Vec<(String, usize)>,
    slugs: std::collections::HashSet<String>,
}

impl Flat {
    fn group(&mut self) -> usize {
        self.groups += 1;
        self.groups
    }

    fn push(&mut self, kind: Kind, pieces: Vec<String>, depth: usize, group: Option<usize>) {
        let prefix = match self.marker.take() {
            Some(m) => "  ".repeat(depth.saturating_sub(1)) + &m,
            None => "  ".repeat(depth),
        };
        self.out.push(Leaf { kind, pieces, prefix, group });
    }

    /// In the order `Ctx::block` numbers the leaves it draws.
    fn blocks(&mut self, blocks: &[Block], depth: usize, group: Option<usize>) {
        for b in blocks {
            match b {
                Block::Heading(level, s) => {
                    let text = plain(s);
                    if *level <= TOC_LEVELS && !text.trim().is_empty() {
                        // On one line (a hard break in a heading is rare).
                        let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
                        self.toc.push(TocEntry { level: *level, text: line, leaf: self.out.len() });
                    }
                    let anchor = unique_slug(&text, &mut self.slugs);
                    self.anchors.push((anchor, self.out.len()));
                    self.push(Kind::Text, vec![text], depth, group);
                }
                Block::Paragraph(s) => self.push(Kind::Text, vec![plain(s)], depth, group),
                Block::Code(t) => {
                    self.ranges.push((self.out.len(), self.out.len() + 1));
                    self.push(Kind::Code, vec![t.clone()], depth, group);
                }
                Block::Html(t) => self.push(Kind::Code, vec![t.clone()], depth, group),
                Block::Quote(inner) => {
                    let start = self.out.len();
                    self.blocks(inner, depth, group);
                    if self.out.len() > start {
                        self.ranges.push((start, self.out.len()));
                    }
                }
                Block::List { start, items } => {
                    let group = Some(group.unwrap_or_else(|| self.group()));
                    for (k, item) in items.iter().enumerate() {
                        self.marker = Some(match (item.task, start) {
                            (Some(true), _) => "[x] ".into(),
                            (Some(false), _) => "[ ] ".into(),
                            (None, Some(n)) => format!("{}. ", n + k as u64),
                            (None, None) => "- ".into(),
                        });
                        self.blocks(&item.blocks, depth + 1, group);
                        self.marker = None;
                    }
                }
                Block::Table { head, rows, .. } => {
                    if table_columns(head, rows) == 0 {
                        continue;
                    }
                    let group = Some(self.group());
                    for cells in std::iter::once(head).chain(rows) {
                        self.push(Kind::Row, cells.iter().map(|c| plain(c)).collect(), 0, group);
                    }
                }
                Block::Rule => {}
            }
        }
    }
}

/// The selectable leaves of `blocks`, in document order.
#[cfg(test)]
pub(super) fn leaves(blocks: &[Block]) -> Vec<Leaf> {
    flatten(blocks).out
}

/// The leaves, the leaf ranges of the code blocks and quotes (copy
/// buttons) and the headings of the contents sidebar.
fn flatten(blocks: &[Block]) -> Flat {
    let mut flat = Flat::default();
    flat.blocks(blocks, 0, None);
    flat
}

/// `hover` if it is a leaf of one of the `ranges` (a block with a copy
/// button): the part of the hover the view depends on.
pub(super) fn copy_hover(ranges: &[(usize, usize)], hover: Option<usize>) -> Option<usize> {
    hover.filter(|h| ranges.iter().any(|&(a, b)| a <= *h && *h < b))
}

/// A find match: in leaf `leaf`, its piece `piece` (a table cell, else 0),
/// bytes `start..end` of the piece's plain text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Hit {
    pub leaf: usize,
    pub piece: usize,
    pub start: usize,
    pub end: usize,
}

/// All matches of `query` (`case`: case-sensitive), in document order; a
/// match never spans leaves or cells.
pub(super) fn find(leaves: &[Leaf], query: &str, case: bool) -> Vec<Hit> {
    let mut hits = Vec::new();
    if query.is_empty() {
        return hits;
    }
    for (leaf, l) in leaves.iter().enumerate() {
        for (piece, hay) in l.pieces.iter().enumerate() {
            let mut from = 0;
            while from < hay.len() {
                let Some((start, end)) = rc_core::viewer::find_text(hay, query, from, case, true) else { break };
                hits.push(Hit { leaf, piece, start, end });
                from = end.max(start + 1);
            }
        }
    }
    hits
}

/// `leaves` as plain text for the clipboard: headings without `#`, list
/// items with their marker and indentation, code verbatim, table cells
/// tab-separated; the lines of one list or table one per line, other blocks
/// separated by a blank line.
pub(super) fn copy_text(leaves: &[Leaf]) -> String {
    let mut out = String::new();
    for (k, l) in leaves.iter().enumerate() {
        if k > 0 {
            let same = l.group.is_some() && l.group == leaves[k - 1].group;
            out.push_str(if same { "\n" } else { "\n\n" });
        }
        match l.kind {
            Kind::Text => {
                out.push_str(&l.prefix);
                out.push_str(l.pieces.first().map_or("", String::as_str));
            }
            Kind::Code => out.push_str(l.pieces.first().map_or("", String::as_str)),
            Kind::Row => out.push_str(&l.pieces.join("\t")),
        }
    }
    out
}

/// A place in the text of the rendered view: byte `byte` of piece `piece`
/// (a table cell, else 0) of leaf `leaf`, in the plain text `Leaf::pieces`
/// holds (which is the text each piece's widget draws). Ordered as in the
/// document.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Pos {
    pub leaf: usize,
    pub piece: usize,
    pub byte: usize,
}

/// What a selection drag extends by: characters, words (it began with a
/// double-click) or whole leaves (a triple-click or a press on a block's gutter).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unit {
    Char,
    Word,
    Block,
}

/// The start and end of leaf `leaf`'s text.
pub(super) fn leaf_range(leaves: &[Leaf], leaf: usize) -> (Pos, Pos) {
    let pieces = leaves.get(leaf).map_or(&[][..], |l| l.pieces.as_slice());
    let piece = pieces.len().saturating_sub(1);
    (Pos { leaf, piece: 0, byte: 0 }, Pos { leaf, piece, byte: pieces.last().map_or(0, String::len) })
}

/// Everything: from the start of the first leaf to the end of the last.
pub(super) fn all_range(leaves: &[Leaf]) -> Option<(Pos, Pos)> {
    let last = leaves.len().checked_sub(1)?;
    Some((leaf_range(leaves, 0).0, leaf_range(leaves, last).1))
}

/// Byte range of the word at byte `at` of `s`: a run of letters, digits
/// and `_`, of white space, or a single other character (the one at `at`,
/// or before it at the end of the text).
pub(super) fn word_at(s: &str, at: usize) -> (usize, usize) {
    #[derive(PartialEq)]
    enum Class {
        Word,
        Space,
        Other,
    }
    let class = |c: char| {
        if c.is_alphanumeric() || c == '_' {
            Class::Word
        } else if c.is_whitespace() {
            Class::Space
        } else {
            Class::Other
        }
    };
    let mut at = at.min(s.len());
    while !s.is_char_boundary(at) {
        at -= 1;
    }
    let Some((start, c)) = s[at..].chars().next().map(|c| (at, c)).or_else(|| s[..at].char_indices().next_back()) else {
        return (0, 0);
    };
    let k = class(c);
    if k == Class::Other {
        return (start, start + c.len_utf8());
    }
    let begin = s[..start].char_indices().rev().take_while(|&(_, c)| class(c) == k).last().map_or(start, |(i, _)| i);
    let end = s[start..].char_indices().find(|&(_, c)| class(c) != k).map_or(s.len(), |(i, _)| start + i);
    (begin, end)
}

/// The range of `unit` around `pos`: the place itself, its word, or its leaf.
pub(super) fn unit_range(leaves: &[Leaf], unit: Unit, pos: Pos) -> (Pos, Pos) {
    match unit {
        Unit::Char => (pos, pos),
        Unit::Word => {
            let s = leaves.get(pos.leaf).and_then(|l| l.pieces.get(pos.piece)).map_or("", String::as_str);
            let (a, b) = word_at(s, pos.byte);
            (Pos { byte: a, ..pos }, Pos { byte: b, ..pos })
        }
        Unit::Block => leaf_range(leaves, pos.leaf),
    }
}

/// The selection (anchor, head) a drag makes when it began on the unit
/// range `anchor` and is now at `head`: from the far side of the anchor's
/// range to the far side of the head's.
pub(super) fn drag_range(leaves: &[Leaf], unit: Unit, anchor: (Pos, Pos), head: Pos) -> (Pos, Pos) {
    let (hs, he) = unit_range(leaves, unit, head);
    if head >= anchor.0 { (anchor.0, he.max(anchor.1)) } else { (anchor.1, hs) }
}

/// Byte `byte` of `s`, clamped into it and back to a character boundary.
fn floor(s: &str, byte: usize) -> usize {
    let mut at = byte.min(s.len());
    while !s.is_char_boundary(at) {
        at -= 1;
    }
    at
}

/// The text between places `a` and `b` (either way round) as `copy_text`
/// writes it: the first and last leaves cut there (the first keeps its list
/// marker only when the selection begins at its start and goes past it, or
/// covers it), the leaves in between whole.
pub(super) fn copy_range(leaves: &[Leaf], a: Pos, b: Pos) -> String {
    let (start, end) = (a.min(b), a.max(b));
    if leaves.is_empty() || start == end {
        return String::new();
    }
    let last = leaves.len() - 1;
    if start.leaf > last {
        return String::new();
    }
    let end = end.min(leaf_range(leaves, last).1);
    let mut part: Vec<Leaf> = leaves[start.leaf..=end.leaf].to_vec();
    let whole_end = end >= leaf_range(leaves, end.leaf).1;
    let tail = part.last_mut().expect("at least one leaf");
    tail.pieces.truncate(end.piece + 1);
    if let Some(p) = tail.pieces.last_mut() {
        let cut = floor(p, end.byte);
        p.truncate(cut);
    }
    let head = &mut part[0];
    let at_start = start.piece == 0 && start.byte == 0;
    let n = start.piece.min(head.pieces.len().saturating_sub(1));
    head.pieces.drain(..n);
    if let Some(p) = head.pieces.first_mut() {
        let cut = floor(p, start.byte);
        p.drain(..cut);
    }
    if !(at_start && (start.leaf < end.leaf || whole_end)) {
        head.prefix.clear();
    }
    copy_text(&part)
}

/// Id of the container around the leaf holding the current find match.
const HIT_ID: &str = "viewer-md-hit";

/// Where the current match's leaf is (its top and height, in the
/// scrollable's content coordinates) and the scroll state, in pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Located {
    pub top: f32,
    pub height: f32,
    /// Height of the visible area.
    pub view: f32,
    /// Current scroll offset.
    pub offset: f32,
    /// Height of the whole content.
    pub content: f32,
}

/// Finds the current match's leaf (as drawn by the last `view`) in the
/// scrollable `scroll`.
pub(super) fn locate(scroll: iced::widget::Id) -> iced::Task<Option<Located>> {
    use iced::advanced::widget::{self, operation, Operation};
    use iced::{Rectangle, Vector};

    struct Locate {
        scroll: widget::Id,
        target: widget::Id,
        frame: Option<(Rectangle, Rectangle, Vector)>,
        found: Option<Located>,
    }

    impl Operation<Option<Located>> for Locate {
        fn traverse(&mut self, operate: &mut dyn FnMut(&mut dyn Operation<Option<Located>>)) {
            // Nothing left to look for once the match's leaf is found.
            if self.found.is_none() {
                operate(self);
            }
        }

        fn scrollable(
            &mut self,
            id: Option<&widget::Id>,
            bounds: Rectangle,
            content: Rectangle,
            translation: Vector,
            _state: &mut dyn operation::Scrollable,
        ) {
            if id == Some(&self.scroll) {
                self.frame = Some((bounds, content, translation));
            }
        }

        fn container(&mut self, id: Option<&widget::Id>, bounds: Rectangle) {
            if self.found.is_some() {
                return;
            }
            if id == Some(&self.target) {
                if let Some((view, content, t)) = self.frame {
                    let top = bounds.y - content.y;
                    self.found =
                        Some(Located { top, height: bounds.height, view: view.height, offset: t.y, content: content.height });
                }
            }
        }

        fn finish(&self) -> operation::Outcome<Option<Located>> {
            operation::Outcome::Some(self.found)
        }
    }

    widget::operate(Locate { scroll, target: widget::Id::new(HIT_ID), frame: None, found: None })
}

/// About how far (pixels) into its leaf the match `hit` is: its line in a
/// code block, else the top.
pub(super) fn hit_depth(leaves: &[Leaf], hit: Hit) -> f32 {
    match leaves.get(hit.leaf) {
        Some(l) if l.kind == Kind::Code => {
            let lines = l.pieces.first().map_or(0, |t| t[..hit.start.min(t.len())].matches('\n').count());
            12.0 + lines as f32 * CODE_SIZE * 1.5
        }
        _ => 0.0,
    }
}

/// New scroll offset that shows the match `depth` pixels into the leaf
/// `at`, or `None` when it is visible already. A leaf that fits is shown
/// whole, a third of the way down when it has to move.
pub(super) fn scroll_target(at: Located, depth: f32) -> Option<f32> {
    let max = (at.content - at.view).max(0.0);
    let (top, bottom) = (at.offset, at.offset + at.view);
    let want = if at.height <= at.view {
        if at.top >= top && at.top + at.height <= bottom {
            return None;
        }
        at.top - (at.view - at.height) / 3.0
    } else {
        let point = at.top + depth;
        // The match's line (about 30 px) inside the visible area.
        if point >= top && point + 30.0 <= bottom {
            return None;
        }
        point - at.view / 3.0
    };
    Some(want.clamp(0.0, max))
}

/// Id of the container around the heading that is leaf `leaf`.
fn heading_id(leaf: usize) -> String {
    format!("viewer-md-h{leaf}")
}

/// Where the headings of the contents sidebar are, for one layout of the
/// view (pixels).
#[derive(Debug, Clone, PartialEq)]
pub struct Tops {
    /// Top of each entry's heading in the scrollable's content (an entry's
    /// heading that wasn't found gets the previous one's top).
    pub tops: Vec<f32>,
    /// Size of the whole content: the layout `tops` belong to.
    pub width: f32,
    pub content: f32,
    /// Height of the visible area.
    pub view: f32,
}

impl Tops {
    /// Whether these were measured for content of this size.
    pub(super) fn fits(&self, width: f32, content: f32) -> bool {
        (self.width - width).abs() < 0.5 && (self.content - content).abs() < 0.5
    }
}

/// Finds the headings that are the leaves `leaves` (as drawn by the last
/// `view`) in the scrollable `scroll`.
pub(super) fn heading_tops(scroll: iced::widget::Id, leaves: &[usize]) -> iced::Task<Option<Tops>> {
    use iced::advanced::widget::{self, operation, Operation};
    use iced::Rectangle;
    use std::collections::HashMap;

    struct Measure {
        scroll: widget::Id,
        /// Heading container id to its entry.
        ids: HashMap<widget::Id, usize>,
        frame: Option<(Rectangle, Rectangle)>,
        tops: Vec<Option<f32>>,
    }

    impl Operation<Option<Tops>> for Measure {
        fn traverse(&mut self, operate: &mut dyn FnMut(&mut dyn Operation<Option<Tops>>)) {
            operate(self);
        }

        fn scrollable(
            &mut self,
            id: Option<&widget::Id>,
            bounds: Rectangle,
            content: Rectangle,
            _translation: iced::Vector,
            _state: &mut dyn operation::Scrollable,
        ) {
            if id == Some(&self.scroll) {
                self.frame = Some((bounds, content));
            }
        }

        fn container(&mut self, id: Option<&widget::Id>, bounds: Rectangle) {
            if let (Some(k), Some((_, content))) = (id.and_then(|id| self.ids.get(id)), self.frame) {
                self.tops[*k] = Some(bounds.y - content.y);
            }
        }

        fn finish(&self) -> operation::Outcome<Option<Tops>> {
            let Some((view, content)) = self.frame else { return operation::Outcome::Some(None) };
            let mut last = 0.0;
            let tops = self
                .tops
                .iter()
                .map(|t| {
                    last = t.unwrap_or(last);
                    last
                })
                .collect();
            let (width, content, view) = (content.width, content.height, view.height);
            operation::Outcome::Some(Some(Tops { tops, width, content, view }))
        }
    }

    let ids = leaves.iter().enumerate().map(|(k, &leaf)| (widget::Id::from(heading_id(leaf)), k)).collect();
    widget::operate(Measure { scroll, ids, frame: None, tops: vec![None; leaves.len()] })
}

/// How far (pixels) below the top of the view a heading jumped to from the
/// sidebar is, and the heading of the section being read may be.
pub(super) const TOC_MARGIN: f32 = 12.0;

/// Scroll offset that puts entry `k`'s heading at the top of the view.
pub(super) fn toc_jump(at: &Tops, k: usize) -> Option<f32> {
    let top = *at.tops.get(k)?;
    Some((top - TOC_MARGIN).clamp(0.0, (at.content - at.view).max(0.0)))
}

/// The entry of the section being read at scroll offset `offset`: the last
/// heading at or above the top of the view (plus `TOC_MARGIN`). The entry
/// last jumped to (`jumped`: it and the offset it scrolled to) stays
/// current while the view is still there, though a heading near the end
/// may not reach the top.
pub(super) fn toc_current(tops: &[f32], offset: f32, jumped: Option<(usize, f32)>) -> Option<usize> {
    if let Some((k, _)) = jumped.filter(|&(k, y)| k < tops.len() && (offset - y).abs() < 1.0) {
        return Some(k);
    }
    // Twice the margin: a heading jumped to counts even if the scroll is off by a few pixels.
    tops.partition_point(|&t| t <= offset + TOC_MARGIN * 2.0).checked_sub(1)
}

/// Width of the contents sidebar, and of the strip that reopens it when collapsed.
pub(super) const TOC_W: f32 = 240.0;
pub(super) const TOC_STRIP: f32 = 24.0;

/// The contents sidebar: the headings, `current` highlighted, with a
/// collapse button; or, when not `open`, a strip with a button to reopen
/// it. Its right edge is a line.
pub(super) fn toc_view(toc: &[TocEntry], current: Option<usize>, open: bool) -> Element<'static, Message> {
    use iced::widget::{button, scrollable, tooltip};
    let c = theme::c();
    let toggle = |label: &'static str, tip: &'static str| -> Element<'static, Message> {
        tooltip(
            button(text(label).size(13).font(BODY).wrapping(Wrapping::None))
                .on_press(Message::Viewer(ViewerMsg::MdTocToggle))
                .padding([0, 6])
                .style(theme::drive(false)),
            container(text(tip).size(12)).padding([3, 8]).style(theme::drag_label),
            tooltip::Position::Right,
        )
        .gap(4)
        .into()
    };
    let line = container(hspace(1)).width(1).height(Length::Fill).style(filled(c.border));
    if !open {
        let strip = container(toggle("»", "Contents (Ctrl+T)"))
            .padding([6, 0])
            .center_x(Length::Fixed(TOC_STRIP - 1.0))
            .height(Length::Fill)
            .style(filled(c.header));
        return row![strip, line].into();
    }
    let head = row![
        text("Contents").size(12).font(BODY).color(c.muted).wrapping(Wrapping::None),
        hspace(Length::Fill),
        toggle("«", "Hide the contents (Ctrl+T)"),
    ]
    .align_y(iced::Alignment::Center)
    .padding(Padding { top: 6.0, right: 6.0, bottom: 4.0, left: 12.0 });
    let entries = Column::with_children(toc.iter().enumerate().map(|(k, e)| {
        let now = current == Some(k);
        let indent = 8.0 + 14.0 * f32::from(e.level.saturating_sub(1));
        let color = if now || e.level < 3 { c.text } else { c.muted };
        let font = if e.level == 1 { Font { weight: Weight::Semibold, ..BODY } } else { BODY };
        let label = text(e.text.clone()).size(13).font(font).color(color).wrapping(Wrapping::None);
        button(container(label).width(Length::Fill).clip(true))
            .on_press(Message::Viewer(ViewerMsg::MdToc(k)))
            .width(Length::Fill)
            .padding(Padding { top: 3.0, right: 6.0, bottom: 3.0, left: indent })
            .style(theme::side_entry(now))
            .into()
    }))
    .spacing(1)
    .padding(Padding { top: 0.0, right: 10.0, bottom: 8.0, left: 6.0 });
    let list = scrollable(scrolled(entries.into()))
        .direction(scrollable::Direction::Vertical(crate::scrollbar::bar()))
        .style(crate::scrollbar::style)
        .height(Length::Fill);
    let side =
        container(column![head, list]).width(Length::Fixed(TOC_W - 1.0)).height(Length::Fill).style(filled(c.header));
    row![side, line].into()
}

/// Changes when the theme's colours do (the cached widgets use them).
pub(super) fn theme_key() -> u64 {
    let c = theme::c();
    let mut h = std::collections::hash_map::DefaultHasher::new();
    for color in [c.text, c.muted, c.accent, c.panel, c.header, c.border, c.bg, c.selected, c.cursor] {
        for x in [color.r, color.g, color.b, color.a] {
            x.to_bits().hash(&mut h);
        }
    }
    h.finish()
}

/// What the view marks besides the text: the selection (start and end, in
/// order), the find matches (in document order) and the current one (an
/// index of `hits`).
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct Marks<'a> {
    pub sel: Option<(Pos, Pos)>,
    /// The text reports pointer positions for selecting (off in quick view).
    pub select: bool,
    pub hits: &'a [Hit],
    pub current: Option<usize>,
    /// The leaf under the pointer: the code blocks and quotes holding it show a copy button.
    pub hover: Option<usize>,
    /// First leaf of the block just copied (its button shows a check).
    pub copied: Option<usize>,
}

/// A find match in a piece: bytes `start..end`, and whether it is the current one.
type Mark = (usize, usize, bool);

/// State while building the view: the colours, the marks, and the number
/// of the next leaf (counted in the order of `leaves`).
struct Ctx<'a> {
    c: Colors,
    marks: Marks<'a>,
    next: Cell<usize>,
}

/// The content of a scrollable (the document, the contents sidebar), drawn in a layer
/// of its own whose bounds change by a hair whenever the scroll offset does.
///
/// For the software renderer: iced's tiny-skia compositor redraws only the
/// damage, diffed item by item within a layer that keeps its bounds. A
/// scroll moves every item, and the many small rectangles that diff gives
/// (20 to 30 per frame) were each drawn by going over all layers again, a
/// full-window clip mask per layer and per text crossing the rectangle's
/// edge: 70+ ms a frame for a long document. A layer whose bounds changed is
/// damaged whole instead, one rectangle. The layer is the visible part of
/// the scrollable as before, at most 0.01 pixel shorter at the bottom (the
/// clip mask isn't anti-aliased, so that's never a pixel), and the stacks in
/// the document get it as their viewport too. Nothing changes for events,
/// layout or the widget tree.
pub(super) fn scrolled(content: Element<'_, Message>) -> Element<'_, Message> {
    Element::new(Scrolled { content })
}

struct Scrolled<'a> {
    content: Element<'a, Message>,
}

impl Widget<Message, iced::Theme, iced::Renderer> for Scrolled<'_> {
    fn size(&self) -> iced::Size<Length> {
        self.content.as_widget().size()
    }

    fn size_hint(&self) -> iced::Size<Length> {
        self.content.as_widget().size_hint()
    }

    fn layout(&mut self, tree: &mut Tree, renderer: &iced::Renderer, limits: &layout::Limits) -> layout::Node {
        self.content.as_widget_mut().layout(tree, renderer, limits)
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut iced::Renderer,
        theme: &iced::Theme,
        style: &renderer::Style,
        layout: Layout<'_>,
        cursor: iced::mouse::Cursor,
        viewport: &Rectangle,
    ) {
        use iced::advanced::Renderer as _;
        // The scroll offset (the viewport is in content coordinates), spread over 0..0.01.
        let offset = viewport.y - layout.bounds().y;
        let trim = ((offset * 0.618_034).rem_euclid(1.0) * 0.01).min(viewport.height);
        let bounds = Rectangle { height: viewport.height - trim, ..*viewport };
        renderer.with_layer(bounds, |renderer| {
            self.content.as_widget().draw(tree, renderer, theme, style, layout, cursor, &bounds);
        });
    }

    fn tag(&self) -> tree::Tag {
        self.content.as_widget().tag()
    }

    fn state(&self) -> tree::State {
        self.content.as_widget().state()
    }

    fn children(&self) -> Vec<Tree> {
        self.content.as_widget().children()
    }

    fn diff(&self, tree: &mut Tree) {
        self.content.as_widget().diff(tree);
    }

    fn operate(
        &mut self,
        tree: &mut Tree,
        layout: Layout<'_>,
        renderer: &iced::Renderer,
        operation: &mut dyn widget::Operation,
    ) {
        self.content.as_widget_mut().operate(tree, layout, renderer, operation);
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &iced::Event,
        layout: Layout<'_>,
        cursor: iced::mouse::Cursor,
        renderer: &iced::Renderer,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        viewport: &Rectangle,
    ) {
        self.content.as_widget_mut().update(tree, event, layout, cursor, renderer, clipboard, shell, viewport);
    }

    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: Layout<'_>,
        cursor: iced::mouse::Cursor,
        viewport: &Rectangle,
        renderer: &iced::Renderer,
    ) -> iced::mouse::Interaction {
        self.content.as_widget().mouse_interaction(tree, layout, cursor, viewport, renderer)
    }

    fn overlay<'b>(
        &'b mut self,
        tree: &'b mut Tree,
        layout: Layout<'b>,
        renderer: &iced::Renderer,
        viewport: &Rectangle,
        translation: iced::Vector,
    ) -> Option<overlay::Element<'b, Message, iced::Theme, iced::Renderer>> {
        self.content.as_widget_mut().overlay(tree, layout, renderer, viewport, translation)
    }
}

/// The blocks in a centred reading column.
pub(super) fn view(blocks: &[Block], marks: Marks<'_>) -> Element<'static, Message> {
    view_counted(blocks, marks).0
}

/// The view, and the number of leaves it drew.
fn view_counted(blocks: &[Block], marks: Marks<'_>) -> (Element<'static, Message>, usize) {
    let ctx = Ctx { c: theme::c(), marks, next: Cell::new(0) };
    let content = Column::with_children(blocks.iter().map(|b| ctx.block(b, 0, ctx.c.text)))
        .spacing(14)
        .width(Length::Fill)
        .max_width(MAX_W);
    (container(content).center_x(Length::Fill).padding([28, 32]).into(), ctx.next.get())
}

/// How a part of a piece is drawn: selected, a find match (the current one
/// or not) or plain.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Look {
    Plain,
    Hit(bool),
    Selected,
}

/// The selected bytes of a piece (`None`: none).
type Sel = Option<(usize, usize)>;

/// A part's look: selected text like the text view's selection, the
/// current find match like the text view's, the other matches fainter.
fn marked(span: Span<'static, Message, Font>, look: Look, c: &Colors) -> Span<'static, Message, Font> {
    match look {
        Look::Selected => span.background(c.cursor),
        Look::Hit(true) => span.color(c.bg).background(c.selected),
        Look::Hit(false) => span.background(iced::Color { a: 0.4, ..c.selected }),
        Look::Plain => span,
    }
}

/// Splits bytes `start..end` of a piece at the edges of `marks` (find
/// matches) and of the selection `sel`: each part with its look (the
/// selection over the matches).
fn cut(start: usize, end: usize, marks: &[Mark], sel: Sel) -> Vec<(usize, usize, Look)> {
    let mut at = vec![start, end];
    let edges = marks.iter().map(|&(a, b, _)| (a, b)).chain(sel);
    at.extend(edges.flat_map(|(a, b)| [a, b]).filter(|&x| x > start && x < end));
    at.sort_unstable();
    at.dedup();
    at.windows(2)
        .map(|w| {
            let look = if sel.is_some_and(|(a, b)| a <= w[0] && w[1] <= b) {
                Look::Selected
            } else {
                marks.iter().find(|&&(a, b, _)| a <= w[0] && w[1] <= b).map_or(Look::Plain, |m| Look::Hit(m.2))
            };
            (w[0], w[1], look)
        })
        .collect()
}

/// Text spans of `inlines`; `bold` makes them all bold; `marks` are find
/// matches, `sel` the selected bytes. Their text is the piece's (`plain`).
fn spans(inlines: &[Inline], c: &Colors, size: f32, bold: bool, marks: &[Mark], sel: Sel) -> Vec<Span<'static, Message, Font>> {
    let mut out = Vec::new();
    let mut pos = 0;
    for i in inlines {
        let start = pos;
        pos += i.text.len();
        for (a, b, look) in cut(start, pos, marks, sel) {
            out.push(marked(styled(i, i.text[a - start..b - start].to_string(), c, size, bold), look, c));
        }
    }
    out
}

/// `text` (a part of `i`) as a span in `i`'s style.
fn styled(i: &Inline, text: String, c: &Colors, size: f32, bold: bool) -> Span<'static, Message, Font> {
    let st = i.style;
    let mut font = if st.code { Font::MONOSPACE } else { BODY };
    if st.bold || bold {
        font.weight = Weight::Bold;
    }
    if st.italic || st.image {
        font.style = FontStyle::Italic;
    }
    let mut span = Span::new(text).font(font);
    if st.code {
        span = span.size(size * 0.9).background(c.header).padding(Padding::from([0, 3]));
    }
    if st.strike {
        span = span.strikethrough(true);
    }
    if st.image {
        span = span.color(c.muted);
    }
    if let Some(url) = &i.link {
        span = span.color(c.accent).underline(true).link(Message::Viewer(ViewerMsg::Link(url.clone())));
    }
    span
}

/// Spans of monospace text (a code or HTML block), with find matches and the selection marked.
fn mono_spans(s: &str, c: &Colors, marks: &[Mark], sel: Sel) -> Vec<Span<'static, Message, Font>> {
    cut(0, s.len(), marks, sel).into_iter().map(|(a, b, look)| marked(Span::new(s[a..b].to_string()), look, c)).collect()
}

fn heading_size(level: u8) -> f32 {
    match level {
        1 => 28.0,
        2 => 22.0,
        3 => 18.0,
        4 => 16.0,
        5 => 15.0,
        _ => 14.0,
    }
}

/// A thin horizontal line.
fn hline<'a>(c: &Colors) -> Element<'a, Message> {
    container(vspace(1)).width(Length::Fill).height(1).style(filled(c.border)).into()
}

/// The number of columns of a table.
fn table_columns(head: &[Vec<Inline>], rows: &[Vec<Vec<Inline>>]) -> usize {
    head.len().max(rows.iter().map(Vec::len).max().unwrap_or(0))
}

impl Ctx<'_> {
    /// Numbers the next leaf.
    fn take(&self) -> usize {
        let i = self.next.get();
        self.next.set(i + 1);
        i
    }

    /// The selected bytes of piece `piece` (`len` bytes long) of leaf `leaf`.
    fn sel_in(&self, leaf: usize, piece: usize, len: usize) -> Sel {
        let (s, e) = self.marks.sel?;
        if (leaf, piece) < (s.leaf, s.piece) || (leaf, piece) > (e.leaf, e.piece) {
            return None;
        }
        let a = if (leaf, piece) == (s.leaf, s.piece) { s.byte.min(len) } else { 0 };
        let b = if (leaf, piece) == (e.leaf, e.piece) { e.byte.min(len) } else { len };
        (a < b).then_some((a, b))
    }

    /// Leaf `leaf` is drawn tinted: it has no text (`empty`) to show the
    /// selection with, and is in it.
    fn tinted(&self, leaf: usize, empty: bool) -> bool {
        empty && self.marks.sel.is_some_and(|(s, e)| s < e && s.leaf <= leaf && leaf <= e.leaf)
    }

    /// The text widget of piece `piece` of leaf `leaf`, in the body font.
    fn text(&self, leaf: usize, piece: usize, spans: Vec<Span<'static, Message, Font>>, size: f32, color: iced::Color) -> MdText {
        MdText::new(spans, size, BODY, color).at(self.marks.select, leaf, piece)
    }

    /// A code or HTML block's text (leaf `leaf`).
    fn mono(&self, leaf: usize, s: &str, color: iced::Color) -> MdText {
        let spans = mono_spans(s, &self.c, &self.marks(leaf, 0), self.sel_in(leaf, 0, s.len()));
        MdText::new(spans, CODE_SIZE, Font::MONOSPACE, color)
            .line_height(1.5)
            .wrapping(Wrapping::WordOrGlyph)
            .at(self.marks.select, leaf, 0)
    }

    /// The find matches in piece `piece` of leaf `leaf`.
    fn marks(&self, leaf: usize, piece: usize) -> Vec<Mark> {
        let hits = self.marks.hits;
        let from = hits.partition_point(|h| (h.leaf, h.piece) < (leaf, piece));
        hits[from..]
            .iter()
            .enumerate()
            .take_while(|(_, h)| h.leaf == leaf && h.piece == piece)
            .map(|(k, h)| (h.start, h.end, self.marks.current == Some(from + k)))
            .collect()
    }

    /// Leaf `leaf` drawn as `content`: tinted if `tint` (see `tinted`; else
    /// `content` shows the selection itself), telling the viewer when the pointer
    /// enters it (selection drags), and with the id `locate` looks for when
    /// it holds the current match.
    fn leaf(&self, leaf: usize, content: Element<'static, Message>, tint: bool) -> Element<'static, Message> {
        let mut wrap = container(content).width(Length::Fill);
        if tint {
            wrap = wrap.style(filled(self.c.cursor));
        }
        if self.marks.current.and_then(|k| self.marks.hits.get(k)).is_some_and(|h| h.leaf == leaf) {
            wrap = wrap.id(iced::widget::Id::new(HIT_ID));
        }
        mouse_area(wrap)
            .on_enter(Message::Viewer(ViewerMsg::MdEnter(leaf)))
            .on_exit(Message::Viewer(ViewerMsg::MdExit(leaf)))
            .into()
    }

    /// `content` (the block of leaves `a..b`) with a copy button in its
    /// top-right corner while the pointer is over one of its leaves.
    fn with_copy(&self, a: usize, b: usize, content: Element<'static, Message>) -> Element<'static, Message> {
        if !self.marks.hover.is_some_and(|h| a <= h && h < b) {
            // A stack all the same: the widget tree keeps its shape when the
            // button shows, so the text keeps its state (a selection drag
            // going on through it).
            return stack![content, sized_space(0, 0)].width(Length::Fill).into();
        }
        let c = &self.c;
        let done = self.marks.copied == Some(a);
        let (bg, border) = (c.panel, c.border);
        // Drawn from boxes: the UI font has no copy glyph (it showed as a missing-glyph box).
        let icon: Element<'static, Message> = if done {
            text("Copied").size(12).font(BODY).color(c.accent).into()
        } else {
            let sheet = |fill: Option<iced::Color>, color: iced::Color| {
                container(sized_space(Length::Fixed(8.0), Length::Fixed(9.0))).style(move |_| container::Style {
                    background: fill.map(Into::into),
                    border: Border { color, width: 1.5, radius: 1.5.into() },
                    ..container::Style::default()
                })
            };
            let front = container(sheet(Some(bg), c.muted)).padding(iced::Padding { top: 4.0, left: 4.0, ..Default::default() });
            stack![sheet(None, c.muted), front].into()
        };
        let button = mouse_area(
            container(icon)
                .center_x(Length::Shrink)
                .center_y(Length::Fixed(22.0))
                .padding([0, 7])
                .style(move |_| container::Style {
                    background: Some(bg.into()),
                    border: Border { color: border, width: 1.0, radius: 4.0.into() },
                    ..container::Style::default()
                }),
        )
        .on_press(Message::Viewer(ViewerMsg::MdCopyBlock(a, b)))
        .interaction(iced::mouse::Interaction::Pointer);
        let corner = container(button).width(Length::Fill).align_x(Horizontal::Right).padding(6);
        stack![content, corner].width(Length::Fill).into()
    }

    /// `color` is the text colour (muted inside quotes); `depth` the list
    /// nesting. Numbers the leaves in the order of `leaves`.
    fn block(&self, b: &Block, depth: usize, color: iced::Color) -> Element<'static, Message> {
        let c = &self.c;
        match b {
            Block::Paragraph(s) => {
                let i = self.take();
                let n = text_len(s);
                let spans = spans(s, c, BODY_SIZE, false, &self.marks(i, 0), self.sel_in(i, 0, n));
                self.leaf(i, self.text(i, 0, spans, BODY_SIZE, color).into(), self.tinted(i, n == 0))
            }
            Block::Heading(level, s) => {
                let i = self.take();
                let size = heading_size(*level);
                let color = if *level == 6 { c.muted } else { color };
                let n = text_len(s);
                let spans = spans(s, c, size, true, &self.marks(i, 0), self.sel_in(i, 0, n));
                let title: Element<'static, Message> = self.text(i, 0, spans, size, color).into();
                let top = if *level <= 2 { 10.0 } else { 6.0 };
                let inner: Element<'static, Message> =
                    if *level <= 2 { column![title, hline(c)].spacing(4).into() } else { title };
                let wrap = container(self.leaf(i, inner, self.tinted(i, n == 0))).padding(Padding { top, ..Padding::ZERO });
                // Found by `heading_tops` (the contents sidebar and links to headings).
                wrap.id(iced::widget::Id::from(heading_id(i))).into()
            }
            Block::Code(code) => {
                let i = self.take();
                let bg = if self.tinted(i, code.is_empty()) { c.cursor } else { c.header };
                let border = c.border;
                // The pointer reaches it over the block's padding too.
                let content = container(self.mono(i, code, c.text).width(Length::Fill).reach(12.0, None))
                    .padding(12)
                    .width(Length::Fill)
                    .style(move |_| container::Style {
                        background: Some(bg.into()),
                        border: Border { color: border, width: 1.0, radius: 4.0.into() },
                        ..container::Style::default()
                    });
                let leaf = self.leaf(i, content.into(), false);
                self.with_copy(i, i + 1, leaf)
            }
            Block::Html(html) => {
                let i = self.take();
                self.leaf(i, self.mono(i, html, c.muted).into(), self.tinted(i, html.is_empty()))
            }
            Block::Quote(inner) => {
                let first = self.next.get();
                let content = Column::with_children(inner.iter().map(|b| self.block(b, depth, c.muted))).spacing(10);
                let last = self.next.get();
                // The bar is a layer, so it gets the quote's height.
                let quote = stack![
                    container(content).padding(Padding { left: 18.0, ..Padding::ZERO }).width(Length::Fill),
                    container(hspace(4)).width(4).height(Length::Fill).style(filled(c.border)),
                ]
                .width(Length::Fill);
                self.with_copy(first, last, quote.into())
            }
            Block::List { start, items } => {
                let digits = start.map_or(0, |s| (s + items.len() as u64).to_string().len());
                let marker_w = if digits > 0 { 12.0 + 8.0 * digits as f32 } else { 20.0 };
                let bullet = ["•", "◦", "▪"][depth % 3];
                Column::with_children(items.iter().enumerate().map(|(k, item)| {
                    let marker = match (item.task, start) {
                        (Some(true), _) => "☑".to_string(),
                        (Some(false), _) => "☐".to_string(),
                        (None, Some(n)) => format!("{}.", n + k as u64),
                        (None, None) => bullet.to_string(),
                    };
                    let marker = text(marker)
                        .size(BODY_SIZE)
                        .line_height(LineHeight::Relative(1.6))
                        .font(BODY)
                        .color(if item.task.is_some() { c.accent } else { color })
                        .width(marker_w)
                        .align_x(Horizontal::Right);
                    let body =
                        Column::with_children(item.blocks.iter().map(|b| self.block(b, depth + 1, color))).spacing(6);
                    row![marker, body.width(Length::Fill)].spacing(8).into()
                }))
                .spacing(4)
                .into()
            }
            Block::Table { align, head, rows } => self.table(align, head, rows),
            Block::Rule => container(hline(c)).padding([6, 0]).into(),
        }
    }

    /// A grid with thin lines; columns get widths by their longest cell.
    /// Each row is a leaf.
    fn table(&self, align: &[Horizontal], head: &[Vec<Inline>], rows: &[Vec<Vec<Inline>>]) -> Element<'static, Message> {
        let c = &self.c;
        let n = table_columns(head, rows);
        if n == 0 {
            return vspace(0).into();
        }
        let widths: Vec<u16> = (0..n)
            .map(|k| {
                let cells = head.get(k).into_iter().chain(rows.iter().filter_map(|r| r.get(k)));
                let longest = cells.map(|cell| cell.iter().map(|i| i.text.chars().count()).sum::<usize>()).max().unwrap_or(0);
                longest.clamp(3, 40) as u16
            })
            .collect();
        let line = |cells: &[Vec<Inline>], bold: bool, bg: iced::Color| -> Element<'static, Message> {
            let leaf = self.take();
            let bg = if self.tinted(leaf, cells.iter().all(|cell| text_len(cell) == 0)) { c.cursor } else { bg };
            let texts = Row::with_children((0..n).map(|k| {
                let s = cells
                    .get(k)
                    .map(|cell| spans(cell, c, BODY_SIZE, bold, &self.marks(leaf, k), self.sel_in(leaf, k, text_len(cell))))
                    .unwrap_or_default();
                let align = align.get(k).copied().unwrap_or(Horizontal::Left);
                // Left-aligned cells fill the cell, so the pointer reaches
                // their text from anywhere in it; others reach over the padding.
                let width = if align == Horizontal::Left { Length::Fill } else { Length::Shrink };
                let cell = self
                    .text(leaf, k, s, BODY_SIZE, c.text)
                    .line_height(1.5)
                    .width(width)
                    .reach(5.0, Some(10.0))
                    .at(self.marks.select && k < cells.len(), leaf, k);
                container(cell)
                    .padding([5, 10])
                    .width(Length::FillPortion(widths[k]))
                    .align_x(align)
                    .into()
            }))
            .width(Length::Fill);
            // Column lines: a layer of the row's height over the cells.
            let lines = Row::with_children((0..n).map(|k| {
                let w = Length::FillPortion(widths[k]);
                if k + 1 < n {
                    row![
                        hspace(Length::Fill),
                        container(hspace(1)).width(1).height(Length::Fill).style(filled(c.border))
                    ]
                    .width(w)
                    .height(Length::Fill)
                    .into()
                } else {
                    hspace(w).into()
                }
            }))
            .width(Length::Fill)
            .height(Length::Fill);
            let content = container(stack![texts, lines].width(Length::Fill)).width(Length::Fill).style(filled(bg));
            self.leaf(leaf, content.into(), false)
        };
        let mut lines = vec![line(head, true, c.header)];
        lines.extend(rows.iter().map(|r| line(r, false, c.panel)));
        container(Column::with_children(lines).spacing(1)).padding(1).width(Length::Fill).style(filled(c.border)).into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plain(text: &str) -> Inline {
        Inline { text: text.into(), style: Style::default(), link: None }
    }

    #[test]
    fn markdown_extensions() {
        assert!(is_markdown(Path::new("README.md")));
        assert!(is_markdown(Path::new(r"C:\docs\Notes.MD")));
        assert!(is_markdown(Path::new("a.Markdown")));
        assert!(!is_markdown(Path::new("a.mdx")));
        assert!(!is_markdown(Path::new("md")));
        assert!(!is_markdown(Path::new("a.txt")));
    }

    #[test]
    fn headings_and_inline_styles() {
        let blocks = parse("# Title\n\n###### Six\n\nSome **bold**, *it*, ~~gone~~ and `code` [here](https://x.org).\n");
        assert_eq!(blocks[0], Block::Heading(1, vec![plain("Title")]));
        assert_eq!(blocks[1], Block::Heading(6, vec![plain("Six")]));
        let Block::Paragraph(p) = &blocks[2] else { panic!("{:?}", blocks[2]) };
        assert_eq!(p[0], plain("Some "));
        assert_eq!(p[1], Inline { text: "bold".into(), style: Style { bold: true, ..Style::default() }, link: None });
        assert!(p[3].style.italic);
        assert!(p[5].style.strike);
        assert_eq!(p[7], Inline { text: "code".into(), style: Style { code: true, ..Style::default() }, link: None });
        assert_eq!(p[9], Inline { text: "here".into(), style: Style::default(), link: Some("https://x.org".into()) });
        assert_eq!(p[10], plain("."));
    }

    #[test]
    fn nested_list() {
        let blocks = parse("- one\n  - inner\n- two\n\n3. three\n4. four\n");
        let Block::List { start: None, items } = &blocks[0] else { panic!("{:?}", blocks[0]) };
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].blocks[0], Block::Paragraph(vec![plain("one")]));
        let Block::List { start: None, items: inner } = &items[0].blocks[1] else { panic!("{:?}", items[0]) };
        assert_eq!(inner[0].blocks, vec![Block::Paragraph(vec![plain("inner")])]);
        assert_eq!(items[1].blocks, vec![Block::Paragraph(vec![plain("two")])]);
        let Block::List { start: Some(3), items } = &blocks[1] else { panic!("{:?}", blocks[1]) };
        assert_eq!(items.len(), 2);
    }

    #[test]
    fn code_block() {
        let blocks = parse("```rust\nfn main() {}\n  let x = 1;\n```\n\n    indented\n");
        assert_eq!(blocks[0], Block::Code("fn main() {}\n  let x = 1;".into()));
        assert_eq!(blocks[1], Block::Code("indented".into()));
    }

    #[test]
    fn table() {
        let blocks = parse("| A | **B** |\n|:--|--:|\n| 1 | 2 |\n| 3 |\n");
        let Block::Table { align, head, rows } = &blocks[0] else { panic!("{:?}", blocks[0]) };
        assert_eq!(align, &vec![Horizontal::Left, Horizontal::Right]);
        assert_eq!(head[0], vec![plain("A")]);
        assert!(head[1][0].style.bold);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0][1], vec![plain("2")]);
    }

    #[test]
    fn task_list() {
        let blocks = parse("- [x] done\n- [ ] todo\n  - [x] sub\n- plain\n");
        let Block::List { items, .. } = &blocks[0] else { panic!("{:?}", blocks[0]) };
        assert_eq!(items[0].task, Some(true));
        assert_eq!(items[0].blocks, vec![Block::Paragraph(vec![plain("done")])]);
        assert_eq!(items[1].task, Some(false));
        let Block::List { items: sub, .. } = &items[1].blocks[1] else { panic!("{:?}", items[1]) };
        assert_eq!(sub[0].task, Some(true));
        assert_eq!(items[2].task, None);
    }

    #[test]
    fn raw_html_kept_as_text() {
        let blocks = parse("<div align=\"center\">\n<b>hi</b>\n</div>\n\nA <span>word</span>.\n");
        assert_eq!(blocks[0], Block::Html("<div align=\"center\">\n<b>hi</b>\n</div>".into()));
        assert_eq!(blocks[1], Block::Paragraph(vec![plain("A <span>word</span>.")]));
    }

    #[test]
    fn quote_rule_and_image() {
        let blocks = parse("> quoted\n> > deeper\n\n---\n\n![alt text](pic.png) ![](x.png)\n");
        let Block::Quote(inner) = &blocks[0] else { panic!("{:?}", blocks[0]) };
        assert_eq!(inner[0], Block::Paragraph(vec![plain("quoted")]));
        assert!(matches!(inner[1], Block::Quote(_)));
        assert_eq!(blocks[1], Block::Rule);
        let Block::Paragraph(p) = &blocks[2] else { panic!("{:?}", blocks[2]) };
        let image = Style { italic: false, image: true, ..Style::default() };
        assert_eq!(p[0], Inline { text: "alt text".into(), style: image, link: None });
        assert_eq!(p[2], Inline { text: "image".into(), style: image, link: None });
    }

    const MIXED: &str = "# Title **bold**\n\nSome *text* and `code`.\n\n- one\n  - inner\n- [x] done\n\n3. three\n\n\
                         > quoted\n\n---\n\n```\nfn a() {}\nfn b() {}\n```\n\n| A | B |\n|---|---|\n| 1 | x2 |\n";

    #[test]
    fn leaves_hold_plain_text_per_block() {
        let l = leaves(&parse(MIXED));
        let texts: Vec<(Kind, &str, Vec<&str>)> =
            l.iter().map(|l| (l.kind, l.prefix.as_str(), l.pieces.iter().map(String::as_str).collect())).collect();
        assert_eq!(
            texts,
            vec![
                (Kind::Text, "", vec!["Title bold"]),
                (Kind::Text, "", vec!["Some text and code."]),
                (Kind::Text, "- ", vec!["one"]),
                (Kind::Text, "  - ", vec!["inner"]),
                (Kind::Text, "[x] ", vec!["done"]),
                (Kind::Text, "3. ", vec!["three"]),
                (Kind::Text, "", vec!["quoted"]),
                (Kind::Code, "", vec!["fn a() {}\nfn b() {}"]),
                (Kind::Row, "", vec!["A", "B"]),
                (Kind::Row, "", vec!["1", "x2"]),
            ]
        );
        // One list with its nested list, another list, the table.
        assert_eq!(l[2].group, l[3].group);
        assert_eq!(l[3].group, l[4].group);
        assert_ne!(l[4].group, l[5].group);
        assert_eq!(l[8].group, l[9].group);
        assert_eq!(l[0].group, None);
    }

    #[test]
    fn copy_ranges_cover_code_and_quotes() {
        let doc = parse_doc("para\n\n> quoted\n>\n> more\n\n```\nfn a() {}\n```\n");
        assert_eq!(doc.copyable, vec![(1, 3), (3, 4)]);
        // A code block copies as its code, without fences.
        let (a, b) = doc.copyable[1];
        assert_eq!(copy_text(&doc.leaves[a..b]), "fn a() {}");
        let (a, b) = doc.copyable[0];
        assert_eq!(copy_text(&doc.leaves[a..b]), "quoted\n\nmore");
        assert_eq!(copy_hover(&doc.copyable, Some(0)), None);
        assert_eq!(copy_hover(&doc.copyable, Some(2)), Some(2));
    }

    #[test]
    fn view_numbers_leaves_like_leaves() {
        for src in [MIXED, include_str!("../../../../docs/markdown-sample.md")] {
            let blocks = parse(src);
            assert_eq!(view_counted(&blocks, Marks::default()).1, leaves(&blocks).len());
        }
    }

    #[test]
    fn find_marks_every_match() {
        let l = leaves(&parse("Aa aa AA\n\n```\nlet aa = 1;\n```\n\n| aa | b |\n|---|---|\n| x | aaa |\n"));
        let hit = |leaf, piece, start, end| Hit { leaf, piece, start, end };
        assert_eq!(
            find(&l, "aa", false),
            vec![
                hit(0, 0, 0, 2),
                hit(0, 0, 3, 5),
                hit(0, 0, 6, 8),
                hit(1, 0, 4, 6),
                hit(2, 0, 0, 2),
                // No overlapping matches.
                hit(3, 1, 0, 2),
            ]
        );
        assert_eq!(find(&l, "aa", true).len(), 4);
        assert_eq!(find(&l, "AA", true), vec![hit(0, 0, 6, 8)]);
        // Matches don't span blocks or cells.
        assert!(find(&l, "aa\nlet", false).is_empty());
        assert!(find(&l, "x\taaa", false).is_empty());
        assert!(find(&l, "", false).is_empty());
        // Byte offsets around non-ASCII text.
        let l = leaves(&parse("Šček ŠČEK\n"));
        assert_eq!(find(&l, "ček", false), vec![hit(0, 0, 2, 6), hit(0, 0, 9, 13)]);
    }

    #[test]
    fn copy_of_a_mixed_selection() {
        let l = leaves(&parse(MIXED));
        let text = copy_text(&l);
        let want = "Title bold\n\nSome text and code.\n\n- one\n  - inner\n[x] done\n\n3. three\n\nquoted\n\n\
                    fn a() {}\nfn b() {}\n\nA\tB\n1\tx2";
        assert_eq!(text, want);
        assert_eq!(copy_text(&l[3..6]), "  - inner\n[x] done\n\n3. three");
    }

    fn pos(leaf: usize, piece: usize, byte: usize) -> Pos {
        Pos { leaf, piece, byte }
    }

    #[test]
    fn copy_of_a_partial_selection() {
        let l = leaves(&parse(MIXED));
        let copy = |a, b| copy_range(&l, a, b);
        // Cut in the first and last leaves; markers kept on the later leaves.
        assert_eq!(copy(pos(1, 0, 5), pos(3, 0, 3)), "text and code.\n\n- one\n  - inn");
        // Either way round.
        assert_eq!(copy(pos(3, 0, 3), pos(1, 0, 5)), "text and code.\n\n- one\n  - inn");
        // From the start of a list item past it: with its marker.
        assert_eq!(copy(pos(2, 0, 0), pos(3, 0, 2)), "- one\n  - in");
        // Within one item: the marker only when the item is whole.
        assert_eq!(copy(pos(2, 0, 0), pos(2, 0, 2)), "on");
        assert_eq!(copy(pos(2, 0, 0), pos(2, 0, 3)), "- one");
        assert_eq!(copy(pos(2, 0, 1), pos(2, 0, 2)), "n");
        // Code without fences, into a table row (cells tab-separated).
        assert_eq!(copy(pos(7, 0, 3), pos(8, 1, 1)), "a() {}\nfn b() {}\n\nA\tB");
        // From the second cell of a row to the middle of the next row's second cell.
        assert_eq!(copy(pos(8, 1, 0), pos(9, 1, 1)), "B\n1\tx");
        assert_eq!(copy(pos(9, 1, 0), pos(9, 1, 1)), "x");
        // Nothing, everything.
        assert_eq!(copy(pos(4, 0, 2), pos(4, 0, 2)), "");
        let (a, b) = all_range(&l).unwrap();
        assert_eq!(copy(a, b), copy_text(&l));
        assert_eq!(all_range(&[]), None);
        // Places past the text are clamped.
        assert_eq!(copy(pos(9, 1, 1), pos(99, 0, 0)), "2");
    }

    #[test]
    fn words_and_units() {
        let s = "hello, world_1 ok";
        assert_eq!(word_at(s, 2), (0, 5));
        assert_eq!(word_at(s, 5), (5, 6));
        assert_eq!(word_at(s, 6), (6, 7));
        assert_eq!(word_at(s, 8), (7, 14));
        // At the end: the word before.
        assert_eq!(word_at(s, s.len()), (15, 17));
        assert_eq!(word_at("a  b", 2), (1, 3));
        assert_eq!(word_at("", 0), (0, 0));
        // Inside a multi-byte character.
        assert_eq!(word_at("Šček x", 3), (0, 6));

        let l = leaves(&parse(MIXED));
        assert_eq!(unit_range(&l, Unit::Word, pos(1, 0, 6)), (pos(1, 0, 5), pos(1, 0, 9)));
        assert_eq!(unit_range(&l, Unit::Block, pos(9, 0, 0)), (pos(9, 0, 0), pos(9, 1, 2)));
        assert_eq!(unit_range(&l, Unit::Char, pos(1, 0, 6)), (pos(1, 0, 6), pos(1, 0, 6)));
        // A drag from a word: the word stays selected whichever way it goes.
        let word = (pos(1, 0, 5), pos(1, 0, 9));
        assert_eq!(drag_range(&l, Unit::Word, word, pos(1, 0, 15)), (pos(1, 0, 5), pos(1, 0, 18)));
        assert_eq!(drag_range(&l, Unit::Word, word, pos(1, 0, 1)), (pos(1, 0, 9), pos(1, 0, 0)));
        // By blocks, and by characters.
        let block = leaf_range(&l, 2);
        assert_eq!(drag_range(&l, Unit::Block, block, pos(0, 0, 3)), (pos(2, 0, 3), pos(0, 0, 0)));
        assert_eq!(drag_range(&l, Unit::Block, block, pos(4, 0, 1)), (pos(2, 0, 0), pos(4, 0, 4)));
        let at = (pos(3, 0, 2), pos(3, 0, 2));
        assert_eq!(drag_range(&l, Unit::Char, at, pos(1, 0, 4)), (pos(3, 0, 2), pos(1, 0, 4)));
    }

    #[test]
    fn drawn_text_is_the_piece_text() {
        // Offsets the text widgets report are offsets in the leaves' pieces.
        let c = theme::c();
        let blocks = parse(include_str!("../../../../docs/markdown-sample.md"));
        let mut n = 0;
        for b in &blocks {
            if let Block::Paragraph(s) | Block::Heading(_, s) = b {
                let len = text_len(s);
                let parts = spans(s, &c, BODY_SIZE, false, &[(0, 1.min(len), true)], Some((len / 3, len / 2)));
                let drawn: String = parts.iter().map(|s| s.text.as_ref()).collect();
                assert_eq!(drawn, super::plain(s));
                n += 1;
            }
            if let Block::Code(t) = b {
                let drawn: String = mono_spans(t, &c, &[], Some((1, t.len()))).iter().map(|s| s.text.as_ref()).collect();
                assert_eq!(&drawn, t);
            }
        }
        assert!(n > 3);
    }

    #[test]
    fn marks_split_spans() {
        assert_eq!(cut(0, 10, &[], None), vec![(0, 10, Look::Plain)]);
        assert_eq!(cut(0, 10, &[(2, 4, false), (6, 12, true)], None), vec![
            (0, 2, Look::Plain),
            (2, 4, Look::Hit(false)),
            (4, 6, Look::Plain),
            (6, 10, Look::Hit(true))
        ]);
        // The selection over a match.
        assert_eq!(cut(0, 10, &[(2, 4, false)], Some((3, 8))), vec![
            (0, 2, Look::Plain),
            (2, 3, Look::Hit(false)),
            (3, 4, Look::Selected),
            (4, 8, Look::Selected),
            (8, 10, Look::Plain)
        ]);
        // Over two inlines: each gets its part of the match.
        let c = theme::c();
        let inlines = [plain("ab"), Inline { text: "cd".into(), style: Style { bold: true, ..Style::default() }, link: None }];
        let s = spans(&inlines, &c, BODY_SIZE, false, &[(1, 3, true)], None);
        let texts: Vec<&str> = s.iter().map(|s| s.text.as_ref()).collect();
        assert_eq!(texts, ["a", "b", "c", "d"]);
        assert!(s[1].highlight.is_some());
        assert!(s[3].highlight.is_none());
    }

    #[test]
    fn scrolls_only_when_the_match_is_hidden() {
        let at = |top, height, offset| Located { top, height, view: 300.0, offset, content: 2000.0 };
        assert_eq!(scroll_target(at(100.0, 50.0, 0.0), 0.0), None);
        // Below the view: the block a third of the way down.
        assert_eq!(scroll_target(at(900.0, 30.0, 0.0), 0.0), Some(810.0));
        // Above it, and clamped at the top and the end.
        assert_eq!(scroll_target(at(20.0, 30.0, 500.0), 0.0), Some(0.0));
        assert_eq!(scroll_target(at(1990.0, 10.0, 0.0), 0.0), Some(1700.0));
        // A block taller than the view: its matched line must show.
        assert_eq!(scroll_target(at(0.0, 1000.0, 0.0), 100.0), None);
        assert_eq!(scroll_target(at(0.0, 1000.0, 0.0), 600.0), Some(500.0));
        let l = leaves(&parse("```\na\nb\nc\n```\n"));
        assert_eq!(hit_depth(&l, Hit { leaf: 0, piece: 0, start: 4, end: 5 }), 12.0 + 2.0 * CODE_SIZE * 1.5);
    }

    #[test]
    fn toc_lists_headings_up_to_level_3() {
        let doc = parse_doc(
            "# Title\n\nIntro\n\n## Part *one*\n\n- item\n\n#### Deep\n\n### Sub `x`\n\n> ## Quoted\n\n\
             ```\n# not a heading\n```\n\n#\n\n## Last\n",
        );
        let toc: Vec<_> = doc.toc.iter().map(|e| (e.level, e.text.as_str())).collect();
        assert_eq!(toc, [(1, "Title"), (2, "Part one"), (3, "Sub x"), (2, "Quoted"), (2, "Last")]);
        // Each entry's leaf is its heading.
        for e in &doc.toc {
            assert_eq!(doc.leaves[e.leaf].pieces, std::slice::from_ref(&e.text), "{e:?}");
        }
        assert_eq!(doc.toc.iter().map(|e| e.leaf).collect::<Vec<_>>(), [0, 2, 5, 6, 9]);
        assert!(doc.has_toc());
        assert!(!parse_doc("# Only one\n\ntext\n\n#### Deep\n").has_toc());
    }

    #[test]
    fn heading_slugs_follow_github() {
        assert_eq!(slug("1. Can the hEX RB750Gr2 handle gigabit?"), "1-can-the-hex-rb750gr2-handle-gigabit");
        assert_eq!(slug("Hello, World!"), "hello-world");
        assert_eq!(slug("Ünïcode Title"), "ünïcode-title");
        assert_eq!(slug("a  b"), "a--b");
        assert_eq!(slug("foo_bar-baz"), "foo_bar-baz");
        assert_eq!(slug("Привет мир 2"), "привет-мир-2");
        assert_eq!(slug("C++ & Rust (2024)"), "c--rust-2024");
    }

    #[test]
    fn heading_anchors_are_unique_and_plain() {
        let doc = parse_doc("# Intro\n\n## Intro\n\ntext\n\n#### Intro\n\n## Use `foo` *now*\n\n> ### Quoted [link](x.md)\n");
        let anchors: Vec<_> = doc.anchors.iter().map(|(a, _)| a.as_str()).collect();
        assert_eq!(anchors, ["intro", "intro-1", "intro-2", "use-foo-now", "quoted-link"]);
        // Each anchor's leaf is its heading.
        assert_eq!(doc.leaves[doc.anchors[2].1].pieces, ["Intro"]);
        assert_eq!(doc.leaves[doc.anchors[3].1].pieces, ["Use foo now"]);
        assert_eq!(doc.anchor_leaf("Use-Foo-Now"), Some(doc.anchors[3].1));
        assert_eq!(doc.anchor_leaf("intro-2"), Some(doc.anchors[2].1));
        assert_eq!(doc.anchor_leaf("missing"), None);
        // Other generators keep a `-` per dropped `:`; GitHub doesn't.
        let doc = parse_doc("## Appendix B: Path B (hAP ax³ as router + AP)\n");
        assert_eq!(doc.anchors[0].0, "appendix-b-path-b-hap-ax³-as-router--ap");
        assert_eq!(doc.anchor_leaf("appendix-b--path-b-hap-ax³-as-router--ap"), Some(doc.anchors[0].1));
    }

    #[test]
    fn toc_current_is_the_last_heading_above_the_top() {
        let tops = [30.0, 400.0, 900.0, 1500.0];
        // The first heading is lower than the margin: no section yet.
        assert_eq!(toc_current(&tops, 0.0, None), None);
        assert_eq!(toc_current(&tops, 10.0, None), Some(0));
        assert_eq!(toc_current(&tops, 399.0, None), Some(1));
        assert_eq!(toc_current(&tops, 899.0 - TOC_MARGIN * 2.0, None), Some(1));
        assert_eq!(toc_current(&tops, 900.0 - TOC_MARGIN * 2.0, None), Some(2));
        assert_eq!(toc_current(&tops, 5000.0, None), Some(3));
        assert_eq!(toc_current(&[], 100.0, None), None);
        // The entry jumped to stays current while the view is there (the
        // last heading can't reach the top at the end of the file)...
        assert_eq!(toc_current(&tops, 1200.0, Some((3, 1200.0))), Some(3));
        // ...but not once it scrolls on.
        assert_eq!(toc_current(&tops, 1150.0, Some((3, 1200.0))), Some(2));
        assert_eq!(toc_current(&tops, 1200.0, Some((7, 1200.0))), Some(2));
        // Jumping puts the heading just below the top, clamped to the content.
        let at = Tops { tops: tops.to_vec(), width: 800.0, content: 2000.0, view: 600.0 };
        assert_eq!(toc_jump(&at, 1), Some(400.0 - TOC_MARGIN));
        assert_eq!(toc_jump(&at, 0), Some(30.0 - TOC_MARGIN));
        assert_eq!(toc_jump(&at, 3), Some(1400.0));
        assert_eq!(toc_jump(&at, 4), None);
        assert!(at.fits(800.2, 2000.0) && !at.fits(700.0, 2000.0) && !at.fits(800.0, 2100.0));
    }

    /// Times frames of a large rendered document with the software
    /// (tiny-skia) renderer, headless, drawn the way iced's compositor
    /// presents them: only the damage against the previous frame. Each
    /// frame is a wheel step (scrolling) or, with `MD_HOVER`, a pointer
    /// move. Run with
    /// `cargo test -p rustcommander --release md_frame_cost -- --ignored --nocapture`;
    /// `MD_FILE` (a .md file to use instead of the sample), `MD_SCALE`
    /// (scale factor) and `MD_STEP` (wheel pixels) change the setup;
    /// `MD_BEFORE` leaves `scrolled` out. The image hash printed at the end
    /// is the same with and without it.
    #[test]
    #[ignore]
    fn md_frame_cost() {
        use crate::scrollbar;
        use iced::advanced::graphics::{damage, Viewport};
        use iced::advanced::renderer::{Headless, Renderer as _};
        use iced::advanced::widget::Tree;
        use iced::advanced::{clipboard, layout, mouse, renderer, Layout, Shell};
        use iced::widget::{lazy, scrollable};
        use iced::{Pixels, Point, Rectangle, Size, Theme};
        use std::time::Instant;
        let env = |k: &str| std::env::var(k).ok();
        let sample = include_str!("../../../../docs/markdown-sample.md");
        let src =
            env("MD_FILE").and_then(|f| std::fs::read_to_string(f).ok()).unwrap_or_else(|| sample.repeat(6));
        let doc = parse_doc(&src);
        let scale: f32 = env("MD_SCALE").and_then(|s| s.parse().ok()).unwrap_or(1.0);
        let step: f32 = env("MD_STEP").and_then(|s| s.parse().ok()).unwrap_or(120.0);
        let hover = env("MD_HOVER").is_some();
        let before = env("MD_BEFORE").is_some();
        let size = Size::new(1600.0, 1000.0);
        let mut r = iced::futures::executor::block_on(<iced::Renderer as Headless>::new(
            Font::DEFAULT,
            Pixels(14.0),
            Some("tiny-skia"),
        ))
        .expect("tiny-skia renderer");
        let (theme, style) = (Theme::Dark, renderer::Style { text_color: iced::Color::WHITE });
        let ms = |t: Instant| t.elapsed().as_secs_f64() * 1000.0;
        // As `viewer::markdown_body` builds it.
        let doc = &doc;
        let build = || -> Element<'_, Message> {
            let marks = Marks { select: true, ..Marks::default() };
            let doc_el: Element<'_, Message> = lazy(0u8, move |_| view(&doc.blocks, marks)).into();
            let doc_el = if before { doc_el } else { scrolled(doc_el) };
            let body = scrollable::Scrollable::new(doc_el)
                .direction(scrollable::Direction::Vertical(scrollbar::bar()))
                .style(scrollbar::style)
                .width(Length::Fill)
                .height(Length::Fill);
            let side = lazy(1u8, move |_| toc_view(&doc.toc, Some(0), true));
            container(row![side, body]).style(filled(theme::c().panel)).into()
        };
        let t = Instant::now();
        drop(view(&doc.blocks, Marks::default()));
        println!("{} lines, {} leaves: view() {:.2} ms", src.lines().count(), doc.leaves.len(), ms(t));
        let mut el = build();
        let mut tree = Tree::new(&el);
        let limits = layout::Limits::new(Size::ZERO, size);
        let t = Instant::now();
        let mut node = el.as_widget_mut().layout(&mut tree, &r, &limits);
        println!("first layout {:.2} ms", ms(t));

        let (w, h) = ((size.width * scale) as u32, (size.height * scale) as u32);
        let viewport = Viewport::with_physical_size(Size::new(w, h), scale);
        let mut pixels = vec![0u8; (w * h * 4) as usize];
        let mut mask = tiny_skia::Mask::new(w, h).expect("mask");
        let mut previous: Option<Vec<iced_tiny_skia::Layer>> = None;
        let (mut tl, mut tr, mut worst, mut rects, mut layers) = (0.0, 0.0, 0.0f64, 0, 0);
        let frames = 60;
        let mut messages = Vec::new();
        for k in 0..frames {
            let cursor = mouse::Cursor::Available(if hover {
                Point::new(600.0 + (k % 7) as f32 * 40.0, 40.0 + k as f32 * 15.0)
            } else {
                Point::new(800.0, 500.0)
            });
            let event = if hover {
                iced::Event::Mouse(mouse::Event::CursorMoved { position: cursor.position().unwrap_or_default() })
            } else {
                iced::Event::Mouse(mouse::Event::WheelScrolled { delta: mouse::ScrollDelta::Pixels { x: 0.0, y: -step } })
            };
            let all = Rectangle::with_size(size);
            let mut shell = Shell::new(&mut messages);
            let at = Layout::new(&node);
            el.as_widget_mut().update(&mut tree, &event, at, cursor, &r, &mut clipboard::Null, &mut shell, &all);
            // A message (`MdScrolled`, `Pointer`, ...) runs `view` and lays it out again.
            let t = Instant::now();
            el = build();
            tree.diff(&el);
            node = el.as_widget_mut().layout(&mut tree, &r, &limits);
            tl += ms(t);
            let t = Instant::now();
            r.reset(all);
            el.as_widget().draw(&tree, &mut r, &theme, &style, Layout::new(&node), cursor, &all);
            let iced::Renderer::Secondary(ts) = &mut r else { panic!("not tiny-skia") };
            // What `iced_tiny_skia::window::compositor::present` does.
            let now = ts.layers().to_vec();
            let found = match &previous {
                Some(before) => damage::diff(before, &now, |l| vec![l.bounds], iced_tiny_skia::Layer::damage),
                None => vec![all],
            };
            let found = damage::group(found, all);
            rects += found.len();
            layers = layers.max(now.len());
            if !found.is_empty() {
                let mut pixmap = tiny_skia::PixmapMut::from_bytes(&mut pixels, w, h).expect("pixmap");
                ts.draw(&mut pixmap, &mut mask, &viewport, &found, iced::Color::BLACK);
            }
            previous = Some(now);
            let spent = ms(t);
            if k > 0 {
                tr += spent;
                worst = worst.max(spent);
            }
        }
        // The frames drawn by damage end as a full redraw of the last one does.
        let iced::Renderer::Secondary(ts) = &mut r else { panic!("not tiny-skia") };
        let mut full = vec![0u8; pixels.len()];
        let mut pixmap = tiny_skia::PixmapMut::from_bytes(&mut full, w, h).expect("pixmap");
        ts.draw(&mut pixmap, &mut mask, &viewport, &[Rectangle::with_size(size)], iced::Color::BLACK);
        let differ = pixels.chunks(4).zip(full.chunks(4)).filter(|(a, b)| a != b).count();
        let hash = full.iter().fold(0u64, |h, &b| h.wrapping_mul(31).wrapping_add(u64::from(b)));
        println!("last frame: {differ} pixels differ from a full redraw; image hash {hash:x}");
        let n = f64::from(frames);
        println!(
            "{}: per frame: rebuild+layout {:.2} ms, draw+raster {:.2} ms (worst {worst:.2}), \
             {:.1} damage rects, max {layers} layers",
            if hover { "pointer moves" } else { "wheel steps" },
            tl / n,
            tr / (n - 1.0),
            rects as f64 / n,
        );
    }
}

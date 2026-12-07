//! The text of a rendered Markdown leaf (a paragraph, heading, code block,
//! table cell, ...): like `rich_text`, but it keeps its paragraph so it can
//! tell the viewer where in the text the pointer is, for character-level
//! selection (`ViewerMsg::MdTextPress` / `MdTextDrag`). Links in it open on
//! a click, as in `rich_text`.

use super::markdown::Pos;
use super::viewer::ViewerMsg;
use super::Message;
use iced::advanced::graphics::text::Paragraph as GraphicsParagraph;
use iced::advanced::layout::{self, Layout};
use iced::advanced::text::{self as core_text, Paragraph as _};
use iced::advanced::widget::{tree, Tree, Widget};
use iced::advanced::{renderer, Clipboard, Shell};
use iced::alignment;
use iced::event::Event;
use iced::mouse;
use iced::widget::text::{LineHeight, Shaping, Span, Wrapping};
use iced::{Color, Element, Font, Length, Pixels, Point, Rectangle, Size, Theme, Vector};

/// How far left of the text a press still counts as on the block's
/// gutter (selects the whole block): list markers, code block padding.
const GUTTER: f32 = 28.0;
/// A press that moves less than this is still a click (for links).
const CLICK_SLOP: f32 = 4.0;

/// Text spans drawn like `rich_text`, reporting pointer positions in them.
pub(super) struct MdText {
    spans: Vec<Span<'static, Message, Font>>,
    size: f32,
    line_height: LineHeight,
    font: Font,
    color: Color,
    width: Length,
    wrapping: Wrapping,
    /// The leaf and piece it shows; `None`: it reports nothing (quick view).
    at: Option<(usize, usize)>,
    /// How far around the text the pointer still hits it: vertically, and
    /// horizontally (`None`: any distance, for blocks spanning the column).
    reach_y: f32,
    reach_x: Option<f32>,
}

impl MdText {
    pub(super) fn new(spans: Vec<Span<'static, Message, Font>>, size: f32, font: Font, color: Color) -> Self {
        Self {
            spans,
            size,
            line_height: LineHeight::Relative(1.6),
            font,
            color,
            width: Length::Fill,
            wrapping: Wrapping::Word,
            at: None,
            reach_y: 2.0,
            reach_x: None,
        }
    }

    pub(super) fn line_height(mut self, h: f32) -> Self {
        self.line_height = LineHeight::Relative(h);
        self
    }

    pub(super) fn width(mut self, width: Length) -> Self {
        self.width = width;
        self
    }

    pub(super) fn wrapping(mut self, wrapping: Wrapping) -> Self {
        self.wrapping = wrapping;
        self
    }

    /// Reports positions as piece `piece` of leaf `leaf` (when `on`).
    pub(super) fn at(mut self, on: bool, leaf: usize, piece: usize) -> Self {
        self.at = on.then_some((leaf, piece));
        self
    }

    pub(super) fn reach(mut self, y: f32, x: Option<f32>) -> Self {
        self.reach_y = y;
        self.reach_x = x;
        self
    }

    /// The byte offset in the text at layout `bounds`' point `p`, clamped
    /// into the text, and whether `p` is on the gutter left of it; `None`
    /// when `p` is out of reach.
    fn hit(&self, state: &State, bounds: Rectangle, p: Point) -> Option<(usize, bool)> {
        if p.y < bounds.y - self.reach_y || p.y > bounds.y + bounds.height + self.reach_y {
            return None;
        }
        if let Some(rx) = self.reach_x {
            if p.x < bounds.x - rx || p.x > bounds.x + bounds.width + rx {
                return None;
            }
        }
        let gutter = self.reach_x.is_none() && p.x < bounds.x && p.x >= bounds.x - GUTTER;
        let x = (p.x - bounds.x).clamp(0.0, bounds.width.max(0.0));
        let y = (p.y - bounds.y).clamp(0.0, (bounds.height - 1.0).max(0.0));
        let buffer = state.paragraph.buffer();
        let offset = match buffer.hit(x, y) {
            Some(cursor) => {
                let lens: Vec<usize> = buffer.lines.iter().map(|l| l.text().len()).collect();
                text_offset(&state.text, &lens, cursor.line, cursor.index)
            }
            None => 0,
        };
        Some((offset, gutter))
    }

    /// The text to shape: `content` in this widget's look, within `bounds`.
    fn text<C>(&self, content: C, bounds: Size) -> core_text::Text<C, Font> {
        core_text::Text {
            content,
            bounds,
            size: Pixels(self.size),
            line_height: self.line_height,
            font: self.font,
            align_x: core_text::Alignment::Left,
            align_y: alignment::Vertical::Top,
            // iced 0.14 shapes spans (`Paragraph::with_spans`) as Advanced whatever this says, so
            // `Auto` would gain nothing: left as `Advanced`.
            shaping: Shaping::Advanced,
            wrapping: self.wrapping,
        }
    }

    fn pos(&self, offset: usize) -> Option<Pos> {
        self.at.map(|(leaf, piece)| Pos { leaf, piece, byte: offset })
    }
}

/// Byte offset in `text` of byte `index` of line `line`, where `lens` are
/// the byte lengths of the lines the text was split into, each line after
/// the first following one line break character (as cosmic-text splits:
/// `\n`, `\r`, ...). Clamped to the text and to a character boundary.
pub(super) fn text_offset(text: &str, lens: &[usize], line: usize, index: usize) -> usize {
    let mut at = 0;
    for &len in lens.iter().take(line) {
        at = (at + len).min(text.len());
        at += text[at..].chars().next().map_or(0, char::len_utf8);
    }
    let mut at = (at + index).min(text.len());
    while !text.is_char_boundary(at) {
        at -= 1;
    }
    at
}

struct State {
    /// The spans the paragraph was shaped from, and their text.
    spans: Vec<Span<'static, Message, Font>>,
    text: String,
    paragraph: GraphicsParagraph,
    /// The left button is down (pointer moves report positions).
    down: bool,
    /// The last offset reported, while the pointer is in reach.
    last: Option<usize>,
    /// A link span pressed, and where.
    link: Option<(usize, Point)>,
    /// The link span under the pointer (drawn underlined).
    hovered: Option<usize>,
}

impl Widget<Message, Theme, iced::Renderer> for MdText {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<State>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(State {
            spans: Vec::new(),
            text: String::new(),
            paragraph: GraphicsParagraph::default(),
            down: false,
            last: None,
            link: None,
            hovered: None,
        })
    }

    fn size(&self) -> Size<Length> {
        Size::new(self.width, Length::Shrink)
    }

    fn layout(&mut self, tree: &mut Tree, _renderer: &iced::Renderer, limits: &layout::Limits) -> layout::Node {
        let state = tree.state.downcast_mut::<State>();
        layout::sized(limits, self.width, Length::Shrink, |limits| {
            let bounds = limits.max();
            let spans = || self.text(self.spans.as_slice(), bounds);
            // Shaped again only when the text or its look changed (`Span`'s
            // `==` leaves out backgrounds and links, which are drawn here).
            if state.spans != self.spans {
                state.paragraph = GraphicsParagraph::with_spans(spans());
                state.spans.clone_from(&self.spans);
                state.text = self.spans.iter().map(|s| s.text.as_ref()).collect();
            } else {
                match state.paragraph.compare(self.text((), bounds)) {
                    core_text::Difference::None => {}
                    core_text::Difference::Bounds => state.paragraph.resize(bounds),
                    core_text::Difference::Shape => {
                        state.paragraph = GraphicsParagraph::with_spans(spans());
                    }
                }
            }
            state.paragraph.min_bounds()
        })
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut iced::Renderer,
        _theme: &Theme,
        _style: &renderer::Style,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        use iced::advanced::Renderer as _;
        use iced::advanced::text::Renderer as _;
        let state = tree.state.downcast_ref::<State>();
        let bounds = layout.bounds();
        let hovered = cursor.position_in(bounds).and_then(|p| state.paragraph.hit_span(p));
        let translation = bounds.position() - Point::ORIGIN;
        for (index, span) in self.spans.iter().enumerate() {
            let hovered_link = span.link.is_some() && hovered == Some(index);
            if span.highlight.is_none() && !span.underline && !span.strikethrough && !hovered_link {
                continue;
            }
            let regions = state.paragraph.span_bounds(index);
            if let Some(highlight) = span.highlight {
                for r in &regions {
                    let r = Rectangle::new(
                        r.position() - Vector::new(span.padding.left, span.padding.top),
                        r.size() + Size::new(span.padding.x(), span.padding.y()),
                    );
                    renderer.fill_quad(
                        renderer::Quad { bounds: r + translation, border: highlight.border, ..Default::default() },
                        highlight.background,
                    );
                }
            }
            if span.underline || span.strikethrough || hovered_link {
                let size = span.size.map_or(self.size, |s| s.0);
                let line_height = span.line_height.unwrap_or(self.line_height).to_absolute(Pixels(size)).0;
                let color = span.color.unwrap_or(self.color);
                let baseline = translation + Vector::new(0.0, size + (line_height - size) / 2.0);
                let lines: &[f32] = match (span.underline || hovered_link, span.strikethrough) {
                    (true, true) => &[0.08, 0.5],
                    (true, false) => &[0.08],
                    (false, _) => &[0.5],
                };
                for r in &regions {
                    for k in lines {
                        let at = r.position() + baseline - Vector::new(0.0, size * k);
                        renderer.fill_quad(
                            renderer::Quad { bounds: Rectangle::new(at, Size::new(r.width, 1.0)), ..Default::default() },
                            color,
                        );
                    }
                }
            }
        }
        renderer.fill_paragraph(&state.paragraph, bounds.position(), self.color, *viewport);
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _renderer: &iced::Renderer,
        _clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        _viewport: &Rectangle,
    ) {
        let state = tree.state.downcast_mut::<State>();
        let bounds = layout.bounds();
        // `draw` underlines the hovered link: redraw when that changes.
        let hovered = cursor
            .position_in(bounds)
            .and_then(|p| state.paragraph.hit_span(p))
            .filter(|&k| self.spans.get(k).is_some_and(|s| s.link.is_some()));
        if hovered != state.hovered {
            state.hovered = hovered;
            shell.request_redraw();
        }
        match event {
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) => {
                state.down = true;
                state.last = None;
                state.link = None;
                let Some(p) = cursor.position() else { return };
                if let Some(span) = cursor.position_in(bounds).and_then(|q| state.paragraph.hit_span(q)) {
                    if self.spans.get(span).is_some_and(|s| s.link.is_some()) {
                        state.link = Some((span, p));
                    }
                }
                if let Some((offset, gutter)) = self.hit(state, bounds, p) {
                    if let Some(pos) = self.pos(offset) {
                        state.last = Some(offset);
                        shell.publish(Message::Viewer(ViewerMsg::MdTextPress(pos, gutter)));
                    }
                }
                // Not captured: the viewer's press subscription sees it too.
            }
            // Redraws too: after a scroll under a still pointer, the text
            // under it changed.
            Event::Mouse(mouse::Event::CursorMoved { .. }) | Event::Window(iced::window::Event::RedrawRequested(_))
                if state.down && self.at.is_some() =>
            {
                match cursor.position().and_then(|p| self.hit(state, bounds, p)) {
                    Some((offset, _)) if state.last != Some(offset) => {
                        state.last = Some(offset);
                        if let Some(pos) = self.pos(offset) {
                            shell.publish(Message::Viewer(ViewerMsg::MdTextDrag(pos)));
                        }
                    }
                    Some(_) => {}
                    None => state.last = None,
                }
            }
            Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)) => {
                state.down = false;
                state.last = None;
                if let Some((span, at)) = state.link.take() {
                    let same = cursor.position_in(bounds).and_then(|q| state.paragraph.hit_span(q)) == Some(span);
                    let still = cursor.position().is_some_and(|p| p.distance(at) < CLICK_SLOP);
                    if same && still {
                        if let Some(link) = self.spans.get(span).and_then(|s| s.link.clone()) {
                            shell.publish(link);
                        }
                    }
                }
            }
            _ => {}
        }
    }

    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _viewport: &Rectangle,
        _renderer: &iced::Renderer,
    ) -> mouse::Interaction {
        let Some(p) = cursor.position_in(layout.bounds()) else { return mouse::Interaction::None };
        let state = tree.state.downcast_ref::<State>();
        match state.paragraph.hit_span(p).and_then(|k| self.spans.get(k)) {
            Some(span) if span.link.is_some() => mouse::Interaction::Pointer,
            _ if self.at.is_some() => mouse::Interaction::Text,
            _ => mouse::Interaction::None,
        }
    }
}

impl From<MdText> for Element<'static, Message> {
    fn from(t: MdText) -> Self {
        Element::new(t)
    }
}

#[cfg(test)]
mod tests {
    use super::text_offset;

    /// Line lengths of `text` split at `\n` (as cosmic-text does).
    fn lens(text: &str) -> Vec<usize> {
        text.split('\n').map(str::len).collect()
    }

    #[test]
    fn offsets_across_lines() {
        let t = "fn a() {}\n\nlet x = 1;";
        let l = lens(t);
        assert_eq!(text_offset(t, &l, 0, 0), 0);
        assert_eq!(text_offset(t, &l, 0, 9), 9);
        // The empty line, then the third one.
        assert_eq!(text_offset(t, &l, 1, 0), 10);
        assert_eq!(text_offset(t, &l, 2, 0), 11);
        assert_eq!(text_offset(t, &l, 2, 3), 14);
        assert_eq!(&t[text_offset(t, &l, 2, 4)..], "x = 1;");
        // Past the end: clamped.
        assert_eq!(text_offset(t, &l, 2, 99), t.len());
        assert_eq!(text_offset(t, &l, 9, 0), t.len());
    }

    #[test]
    fn offsets_with_crlf_and_non_ascii() {
        // `\r\n` split as one break, the `\r` staying in the line (or as two).
        let t = "ab\r\nčd";
        assert_eq!(text_offset(t, &[3, 3], 1, 0), 4);
        assert_eq!(text_offset(t, &[2, 0, 3], 2, 0), 4);
        assert_eq!(text_offset(t, &[3, 3], 1, 2), 6);
        // Inside a multi-byte character: back to its start.
        assert_eq!(text_offset(t, &[3, 3], 1, 1), 4);
        assert_eq!(text_offset("", &[0], 0, 0), 0);
    }
}

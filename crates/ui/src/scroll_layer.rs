//! Scrolling content drawn in a layer of its own whose bounds change by a
//! hair whenever the scroll offset does.
//!
//! For the software renderer: iced's tiny-skia compositor redraws only the
//! damage, diffed item by item within a layer that keeps its bounds. A
//! scroll moves every item, and the many small rectangles that diff gives
//! (20 to 30 per frame for a markdown document, 160 for a file panel) were
//! each drawn by going over all layers again, a full-window clip mask per
//! layer and per text crossing the rectangle's edge: 70+ ms a frame for a
//! long document, 500 for the file list. A layer whose bounds changed is
//! damaged whole instead, one rectangle. The layer is the viewport (the
//! visible part of a scrollable, the clip of a container) as before, at
//! most 0.01 pixel shorter at the bottom (the clip mask isn't anti-aliased,
//! so that's never a pixel), and the content gets it as its viewport too.
//! Nothing changes for events, layout or the widget tree.
//!
//! The layer is drawn after whatever its parent layer gets later, so
//! nothing drawn after the content may overlap it in the same layer.

use iced::advanced::layout::{self, Layout};
use iced::advanced::widget::{self, tree, Tree, Widget};
use iced::advanced::{overlay, renderer, Clipboard, Shell};
use iced::{Element, Length, Rectangle};

/// `content` of a `scrollable`: the offset is where the viewport is in it.
pub fn scrolled<'a, Message: 'a>(content: Element<'a, Message>) -> Element<'a, Message> {
    Element::new(Layered { content, offset: None, whole: false })
}

/// `content` scrolled by itself (a virtual list), at `offset` (any unit,
/// e.g. rows): give it a viewport such as a clipping container's.
pub fn shifted<'a, Message: 'a>(content: Element<'a, Message>, offset: f32) -> Element<'a, Message> {
    Element::new(Layered { content, offset: Some(offset), whole: false })
}

/// `content` filling its viewport (a whole screen), redrawn in one piece
/// whenever `key` changes (e.g. the page shown). Its layer covers the
/// viewport and reaches as far above and left of the window's origin, so
/// the damage of a changed layer, the first rectangle the compositor
/// groups by distance from the origin, swallows all the other damage of
/// the frame. Without it a page switch in Settings was 50 to 200
/// rectangles, each costing a few ms. The layer clips nothing inside the
/// window, so the content must stay within its viewport.
pub fn keyed<'a, Message: 'a>(content: Element<'a, Message>, key: f32) -> Element<'a, Message> {
    Element::new(Layered { content, offset: Some(key), whole: true })
}

/// Height taken off the bottom of the layer at `offset`: different for
/// neighbouring offsets, in 0..0.01.
fn trim(offset: f32) -> f32 {
    (offset * 0.618_034).rem_euclid(1.0) * 0.01
}

struct Layered<'a, Message> {
    content: Element<'a, Message>,
    offset: Option<f32>,
    /// `keyed`: the layer is centred on the origin.
    whole: bool,
}

impl<Message> Widget<Message, iced::Theme, iced::Renderer> for Layered<'_, Message> {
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
        // In a scrollable the viewport is in content coordinates.
        let offset = self.offset.unwrap_or(viewport.y - layout.bounds().y);
        if self.whole {
            let (right, bottom) = (viewport.x + viewport.width, viewport.y + viewport.height);
            let t = trim(offset);
            let layer = Rectangle { x: -right, y: -bottom - t, width: 2.0 * right, height: 2.0 * bottom + t };
            renderer.with_layer(layer, |renderer| {
                self.content.as_widget().draw(tree, renderer, theme, style, layout, cursor, viewport);
            });
            return;
        }
        let bounds = Rectangle { height: viewport.height - trim(offset).min(viewport.height), ..*viewport };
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

#[cfg(test)]
mod tests {
    use super::trim;

    #[test]
    fn neighbouring_offsets_trim_differently() {
        // Rows of a list a few steps apart, and pixels of a scrollable.
        for at in [0.0, 1.0, 57.0, 1999.0, 4321.5] {
            for step in [1.0, 2.0, 3.0, 5.0, 8.0, 40.0, 120.0] {
                let (a, b) = (trim(at), trim(at + step));
                assert!((0.0..0.01).contains(&a) && (a - b).abs() > 1e-4, "{at} {step}");
            }
        }
    }
}

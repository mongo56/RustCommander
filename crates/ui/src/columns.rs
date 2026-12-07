//! `Columns`: a row of children whose widths come from the width it gets,
//! like an HTML table's automatic layout. Each column has a minimum (its
//! longest unbreakable word) and a wanted width (its longest cell): the
//! minimums come first, the rest of the space goes to the columns that
//! want more. A `Row` of `FillPortion`s can't do this: it can squeeze a
//! column below its longest word, and the text then runs into the next one.

use iced::advanced::layout::{self, Layout};
use iced::advanced::widget::{Operation, Tree, Widget};
use iced::advanced::{mouse, overlay, renderer, Clipboard, Shell};
use iced::{Element, Event, Length, Rectangle, Size, Vector};

pub struct Columns<'a, Message, Theme, Renderer> {
    children: Vec<Element<'a, Message, Theme, Renderer>>,
    /// Each column's (minimum, wanted) width in pixels.
    cols: Vec<(f32, f32)>,
    height: Length,
}

impl<'a, Message, Theme, Renderer> Columns<'a, Message, Theme, Renderer> {
    /// One child per entry of `cols` (each column's minimum and wanted width).
    pub fn new(cols: Vec<(f32, f32)>, children: impl IntoIterator<Item = Element<'a, Message, Theme, Renderer>>) -> Self {
        let children: Vec<_> = children.into_iter().collect();
        debug_assert_eq!(children.len(), cols.len());
        Self { children, cols, height: Length::Shrink }
    }

    /// `Shrink` (default): as tall as the tallest child; `Fill`: as tall as
    /// the parent allows, e.g. a layer of a `stack`.
    pub fn height(mut self, height: Length) -> Self {
        self.height = height;
        self
    }
}

/// The columns' widths in `avail` pixels. All columns get at least their
/// minimum when that fits (else the minimums shrink in proportion); then
/// they grow towards their wanted widths in proportion to how much they
/// lack, and past them in proportion to the wanted widths, so the row
/// always fills `avail`.
pub fn share(avail: f32, cols: &[(f32, f32)]) -> Vec<f32> {
    let cols: Vec<(f32, f32)> = cols.iter().map(|&(min, want)| (min.max(1.0), want.max(min).max(1.0))).collect();
    let mins: f32 = cols.iter().map(|c| c.0).sum();
    let wants: f32 = cols.iter().map(|c| c.1).sum();
    if avail <= mins {
        cols.iter().map(|c| c.0 * avail / mins).collect()
    } else if avail >= wants {
        cols.iter().map(|c| c.1 + (avail - wants) * c.1 / wants).collect()
    } else {
        let lack = wants - mins;
        cols.iter().map(|c| c.0 + (avail - mins) * (c.1 - c.0) / lack).collect()
    }
}

impl<Message, Theme, Renderer> Widget<Message, Theme, Renderer> for Columns<'_, Message, Theme, Renderer>
where
    Renderer: iced::advanced::Renderer,
{
    fn children(&self) -> Vec<Tree> {
        self.children.iter().map(Tree::new).collect()
    }

    fn diff(&self, tree: &mut Tree) {
        tree.diff_children(&self.children);
    }

    fn size(&self) -> Size<Length> {
        Size::new(Length::Fill, self.height)
    }

    fn layout(&mut self, tree: &mut Tree, renderer: &Renderer, limits: &layout::Limits) -> layout::Node {
        let limits = limits.width(Length::Fill).height(self.height);
        let max = limits.max();
        let widths = share(max.width, &self.cols);
        let fill = |child: &Element<'_, Message, Theme, Renderer>| child.as_widget().size().height.is_fill();
        // Children of their own height first; the row is as tall as the
        // tallest, then the filling ones get that height.
        let mut nodes: Vec<Option<layout::Node>> = vec![None; self.children.len()];
        let mut tallest = 0.0f32;
        for (k, (child, state)) in self.children.iter_mut().zip(&mut tree.children).enumerate() {
            if !fill(child) {
                let w = widths[k];
                let lim = layout::Limits::new(Size::new(w, 0.0), Size::new(w, max.height));
                let node = child.as_widget_mut().layout(state, renderer, &lim);
                tallest = tallest.max(node.size().height);
                nodes[k] = Some(node);
            }
        }
        let height = if self.height.is_fill() { max.height } else { limits.resolve(Length::Fill, self.height, Size::new(0.0, tallest)).height };
        let mut x = 0.0;
        let nodes = nodes
            .into_iter()
            .zip(self.children.iter_mut().zip(&mut tree.children))
            .enumerate()
            .map(|(k, (node, (child, state)))| {
                let w = widths[k];
                let node = node.unwrap_or_else(|| {
                    let size = Size::new(w, height);
                    child.as_widget_mut().layout(state, renderer, &layout::Limits::new(size, size))
                });
                let node = node.move_to((x, 0.0));
                x += w;
                node
            })
            .collect();
        layout::Node::with_children(Size::new(max.width, height), nodes)
    }

    fn operate(&mut self, tree: &mut Tree, layout: Layout<'_>, renderer: &Renderer, operation: &mut dyn Operation) {
        operation.container(None, layout.bounds());
        operation.traverse(&mut |operation| {
            for ((child, state), layout) in self.children.iter_mut().zip(&mut tree.children).zip(layout.children()) {
                child.as_widget_mut().operate(state, layout, renderer, operation);
            }
        });
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &Renderer,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        viewport: &Rectangle,
    ) {
        for ((child, state), layout) in self.children.iter_mut().zip(&mut tree.children).zip(layout.children()) {
            child.as_widget_mut().update(state, event, layout, cursor, renderer, clipboard, shell, viewport);
        }
    }

    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
        renderer: &Renderer,
    ) -> mouse::Interaction {
        self.children
            .iter()
            .zip(&tree.children)
            .zip(layout.children())
            .map(|((child, state), layout)| child.as_widget().mouse_interaction(state, layout, cursor, viewport, renderer))
            .max()
            .unwrap_or_default()
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut Renderer,
        theme: &Theme,
        style: &renderer::Style,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        for ((child, state), layout) in self.children.iter().zip(&tree.children).zip(layout.children()) {
            if layout.bounds().intersects(viewport) {
                child.as_widget().draw(state, renderer, theme, style, layout, cursor, viewport);
            }
        }
    }

    fn overlay<'b>(
        &'b mut self,
        tree: &'b mut Tree,
        layout: Layout<'b>,
        renderer: &Renderer,
        viewport: &Rectangle,
        translation: Vector,
    ) -> Option<overlay::Element<'b, Message, Theme, Renderer>> {
        overlay::from_children(&mut self.children, tree, layout, renderer, viewport, translation)
    }
}

impl<'a, Message: 'a, Theme: 'a, Renderer> From<Columns<'a, Message, Theme, Renderer>> for Element<'a, Message, Theme, Renderer>
where
    Renderer: iced::advanced::Renderer + 'a,
{
    fn from(widget: Columns<'a, Message, Theme, Renderer>) -> Self {
        Element::new(widget)
    }
}

#[cfg(test)]
mod tests {
    use super::share;

    fn close(a: &[f32], b: &[f32]) -> bool {
        a.len() == b.len() && a.iter().zip(b).all(|(x, y)| (x - y).abs() < 0.01)
    }

    #[test]
    fn room_for_everything_grows_in_proportion() {
        assert!(close(&share(400.0, &[(50.0, 100.0), (50.0, 100.0)]), &[200.0, 200.0]));
        assert!(close(&share(300.0, &[(50.0, 100.0), (20.0, 50.0)]), &[200.0, 100.0]));
    }

    #[test]
    fn short_column_keeps_its_longest_word() {
        // A MAC address column (can't wrap) next to a long, wrappable one.
        let w = share(500.0, &[(150.0, 150.0), (60.0, 600.0)]);
        assert!(close(&w, &[150.0, 350.0]), "{w:?}");
    }

    #[test]
    fn too_narrow_shrinks_the_minimums() {
        assert!(close(&share(100.0, &[(150.0, 150.0), (50.0, 600.0)]), &[75.0, 25.0]));
    }
}

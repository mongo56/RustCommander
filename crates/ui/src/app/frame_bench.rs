//! Test helper: draws frames of a view with the software (tiny-skia)
//! renderer, headless, the way iced's compositor presents them: only the
//! damage against the previous frame. Used by the ignored `*_frame_cost`
//! timing tests.

use super::Message;
use iced::advanced::graphics::{damage, Viewport};
use iced::advanced::renderer::{self, Headless, Renderer as _};
use iced::advanced::widget::Tree;
use iced::advanced::{layout, mouse, Layout};
use iced::{Element, Font, Pixels, Rectangle, Size, Theme};
use std::time::Instant;

pub(super) struct Bench {
    pub r: iced::Renderer,
    size: Size,
    viewport: Viewport,
    pixels: Vec<u8>,
    mask: tiny_skia::Mask,
    previous: Option<Vec<iced_tiny_skia::Layer>>,
    /// Damage rectangles drawn and frames, over all frames.
    pub rects: usize,
    pub frames: usize,
    /// Most layers in a frame.
    pub layers: usize,
    /// Time of the last frame's rasterising (ms), part of what `frame` returns.
    pub raster: f64,
}

pub(super) fn ms(t: Instant) -> f64 {
    t.elapsed().as_secs_f64() * 1000.0
}

impl Bench {
    /// A `size` (logical pixels) window drawn at `scale`.
    pub fn new(size: Size, scale: f32, font: Font) -> Self {
        let r = iced::futures::executor::block_on(<iced::Renderer as Headless>::new(font, Pixels(14.0), Some("tiny-skia")))
            .expect("tiny-skia renderer");
        let (w, h) = ((size.width * scale) as u32, (size.height * scale) as u32);
        Self {
            r,
            size,
            viewport: Viewport::with_physical_size(Size::new(w, h), scale),
            pixels: vec![0u8; (w * h * 4) as usize],
            mask: tiny_skia::Mask::new(w, h).expect("mask"),
            previous: None,
            rects: 0,
            frames: 0,
            layers: 0,
            raster: 0.0,
        }
    }

    pub fn limits(&self) -> layout::Limits {
        layout::Limits::new(Size::ZERO, self.size)
    }

    /// Draws `el` and rasterises the damage; returns the time it took (ms).
    pub fn frame(&mut self, el: &Element<'_, Message>, tree: &Tree, node: &layout::Node, cursor: mouse::Cursor) -> f64 {
        let (theme, style) = (Theme::Dark, renderer::Style { text_color: iced::Color::WHITE });
        let all = Rectangle::with_size(self.size);
        let t = Instant::now();
        self.r.reset(all);
        el.as_widget().draw(tree, &mut self.r, &theme, &style, Layout::new(node), cursor, &all);
        let iced::Renderer::Secondary(ts) = &mut self.r else { panic!("not tiny-skia") };
        // What `iced_tiny_skia::window::compositor::present` does.
        let now = ts.layers().to_vec();
        let found = match &self.previous {
            Some(before) => damage::diff(before, &now, |l| vec![l.bounds], iced_tiny_skia::Layer::damage),
            None => vec![all],
        };
        let found = damage::group(found, all);
        self.rects += found.len();
        self.frames += 1;
        self.layers = self.layers.max(now.len());
        let r = Instant::now();
        if !found.is_empty() {
            let (w, h) = (self.viewport.physical_width(), self.viewport.physical_height());
            let mut pixmap = tiny_skia::PixmapMut::from_bytes(&mut self.pixels, w, h).expect("pixmap");
            ts.draw(&mut pixmap, &mut self.mask, &self.viewport, &found, iced::Color::BLACK);
        }
        self.raster = ms(r);
        self.previous = Some(now);
        ms(t)
    }

    /// Average damage rectangles per frame.
    pub fn rects_per_frame(&self) -> f64 {
        self.rects as f64 / self.frames.max(1) as f64
    }

    /// Compares the last frame, drawn damage by damage, with a full redraw
    /// of it; prints the differing pixels and an image hash (the same
    /// with and without a change that shouldn't alter the picture).
    pub fn check(&mut self) {
        let iced::Renderer::Secondary(ts) = &mut self.r else { panic!("not tiny-skia") };
        let (w, h) = (self.viewport.physical_width(), self.viewport.physical_height());
        let mut full = vec![0u8; self.pixels.len()];
        let mut pixmap = tiny_skia::PixmapMut::from_bytes(&mut full, w, h).expect("pixmap");
        ts.draw(&mut pixmap, &mut self.mask, &self.viewport, &[Rectangle::with_size(self.size)], iced::Color::BLACK);
        let differ = self.pixels.chunks(4).zip(full.chunks(4)).filter(|(a, b)| a != b).count();
        let hash = full.iter().fold(0u64, |h, &b| h.wrapping_mul(31).wrapping_add(u64::from(b)));
        println!("last frame: {differ} pixels differ from a full redraw; image hash {hash:x}");
        // `BENCH_DUMP=<folder>`: both pictures as PNG (tiny-skia's bytes are premultiplied RGBA).
        if let Some(dir) = std::env::var_os("BENCH_DUMP").map(std::path::PathBuf::from) {
            for (name, bytes) in [("damage.png", &self.pixels), ("full.png", &full)] {
                ::image::RgbaImage::from_raw(w, h, bytes.clone()).expect("image").save(dir.join(name)).expect("png");
            }
        }
    }
}

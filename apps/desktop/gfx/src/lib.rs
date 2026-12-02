//! Jarvis's 2D drawing, on the CPU.
//!
//! A [`Canvas`] takes shapes, shadows, clips and text for one frame and
//! renders them into a pixel buffer, with Linebender's vello_cpu doing the
//! rasterising and parley the text layout (shaping, line breaking). The
//! renderer's types stay behind this API, so a GPU renderer can replace it
//! later (vello_hybrid draws the same scenes).
//!
//! Colours follow the design tokens in [`palette`]; text uses the fonts
//! bundled here (Inter, and DejaVu Sans Mono for code), through [`Fonts`].

use std::sync::Arc;

use parley::{
    FontContext, FontFamily, FontFamilyName, FontWeight, Layout, LayoutContext, LineHeight,
    PositionedLayoutItem, StyleProperty, fontique::Blob,
};
use vello_cpu::kurbo::Shape;
pub use vello_cpu::kurbo::{Affine, BezPath, Point, Rect, RoundedRect, Size, Vec2};
use vello_cpu::peniko::color::AlphaColor;
use vello_cpu::{Glyph, Pixmap, PixmapMut, RenderContext, Resources};

pub mod palette;

/// A colour, straight (not premultiplied) 8-bit sRGB with alpha.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Color {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Color {
    pub const TRANSPARENT: Self = Self::rgba(0, 0, 0, 0);
    pub const BLACK: Self = Self::rgb(0x000000);
    pub const WHITE: Self = Self::rgb(0xffffff);

    /// From `0xRRGGBB`, opaque.
    pub const fn rgb(hex: u32) -> Self {
        Self {
            r: (hex >> 16) as u8,
            g: (hex >> 8) as u8,
            b: hex as u8,
            a: 255,
        }
    }

    pub const fn rgba(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }

    /// The same colour with opacity `alpha` (0 to 1).
    pub fn alpha(self, alpha: f32) -> Self {
        Self {
            a: (alpha.clamp(0.0, 1.0) * 255.0).round() as u8,
            ..self
        }
    }

    /// The colour as the renderer takes it, with red and blue swapped:
    /// the renderer writes pixels as RGBA, and what is drawn goes out as
    /// BGRA (see [`Canvas::finish_bgra`]). With every colour and picture
    /// swapped on the way in, the rendered pixels are BGRA as they are.
    fn paint(self) -> AlphaColor<vello_cpu::peniko::color::Srgb> {
        AlphaColor::from_rgba8(self.b, self.g, self.r, self.a)
    }
}

/// Weights of the bundled sans-serif.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Weight {
    Regular,
    SemiBold,
}

/// How a piece of text looks.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TextStyle {
    /// In pixels.
    pub size: f32,
    pub weight: Weight,
    /// Monospaced (code, terminals) rather than sans-serif.
    pub mono: bool,
    /// Line height as a multiple of the size.
    pub line_height: f32,
}

impl TextStyle {
    pub const fn sans(size: f32) -> Self {
        Self {
            size,
            weight: Weight::Regular,
            mono: false,
            line_height: 1.4,
        }
    }

    pub const fn mono(size: f32) -> Self {
        Self {
            size,
            weight: Weight::Regular,
            mono: true,
            line_height: 1.3,
        }
    }

    pub const fn semibold(self) -> Self {
        Self {
            weight: Weight::SemiBold,
            ..self
        }
    }
}

const SANS: &str = "Inter";
const MONO: &str = "DejaVu Sans Mono";
static INTER_REGULAR: &[u8] = include_bytes!("../fonts/Inter-Regular.otf");
static INTER_SEMIBOLD: &[u8] = include_bytes!("../fonts/Inter-SemiBold.otf");
static DEJAVU_MONO: &[u8] = include_bytes!("../fonts/DejaVuSansMono.ttf");

/// The bundled fonts, and space for laying text out with them.
pub struct Fonts {
    fonts: FontContext,
    layouts: LayoutContext<()>,
}

impl Default for Fonts {
    fn default() -> Self {
        Self::new()
    }
}

impl Fonts {
    /// Only the bundled fonts, never the system's: text looks the same on
    /// Jarvis and on a development machine.
    pub fn new() -> Self {
        let mut fonts = FontContext::default();
        for data in [INTER_REGULAR, INTER_SEMIBOLD, DEJAVU_MONO] {
            fonts
                .collection
                .register_fonts(Blob::new(Arc::new(data)), None);
        }
        Self {
            fonts,
            layouts: LayoutContext::new(),
        }
    }

    /// `text` laid out in `style`, broken into lines no wider than
    /// `max_width` if given.
    pub fn layout(&mut self, text: &str, style: &TextStyle, max_width: Option<f32>) -> Text {
        let family = if style.mono { MONO } else { SANS };
        let mut builder = self
            .layouts
            .ranged_builder(&mut self.fonts, text, 1.0, true);
        builder.push_default(StyleProperty::FontFamily(FontFamily::Single(
            FontFamilyName::Named(family.into()),
        )));
        builder.push_default(StyleProperty::FontSize(style.size));
        builder.push_default(StyleProperty::LineHeight(LineHeight::FontSizeRelative(
            style.line_height,
        )));
        builder.push_default(StyleProperty::FontWeight(match style.weight {
            Weight::Regular => FontWeight::NORMAL,
            Weight::SemiBold => FontWeight::new(600.0),
        }));
        let mut layout: Layout<()> = builder.build(text);
        layout.break_all_lines(max_width);
        layout.align(
            parley::Alignment::Start,
            parley::AlignmentOptions::default(),
        );
        Text { layout }
    }
}

/// A picture to draw: premultiplied BGRA pixels, which is what the
/// renderer draws with here (see [`Color::paint`]).
#[derive(Clone)]
pub struct Image {
    pixmap: Arc<Pixmap>,
}

impl Image {
    /// From premultiplied BGRA pixels (Wayland's ARGB8888), `stride` bytes
    /// per line. `opaque` says every pixel is (XRGB8888: alpha ignored).
    pub fn from_bgra(width: u16, height: u16, stride: usize, bgra: &[u8], opaque: bool) -> Self {
        let row = width as usize * 4;
        let mut pixels = Vec::with_capacity(row * height as usize);
        for y in 0..height as usize {
            pixels.extend_from_slice(&bgra[y * stride..y * stride + row]);
        }
        if opaque {
            for pixel in pixels.as_chunks_mut::<4>().0 {
                pixel[3] = 255;
            }
        }
        let metadata = vello_cpu::PixelMetadata {
            may_have_transparency: !opaque,
            alpha_type: vello_cpu::peniko::ImageAlphaType::AlphaPremultiplied,
        };
        Self {
            pixmap: Arc::new(Pixmap::from_parts(pixels, width, height, metadata)),
        }
    }

    pub fn size(&self) -> Size {
        Size::new(self.pixmap.width() as f64, self.pixmap.height() as f64)
    }

    /// Whether every pixel is opaque, as [`Self::from_bgra`] was told.
    pub fn opaque(&self) -> bool {
        !self.pixmap.may_have_transparency()
    }

    /// Takes the pixels inside `area` again from `bgra`, a buffer like the
    /// one the picture was made from (its size, `stride` bytes per line,
    /// as opaque or not). The rest stays.
    ///
    /// In place if nothing else holds the picture; a canvas does from
    /// drawing it until [`Canvas::forget`] or its next frame.
    pub fn update_bgra(&mut self, stride: usize, bgra: &[u8], area: Rect) {
        let (width, height) = (self.pixmap.width() as usize, self.pixmap.height() as usize);
        let x0 = (area.x0.floor().max(0.0) as usize).min(width);
        let y0 = (area.y0.floor().max(0.0) as usize).min(height);
        let x1 = (area.x1.ceil().max(0.0) as usize).min(width);
        let y1 = (area.y1.ceil().max(0.0) as usize).min(height);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let opaque = self.opaque();
        let pixels = Arc::make_mut(&mut self.pixmap).data_as_u8_slice_mut();
        for y in y0..y1 {
            let Some(from) = bgra.get(y * stride + x0 * 4..y * stride + x1 * 4) else {
                break;
            };
            let to = &mut pixels[(y * width + x0) * 4..(y * width + x1) * 4];
            to.copy_from_slice(from);
            if opaque {
                for pixel in to.as_chunks_mut::<4>().0 {
                    pixel[3] = 255;
                }
            }
        }
    }
}

/// Text laid out, ready to draw.
pub struct Text {
    layout: Layout<()>,
}

impl Text {
    pub fn size(&self) -> Size {
        Size::new(self.layout.width() as f64, self.layout.height() as f64)
    }

    /// Where a text cursor before byte `index` goes, from the left. (The
    /// width of the text before it is not that: an empty text is as wide
    /// as a space.)
    pub fn caret_x(&self, index: usize) -> f64 {
        parley::Cursor::from_byte_index(&self.layout, index, parley::Affinity::Downstream)
            .geometry(&self.layout, 0.0)
            .x0
    }

    /// The distance from the top to the first line's baseline.
    pub fn baseline(&self) -> f64 {
        self.layout
            .lines()
            .next()
            .map_or(0.0, |line| line.metrics().baseline as f64)
    }
}

/// One frame's drawing, rendered into pixels.
pub struct Canvas {
    context: RenderContext,
    resources: Resources,
    pixmap: Pixmap,
}

impl Canvas {
    pub fn new(width: u16, height: u16) -> Self {
        Self::threaded(width, height, 0)
    }

    /// A canvas that renders with `workers` more threads beside the
    /// caller's (none: all on the caller's). They stay for the canvas's
    /// life, so this is for the one canvas a program draws large frames
    /// with.
    pub fn threaded(width: u16, height: u16, workers: u16) -> Self {
        let settings = vello_cpu::RenderSettings {
            num_threads: workers,
            ..Default::default()
        };
        Self {
            context: RenderContext::new_with(width, height, settings),
            resources: Resources::new(),
            pixmap: Pixmap::new(width, height),
        }
    }

    pub fn width(&self) -> u16 {
        self.context.width()
    }

    pub fn height(&self) -> u16 {
        self.context.height()
    }

    /// Starts a new frame, at a new size if it changed. Everything is
    /// transparent until drawn.
    pub fn begin(&mut self, width: u16, height: u16) {
        if width != self.width() || height != self.height() {
            self.context.reset_and_resize(width, height);
            self.pixmap = Pixmap::new(width, height);
        } else {
            self.context.reset();
        }
    }

    /// Drops the frame's drawing, once it is rendered: the canvas no
    /// longer holds the pictures drawn (see [`Image::update_bgra`]).
    pub fn forget(&mut self) {
        self.context.reset();
    }

    /// Starts a frame of only `region` of a larger picture: drawing uses
    /// the larger picture's coordinates, and only what falls inside the
    /// region is rendered. The rendered pixels belong at `region`'s
    /// origin (see [`Self::finish_bgra`]).
    pub fn begin_region(&mut self, region: Rect) {
        let width = region.width().ceil().max(1.0) as u16;
        let height = region.height().ceil().max(1.0) as u16;
        self.begin(width, height);
        self.context
            .set_transform(Affine::translate(-region.origin().to_vec2()));
    }

    pub fn fill_rect(&mut self, rect: Rect, color: Color) {
        self.context.set_paint(color.paint());
        self.context.fill_rect(&rect);
    }

    pub fn fill_rounded(&mut self, rect: Rect, radius: f64, color: Color) {
        self.context.set_paint(color.paint());
        self.context
            .fill_path(&RoundedRect::from_rect(rect, radius).to_path(0.1));
    }

    /// A line of `width` along the inside of the rounded rectangle.
    pub fn stroke_rounded(&mut self, rect: Rect, radius: f64, width: f64, color: Color) {
        let inset = rect.inset(-width / 2.0);
        self.context.set_paint(color.paint());
        self.context
            .set_stroke(vello_cpu::kurbo::Stroke::new(width));
        self.context.stroke_path(
            &RoundedRect::from_rect(inset, (radius - width / 2.0).max(0.0)).to_path(0.1),
        );
    }

    /// A straight line of `width`, with round ends.
    pub fn line(&mut self, from: Point, to: Point, width: f64, color: Color) {
        let mut path = BezPath::new();
        path.move_to(from);
        path.line_to(to);
        self.context.set_paint(color.paint());
        self.context.set_stroke(
            vello_cpu::kurbo::Stroke::new(width).with_caps(vello_cpu::kurbo::Cap::Round),
        );
        self.context.stroke_path(&path);
    }

    pub fn fill_path(&mut self, path: &BezPath, color: Color) {
        self.context.set_paint(color.paint());
        self.context.fill_path(path);
    }

    /// A soft shadow under a rounded rectangle: `blur` is how far it fades.
    pub fn shadow(&mut self, rect: Rect, radius: f64, blur: f64, color: Color) {
        self.context.set_paint(color.paint());
        self.context
            .fill_blurred_rounded_rect(&rect, radius as f32, (blur / 2.0) as f32, false);
    }

    /// Only what falls inside `rect` is drawn until [`Self::pop_clip`].
    pub fn push_clip(&mut self, rect: Rect) {
        self.context.push_clip_rect(&rect);
    }

    pub fn pop_clip(&mut self) {
        self.context.pop_clip();
    }

    /// Draws `image` with its top left corner at `origin`, pixel for pixel.
    pub fn image(&mut self, image: &Image, origin: Point) {
        let brush = vello_cpu::peniko::ImageBrush {
            image: vello_cpu::ImageSource::Pixmap(image.pixmap.clone()),
            sampler: vello_cpu::peniko::ImageSampler::new()
                .with_quality(vello_cpu::peniko::ImageQuality::Low),
        };
        self.context.set_paint(brush);
        // The paint is placed in the drawing's own coordinates; the frame's
        // transform (see `begin_region`) moves it with the shape.
        self.context
            .set_paint_transform(Affine::translate(origin.to_vec2()));
        self.context
            .fill_rect(&Rect::from_origin_size(origin, image.size()));
        self.context.reset_paint_transform();
    }

    /// Draws `text` with its top left corner at `origin`.
    pub fn text(&mut self, text: &Text, origin: Point, color: Color) {
        self.context.set_paint(color.paint());
        for line in text.layout.lines() {
            for item in line.items() {
                let PositionedLayoutItem::GlyphRun(glyph_run) = item else {
                    continue;
                };
                let run = glyph_run.run();
                let baseline = glyph_run.baseline();
                let mut x = glyph_run.offset();
                let glyphs: Vec<Glyph> = glyph_run
                    .glyphs()
                    .map(|glyph| {
                        let placed = Glyph {
                            id: glyph.id,
                            x: origin.x as f32 + x + glyph.x,
                            y: origin.y as f32 + baseline - glyph.y,
                        };
                        x += glyph.advance;
                        placed
                    })
                    .collect();
                let _ = self
                    .context
                    .glyph_run(&mut self.resources, run.font())
                    // The bundled fonts are not variable: no coordinates.
                    .font_size(run.font_size())
                    .hint(true)
                    .fill_glyphs(glyphs.into_iter());
            }
        }
    }

    /// Renders the frame into `out`, `stride` bytes per line, as
    /// premultiplied BGRA (what Wayland's ARGB8888 and the framebuffer
    /// take). Only the part inside both sizes is written.
    pub fn finish_bgra(&mut self, out: &mut [u8], stride: usize) {
        self.context.flush();
        let (width, height) = (self.pixmap.width(), self.pixmap.height());
        let row = width as usize * 4;
        // Lines that follow each other in `out`: rendered in place.
        if stride == row
            && let Some(out) = out.get_mut(..row * height as usize)
            && let Some(target) = PixmapMut::new(width, height, out)
        {
            self.context.render(target, &mut self.resources);
            return;
        }
        self.render();
        let pixels = self.pixmap.data_as_u8_slice();
        for (y, line) in pixels.chunks_exact(row).enumerate() {
            let length = row.min(stride);
            let Some(target) = out.get_mut(y * stride..y * stride + length) else {
                break;
            };
            target.copy_from_slice(&line[..length]);
        }
    }

    /// The rendered frame as premultiplied RGBA, for tests.
    pub fn finish_rgba(&mut self) -> Vec<u8> {
        self.context.flush();
        self.render();
        let mut pixels = self.pixmap.data_as_u8_slice().to_vec();
        for pixel in pixels.as_chunks_mut::<4>().0 {
            pixel.swap(0, 2);
        }
        pixels
    }

    /// Renders the frame into the canvas's own pixels.
    fn render(&mut self) {
        let (width, height) = (self.pixmap.width(), self.pixmap.height());
        let target = PixmapMut::new(width, height, self.pixmap.data_as_u8_slice_mut())
            .expect("the pixmap is the frame's size");
        self.context.render(target, &mut self.resources);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A canvas holds a picture from drawing it until told to forget the
    /// frame, with or without more threads: then it changes in place.
    #[test]
    fn a_canvas_lets_go_of_pictures() {
        for workers in [0, 2] {
            let picture = Image::from_bgra(2, 2, 8, &[0; 16], true);
            let mut canvas = Canvas::threaded(2, 2, workers);
            canvas.begin(2, 2);
            canvas.image(&picture, Point::ORIGIN);
            canvas.finish_bgra(&mut [0; 16], 8);
            assert!(Arc::strong_count(&picture.pixmap) > 1);
            canvas.forget();
            assert_eq!(Arc::strong_count(&picture.pixmap), 1, "{workers} workers");
        }
    }
}

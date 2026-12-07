//! Jarvis's 2D drawing, on the GPU or the CPU.
//!
//! A [`Canvas`] takes shapes, shadows, clips and text for one frame and
//! renders them into a pixel buffer. Linebender's vello does the
//! rasterising on the GPU (with the `gpu` feature, when the process finds
//! one), vello_cpu on the CPU otherwise; parley lays text out (shaping,
//! line breaking). Which one draws stays behind this API: programs draw
//! the same way on either.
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
use vello_cpu::kurbo::{Cap, Stroke};
use vello_cpu::peniko::FontData;
use vello_cpu::peniko::color::AlphaColor;
use vello_cpu::{Glyph, Pixmap, PixmapMut, RenderContext, Resources};

#[cfg(feature = "gpu")]
mod gpu;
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
/// renderer draws with here (see [`Color::paint`]). On the GPU when the
/// canvases are.
#[derive(Clone)]
pub struct Image {
    pixels: Pixels,
    width: u16,
    height: u16,
    opaque: bool,
}

#[derive(Clone)]
enum Pixels {
    Cpu(Arc<Pixmap>),
    #[cfg(feature = "gpu")]
    Gpu(Arc<gpu::Picture>),
}

impl Image {
    /// From premultiplied BGRA pixels (Wayland's ARGB8888), `stride` bytes
    /// per line. `opaque` says every pixel is (XRGB8888: alpha ignored).
    pub fn from_bgra(width: u16, height: u16, stride: usize, bgra: &[u8], opaque: bool) -> Self {
        let mut pixels = lines(bgra, stride, 0..width as usize, 0..height as usize, opaque);
        pixels.resize(width as usize * 4 * height as usize, 0);
        #[cfg(feature = "gpu")]
        if let Some(gpu) = gpu::shared() {
            let picture = gpu::Picture::new(gpu, width, height);
            picture.write(0, 0, width.into(), height.into(), &pixels);
            return Self {
                pixels: Pixels::Gpu(Arc::new(picture)),
                width,
                height,
                opaque,
            };
        }
        let metadata = vello_cpu::PixelMetadata {
            may_have_transparency: !opaque,
            alpha_type: vello_cpu::peniko::ImageAlphaType::AlphaPremultiplied,
        };
        Self {
            pixels: Pixels::Cpu(Arc::new(Pixmap::from_parts(
                pixels, width, height, metadata,
            ))),
            width,
            height,
            opaque,
        }
    }

    pub fn size(&self) -> Size {
        Size::new(self.width as f64, self.height as f64)
    }

    /// Whether every pixel is opaque, as [`Self::from_bgra`] was told.
    pub fn opaque(&self) -> bool {
        self.opaque
    }

    /// Takes the pixels inside `area` again from `bgra`, a buffer like the
    /// one the picture was made from (its size, `stride` bytes per line,
    /// as opaque or not). The rest stays.
    ///
    /// On the CPU, in place if nothing else holds the picture; a canvas
    /// does from drawing it until [`Canvas::forget`] or its next frame. On
    /// the GPU, always in place: copies of the picture change with it.
    pub fn update_bgra(&mut self, stride: usize, bgra: &[u8], area: Rect) {
        let (width, height) = (self.width as usize, self.height as usize);
        let x0 = (area.x0.floor().max(0.0) as usize).min(width);
        let y0 = (area.y0.floor().max(0.0) as usize).min(height);
        let x1 = (area.x1.ceil().max(0.0) as usize).min(width);
        let y1 = (area.y1.ceil().max(0.0) as usize).min(height);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let pixels = lines(bgra, stride, x0..x1, y0..y1, self.opaque);
        let row = (x1 - x0) * 4;
        match &mut self.pixels {
            Pixels::Cpu(pixmap) => {
                let to = Arc::make_mut(pixmap).data_as_u8_slice_mut();
                for (y, line) in (y0..).zip(pixels.chunks_exact(row)) {
                    to[(y * width + x0) * 4..(y * width + x1) * 4].copy_from_slice(line);
                }
            }
            #[cfg(feature = "gpu")]
            Pixels::Gpu(picture) => picture.write(
                x0 as u32,
                y0 as u32,
                (x1 - x0) as u32,
                (pixels.len() / row) as u32,
                &pixels,
            ),
        }
    }
}

/// The pixels of `columns` and `rows` of `bgra` (`stride` bytes per
/// line), line after line, as far as `bgra` goes; with alpha set if
/// `opaque`.
fn lines(
    bgra: &[u8],
    stride: usize,
    columns: std::ops::Range<usize>,
    rows: std::ops::Range<usize>,
    opaque: bool,
) -> Vec<u8> {
    let mut pixels = Vec::with_capacity(columns.len() * 4 * rows.len());
    for y in rows {
        let Some(line) = bgra.get(y * stride + columns.start * 4..y * stride + columns.end * 4)
        else {
            break;
        };
        pixels.extend_from_slice(line);
    }
    if opaque {
        for pixel in pixels.as_chunks_mut::<4>().0 {
            pixel[3] = 255;
        }
    }
    pixels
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

/// The screen, when the GPU drives it: canvases are shown on it without
/// their pixels passing through memory. Only the screen's owner (the
/// desktop) can open it.
pub struct Display {
    #[cfg(feature = "gpu")]
    inner: gpu::Display,
    #[cfg(not(feature = "gpu"))]
    never: std::convert::Infallible,
}

impl Display {
    /// The screen, or why it cannot be shown on through the GPU: then
    /// canvases are rendered into memory the screen shows.
    pub fn open() -> Result<Self, String> {
        #[cfg(feature = "gpu")]
        {
            let gpu = gpu::shared().ok_or("no GPU")?;
            gpu::Display::open(gpu).map(|inner| Self { inner })
        }
        #[cfg(not(feature = "gpu"))]
        Err("built without the GPU".into())
    }

    pub fn width(&self) -> u16 {
        #[cfg(feature = "gpu")]
        return self.inner.width.min(u16::MAX.into()) as u16;
        #[cfg(not(feature = "gpu"))]
        match self.never {}
    }

    pub fn height(&self) -> u16 {
        #[cfg(feature = "gpu")]
        return self.inner.height.min(u16::MAX.into()) as u16;
        #[cfg(not(feature = "gpu"))]
        match self.never {}
    }

    /// Renders `canvas` and shows it with its top left corner at `x`,
    /// `y`; the rest of the screen stays. The canvas must draw on the GPU
    /// (see [`Canvas::gpu`]).
    pub fn show(&mut self, canvas: &mut Canvas, x: u16, y: u16) -> Result<(), String> {
        #[cfg(feature = "gpu")]
        match &mut canvas.backend {
            Backend::Gpu(frame) => self.inner.show(frame, x.into(), y.into()),
            Backend::Cpu(_) => Err("the canvas draws on the CPU".into()),
        }
        #[cfg(not(feature = "gpu"))]
        {
            let _ = (canvas, x, y);
            match self.never {}
        }
    }

    /// What is on the screen, as premultiplied RGBA.
    pub fn rgba(&self) -> Result<Vec<u8>, String> {
        #[cfg(feature = "gpu")]
        {
            let mut pixels = self.inner.bgra()?;
            for pixel in pixels.as_chunks_mut::<4>().0 {
                pixel.swap(0, 2);
            }
            Ok(pixels)
        }
        #[cfg(not(feature = "gpu"))]
        match self.never {}
    }
}

/// One frame's drawing, rendered into pixels.
pub struct Canvas {
    backend: Backend,
    /// Where the frame's drawing goes: from units to the frame's pixels
    /// (see [`Self::set_scale`] and [`Self::begin_region`]).
    transform: Affine,
    /// Pixels per unit.
    scale: f64,
    /// The frame's top left corner in the larger picture, in pixels.
    origin: Vec2,
}

enum Backend {
    Cpu(Box<Cpu>),
    #[cfg(feature = "gpu")]
    Gpu(Box<gpu::Canvas>),
}

struct Cpu {
    context: RenderContext,
    resources: Resources,
    pixmap: Pixmap,
}

impl Canvas {
    pub fn new(width: u16, height: u16) -> Self {
        Self::threaded(width, height, 0)
    }

    /// A canvas that renders with `workers` more threads beside the
    /// caller's (none: all on the caller's) when it draws on the CPU.
    /// They stay for the canvas's life, so this is for the one canvas a
    /// program draws large frames with.
    pub fn threaded(width: u16, height: u16, workers: u16) -> Self {
        #[cfg(feature = "gpu")]
        if let Some(gpu) = gpu::shared() {
            return Self {
                backend: Backend::Gpu(Box::new(gpu::Canvas::new(gpu, width, height))),
                transform: Affine::IDENTITY,
                scale: 1.0,
                origin: Vec2::ZERO,
            };
        }
        let settings = vello_cpu::RenderSettings {
            num_threads: workers,
            ..Default::default()
        };
        Self {
            backend: Backend::Cpu(Box::new(Cpu {
                context: RenderContext::new_with(width, height, settings),
                resources: Resources::new(),
                pixmap: Pixmap::new(width, height),
            })),
            transform: Affine::IDENTITY,
            scale: 1.0,
            origin: Vec2::ZERO,
        }
    }

    /// Pixels per unit (see [`Self::set_scale`]).
    pub fn scale(&self) -> f64 {
        self.scale
    }

    /// Draws `scale` pixels for each unit from now on, in this frame and
    /// the ones after it: what is drawn is given in units, and the
    /// canvas's size and a region ([`Self::begin_region`]) in pixels. So
    /// a view drawn at scale 2 into a canvas twice as wide and high looks
    /// the same, twice as fine.
    pub fn set_scale(&mut self, scale: f64) {
        self.scale = if scale.is_finite() && scale > 0.0 {
            scale
        } else {
            1.0
        };
        self.place();
    }

    /// Works out where drawing goes, from the scale and the frame's
    /// origin.
    #[allow(irrefutable_let_patterns)] // Without the `gpu` feature.
    fn place(&mut self) {
        self.transform = Affine::translate(-self.origin) * Affine::scale(self.scale);
        if let Backend::Cpu(cpu) = &mut self.backend {
            cpu.context.set_transform(self.transform);
        }
    }

    /// What draws: the GPU's name, or `None` for the CPU.
    pub fn gpu(&self) -> Option<&str> {
        match &self.backend {
            Backend::Cpu(_) => None,
            #[cfg(feature = "gpu")]
            Backend::Gpu(canvas) => Some(canvas.gpu.name()),
        }
    }

    pub fn width(&self) -> u16 {
        match &self.backend {
            Backend::Cpu(cpu) => cpu.context.width(),
            #[cfg(feature = "gpu")]
            Backend::Gpu(canvas) => canvas.width,
        }
    }

    pub fn height(&self) -> u16 {
        match &self.backend {
            Backend::Cpu(cpu) => cpu.context.height(),
            #[cfg(feature = "gpu")]
            Backend::Gpu(canvas) => canvas.height,
        }
    }

    /// Starts a new frame, at a new size (in pixels) if it changed.
    /// Everything is transparent until drawn.
    pub fn begin(&mut self, width: u16, height: u16) {
        self.origin = Vec2::ZERO;
        match &mut self.backend {
            Backend::Cpu(cpu) => {
                if width != cpu.context.width() || height != cpu.context.height() {
                    cpu.context.reset_and_resize(width, height);
                    cpu.pixmap = Pixmap::new(width, height);
                } else {
                    cpu.context.reset();
                }
            }
            #[cfg(feature = "gpu")]
            Backend::Gpu(canvas) => {
                canvas.scene.reset();
                canvas.width = width;
                canvas.height = height;
            }
        }
        self.place();
    }

    /// Drops the frame's drawing, once it is rendered: the canvas no
    /// longer holds the pictures drawn (see [`Image::update_bgra`]).
    pub fn forget(&mut self) {
        match &mut self.backend {
            Backend::Cpu(cpu) => cpu.context.reset(),
            #[cfg(feature = "gpu")]
            Backend::Gpu(canvas) => canvas.scene.reset(),
        }
    }

    /// Starts a frame of only `region` (in pixels) of a larger picture:
    /// drawing uses the larger picture's coordinates, and only what falls
    /// inside the region is rendered. The rendered pixels belong at
    /// `region`'s origin (see [`Self::finish_bgra`]).
    pub fn begin_region(&mut self, region: Rect) {
        let width = region.width().ceil().max(1.0) as u16;
        let height = region.height().ceil().max(1.0) as u16;
        self.begin(width, height);
        self.origin = region.origin().to_vec2();
        self.place();
    }

    #[allow(irrefutable_let_patterns)] // Without the `gpu` feature.
    pub fn fill_rect(&mut self, rect: Rect, color: Color) {
        if let Backend::Cpu(cpu) = &mut self.backend {
            cpu.context.set_paint(color.paint());
            cpu.context.fill_rect(&rect);
            return;
        }
        self.fill(&rect, color);
    }

    pub fn fill_rounded(&mut self, rect: Rect, radius: f64, color: Color) {
        self.fill(&RoundedRect::from_rect(rect, radius), color);
    }

    /// A line of `width` along the inside of the rounded rectangle.
    pub fn stroke_rounded(&mut self, rect: Rect, radius: f64, width: f64, color: Color) {
        let inset = rect.inset(-width / 2.0);
        let shape = RoundedRect::from_rect(inset, (radius - width / 2.0).max(0.0));
        self.stroke(&shape, Stroke::new(width), color);
    }

    /// A straight line of `width`, with round ends.
    pub fn line(&mut self, from: Point, to: Point, width: f64, color: Color) {
        let mut path = BezPath::new();
        path.move_to(from);
        path.line_to(to);
        self.stroke(&path, Stroke::new(width).with_caps(Cap::Round), color);
    }

    pub fn fill_path(&mut self, path: &BezPath, color: Color) {
        self.fill(path, color);
    }

    fn fill(&mut self, shape: &impl Shape, color: Color) {
        match &mut self.backend {
            Backend::Cpu(cpu) => {
                cpu.context.set_paint(color.paint());
                cpu.context.fill_path(&shape.to_path(0.1));
            }
            #[cfg(feature = "gpu")]
            Backend::Gpu(canvas) => canvas.scene.fill(
                vello::peniko::Fill::NonZero,
                self.transform,
                color.paint(),
                None,
                shape,
            ),
        }
    }

    fn stroke(&mut self, shape: &impl Shape, stroke: Stroke, color: Color) {
        match &mut self.backend {
            Backend::Cpu(cpu) => {
                cpu.context.set_paint(color.paint());
                cpu.context.set_stroke(stroke);
                cpu.context.stroke_path(&shape.to_path(0.1));
            }
            #[cfg(feature = "gpu")]
            Backend::Gpu(canvas) => {
                canvas
                    .scene
                    .stroke(&stroke, self.transform, color.paint(), None, shape)
            }
        }
    }

    /// A soft shadow under a rounded rectangle: `blur` is how far it fades.
    pub fn shadow(&mut self, rect: Rect, radius: f64, blur: f64, color: Color) {
        match &mut self.backend {
            Backend::Cpu(cpu) => {
                cpu.context.set_paint(color.paint());
                cpu.context
                    .fill_blurred_rounded_rect(&rect, radius as f32, (blur / 2.0) as f32);
            }
            #[cfg(feature = "gpu")]
            Backend::Gpu(canvas) => canvas.scene.draw_blurred_rounded_rect(
                self.transform,
                rect,
                color.paint(),
                radius,
                blur / 2.0,
            ),
        }
    }

    /// Only what falls inside `rect` is drawn until [`Self::pop_clip`].
    pub fn push_clip(&mut self, rect: Rect) {
        match &mut self.backend {
            Backend::Cpu(cpu) => cpu.context.push_clip_rect(&rect),
            #[cfg(feature = "gpu")]
            Backend::Gpu(canvas) => {
                canvas
                    .scene
                    .push_clip_layer(vello::peniko::Fill::NonZero, self.transform, &rect)
            }
        }
    }

    pub fn pop_clip(&mut self) {
        match &mut self.backend {
            Backend::Cpu(cpu) => cpu.context.pop_clip(),
            #[cfg(feature = "gpu")]
            Backend::Gpu(canvas) => canvas.scene.pop_layer(),
        }
    }

    /// Draws `image` with its top left corner at `origin`, a unit for
    /// each of its pixels.
    pub fn image(&mut self, image: &Image, origin: Point) {
        self.image_in(image, Rect::from_origin_size(origin, image.size()));
    }

    /// Draws `image` filling `rect`. A picture made for the canvas's
    /// scale (its pixels the rectangle's units times the scale) is drawn
    /// pixel for pixel; any other is stretched to fit.
    pub fn image_in(&mut self, image: &Image, rect: Rect) {
        let size = image.size();
        if rect.is_zero_area() || size.is_zero_area() {
            return;
        }
        let (across, down) = (rect.width() / size.width, rect.height() / size.height);
        // The paint is placed in the drawing's own coordinates; the frame's
        // transform (see `place`) moves it with the shape.
        let placed =
            Affine::translate(rect.origin().to_vec2()) * Affine::scale_non_uniform(across, down);
        // Pixel for pixel: taken as they are. Stretched: smoothed.
        let exact = |by: f64| (by * self.scale - 1.0).abs() < 1e-3;
        let smooth = !(exact(across) && exact(down));
        match (&mut self.backend, &image.pixels) {
            (Backend::Cpu(cpu), Pixels::Cpu(pixmap)) => {
                let brush = vello_cpu::peniko::ImageBrush {
                    image: vello_cpu::ImageSource::Pixmap(pixmap.clone()),
                    sampler: vello_cpu::peniko::ImageSampler::new().with_quality(if smooth {
                        vello_cpu::peniko::ImageQuality::Medium
                    } else {
                        vello_cpu::peniko::ImageQuality::Low
                    }),
                };
                cpu.context.set_paint(brush);
                cpu.context.set_paint_transform(placed);
                cpu.context.fill_rect(&rect);
                cpu.context.reset_paint_transform();
            }
            #[cfg(feature = "gpu")]
            (Backend::Gpu(canvas), Pixels::Gpu(picture)) => {
                let brush = vello::peniko::ImageBrush {
                    image: picture.data.clone(),
                    sampler: vello::peniko::ImageSampler::new().with_quality(if smooth {
                        vello::peniko::ImageQuality::Medium
                    } else {
                        vello::peniko::ImageQuality::Low
                    }),
                };
                canvas.scene.fill(
                    vello::peniko::Fill::NonZero,
                    self.transform,
                    &brush,
                    Some(placed),
                    &rect,
                );
            }
            // A picture made where the canvas does not draw: the process
            // has one or the other.
            #[cfg(feature = "gpu")]
            _ => {}
        }
    }

    /// Draws `text` with its top left corner at `origin`.
    pub fn text(&mut self, text: &Text, origin: Point, color: Color) {
        for line in text.layout.lines() {
            for item in line.items() {
                let PositionedLayoutItem::GlyphRun(glyph_run) = item else {
                    continue;
                };
                let run = glyph_run.run();
                let baseline = glyph_run.baseline();
                let mut x = glyph_run.offset();
                let glyphs = glyph_run.glyphs().map(|glyph| {
                    let placed = (
                        glyph.id,
                        origin.x as f32 + x + glyph.x,
                        origin.y as f32 + baseline - glyph.y,
                    );
                    x += glyph.advance;
                    placed
                });
                self.glyphs(run.font(), run.font_size(), glyphs, color);
            }
        }
    }

    /// Draws glyphs of `font` at `size`: (id, x, y), at the baseline.
    fn glyphs(
        &mut self,
        font: &FontData,
        size: f32,
        glyphs: impl Iterator<Item = (u32, f32, f32)>,
        color: Color,
    ) {
        match &mut self.backend {
            Backend::Cpu(cpu) => {
                cpu.context.set_paint(color.paint());
                // vello_cpu goes over the glyphs more than once.
                let glyphs: Vec<_> = glyphs.collect();
                let _ = cpu
                    .context
                    .glyph_run(&mut cpu.resources, font)
                    // The bundled fonts are not variable: no coordinates.
                    .font_size(size)
                    .hint(true)
                    .fill_glyphs(glyphs.into_iter().map(|(id, x, y)| Glyph { id, x, y }));
            }
            #[cfg(feature = "gpu")]
            Backend::Gpu(canvas) => canvas
                .scene
                .draw_glyphs(font)
                .transform(self.transform)
                .font_size(size)
                .hint(true)
                .brush(color.paint())
                .draw(
                    vello::peniko::Fill::NonZero,
                    glyphs.map(|(id, x, y)| vello::Glyph { id, x, y }),
                ),
        }
    }

    /// Renders the frame into `out`, `stride` bytes per line, as
    /// premultiplied BGRA (what Wayland's ARGB8888 and the framebuffer
    /// take). Only the part inside both sizes is written.
    #[allow(clippy::infallible_destructuring_match)] // Without `gpu`.
    pub fn finish_bgra(&mut self, out: &mut [u8], stride: usize) {
        let cpu = match &mut self.backend {
            Backend::Cpu(cpu) => cpu,
            #[cfg(feature = "gpu")]
            Backend::Gpu(canvas) => {
                if let Err(why) = canvas.render(out, stride) {
                    eprintln!("gfx: the GPU did not draw the frame: {why}");
                }
                return;
            }
        };
        cpu.context.flush();
        let (width, height) = (cpu.pixmap.width(), cpu.pixmap.height());
        let row = width as usize * 4;
        // Lines that follow each other in `out`: rendered in place.
        if stride == row
            && let Some(out) = out.get_mut(..row * height as usize)
            && let Some(target) = PixmapMut::new(width, height, out)
        {
            cpu.context.render(target, &mut cpu.resources);
            return;
        }
        cpu.render();
        let pixels = cpu.pixmap.data_as_u8_slice();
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
        let row = self.width() as usize * 4;
        let mut pixels = vec![0; row * self.height() as usize];
        self.finish_bgra(&mut pixels, row);
        for pixel in pixels.as_chunks_mut::<4>().0 {
            pixel.swap(0, 2);
        }
        pixels
    }
}

impl Cpu {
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
            // On the GPU, pictures are never copied.
            #[allow(irrefutable_let_patterns)]
            let Pixels::Cpu(pixmap) = &picture.pixels else {
                return;
            };
            assert!(Arc::strong_count(pixmap) > 1);
            canvas.forget();
            assert_eq!(Arc::strong_count(pixmap), 1, "{workers} workers");
        }
    }
}

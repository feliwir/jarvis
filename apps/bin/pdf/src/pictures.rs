//! The pictures in a document: photos, drawings saved as pictures,
//! scans. Small ones (rules, bullets, the pieces of a pattern) and
//! masks are left out; one drawn on several pages is one picture.

use hayro::hayro_interpret::TransformExt;
use hayro::hayro_interpret::font::GlyphRun;
use hayro::hayro_interpret::hayro_syntax::page::Page;
use hayro::hayro_interpret::{
    BlendMode, CacheKey, ClipPath, Context, Device, DrawMode, DrawProps, Image, ImageData,
    ImageDrawProps, InterpreterCache, InterpreterSettings, SoftMask, interpret_page,
};
use hayro::hayro_syntax::Pdf;
use hayro::kurbo::{BezPath, Rect};
use image::RgbaImage;

/// Smaller than this on either side (pixels): not a picture worth telling
/// of.
const SMALLEST: u32 = 48;
/// Larger than this on a page (points), either side: worth telling of
/// even if it has few pixels.
const SHOWN_LARGE: f64 = 120.0;

/// A picture in the document.
#[derive(Clone)]
pub struct Picture {
    /// The pages it is on (from 0), and where on the first (points from
    /// the top left).
    pub pages: Vec<usize>,
    pub place: Rect,
    /// Its pixels, if they were kept.
    pub pixels: Option<RgbaImage>,
    pub width: u32,
    pub height: u32,
    key: u128,
}

/// The device that keeps the pictures drawn, and draws nothing.
struct Finder {
    page: usize,
    keep_pixels: bool,
    found: Vec<Picture>,
}

fn rgba(data: ImageData, alpha: Option<hayro::hayro_interpret::LumaData>) -> Option<RgbaImage> {
    let (width, height) = (data.width(), data.height());
    let mut out = RgbaImage::new(width, height);
    match &data {
        ImageData::Rgb(rgb) => {
            for (pixel, from) in out.pixels_mut().zip(rgb.data.as_chunks::<3>().0) {
                pixel.0 = [from[0], from[1], from[2], 255];
            }
        }
        ImageData::Luma(luma) => {
            for (pixel, &v) in out.pixels_mut().zip(&luma.data) {
                pixel.0 = [v, v, v, 255];
            }
        }
    }
    // A soft mask the same size: its transparency.
    if let Some(alpha) = alpha
        && alpha.width == width
        && alpha.height == height
    {
        for (pixel, &a) in out.pixels_mut().zip(&alpha.data) {
            pixel.0[3] = a;
        }
    }
    (width > 0 && height > 0).then_some(out)
}

impl<'a> Device<'a> for Finder {
    fn draw_path(&mut self, _: &BezPath, _: DrawProps<'a>, _: &DrawMode) {}
    fn push_clip_path(&mut self, _: &ClipPath) {}
    fn push_transparency_group(
        &mut self,
        _: f32,
        _: Option<SoftMask<'a>>,
        _: BlendMode,
        _: bool,
        _: bool,
    ) {
    }
    fn draw_glyph_run(&mut self, _: &GlyphRun<'_, 'a>, _: DrawProps<'a>, _: &DrawMode) {}
    fn pop_clip(&mut self) {}
    fn pop_transparency_group(&mut self) {}

    fn draw_image(&mut self, image: Image<'a, '_>, props: ImageDrawProps<'a>) {
        let Image::Raster(raster) = image else {
            return;
        };
        let key = raster.cache_key();
        if let Some(known) = self.found.iter_mut().find(|p| p.key == key) {
            if !known.pages.contains(&self.page) {
                known.pages.push(self.page);
            }
            return;
        }
        // Its transform maps its pixels onto the page.
        let (mut width, mut height) = (raster.width(), raster.height());
        let place =
            props
                .transform
                .transform_rect_bbox(Rect::new(0.0, 0.0, width as f64, height as f64));
        let large = place.width() >= SHOWN_LARGE || place.height() >= SHOWN_LARGE;
        if (width < SMALLEST || height < SMALLEST) && !large {
            return;
        }
        let mut pixels = None;
        if self.keep_pixels {
            raster.with_rgba(
                |data, alpha| {
                    pixels = rgba(data, alpha);
                },
                None,
            );
            if let Some(kept) = &pixels {
                (width, height) = kept.dimensions();
            }
        }
        self.found.push(Picture {
            pages: vec![self.page],
            place,
            pixels,
            width,
            height,
            key,
        });
    }
}

fn look(page: &Page<'_>, finder: &mut Finder) {
    let (width, height) = page.render_dimensions();
    let cache = InterpreterCache::new();
    let mut context = Context::new(
        page.initial_transform(true).to_kurbo(),
        Rect::new(0.0, 0.0, width as f64, height as f64),
        &cache,
        page.xref(),
        InterpreterSettings::default(),
    );
    interpret_page(page, &mut context, finder);
}

/// The pictures on `pdf`'s pages `pages`, in the order they are first
/// drawn; with their pixels if `keep_pixels`.
pub fn pictures(pdf: &Pdf, pages: std::ops::Range<usize>, keep_pixels: bool) -> Vec<Picture> {
    let mut finder = Finder {
        page: 0,
        keep_pixels,
        found: Vec::new(),
    };
    for index in pages {
        if let Some(page) = pdf.pages().get(index) {
            finder.page = index;
            look(page, &mut finder);
        }
    }
    finder.found
}

//! A page's text, in reading order: the glyphs the page draws, with
//! what they stand for (the font's Unicode map), put together into
//! words, lines and paragraphs by where they are.

use hayro::hayro_interpret::TransformExt;
use hayro::hayro_interpret::font::{Glyph as PdfGlyph, GlyphRun};
use hayro::hayro_interpret::{BlendMode, hayro_syntax::page::Page};
use hayro::hayro_interpret::{
    ClipPath, Context, Device, DrawMode, DrawProps, Image, ImageDrawProps, InterpreterCache,
    InterpreterSettings, SoftMask, interpret_page,
};
use hayro::kurbo::{Affine, BezPath, Point, Rect};

/// A glyph's text where it was drawn, on the page (points, from the top
/// left).
#[derive(Clone, Debug, PartialEq)]
pub struct Piece {
    pub text: String,
    /// Where its baseline starts and ends.
    pub start: Point,
    pub end: Point,
    /// Its font's size.
    pub size: f64,
}

/// The device that keeps the glyphs drawn, and draws nothing.
#[derive(Default)]
struct Reader {
    pieces: Vec<Piece>,
}

fn advance(glyph: &PdfGlyph<'_>) -> f64 {
    match glyph {
        PdfGlyph::Outline(outline) => outline.advance_width().unwrap_or(500.0) as f64,
        PdfGlyph::Type3(glyph) => glyph.advance_width().unwrap_or(500.0) as f64,
    }
}

impl<'a> Device<'a> for Reader {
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
    fn draw_image(&mut self, _: Image<'a, '_>, _: ImageDrawProps<'a>) {}
    fn pop_clip(&mut self) {}
    fn pop_transparency_group(&mut self) {}

    fn draw_glyph_run(&mut self, run: &GlyphRun<'_, 'a>, props: DrawProps<'a>, _: &DrawMode) {
        for glyph in run.glyphs() {
            let Some(text) = glyph.as_unicode() else {
                continue;
            };
            let text = match text {
                hayro::hayro_interpret::hayro_cmap::BfString::Char(c) => c.to_string(),
                hayro::hayro_interpret::hayro_cmap::BfString::String(s) => s,
            };
            // Glyphs are 1000 units an em.
            let at: Affine = props.transform * glyph.transform();
            let start = at * Point::ZERO;
            let end = at * Point::new(advance(glyph), 0.0);
            let size = (at * Point::new(0.0, 1000.0)).distance(start);
            self.pieces.push(Piece {
                text,
                start,
                end,
                size,
            });
        }
    }
}

/// The glyphs page `page` draws, in the order it draws them.
pub fn pieces(page: &Page<'_>) -> Vec<Piece> {
    let (width, height) = page.render_dimensions();
    let cache = InterpreterCache::new();
    let mut context = Context::new(
        page.initial_transform(true).to_kurbo(),
        Rect::new(0.0, 0.0, width as f64, height as f64),
        &cache,
        page.xref(),
        InterpreterSettings::default(),
    );
    let mut reader = Reader::default();
    interpret_page(page, &mut context, &mut reader);
    reader.pieces
}

/// `pieces` as text: words where there is room between glyphs, a line
/// where the baseline moves, an empty line where it moves further than
/// lines do.
pub fn arrange(pieces: &[Piece]) -> String {
    let mut out = String::new();
    let mut last: Option<&Piece> = None;
    for piece in pieces {
        if piece.text.chars().all(char::is_control) {
            continue;
        }
        if let Some(before) = last {
            let size = before.size.max(piece.size).max(1.0);
            let drop = piece.start.y - before.start.y;
            let gap = piece.start.x - before.end.x;
            // The same glyph again on itself: drawn twice for boldness.
            if piece.text == before.text && piece.start.distance(before.start) < size * 0.05 {
                continue;
            }
            if drop.abs() > size * 0.5 || gap < -size * 2.0 {
                // A new line, or a new paragraph further down.
                while out.ends_with(' ') {
                    out.pop();
                }
                out.push('\n');
                // Measured by the smaller, so a heading over its text
                // stands apart too.
                let line = before.size.min(piece.size).max(1.0);
                if drop > line * 1.8 || drop < -size {
                    out.push('\n');
                }
            } else if gap > size * 0.18 && !out.ends_with(' ') && !piece.text.starts_with(' ') {
                out.push(' ');
            }
        }
        out.push_str(&piece.text);
        last = Some(piece);
    }
    // Words split at a line's end come together again.
    let mut joined = String::with_capacity(out.len());
    let lines: Vec<&str> = out.lines().map(str::trim_end).collect();
    for (i, line) in lines.iter().enumerate() {
        let next_starts_low = lines
            .get(i + 1)
            .and_then(|next| next.chars().next())
            .is_some_and(char::is_lowercase);
        if let Some(cut) = line.strip_suffix('-')
            && next_starts_low
            && cut.chars().last().is_some_and(char::is_alphabetic)
        {
            joined.push_str(cut);
        } else {
            joined.push_str(line);
            joined.push('\n');
        }
    }
    joined.trim_end().to_string()
}

//! A PDF document: read, its pages drawn, and what it says about itself.

use std::path::Path;
use std::sync::Arc;

use hayro::hayro_interpret::InterpreterSettings;
use hayro::hayro_syntax::Pdf;
use hayro::vello_cpu::color::palette::css::WHITE;
use hayro::{PixmapSettings, RenderCache, RenderSettings};

/// The largest document read whole.
const MAX_BYTES: u64 = 512 << 20;
/// The most pixels on a side a page is drawn with.
pub const MAX_SIDE: f32 = 6000.0;

/// What is known of a document without drawing it.
#[derive(Clone, Debug, Default)]
pub struct About {
    pub title: Option<String>,
    pub author: Option<String>,
    pub subject: Option<String>,
    pub keywords: Option<String>,
    pub creator: Option<String>,
    pub producer: Option<String>,
    /// Each page's size in points (1/72 inch), as shown (turned).
    pub pages: Vec<(f32, f32)>,
}

/// Reads the PDF file at `path`.
pub fn open(path: &Path) -> Result<Pdf, String> {
    let size = std::fs::metadata(path)
        .map_err(|e| format!("It cannot be read: {e}"))?
        .len();
    if size > MAX_BYTES {
        return Err(format!("It is too large ({} MB).", size >> 20));
    }
    let data = std::fs::read(path).map_err(|e| format!("It cannot be read: {e}"))?;
    Pdf::new(Arc::new(data)).map_err(|e| match format!("{e:?}") {
        e if e.contains("Encrypt") || e.contains("Password") => {
            "It is locked with a password.".to_string()
        }
        e => format!("It is not a PDF this program can read ({e})."),
    })
}

/// A string from the document's information: UTF-16 with its byte order
/// mark, UTF-8 with its, else PDFDocEncoding (as Latin-1, nearly).
pub fn text_string(bytes: &[u8]) -> String {
    let text = if let Some(utf16) = bytes.strip_prefix(&[0xfe, 0xff]) {
        let units: Vec<u16> = utf16
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&pair| u16::from_be_bytes(pair))
            .collect();
        String::from_utf16_lossy(&units)
    } else if let Some(utf8) = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]) {
        String::from_utf8_lossy(utf8).into_owned()
    } else {
        bytes.iter().map(|&b| b as char).collect()
    };
    text.trim().to_string()
}

impl About {
    pub fn of(pdf: &Pdf) -> Self {
        let meta = pdf.metadata();
        let field = |value: &Option<Box<[u8]>>| {
            value
                .as_deref()
                .map(text_string)
                .filter(|text| !text.is_empty())
        };
        About {
            title: field(&meta.title),
            author: field(&meta.author),
            subject: field(&meta.subject),
            keywords: field(&meta.keywords),
            creator: field(&meta.creator),
            producer: field(&meta.producer),
            pages: pdf
                .pages()
                .iter()
                .map(|page| page.render_dimensions())
                .collect(),
        }
    }
}

/// Page `index` of `pdf` drawn on white, `scale` pixels a point (less if
/// it would be larger than [`MAX_SIDE`]): its width, height and
/// premultiplied RGBA pixels.
pub fn draw<'a>(
    pdf: &'a Pdf,
    cache: &RenderCache<'a>,
    index: usize,
    scale: f32,
) -> Option<(u16, u16, Vec<u8>)> {
    let page = pdf.pages().get(index)?;
    let (width, height) = page.render_dimensions();
    let scale = scale
        .min(MAX_SIDE / width.max(1.0))
        .min(MAX_SIDE / height.max(1.0))
        .max(0.01);
    let pixmap = hayro::render(
        page,
        cache,
        &InterpreterSettings::default(),
        &RenderSettings::default(),
        &PixmapSettings {
            x_scale: scale,
            y_scale: scale,
            bg_color: WHITE,
        },
    );
    Some((
        pixmap.width(),
        pixmap.height(),
        pixmap.data_as_u8_slice().to_vec(),
    ))
}

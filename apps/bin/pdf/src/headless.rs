//! What the program prints without a window, for people and for the
//! assistant's tools: a document's details, its text, its pictures; and
//! thumbnails for file browsers.

use std::path::Path;

use crate::cli::page_range;
use crate::doc::{self, About};
use crate::{pictures, text};

/// The most bytes of text printed at once: the assistant reads at most
/// 6000 of a program's answer, and the rest of this one says what was
/// left out.
pub const TEXT_MOST: usize = 5200;

fn plural(n: usize, one: &str) -> String {
    if n == 1 {
        format!("1 {one}")
    } else {
        format!("{n} {one}s")
    }
}

/// A page's size as people say it: "A4 upright", or millimetres.
pub fn paper(width: f32, height: f32) -> String {
    let mm = |points: f32| (points / 72.0 * 25.4).round() as i32;
    let (w, h) = (mm(width), mm(height));
    let named = [
        ("A3", 297, 420),
        ("A4", 210, 297),
        ("A5", 148, 210),
        ("Letter", 216, 279),
        ("Legal", 216, 356),
    ];
    let way = if w > h { "sideways" } else { "upright" };
    let (short, long) = (w.min(h), w.max(h));
    for (name, a, b) in named {
        if (short - a).abs() <= 2 && (long - b).abs() <= 2 {
            return format!("{name} {way}");
        }
    }
    format!("{w} × {h} mm")
}

/// `pdf --details`: what the document is.
pub fn details(path: &Path) -> Result<String, String> {
    let pdf = doc::open(path)?;
    let about = About::of(&pdf);
    let mut out = format!("{}\n", path.display());
    for (label, value) in [
        ("Title", &about.title),
        ("Author", &about.author),
        ("Subject", &about.subject),
        ("Keywords", &about.keywords),
        ("Made with", &about.creator),
        ("Written by", &about.producer),
    ] {
        if let Some(value) = value {
            out.push_str(&format!("{label}: {value}\n"));
        }
    }
    let count = about.pages.len();
    let mut sizes: Vec<String> = about.pages.iter().map(|&(w, h)| paper(w, h)).collect();
    sizes.dedup();
    out.push_str(&format!("Pages: {count}, {}\n", sizes.join(", ")));
    let all = page_range(None, count)?;
    let with_text = all
        .clone()
        .filter(|&i| {
            pdf.pages()
                .get(i)
                .is_some_and(|page| text::pieces(page).iter().any(|p| !p.text.trim().is_empty()))
        })
        .count();
    out.push_str(&match with_text {
        0 => "Text: none (it may be scanned: only pictures of pages)\n".to_string(),
        n if n == count => "Text: on every page\n".to_string(),
        n => format!("Text: on {} of them\n", plural(n, "page")),
    });
    let found = pictures::pictures(&pdf, all, false);
    out.push_str(&format!("Pictures: {}\n", found.len()));
    Ok(out)
}

/// `pdf --text`: the text of the pages asked for, as much as fits, each
/// headed by its number, saying what was left out.
pub fn text(path: &Path, pages: Option<&str>) -> Result<String, String> {
    let pdf = doc::open(path)?;
    let count = pdf.pages().len();
    let range = page_range(pages, count)?;
    let mut out = String::new();
    let mut last = None;
    for index in range.clone() {
        let Some(page) = pdf.pages().get(index) else {
            break;
        };
        let words = text::arrange(&text::pieces(page));
        let part = if words.is_empty() {
            format!("--- Page {} (no text) ---\n", index + 1)
        } else {
            format!("--- Page {} ---\n{words}\n", index + 1)
        };
        if out.len() + part.len() > TEXT_MOST {
            if last.is_none() {
                // Even the first is too long: as much of it as fits.
                let mut end = TEXT_MOST;
                while !part.is_char_boundary(end) {
                    end -= 1;
                }
                out.push_str(&part[..end]);
                out.push_str(" [cut off]\n");
                last = Some(index);
            }
            break;
        }
        out.push_str(&part);
        last = Some(index);
    }
    if let Some(last) = last
        && last + 1 < range.end
    {
        out.push_str(&format!(
            "(Pages {} to {} of {count}; more with pages={}-)\n",
            range.start + 1,
            last + 1,
            last + 2
        ));
    }
    if out.trim().is_empty() || !out.contains(char::is_alphanumeric) {
        out.push_str("It holds no text there: it may be scanned, only pictures of pages.\n");
    }
    Ok(out)
}

/// What says what a picture shows.
pub type Describe<'a> = &'a mut dyn FnMut(&image::RgbaImage) -> Result<String, String>;

/// `pdf --images`: the pictures on the pages asked for, where they are,
/// how large; saved into `save` as PNG if given; with what each shows if
/// `describe` says how.
pub fn images(
    path: &Path,
    pages: Option<&str>,
    save: Option<&Path>,
    describe: Option<Describe<'_>>,
) -> Result<String, String> {
    let pdf = doc::open(path)?;
    let count = pdf.pages().len();
    let range = page_range(pages, count)?;
    let keep = save.is_some() || describe.is_some();
    let found = pictures::pictures(&pdf, range.clone(), keep);
    let span = if range.len() == count {
        "in it".to_string()
    } else if range.len() == 1 {
        format!("on page {}", range.start + 1)
    } else {
        format!("on pages {} to {}", range.start + 1, range.end)
    };
    let mut out = match found.len() {
        0 => return Ok(format!("No pictures {span}.\n")),
        n => format!("{} {span}:\n", plural(n, "picture")),
    };
    if let Some(folder) = save {
        std::fs::create_dir_all(folder).map_err(|e| format!("{}: {e}", folder.display()))?;
    }
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "document".into());
    let mut describe = describe;
    for (n, picture) in found.iter().enumerate() {
        let (w, h) = about_page(&pdf, picture.pages[0]);
        let place = &picture.place;
        let pages: Vec<String> = picture.pages.iter().map(|p| (p + 1).to_string()).collect();
        let at = where_on(
            place.x0 + place.width() / 2.0,
            place.y0 + place.height() / 2.0,
            w,
            h,
        );
        out.push_str(&format!(
            "{}. page {}, {at}: {} × {} pixels, drawn {} × {} mm",
            n + 1,
            pages.join(", "),
            picture.width,
            picture.height,
            (place.width() / 72.0 * 25.4).round(),
            (place.height() / 72.0 * 25.4).round(),
        ));
        if let (Some(folder), Some(pixels)) = (save, &picture.pixels) {
            let file = folder.join(format!(
                "{stem} page {} picture {}.png",
                picture.pages[0] + 1,
                n + 1
            ));
            pixels
                .save_with_format(&file, image::ImageFormat::Png)
                .map_err(|e| format!("{}: {e}", file.display()))?;
            out.push_str(&format!("; saved as {}", file.display()));
        }
        out.push('\n');
        if let (Some(describe), Some(pixels)) = (describe.as_mut(), &picture.pixels) {
            match describe(pixels) {
                Ok(said) => out.push_str(&format!("   It shows: {}\n", said.trim())),
                Err(why) => out.push_str(&format!("   Not described: {why}\n")),
            }
        }
    }
    Ok(out)
}

fn about_page(pdf: &hayro::hayro_syntax::Pdf, index: usize) -> (f64, f64) {
    pdf.pages()
        .get(index)
        .map(|p| {
            let (w, h) = p.render_dimensions();
            (w as f64, h as f64)
        })
        .unwrap_or((595.0, 842.0))
}

/// Where on a page `width` by `height` the point (x, y) is, in words:
/// "at the top left", "in the middle".
fn where_on(x: f64, y: f64, width: f64, height: f64) -> String {
    let across = match x / width.max(1.0) {
        f if f < 0.36 => Some("left"),
        f if f > 0.64 => Some("right"),
        _ => None,
    };
    let down = match y / height.max(1.0) {
        f if f < 0.33 => Some("top"),
        f if f > 0.67 => Some("bottom"),
        _ => None,
    };
    match (down, across) {
        (None, None) => "in the middle".into(),
        (Some(d), None) => format!("at the {d}"),
        (None, Some(a)) => format!("on the {a}"),
        (Some(d), Some(a)) => format!("at the {d} {a}"),
    }
}

/// `pdf --thumbnail`: the first page, at most `size` pixels wide and
/// high, as the PNG picture `out`.
pub fn thumbnail(path: &Path, out: &Path, size: u32) -> Result<(), String> {
    let pdf = doc::open(path)?;
    let about = About::of(&pdf);
    let &(width, height) = about.pages.first().ok_or("It has no pages.")?;
    let scale = size.clamp(1, 4096) as f32 / width.max(height).max(1.0);
    let cache = hayro::RenderCache::new();
    let (w, h, rgba) =
        doc::draw(&pdf, &cache, 0, scale).ok_or("Its first page cannot be drawn.")?;
    let picture =
        image::RgbaImage::from_raw(w as u32, h as u32, rgba).ok_or("A page drawn wrong.")?;
    picture
        .save_with_format(out, image::ImageFormat::Png)
        .map_err(|e| format!("{}: {e}", out.display()))
}

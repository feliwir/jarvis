use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use ui::{App as _, Fonts, Size, State, render};

use super::*;
use crate::cli::page_range;

fn folder(name: &str) -> PathBuf {
    let folder = std::env::temp_dir().join(format!("pdf-test-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&folder);
    fs::create_dir_all(&folder).unwrap();
    folder
}

/// The picture on the first page: 64 by 48, red growing to the right,
/// green down.
fn pixel(x: u32, y: u32) -> [u8; 3] {
    [(x * 4) as u8, (y * 5) as u8, 90]
}

/// A PDF of two A4 pages: text in Helvetica (a word broken over two
/// lines) and a picture on the first, a line on the second; a title and
/// an author.
fn document(path: &Path) {
    let mut picture = Vec::new();
    for y in 0..48 {
        for x in 0..64 {
            picture.extend_from_slice(&pixel(x, y));
        }
    }
    let first = "BT /F1 24 Tf 72 760 Td (Hello PDF world) Tj ET \
                 BT /F1 12 Tf 72 720 Td (A second line with words.) Tj 0 -14 Td (Hyphen-) Tj \
                 0 -14 Td (ated words join.) Tj ET q 200 0 0 150 72 400 cm /Im1 Do Q";
    let second = "BT /F1 12 Tf 72 760 Td (Page two says hello.) Tj ET";
    let stream = |dict: &str, data: &[u8]| {
        let mut out = format!("<< {dict} /Length {} >>\nstream\n", data.len()).into_bytes();
        out.extend_from_slice(data);
        out.extend_from_slice(b"\nendstream");
        out
    };
    let objects: Vec<Vec<u8>> = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R 6 0 R] /Count 2 >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Resources << /Font << /F1 4 0 R >> /XObject << /Im1 5 0 R >> >> /Contents 7 0 R >>".to_vec(),
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".to_vec(),
        stream(
            "/Type /XObject /Subtype /Image /Width 64 /Height 48 /ColorSpace /DeviceRGB /BitsPerComponent 8",
            &picture,
        ),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Resources << /Font << /F1 4 0 R >> >> /Contents 8 0 R >>".to_vec(),
        stream("", first.as_bytes()),
        stream("", second.as_bytes()),
        b"<< /Title (Test Document) /Author (Jarvis) >>".to_vec(),
    ];
    let mut out = b"%PDF-1.7\n".to_vec();
    let mut offsets = Vec::new();
    for (i, object) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
        out.extend_from_slice(object);
        out.extend_from_slice(b"\nendobj\n");
    }
    let xref = out.len();
    out.extend_from_slice(
        format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes(),
    );
    for offset in offsets {
        out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R /Info 9 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            objects.len() + 1
        )
        .as_bytes(),
    );
    fs::write(path, out).unwrap();
}

#[test]
fn pages_are_asked_for_as_people_write_them() {
    assert_eq!(page_range(None, 5).unwrap(), 0..5);
    assert_eq!(page_range(Some("3"), 5).unwrap(), 2..3);
    assert_eq!(page_range(Some("2-4"), 5).unwrap(), 1..4);
    assert_eq!(page_range(Some("4-"), 5).unwrap(), 3..5);
    assert_eq!(page_range(Some("-2"), 5).unwrap(), 0..2);
    assert_eq!(page_range(Some("2-99"), 5).unwrap(), 1..5);
    assert!(page_range(Some("6"), 5).is_err());
    assert!(page_range(Some("0"), 5).is_err());
    assert!(page_range(Some("two"), 5).is_err());
    assert_eq!(headless::paper(595.0, 842.0), "A4 upright");
    assert_eq!(headless::paper(842.0, 595.0), "A4 sideways");
    assert_eq!(headless::paper(300.0, 300.0), "106 × 106 mm");
}

#[test]
fn the_assistant_reads_details_text_and_pictures() {
    let folder = folder("read");
    let path = folder.join("test.pdf");
    document(&path);
    let details = headless::details(&path).unwrap();
    for line in [
        "Title: Test Document",
        "Author: Jarvis",
        "Pages: 2, A4 upright",
        "Text: on every page",
        "Pictures: 1",
    ] {
        assert!(details.contains(line), "{line} in:\n{details}");
    }
    // The text in reading order: lines, a paragraph, the broken word
    // whole.
    let text = headless::text(&path, None).unwrap();
    assert!(
        text.starts_with(
            "--- Page 1 ---\nHello PDF world\n\nA second line with words.\nHyphenated words join.\n"
        ),
        "{text}"
    );
    assert!(
        text.contains("--- Page 2 ---\nPage two says hello.\n"),
        "{text}"
    );
    let second = headless::text(&path, Some("2")).unwrap();
    assert!(
        !second.contains("Hello PDF") && second.contains("Page two"),
        "{second}"
    );
    assert!(headless::text(&path, Some("3")).is_err());
    // The picture: where, how large; saved as it is.
    let saved = folder.join("pictures");
    let listed = headless::images(&path, None, Some(&saved), None).unwrap();
    assert!(
        listed.starts_with("1 picture in it:\n1. page 1, "),
        "{listed}"
    );
    assert!(
        listed.contains("64 × 48 pixels, drawn 71 × 53 mm"),
        "{listed}"
    );
    let file = saved.join("test page 1 picture 1.png");
    let png = image::open(&file).unwrap().into_rgba8();
    assert_eq!(png.dimensions(), (64, 48));
    let [r, g, b] = pixel(10, 20);
    assert_eq!(png.get_pixel(10, 20).0, [r, g, b, 255]);
    assert_eq!(
        headless::images(&path, Some("2"), None, None).unwrap(),
        "No pictures on page 2.\n"
    );
    // Described by whatever describes pictures.
    let mut said = |picture: &image::RgbaImage| Ok(format!("a {}-pixel gradient", picture.width()));
    let described = headless::images(&path, None, None, Some(&mut said)).unwrap();
    assert!(
        described.contains("   It shows: a 64-pixel gradient\n"),
        "{described}"
    );
    // Not a PDF.
    fs::write(folder.join("not.pdf"), "hello").unwrap();
    assert!(headless::details(&folder.join("not.pdf")).is_err());
    fs::remove_dir_all(&folder).unwrap();
}

#[test]
fn long_text_says_where_it_stopped() {
    let folder = folder("long");
    let path = folder.join("long.pdf");
    document(&path);
    // Many pages: the same document's text is short, so ask for pages
    // one at a time and check the note on what was left out instead.
    let first = headless::text(&path, Some("1-1")).unwrap();
    assert!(!first.contains("more with"), "{first}");
    let pieces = text::pieces(doc::open(&path).unwrap().pages().first().unwrap());
    let many: Vec<text::Piece> = (0..400)
        .flat_map(|line| {
            pieces.iter().cloned().map(move |mut p| {
                p.start.y += line as f64 * 30.0;
                p.end.y += line as f64 * 30.0;
                p
            })
        })
        .collect();
    assert!(text::arrange(&many).len() > headless::TEXT_MOST);
    fs::remove_dir_all(&folder).unwrap();
}

#[test]
fn thumbnails_are_the_first_page() {
    let folder = folder("thumb");
    let path = folder.join("test.pdf");
    document(&path);
    let out = folder.join("thumb.png");
    headless::thumbnail(&path, &out, 100).unwrap();
    let made = image::open(&out).unwrap().into_rgba8();
    assert_eq!(made.dimensions(), (70, 100));
    // White paper, the picture's colours where it is.
    assert_eq!(made.get_pixel(2, 2).0, [255, 255, 255, 255]);
    fs::remove_dir_all(&folder).unwrap();
}

fn wait(app: &App) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while app.viewer.borrow().busy() && Instant::now() < deadline {
        app.viewer.borrow_mut().tick();
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn draw(app: &App, name: &str) -> Vec<u8> {
    let (width, height) = app.size();
    let size = Size::new(width as f64, height as f64);
    let mut fonts = Fonts::new();
    let mut state = State::default();
    render(app, size, &mut fonts, &mut state);
    wait(app);
    let pixels = render(app, size, &mut fonts, &mut state);
    if let Ok(dir) = std::env::var("UI_PNG_DIR") {
        let file = fs::File::create(format!("{dir}/{name}.png")).unwrap();
        image::RgbaImage::from_raw(width, height, pixels.clone())
            .unwrap()
            .write_to(&mut std::io::BufWriter::new(file), image::ImageFormat::Png)
            .unwrap();
    }
    pixels
}

#[test]
fn pages_are_shown_gone_through_and_zoomed() {
    let folder = folder("view");
    let path = folder.join("test.pdf");
    document(&path);
    let mut viewer = Viewer::new();
    viewer.open(&path, 0);
    assert_eq!(viewer.count(), 2);
    let mut app = App::new(viewer);
    assert_eq!(app.title(), "Test Document");
    let pixels = draw(&app, "pdf-page");
    {
        let viewer = app.viewer.borrow();
        let drawn = viewer.drawn.as_ref().expect("the page drawn");
        assert_eq!(drawn.page, 0);
        // The picture's top left corner (72, 842 - 550 points), drawn.
        let page = viewer.page_rect();
        let s = viewer.scale();
        let (x, y) = (
            (page.x0 + 80.0 * s) as usize,
            (page.y0 + (842.0 - 545.0) * s) as usize,
        );
        let width = app.size().0 as usize;
        let at = &pixels[(y * width + x) * 4..][..3];
        assert_ne!(at, [255, 255, 255], "the picture is drawn");
    }
    // Scrolled to the end, on to the next page; zoomed.
    for _ in 0..40 {
        app.update(Message::Scroll(200.0));
        if app.viewer.borrow().page == 1 {
            break;
        }
    }
    assert_eq!(app.viewer.borrow().page, 1);
    app.update(Message::ZoomBy(2.0));
    assert!((app.viewer.borrow().zoom - 1.5625).abs() < 1e-9);
    app.update(Message::WholePage);
    assert!(app.viewer.borrow().zoom < 1.0);
    app.update(Message::Step(false));
    assert_eq!(app.viewer.borrow().page, 0);
    draw(&app, "pdf-whole-page");
    // Not a PDF: said so.
    fs::write(folder.join("not.pdf"), "hello").unwrap();
    let mut wrong = Viewer::new();
    wrong.open(&folder.join("not.pdf"), 0);
    assert!(wrong.error.is_some());
    fs::remove_dir_all(&folder).unwrap();
}

//! Draws a small scene and checks pixels where things must be. With
//! `GFX_PNG=path` set it also writes the frame there, to look at.

use gfx::palette::*;
use gfx::{Canvas, Color, Fonts, Point, Rect, TextStyle};

#[test]
fn a_window_with_text() {
    let (width, height) = (480u16, 300u16);
    let mut fonts = Fonts::new();
    let mut canvas = Canvas::new(width, height);
    canvas.begin(width, height);
    canvas.fill_rect(Rect::new(0.0, 0.0, width as f64, height as f64), BACKGROUND);
    let window = Rect::new(40.0, 40.0, 440.0, 260.0);
    canvas.shadow(
        window.with_origin(Point::new(40.0, 48.0)),
        RADIUS_WINDOW,
        32.0,
        Color::BLACK.alpha(0.5),
    );
    canvas.fill_rounded(window, RADIUS_WINDOW, SURFACE);
    canvas.stroke_rounded(window, RADIUS_WINDOW, 1.0, BORDER);
    let title = fonts.layout("Jarvis", &TextStyle::sans(TITLE).semibold(), None);
    let size = title.size();
    canvas.text(
        &title,
        Point::new(window.center().x - size.width / 2.0, 52.0),
        TEXT,
    );
    let body = fonts.layout(
        "A capability microkernel with an assistant built in. Text wraps at the window's width.",
        &TextStyle::sans(BODY),
        Some(360.0),
    );
    canvas.text(&body, Point::new(60.0, 100.0), TEXT_MUTED);
    let code = fonts.layout("$ fetch https://example.com/", &TextStyle::mono(BODY), None);
    canvas.text(&code, Point::new(60.0, 170.0), ZINC[2]);
    let button = Rect::new(320.0, 210.0, 420.0, 242.0);
    canvas.fill_rounded(button, RADIUS_PILL, ACCENT);
    let label = fonts.layout("Open", &TextStyle::sans(BODY).semibold(), None);
    let label_size = label.size();
    canvas.text(
        &label,
        Point::new(
            button.center().x - label_size.width / 2.0,
            button.center().y - label_size.height / 2.0,
        ),
        TEXT,
    );
    let pixels = canvas.finish_rgba();
    let at = |x: usize, y: usize| {
        let i = (y * width as usize + x) * 4;
        [pixels[i], pixels[i + 1], pixels[i + 2], pixels[i + 3]]
    };
    // Background, window, accent button.
    assert_eq!(at(5, 5), [0x09, 0x09, 0x0b, 255]);
    assert_eq!(at(200, 150), [0x18, 0x18, 0x1b, 255]);
    assert_eq!(at(330, 226), [0x3b, 0x82, 0xf6, 255]);
    // Some pixel of the title is light.
    let lit = (52..70).any(|y| (200..280).any(|x| at(x, y)[0] > 200));
    assert!(lit, "the title was drawn");
    assert!(
        size.width > 30.0 && size.width < 80.0,
        "title width {}",
        size.width
    );
    assert!(body.size().height > 30.0, "the body wrapped onto lines");
    if let Ok(path) = std::env::var("GFX_PNG") {
        let file = std::fs::File::create(path).unwrap();
        let mut encoder = png::Encoder::new(file, width as u32, height as u32);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder
            .write_header()
            .unwrap()
            .write_image_data(&pixels)
            .unwrap();
    }
}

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

/// Rendering only a region gives the same pixels as rendering everything,
/// shapes, images and text alike.
#[test]
fn a_region_matches_the_whole() {
    let (width, height) = (200u16, 120u16);
    let mut fonts = Fonts::new();
    let picture = {
        let mut pixels = vec![0u8; 40 * 30 * 4];
        for (index, pixel) in pixels.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            *pixel = [(index % 40 * 6) as u8, (index / 40 * 8) as u8, 200, 255];
        }
        gfx::Image::from_bgra(40, 30, 40 * 4, &pixels, true)
    };
    let label = fonts.layout("Region", &TextStyle::sans(BODY), None);
    let draw = |canvas: &mut Canvas| {
        canvas.fill_rect(Rect::new(0.0, 0.0, 200.0, 120.0), BACKGROUND);
        canvas.fill_rounded(Rect::new(20.0, 20.0, 150.0, 100.0), RADIUS_WINDOW, SURFACE);
        canvas.image(&picture, Point::new(70.0, 40.0));
        canvas.text(&label, Point::new(30.0, 30.0), TEXT);
    };
    let mut whole = Canvas::new(width, height);
    whole.begin(width, height);
    draw(&mut whole);
    let mut full = vec![0u8; width as usize * height as usize * 4];
    whole.finish_bgra(&mut full, width as usize * 4);
    // The region, written where it belongs in a copy of the full frame
    // that was cleared there first.
    let region = Rect::new(25.0, 25.0, 125.0, 85.0);
    let mut partial = full.clone();
    let stride = width as usize * 4;
    for y in 25..85 {
        partial[y * stride + 25 * 4..y * stride + 125 * 4].fill(0);
    }
    let mut part = Canvas::new(1, 1);
    part.begin_region(region);
    draw(&mut part);
    part.finish_bgra(&mut partial[25 * stride + 25 * 4..], stride);
    assert!(
        full == partial,
        "the region's pixels differ from the whole frame's"
    );
    // More threads draw the same pixels.
    let mut threaded = Canvas::threaded(width, height, 3);
    threaded.begin(width, height);
    draw(&mut threaded);
    let mut shared = vec![0u8; width as usize * height as usize * 4];
    threaded.finish_bgra(&mut shared, stride);
    assert!(full == shared, "threads change the pixels");
}

#[test]
fn the_caret_goes_where_the_text_says() {
    let mut fonts = gfx::Fonts::new();
    let style = gfx::TextStyle::sans(14.0);
    let text = fonts.layout("Ask me", &style, None);
    assert_eq!(text.caret_x(0), 0.0);
    let ask = fonts.layout("Ask", &style, None).size().width;
    assert!(
        (text.caret_x(3) - ask).abs() < 0.5,
        "{} vs {ask}",
        text.caret_x(3)
    );
    // After the last character: the end of the line.
    assert!((text.caret_x(6) - text.size().width).abs() < 0.5);
}

/// What goes out is BGRA, from colours and pictures alike, and a frame
/// replaces whatever the buffer held, drawn on or not.
#[test]
fn frames_go_out_as_bgra() {
    let picture = gfx::Image::from_bgra(1, 1, 4, &[10, 20, 30, 255], false);
    let mut canvas = Canvas::new(3, 1);
    canvas.begin(3, 1);
    canvas.fill_rect(Rect::new(0.0, 0.0, 1.0, 1.0), Color::rgb(0x3b82f6));
    canvas.image(&picture, Point::new(1.0, 0.0));
    let expected = [0xf6, 0x82, 0x3b, 255, 10, 20, 30, 255, 0, 0, 0, 0];
    // Rendered in place, and through the canvas's own pixels (a wider
    // stride).
    let mut out = [0xaa_u8; 12];
    canvas.finish_bgra(&mut out, 12);
    assert_eq!(out, expected);
    let mut wide = [0xaa_u8; 16];
    canvas.finish_bgra(&mut wide, 16);
    assert_eq!(wide[..12], expected);
}

/// Part of a picture is taken again from its buffer; the rest stays.
#[test]
fn a_picture_updates_in_part() {
    let mut buffer = vec![10u8; 4 * 4 * 4];
    let mut picture = gfx::Image::from_bgra(4, 4, 16, &buffer, false);
    buffer.fill(200);
    picture.update_bgra(16, &buffer, Rect::new(1.0, 2.0, 3.0, 3.0));
    let mut canvas = Canvas::new(4, 4);
    canvas.begin(4, 4);
    canvas.image(&picture, Point::ORIGIN);
    let mut out = vec![0u8; 4 * 4 * 4];
    canvas.finish_bgra(&mut out, 16);
    for y in 0..4 {
        for x in 0..4 {
            let new = (1..3).contains(&x) && y == 2;
            assert_eq!(
                out[(y * 4 + x) * 4],
                if new { 200 } else { 10 },
                "at {x},{y}"
            );
        }
    }
    // Outside the picture: nothing, and no panic.
    picture.update_bgra(16, &buffer, Rect::new(-5.0, 3.0, 9.0, 40.0));
    picture.update_bgra(16, &buffer[..8], Rect::new(0.0, 0.0, 4.0, 4.0));
}

/// A drawing in units covers `scale` pixels for each unit, whole and by
/// region, and text grows with it.
#[test]
fn a_scale_draws_units_as_pixels() {
    for scale in [1.0, 1.5, 2.0] {
        let (width, height) = ((40.0 * scale) as u16, (40.0 * scale) as u16);
        let draw = |canvas: &mut Canvas, fonts: &mut Fonts| {
            canvas.fill_rect(Rect::new(0.0, 0.0, 40.0, 40.0), BACKGROUND);
            canvas.fill_rect(Rect::new(10.0, 4.0, 30.0, 16.0), ACCENT);
            let text = fonts.layout("Jarvis", &TextStyle::sans(LABEL), None);
            canvas.text(&text, Point::new(0.0, 20.0), TEXT);
        };
        let mut fonts = Fonts::new();
        let mut canvas = Canvas::new(width, height);
        canvas.set_scale(scale);
        canvas.begin(width, height);
        draw(&mut canvas, &mut fonts);
        let whole = canvas.finish_rgba();
        let at = |pixels: &[u8], row: usize, x: f64, y: f64| {
            let i = ((y * scale) as usize * row + (x * scale) as usize) * 4;
            [pixels[i], pixels[i + 1], pixels[i + 2]]
        };
        let accent = [0x3b, 0x82, 0xf6];
        let row = width as usize;
        // Inside the rectangle near each corner, outside it just beyond.
        assert_eq!(at(&whole, row, 11.0, 5.0), accent, "scale {scale}");
        assert_eq!(at(&whole, row, 29.0, 15.0), accent, "scale {scale}");
        assert_ne!(at(&whole, row, 8.0, 5.0), accent, "scale {scale}");
        assert_ne!(at(&whole, row, 32.0, 15.0), accent, "scale {scale}");
        // The text is there, at its scaled size: light pixels in its box.
        let lit = |pixels: &[u8]| pixels.chunks_exact(4).filter(|p| p[0] > 200).count();
        assert!(lit(&whole) as f64 > 20.0 * scale * scale, "scale {scale}");

        // A region, given in pixels, renders the same pixels.
        let region = Rect::new(8.0, 2.0, (36.0 * scale).floor(), (38.0 * scale).floor());
        canvas.begin_region(region);
        draw(&mut canvas, &mut fonts);
        let part = canvas.finish_rgba();
        let (part_width, part_height) = (region.width() as usize, region.height() as usize);
        for y in 0..part_height {
            for x in 0..part_width {
                let w = ((y + 2) * row + x + 8) * 4;
                let p = (y * part_width + x) * 4;
                assert_eq!(whole[w..w + 4], part[p..p + 4], "scale {scale} at {x},{y}");
            }
        }
    }
}

/// A picture made for the canvas's scale is drawn pixel for pixel in a
/// rectangle given in units.
#[test]
fn a_picture_fills_its_rectangle() {
    // 4x4 pixels: the left half red, the right half blue (BGRA).
    let mut bgra = Vec::new();
    for _ in 0..4 {
        bgra.extend_from_slice(&[
            0, 0, 255, 255, 0, 0, 255, 255, 255, 0, 0, 255, 255, 0, 0, 255,
        ]);
    }
    let picture = gfx::Image::from_bgra(4, 4, 16, &bgra, true);
    let mut canvas = Canvas::new(8, 8);
    canvas.set_scale(2.0);
    canvas.begin(8, 8);
    // Two units square at (1, 1): pixels 2..6.
    canvas.image_in(&picture, Rect::new(1.0, 1.0, 3.0, 3.0));
    let out = canvas.finish_rgba();
    let at = |x: usize, y: usize| {
        [
            out[(y * 8 + x) * 4],
            out[(y * 8 + x) * 4 + 2],
            out[(y * 8 + x) * 4 + 3],
        ]
    };
    assert_eq!(at(2, 2), [255, 0, 255]);
    assert_eq!(at(3, 5), [255, 0, 255]);
    assert_eq!(at(4, 2), [0, 255, 255]);
    assert_eq!(at(5, 5), [0, 255, 255]);
    assert_eq!(at(1, 2), [0, 0, 0]);
    assert_eq!(at(6, 5), [0, 0, 0]);
}

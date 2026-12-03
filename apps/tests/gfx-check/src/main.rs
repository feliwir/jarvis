//! gfx on the GPU, for the boot checks: draws a window with text, a
//! shadow and a picture updated in part, through vello on wgpu (Vulkan,
//! Mesa's Venus driver), and checks pixels where things must be.
//!
//! Exits with 0 when the GPU drew the frame right, 1 otherwise (also when
//! gfx fell back to the CPU).

use std::time::Instant;

use gfx::palette::*;
use gfx::{Canvas, Color, Fonts, Image, Point, Rect, TextStyle};

const WIDTH: u16 = 1280;
const HEIGHT: u16 = 800;

fn main() {
    std::process::exit(match run() {
        Ok(()) => {
            println!("gfx-check: ok");
            0
        }
        Err(what) => {
            println!("gfx-check: {what}");
            1
        }
    })
}

fn run() -> Result<(), String> {
    let mut fonts = Fonts::new();
    let mut canvas = Canvas::new(WIDTH, HEIGHT);
    let gpu = canvas.gpu().ok_or("drew on the CPU: no GPU")?.to_string();
    println!("gfx-check: drawing on {gpu}");

    // A picture, 10s with a band of 200s taken again from its buffer.
    let mut buffer = vec![10u8; 64 * 64 * 4];
    let mut picture = Image::from_bgra(64, 64, 64 * 4, &buffer, true);
    buffer.fill(200);
    picture.update_bgra(64 * 4, &buffer, Rect::new(0.0, 16.0, 64.0, 32.0));

    let mut out = vec![0u8; WIDTH as usize * HEIGHT as usize * 4];
    let mut times = Vec::new();
    for _ in 0..5 {
        let start = Instant::now();
        draw(&mut canvas, &mut fonts, &picture);
        canvas.finish_bgra(&mut out, WIDTH as usize * 4);
        times.push(start.elapsed().as_micros());
        canvas.forget();
    }
    println!(
        "gfx-check: {WIDTH}x{HEIGHT} frames in {} µs (first), {} µs (last)",
        times[0],
        times[times.len() - 1]
    );

    let at = |x: usize, y: usize| {
        let i = (y * WIDTH as usize + x) * 4;
        // BGRA.
        [out[i + 2], out[i + 1], out[i], out[i + 3]]
    };
    let expect = |x, y, rgba: [u8; 4], what: &str| {
        let got = at(x, y);
        if got.iter().zip(rgba).all(|(a, b)| a.abs_diff(b) <= 2) {
            Ok(())
        } else {
            Err(format!("{what} at {x},{y} is {got:?}, not {rgba:?}"))
        }
    };
    expect(5, 5, [0x09, 0x09, 0x0b, 255], "the background")?;
    expect(400, 400, [0x18, 0x18, 0x1b, 255], "the window")?;
    expect(1110, 666, [0x3b, 0x82, 0xf6, 255], "the button")?;
    expect(1010, 210, [10, 10, 10, 255], "the picture")?;
    expect(1010, 230, [200, 200, 200, 255], "the picture's new band")?;
    // Under the window's lower edge the shadow darkens the background.
    if at(640, 712)[0] >= 0x09 {
        return Err(format!("no shadow: {:?}", at(640, 712)));
    }
    let lit = (190..230).any(|y| (500..780).any(|x| at(x, y)[0] > 200));
    if !lit {
        return Err("no title".into());
    }
    Ok(())
}

fn draw(canvas: &mut Canvas, fonts: &mut Fonts, picture: &Image) {
    canvas.begin(WIDTH, HEIGHT);
    canvas.fill_rect(Rect::new(0.0, 0.0, WIDTH as f64, HEIGHT as f64), BACKGROUND);
    let window = Rect::new(140.0, 140.0, 1140.0, 700.0);
    canvas.shadow(
        window.with_origin(Point::new(140.0, 156.0)),
        RADIUS_WINDOW,
        48.0,
        Color::BLACK.alpha(0.6),
    );
    canvas.fill_rounded(window, RADIUS_WINDOW, SURFACE);
    canvas.stroke_rounded(window, RADIUS_WINDOW, 1.0, BORDER);
    let title = fonts.layout("Jarvis", &TextStyle::sans(48.0).semibold(), None);
    let size = title.size();
    canvas.text(
        &title,
        Point::new(window.center().x - size.width / 2.0, 180.0),
        TEXT,
    );
    let body = fonts.layout(
        "Drawn by the host's GPU: vello's compute shaders, wgpu, Vulkan and Venus.",
        &TextStyle::sans(BODY),
        Some(800.0),
    );
    canvas.text(&body, Point::new(180.0, 300.0), TEXT_MUTED);
    canvas.push_clip(Rect::new(180.0, 400.0, 400.0, 440.0));
    let code = fonts.layout(
        "$ fetch https://example.com/ (clipped)",
        &TextStyle::mono(BODY),
        None,
    );
    canvas.text(&code, Point::new(180.0, 410.0), ZINC[2]);
    canvas.pop_clip();
    canvas.image(picture, Point::new(1000.0, 200.0));
    let button = Rect::new(1020.0, 640.0, 1120.0, 680.0);
    canvas.fill_rounded(button, RADIUS_PILL, ACCENT);
    canvas.line(
        Point::new(180.0, 600.0),
        Point::new(900.0, 600.0),
        2.0,
        BORDER,
    );
}

//! Drawing the part of the picture on screen at the screen's resolution,
//! on a thread: the canvas could stretch the preview, but a picture made
//! smaller by bilinear sampling shimmers, and the preview has too few
//! pixels to look closely. So once the view stops moving, the part shown
//! is made again from the preview if it has pixels enough, else from the
//! picture itself (then the part is small: it is what fits on screen).

use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};

use image::imageops::FilterType;
use image::{DynamicImage, GenericImageView, RgbaImage};

use crate::edit::Edit;
use crate::orient::Area;

/// What to draw.
#[derive(Clone)]
pub struct Job {
    pub source: Arc<DynamicImage>,
    pub preview: Arc<DynamicImage>,
    pub edit: Edit,
    /// The part, in pixels of the picture as shown (edited).
    pub area: Area,
    /// The pixels to draw it in.
    pub width: u32,
    pub height: u32,
    /// Told back with the result.
    pub key: u64,
}

pub struct Detail {
    pub area: Area,
    pub pixels: RgbaImage,
    pub key: u64,
}

/// `job`'s part, drawn.
pub fn draw(job: &Job) -> Option<Detail> {
    let (width, height) = (job.source.width(), job.source.height());
    let (turned_width, turned_height) = job.edit.turn.size(width, height);
    let offset = job.edit.crop.map_or((0, 0), |c| (c.x, c.y));
    let turned = Area {
        x: job.area.x + offset.0,
        y: job.area.y + offset.1,
        ..job.area
    };
    if turned.width == 0
        || turned.height == 0
        || turned.x + turned.width > turned_width
        || turned.y + turned.height > turned_height
    {
        return None;
    }
    let area = job
        .edit
        .turn
        .inverse()
        .area(turned, turned_width, turned_height);
    // The preview, if it has a pixel for each one drawn.
    let wanted = job.width as f64 / job.area.width as f64;
    let ratio = job.preview.width() as f64 / width as f64;
    let (base, scale): (&DynamicImage, f64) = if wanted <= ratio * 1.01 {
        (&job.preview, ratio)
    } else {
        (&job.source, 1.0)
    };
    let x0 = ((area.x as f64 * scale).floor() as u32).min(base.width() - 1);
    let y0 = ((area.y as f64 * scale).floor() as u32).min(base.height() - 1);
    let x1 = (((area.x + area.width) as f64 * scale).ceil() as u32).clamp(x0 + 1, base.width());
    let y1 = (((area.y + area.height) as f64 * scale).ceil() as u32).clamp(y0 + 1, base.height());
    let part = base.view(x0, y0, x1 - x0, y1 - y0);
    let (out_width, out_height) = job.edit.turn.inverse().size(job.width, job.height);
    let pixels = if out_width < x1 - x0 {
        image::imageops::resize(
            &*part,
            out_width.max(1),
            out_height.max(1),
            FilterType::Triangle,
        )
    } else {
        // Larger than its pixels: they are shown as they are.
        part.to_image()
    };
    let turned = job
        .edit
        .turn
        .apply(&DynamicImage::ImageRgba8(pixels))
        .into_rgba8();
    Some(Detail {
        area: job.area,
        pixels: turned,
        key: job.key,
    })
}

/// The thread that draws, the newest job first (those before are dropped).
pub struct Renderer {
    jobs: Sender<Job>,
    results: Receiver<Detail>,
}

impl Renderer {
    pub fn start() -> Self {
        let (jobs, inbox) = channel::<Job>();
        let (outbox, results) = channel();
        std::thread::spawn(move || {
            while let Ok(mut job) = inbox.recv() {
                while let Ok(newer) = inbox.try_recv() {
                    job = newer;
                }
                if let Some(detail) = draw(&job)
                    && outbox.send(detail).is_err()
                {
                    return;
                }
            }
        });
        Renderer { jobs, results }
    }

    pub fn ask(&self, job: Job) {
        let _ = self.jobs.send(job);
    }

    /// The newest result, if one came.
    pub fn poll(&self) -> Option<Detail> {
        let mut newest = None;
        loop {
            match self.results.try_recv() {
                Ok(detail) => newest = Some(detail),
                Err(TryRecvError::Empty | TryRecvError::Disconnected) => return newest,
            }
        }
    }
}

/// `pixels` (straight alpha, RGBA) as the canvas takes them: BGRA,
/// premultiplied.
pub fn to_bgra(pixels: &RgbaImage) -> Vec<u8> {
    let mut out = Vec::with_capacity(pixels.as_raw().len());
    for pixel in pixels.as_raw().as_chunks::<4>().0 {
        let alpha = pixel[3] as u16;
        let multiply = |c: u8| ((c as u16 * alpha + 127) / 255) as u8;
        out.extend_from_slice(&[
            multiply(pixel[2]),
            multiply(pixel[1]),
            multiply(pixel[0]),
            pixel[3],
        ]);
    }
    out
}

/// `pixels` as a picture for the canvas, if not too large for one.
pub fn to_image(pixels: &RgbaImage) -> Option<gfx::Image> {
    let (width, height) = pixels.dimensions();
    if width == 0 || height == 0 || width > u16::MAX as u32 || height > u16::MAX as u32 {
        return None;
    }
    let opaque = pixels
        .as_raw()
        .as_chunks::<4>()
        .0
        .iter()
        .all(|p| p[3] == 255);
    Some(gfx::Image::from_bgra(
        width as u16,
        height as u16,
        width as usize * 4,
        &to_bgra(pixels),
        opaque,
    ))
}

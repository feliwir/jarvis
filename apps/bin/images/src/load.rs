//! Reading pictures, on a thread: decoded with image-rs within limits (a
//! picture too large for them is refused, not tried), turned the way its
//! EXIF orientation says, with a smaller copy to show while the parts on
//! screen are drawn from the whole (see `render`).

use std::fs::File;
use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::Duration;

use image::{
    AnimationDecoder, DynamicImage, ImageDecoder, ImageFormat, ImageReader, Limits, RgbaImage,
};

use crate::orient::Turn;

/// The most memory a picture may take decoded.
pub const MAX_BYTES: u64 = 1 << 30;
/// The longest side of the copy shown while the screen's parts are drawn.
pub const PREVIEW: u32 = 2048;
/// The most memory an animation's frames may take; past it, the frames
/// so far play.
const MAX_FRAMES_BYTES: u64 = 256 << 20;

/// The endings of the files it reads (those the file browser offers it
/// for).
pub const ENDINGS: &[&str] = &[
    "jpg", "jpeg", "jpe", "jfif", "png", "apng", "gif", "webp", "bmp", "dib", "ico", "tif", "tiff",
    "tga", "pbm", "pgm", "ppm", "pnm", "pam", "qoi", "hdr", "exr", "dds", "ff",
];

/// Whether `path` names a picture it reads, by its ending.
pub fn is_picture(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| ENDINGS.contains(&e.to_ascii_lowercase().as_str()))
}

/// A picture read.
pub struct Picture {
    pub path: PathBuf,
    pub format: ImageFormat,
    /// The picture, the right way up (its EXIF orientation applied).
    pub source: Arc<DynamicImage>,
    /// How it is stored: what was done to it to show it.
    pub stored: Turn,
    /// Its EXIF block, as stored (orientation and all).
    pub exif: Option<Vec<u8>>,
    pub icc: Option<Vec<u8>>,
    /// The source made at most [`PREVIEW`] on its longer side.
    pub preview: Arc<DynamicImage>,
    /// For an animation: its frames, right way up, and how long each
    /// shows.
    pub frames: Vec<(RgbaImage, Duration)>,
    pub file_size: u64,
    /// For the information pane: about the file, then from its EXIF.
    pub details: Vec<(String, String)>,
}

impl Picture {
    pub fn width(&self) -> u32 {
        self.source.width()
    }

    pub fn height(&self) -> u32 {
        self.source.height()
    }

    /// How many preview pixels there are to a source pixel.
    pub fn preview_scale(&self) -> f64 {
        self.preview.width() as f64 / self.source.width().max(1) as f64
    }
}

/// Why a picture could not be read, for people.
fn explain(error: image::ImageError) -> String {
    match error {
        image::ImageError::Limits(_) => format!(
            "It is too large to show: it would take more than {} MB.",
            MAX_BYTES >> 20
        ),
        image::ImageError::Unsupported(error) => {
            format!("This kind of picture is not supported ({error}).")
        }
        image::ImageError::IoError(error) => format!("It cannot be read: {error}"),
        error => format!("It is damaged or not a picture: {error}"),
    }
}

fn limits() -> Limits {
    let mut limits = Limits::default();
    limits.max_alloc = Some(MAX_BYTES);
    limits
}

/// The name of a format, as people know it.
pub fn format_name(format: ImageFormat) -> &'static str {
    match format {
        ImageFormat::Png => "PNG",
        ImageFormat::Jpeg => "JPEG",
        ImageFormat::Gif => "GIF",
        ImageFormat::WebP => "WebP",
        ImageFormat::Pnm => "PNM",
        ImageFormat::Tiff => "TIFF",
        ImageFormat::Tga => "TGA",
        ImageFormat::Dds => "DDS",
        ImageFormat::Bmp => "BMP",
        ImageFormat::Ico => "ICO",
        ImageFormat::Hdr => "Radiance HDR",
        ImageFormat::OpenExr => "OpenEXR",
        ImageFormat::Farbfeld => "Farbfeld",
        ImageFormat::Avif => "AVIF",
        ImageFormat::Qoi => "QOI",
        _ => "picture",
    }
}

fn color_name(color: image::ColorType) -> String {
    use image::ColorType::*;
    let (channels, bits) = match color {
        L8 => ("Grey", 8),
        La8 => ("Grey and alpha", 8),
        Rgb8 => ("RGB", 8),
        Rgba8 => ("RGBA", 8),
        L16 => ("Grey", 16),
        La16 => ("Grey and alpha", 16),
        Rgb16 => ("RGB", 16),
        Rgba16 => ("RGBA", 16),
        Rgb32F => ("RGB", 32),
        Rgba32F => ("RGBA", 32),
        _ => ("Colour", 8),
    };
    format!("{channels}, {bits} bits a channel")
}

/// A size for people: 1.5 MB.
pub fn size_text(bytes: u64) -> String {
    if bytes < 1000 {
        return format!("{bytes} bytes");
    }
    let mut value = bytes as f64;
    let mut unit = 0;
    let units = ["bytes", "KB", "MB", "GB", "TB"];
    while value >= 1000.0 && unit < units.len() - 1 {
        value /= 1000.0;
        unit += 1;
    }
    format!("{value:.1} {}", units[unit])
}

/// The frames of an animation, if `path` is one (of more than a frame).
fn frames(path: &Path, format: ImageFormat, turn: Turn) -> Vec<(RgbaImage, Duration)> {
    let open = || File::open(path).map(BufReader::new);
    let frames: Box<dyn Iterator<Item = image::ImageResult<image::Frame>>> = match format {
        ImageFormat::Gif => {
            let Ok(Ok(mut decoder)) = open().map(image::codecs::gif::GifDecoder::new) else {
                return Vec::new();
            };
            if decoder.set_limits(limits()).is_err() {
                return Vec::new();
            }
            Box::new(decoder.into_frames())
        }
        ImageFormat::WebP => {
            let Ok(Ok(decoder)) = open().map(image::codecs::webp::WebPDecoder::new) else {
                return Vec::new();
            };
            if !decoder.has_animation() {
                return Vec::new();
            }
            Box::new(decoder.into_frames())
        }
        ImageFormat::Png => {
            let Ok(Ok(decoder)) = open().map(image::codecs::png::PngDecoder::new) else {
                return Vec::new();
            };
            if !decoder.is_apng().unwrap_or(false) {
                return Vec::new();
            }
            let Ok(apng) = decoder.apng() else {
                return Vec::new();
            };
            Box::new(apng.into_frames())
        }
        _ => return Vec::new(),
    };
    let mut out = Vec::new();
    let mut bytes = 0u64;
    for frame in frames {
        let Ok(frame) = frame else { break };
        let (numerator, denominator) = frame.delay().numer_denom_ms();
        // As browsers do: very short delays play at 10 frames a second.
        let ms = numerator.checked_div(denominator).unwrap_or(100);
        let delay = Duration::from_millis(if ms < 20 { 100 } else { ms as u64 });
        let buffer = frame.into_buffer();
        bytes += buffer.as_raw().len() as u64;
        if bytes > MAX_FRAMES_BYTES {
            break;
        }
        let buffer = if turn == Turn::NONE {
            buffer
        } else {
            turn.apply(&DynamicImage::ImageRgba8(buffer)).into_rgba8()
        };
        out.push((buffer, delay));
    }
    if out.len() < 2 {
        out.clear();
    }
    out
}

/// Reads the picture at `path`.
pub fn load(path: &Path) -> Result<Picture, String> {
    let file_size = std::fs::metadata(path)
        .map_err(|e| format!("It cannot be read: {e}"))?
        .len();
    let mut reader = ImageReader::open(path)
        .map_err(|e| format!("It cannot be read: {e}"))?
        .with_guessed_format()
        .map_err(|e| format!("It cannot be read: {e}"))?;
    reader.limits(limits());
    let format = reader
        .format()
        .ok_or_else(|| "It is not a picture this program knows.".to_string())?;
    let mut decoder = reader.into_decoder().map_err(explain)?;
    // image-rs checks its limit only when it decodes by itself: by way
    // of `into_decoder`, the picture's buffer is ours to check.
    if decoder.total_bytes() > MAX_BYTES {
        return Err(explain(image::ImageError::Limits(
            image::error::LimitError::from_kind(image::error::LimitErrorKind::InsufficientMemory),
        )));
    }
    let exif = decoder.exif_metadata().ok().flatten();
    let icc = decoder.icc_profile().ok().flatten();
    let orientation = decoder
        .orientation()
        .unwrap_or(image::metadata::Orientation::NoTransforms);
    let color = decoder.color_type();
    let (stored_width, stored_height) = decoder.dimensions();
    let mut source = DynamicImage::from_decoder(decoder).map_err(explain)?;
    source.apply_orientation(orientation);
    let stored = Turn::from_orientation(orientation);
    let frames = frames(path, format, stored);
    let (width, height) = (source.width(), source.height());
    let preview = if width.max(height) > PREVIEW {
        let scale = PREVIEW as f64 / width.max(height) as f64;
        let w = ((width as f64 * scale).round() as u32).max(1);
        let h = ((height as f64 * scale).round() as u32).max(1);
        DynamicImage::ImageRgba8(image::imageops::resize(
            &source,
            w,
            h,
            image::imageops::FilterType::Triangle,
        ))
    } else {
        DynamicImage::ImageRgba8(source.to_rgba8())
    };
    let mut details = vec![
        ("Size".to_string(), format!("{width} × {height} pixels")),
        ("Kind".to_string(), format_name(format).to_string()),
        ("Colour".to_string(), color_name(color)),
        ("File".to_string(), size_text(file_size)),
    ];
    if stored != Turn::NONE {
        details.push((
            "Stored".to_string(),
            format!("{stored_width} × {stored_height}, shown turned as its EXIF says"),
        ));
    }
    if !frames.is_empty() {
        details.push(("Animation".to_string(), format!("{} frames", frames.len())));
    }
    if let Ok(file) = File::open(path) {
        details.extend(crate::exif::details(&mut BufReader::new(file)));
    }
    Ok(Picture {
        path: path.to_path_buf(),
        format,
        source: Arc::new(source),
        stored,
        exif,
        icc,
        preview: Arc::new(preview),
        frames,
        file_size,
        details,
    })
}

/// A picture being read on a thread.
pub struct Loading {
    pub path: PathBuf,
    result: Receiver<Result<Picture, String>>,
}

impl Loading {
    pub fn start(path: PathBuf) -> Self {
        let (send, result) = channel();
        let thread_path = path.clone();
        std::thread::spawn(move || {
            let _ = send.send(load(&thread_path));
        });
        Loading { path, result }
    }

    /// The picture, once it is read.
    pub fn poll(&self) -> Option<Result<Picture, String>> {
        match self.result.try_recv() {
            Ok(result) => Some(result),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(Err("Reading it stopped unexpectedly.".into())),
        }
    }
}

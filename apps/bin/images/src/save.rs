//! Saving an edited picture, on a thread.
//!
//! A JPEG that is only turned or mirrored is saved without decoding it:
//! its EXIF orientation tag is changed, so not a pixel is lost (see
//! `exif`). Anything else is encoded anew: the pixels turned as shown,
//! the orientation tag set back to "as stored" (else viewers would turn
//! it again), the rest of the EXIF block and the colour profile kept.
//!
//! The file is written beside the old one and takes its place only when
//! it is all on disk, so a failure leaves the old one as it was.

use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, TryRecvError, channel};

use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::PngEncoder;
use image::codecs::webp::WebPEncoder;
use image::metadata::Orientation;
use image::{DynamicImage, ImageEncoder, ImageFormat};

use crate::edit::Edit;
use crate::orient::Turn;

/// How good re-encoded JPEGs are (of 100).
const JPEG_QUALITY: u8 = 92;

/// What to save.
pub struct Job {
    /// The file the picture came from.
    pub from: PathBuf,
    pub to: PathBuf,
    pub format: ImageFormat,
    pub source: Arc<DynamicImage>,
    pub stored: Turn,
    pub edit: Edit,
    pub exif: Option<Vec<u8>>,
    pub icc: Option<Vec<u8>>,
}

/// How it went.
#[derive(Debug, PartialEq, Eq)]
pub enum Saved {
    /// Its orientation tag changed, its pixels as they were.
    Losslessly,
    Encoded,
}

/// A save under way.
pub struct Saving {
    pub to: PathBuf,
    result: Receiver<Result<Saved, String>>,
}

impl Saving {
    pub fn start(job: Job) -> Self {
        let (send, result) = channel();
        let to = job.to.clone();
        std::thread::spawn(move || {
            let _ = send.send(save(&job));
        });
        Saving { to, result }
    }

    pub fn poll(&self) -> Option<Result<Saved, String>> {
        match self.result.try_recv() {
            Ok(result) => Some(result),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(Err("Saving stopped unexpectedly.".into())),
        }
    }
}

/// Whether `path`'s ending says JPEG.
fn is_jpeg(path: &Path) -> bool {
    matches!(ImageFormat::from_path(path), Ok(ImageFormat::Jpeg))
}

/// Saves as `job` says.
pub fn save(job: &Job) -> Result<Saved, String> {
    if job.edit.crop.is_none() && job.format == ImageFormat::Jpeg && is_jpeg(&job.to) {
        let bytes = std::fs::read(&job.from).map_err(|e| format!("Cannot read it again: {e}"))?;
        let orientation = job.stored.then(job.edit.turn).to_orientation().to_exif();
        if let Some(bytes) = crate::exif::reorient_jpeg(&bytes, orientation) {
            write(&job.to, &bytes).map_err(|e| format!("Cannot save: {e}"))?;
            return Ok(Saved::Losslessly);
        }
    }
    let format = ImageFormat::from_path(&job.to).map_err(|_| {
        "Its name's ending says no kind of picture: end it in .png or .jpg.".to_string()
    })?;
    let picture = job.edit.apply(&job.source);
    let exif = job.exif.clone().map(|mut exif| {
        // The pixels are turned now: the tag must say so.
        let _ = Orientation::remove_from_exif_chunk(&mut exif);
        exif
    });
    let mut out = Vec::new();
    encode(&picture, format, exif, job.icc.clone(), &mut out)?;
    write(&job.to, &out).map_err(|e| format!("Cannot save: {e}"))?;
    Ok(Saved::Encoded)
}

/// `picture` as a file of `format`, with its EXIF and colour profile
/// where the format keeps them.
fn encode(
    picture: &DynamicImage,
    format: ImageFormat,
    exif: Option<Vec<u8>>,
    icc: Option<Vec<u8>>,
    out: &mut Vec<u8>,
) -> Result<(), String> {
    let failed = |e: image::ImageError| format!("Cannot encode it: {e}");
    let add = |encoder: &mut dyn FnMut(Vec<u8>, bool)| {
        if let Some(icc) = &icc {
            encoder(icc.clone(), true);
        }
        if let Some(exif) = &exif {
            encoder(exif.clone(), false);
        }
    };
    match format {
        ImageFormat::Jpeg => {
            let mut encoder = JpegEncoder::new_with_quality(&mut *out, JPEG_QUALITY);
            add(&mut |data, icc| {
                let _ = if icc {
                    encoder.set_icc_profile(data)
                } else {
                    encoder.set_exif_metadata(data)
                };
            });
            // JPEG has no transparency.
            let picture = match picture {
                DynamicImage::ImageLuma8(_) => picture.clone(),
                _ => DynamicImage::ImageRgb8(picture.to_rgb8()),
            };
            picture.write_with_encoder(encoder).map_err(failed)
        }
        ImageFormat::Png => {
            let mut encoder = PngEncoder::new(&mut *out);
            add(&mut |data, icc| {
                let _ = if icc {
                    encoder.set_icc_profile(data)
                } else {
                    encoder.set_exif_metadata(data)
                };
            });
            picture.write_with_encoder(encoder).map_err(failed)
        }
        ImageFormat::WebP => {
            let mut encoder = WebPEncoder::new_lossless(&mut *out);
            add(&mut |data, icc| {
                let _ = if icc {
                    encoder.set_icc_profile(data)
                } else {
                    encoder.set_exif_metadata(data)
                };
            });
            let picture = if picture.color().has_alpha() {
                DynamicImage::ImageRgba8(picture.to_rgba8())
            } else {
                DynamicImage::ImageRgb8(picture.to_rgb8())
            };
            picture.write_with_encoder(encoder).map_err(failed)
        }
        format => {
            let mut cursor = io::Cursor::new(&mut *out);
            picture.write_to(&mut cursor, format).or_else(|_| {
                // Not every format takes every kind of pixel: 8 bits RGBA
                // is the most taken.
                out.clear();
                let mut cursor = io::Cursor::new(&mut *out);
                DynamicImage::ImageRgba8(picture.to_rgba8())
                    .write_to(&mut cursor, format)
                    .map_err(|e| {
                        format!(
                            "Cannot write {} files ({e}): save a copy ending in .png or .jpg.",
                            crate::load::format_name(format)
                        )
                    })
            })
        }
    }
}

/// Writes `bytes` to `path` by way of a new file beside it, which then
/// takes its place.
fn write(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let path = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let folder = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "picture".into());
    let old = std::fs::metadata(&path).ok();
    let mut temporary = None;
    for attempt in 0..100 {
        let candidate = folder.join(format!(".{name}.saving-{}-{attempt}", std::process::id()));
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(file) => {
                temporary = Some((candidate, file));
                break;
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
    }
    let Some((temporary, mut file)) = temporary else {
        return Err(io::Error::other("no name free for the new file"));
    };
    let result = (|| {
        file.write_all(bytes)?;
        if let Some(old) = &old {
            file.set_permissions(old.permissions())?;
        }
        file.sync_all()?;
        std::fs::rename(&temporary, &path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    result
}

/// A name for a copy of `path` beside it that is not taken: "photo
/// (edited).jpg", then "photo (edited 2).jpg".
pub fn copy_name(path: &Path) -> PathBuf {
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "picture".into());
    let ending = path
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();
    let folder = path.parent().unwrap_or(Path::new("."));
    for n in 1.. {
        let name = if n == 1 {
            format!("{stem} (edited){ending}")
        } else {
            format!("{stem} (edited {n}){ending}")
        };
        let candidate = folder.join(name);
        if !candidate.exists() {
            return candidate;
        }
    }
    unreachable!()
}

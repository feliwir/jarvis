//! The photo library's index (see the `library` crate): which pictures
//! there are, when and where they were taken, and, when the user switched
//! face recognition on, the faces in them.
//!
//! `images --index [FOLDER…]` goes through the folders once (by default
//! `~/Pictures`); with `--watch` it goes through them again every few
//! minutes, as the desktop session starts it. Pictures already indexed
//! and unchanged are skipped, so a pass after the first is quick, and
//! one stopped halfway goes on where it stopped. It works on one thread,
//! the faces after the files, newest photos first.

use std::fs::File;
use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use image::{DynamicImage, ImageDecoder, ImageReader};
use library::Library;
use library::faces::NewFace;
use library::photos::{FileState, Recorded};
use models::faces::{Detector, Recognizer, Rgb};
use tensor::cpu::Cpu;

use crate::load;

/// How long `--watch` waits between passes.
pub const AGAIN: Duration = Duration::from_secs(5 * 60);
/// The face networks, in the models folder (see `tools/fetch-model.sh`).
pub const DETECTOR: &str = "face_detection_yunet_2023mar.onnx";
pub const RECOGNIZER: &str = "face_recognition_sface_2021dec.onnx";
/// What the library records as having found a photo's faces.
pub const FACES_MODEL: &str = "yunet-2023mar+sface-2021dec";
/// The longest side a picture is made before faces are looked for: the
/// detector works at 640 at most, and the faces are cut for the
/// recogniser at 112 × 112.
const FACES_SIDE: u32 = 2048;
/// Photos asked for at a time.
const BATCH: usize = 32;

/// The folder pictures are in unless told otherwise.
pub fn default_folder() -> PathBuf {
    PathBuf::from(std::env::var_os("HOME").unwrap_or_else(|| "/".into())).join("Pictures")
}

/// What a pass did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Pass {
    pub seen: usize,
    pub new: usize,
    pub moved: usize,
    pub changed: usize,
    pub gone: usize,
    /// Photos whose faces were looked for, and the faces found.
    pub looked: usize,
    pub faces: usize,
    /// Pictures that could not be read, with why.
    pub problems: Vec<String>,
}

impl Pass {
    /// A line for people.
    pub fn summary(&self) -> String {
        let mut text = format!(
            "{} pictures: {} new, {} moved, {} changed, {} gone",
            self.seen, self.new, self.moved, self.changed, self.gone
        );
        if self.looked > 0 {
            text.push_str(&format!(
                "; looked for faces in {}, found {}",
                self.looked, self.faces
            ));
        }
        if !self.problems.is_empty() {
            text.push_str(&format!("; {} could not be read", self.problems.len()));
        }
        text
    }
}

/// The face networks, loaded when first needed.
pub struct Faces {
    cpu: Cpu,
    detector: Detector<Cpu>,
    recognizer: Recognizer<Cpu>,
}

impl Faces {
    /// The networks in the folder `models`.
    pub fn open(models: &Path) -> Result<Self, String> {
        let cpu = Cpu::new();
        let detector = Detector::open(&cpu, models.join(DETECTOR))
            .map_err(|e| format!("{}: {e}", models.join(DETECTOR).display()))?;
        let recognizer = Recognizer::open(&cpu, models.join(RECOGNIZER))
            .map_err(|e| format!("{}: {e}", models.join(RECOGNIZER).display()))?;
        Ok(Faces {
            cpu,
            detector,
            recognizer,
        })
    }

    /// The faces in the picture at `path`, in its pixels the right way
    /// up (as the viewer shows it).
    pub fn find(&self, path: &Path) -> Result<Vec<NewFace>, String> {
        let (picture, scale) = for_faces(path)?;
        let rgb = Rgb {
            width: picture.width() as usize,
            height: picture.height() as usize,
            pixels: picture.as_raw(),
        };
        let back = 1.0 / scale;
        Ok(self
            .detector
            .detect(&self.cpu, rgb)
            .iter()
            .map(|face| NewFace {
                x: face.x * back,
                y: face.y * back,
                width: face.width * back,
                height: face.height * back,
                landmarks: face.landmarks.map(|(x, y)| (x * back, y * back)),
                embedding: self.recognizer.embed(&self.cpu, rgb, face),
                score: face.score,
            })
            .collect())
    }
}

/// The picture at `path` the right way up, made at most [`FACES_SIDE`]
/// on its longer side, and by how much it was made smaller.
fn for_faces(path: &Path) -> Result<(image::RgbImage, f32), String> {
    let mut reader = ImageReader::open(path)
        .and_then(ImageReader::with_guessed_format)
        .map_err(|e| e.to_string())?;
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(load::MAX_BYTES);
    reader.limits(limits);
    let mut decoder = reader.into_decoder().map_err(|e| e.to_string())?;
    if decoder.total_bytes() > load::MAX_BYTES {
        return Err("too large".into());
    }
    let orientation = decoder
        .orientation()
        .unwrap_or(image::metadata::Orientation::NoTransforms);
    let mut picture = DynamicImage::from_decoder(decoder).map_err(|e| e.to_string())?;
    picture.apply_orientation(orientation);
    let longer = picture.width().max(picture.height());
    if longer <= FACES_SIDE {
        return Ok((picture.into_rgb8(), 1.0));
    }
    let scale = FACES_SIDE as f32 / longer as f32;
    let width = ((picture.width() as f32 * scale).round() as u32).max(1);
    let height = ((picture.height() as f32 * scale).round() as u32).max(1);
    let smaller = picture.resize_exact(width, height, image::imageops::FilterType::Triangle);
    Ok((smaller.into_rgb8(), width as f32 / picture.width() as f32))
}

/// The size the picture shows at (its EXIF orientation applied), read
/// from its header alone.
fn shown_size(path: &Path) -> Option<(u32, u32)> {
    let mut decoder = ImageReader::open(path)
        .ok()?
        .with_guessed_format()
        .ok()?
        .into_decoder()
        .ok()?;
    let (width, height) = decoder.dimensions();
    let turned = matches!(
        decoder.orientation(),
        Ok(image::metadata::Orientation::Rotate90
            | image::metadata::Orientation::Rotate270
            | image::metadata::Orientation::Rotate90FlipH
            | image::metadata::Orientation::Rotate270FlipH)
    );
    Some(if turned {
        (height, width)
    } else {
        (width, height)
    })
}

/// The pictures in `folder` and below, hidden folders left out.
fn pictures(folder: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return;
    };
    let mut entries: Vec<_> = entries.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let path = entry.path();
        let hidden = entry.file_name().to_string_lossy().starts_with('.');
        match entry.file_type() {
            Ok(kind) if kind.is_dir() && !hidden => pictures(&path, out),
            Ok(kind) if kind.is_file() && load::is_picture(&path) => out.push(path),
            _ => {}
        }
    }
}

/// Indexes the picture at `path`: recorded, its details read if it is
/// new or changed. Whether it was new, moved or changed.
pub fn record(library: &mut Library, path: &Path) -> Result<(i64, Recorded), String> {
    let state = FileState::of(path).map_err(|e| e.to_string())?;
    let (id, recorded) = library.record_file(&state).map_err(|e| e.to_string())?;
    if matches!(recorded, Recorded::New | Recorded::Changed) {
        let (taken, place) = File::open(path)
            .map(|file| crate::exif::taken_and_place(&mut BufReader::new(file)))
            .unwrap_or_default();
        library
            .set_photo_details(id, shown_size(path), taken.as_deref(), place)
            .map_err(|e| e.to_string())?;
    }
    Ok((id, recorded))
}

/// Looks for the faces in photo `id` at `path`, and records them.
pub fn look_for_faces(
    library: &mut Library,
    faces: &Faces,
    id: i64,
    path: &Path,
) -> Result<usize, String> {
    // A picture that cannot be read counts as looked at, with no faces,
    // so it is not tried on every pass; it is again once it changes.
    let (found, problem) = match faces.find(path) {
        Ok(found) => (found, None),
        Err(why) => (Vec::new(), Some(why)),
    };
    library
        .set_faces(id, &found, FACES_MODEL)
        .map_err(|e| e.to_string())?;
    match problem {
        Some(why) => Err(why),
        None => Ok(found.len()),
    }
}

/// One pass through `folders`. `faces` loads the face networks when
/// there are faces to look for and recognition is on.
pub fn pass(
    library: &mut Library,
    folders: &[PathBuf],
    faces: &mut dyn FnMut() -> Option<&'static Faces>,
) -> Result<Pass, String> {
    let mut done = Pass::default();
    for folder in folders {
        let mut found = Vec::new();
        pictures(folder, &mut found);
        for path in found {
            done.seen += 1;
            match record(library, &path) {
                Ok((_, Recorded::New)) => done.new += 1,
                Ok((_, Recorded::Moved)) => done.moved += 1,
                Ok((_, Recorded::Changed)) => done.changed += 1,
                Ok((_, Recorded::Same)) => {}
                Err(why) => done.problems.push(format!("{}: {why}", path.display())),
            }
        }
        done.gone += library.forget_missing(folder).map_err(|e| e.to_string())?;
    }
    if !library.faces_enabled().map_err(|e| e.to_string())? {
        return Ok(done);
    }
    loop {
        let todo = library
            .faces_not_looked_for(BATCH)
            .map_err(|e| e.to_string())?;
        if todo.is_empty() {
            break;
        }
        let Some(networks) = faces() else { break };
        for photo in todo {
            done.looked += 1;
            match look_for_faces(library, networks, photo.id, &photo.path) {
                Ok(n) => done.faces += n,
                Err(why) => done
                    .problems
                    .push(format!("{}: {why}", photo.path.display())),
            }
            // Switched off meanwhile: stop.
            if !library.faces_enabled().map_err(|e| e.to_string())? {
                return Ok(done);
            }
        }
    }
    Ok(done)
}

/// `images --index`: passes through `folders`, once or, with `watch`,
/// for good. Prints what each pass did.
pub fn run(folders: Vec<PathBuf>, watch: bool, models: &Path) -> Result<(), String> {
    let folders = if folders.is_empty() {
        vec![default_folder()]
    } else {
        folders
    };
    let mut library = Library::open_default().map_err(|e| format!("the library: {e}"))?;
    // Loaded once, when first needed, and kept: a pass may need them
    // again in five minutes.
    let mut networks: Option<Result<&'static Faces, String>> = None;
    let mut faces = || -> Option<&'static Faces> {
        let loaded = networks
            .get_or_insert_with(|| Faces::open(models).map(|faces| &*Box::leak(Box::new(faces))));
        match loaded {
            Ok(faces) => Some(*faces),
            Err(why) => {
                eprintln!("images: no face recognition: {why}");
                None
            }
        }
    };
    loop {
        let started = Instant::now();
        let done = pass(&mut library, &folders, &mut faces)?;
        for problem in &done.problems {
            eprintln!("images: {problem}");
        }
        // Watching, a pass that changed nothing says nothing.
        let quiet = Pass {
            seen: done.seen,
            ..Pass::default()
        };
        if !watch || done != quiet {
            println!(
                "images: {} ({:.1} s)",
                done.summary(),
                started.elapsed().as_secs_f32()
            );
        }
        if !watch {
            return Ok(());
        }
        std::thread::sleep(AGAIN);
    }
}

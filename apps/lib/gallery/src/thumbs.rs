//! Making thumbnails, and keeping them.

use std::cell::{Cell, OnceCell, RefCell};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use gfx::Image;
use image::{DynamicImage, ImageReader, RgbaImage};

/// Pixels per unit a thumbnail is made with: sharp on screens of up to
/// twice the usual density.
const DENSITY: f64 = 2.0;
/// The largest picture decoded, in bytes of its pixels (as the image
/// viewer's).
const MAX_BYTES: u64 = 1 << 30;
/// At most this many thumbnails are kept in memory; the oldest go.
const KEPT: usize = 600;
/// Threads making them.
const WORKERS: usize = 2;
/// How much more than a face is shown of it: hair, chin, some of the
/// shoulders.
const AROUND_FACE: f32 = 1.7;
/// The longest a thumbnailer program may take.
const PROGRAM_TIME: Duration = Duration::from_secs(20);

/// How a thumbnail is cut.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Shape {
    Square,
    /// With rounded corners, as tiles in a grid.
    Rounded,
    /// A circle, as a person's picture.
    Circle,
    /// The whole picture, its shape kept: at most the side long on its
    /// longer side.
    Whole,
}

impl Shape {
    /// The corners' radius of a tile `side` long.
    pub fn radius(self, side: f64) -> f64 {
        match self {
            Shape::Square | Shape::Whole => 0.0,
            Shape::Rounded => side * 0.06,
            Shape::Circle => side / 2.0,
        }
    }
}

/// A thumbnail: of which picture, which part of it, how large, cut how.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Key {
    pub path: PathBuf,
    /// The part shown (x, y, width, height, in the picture's pixels the
    /// right way up), its middle made square; None: the whole picture's
    /// middle.
    pub area: Option<[u32; 4]>,
    /// Pixels on a side.
    pub side: u32,
    pub shape: Shape,
}

/// Pixels on a side for a thumbnail `size` units wide.
fn pixels(size: f64) -> u32 {
    (size * DENSITY).ceil().clamp(1.0, 4096.0) as u32
}

impl Key {
    /// The picture at `path`, as a tile `size` units wide.
    pub fn picture(path: impl Into<PathBuf>, size: f64) -> Key {
        Key {
            path: path.into(),
            area: None,
            side: pixels(size),
            shape: Shape::Rounded,
        }
    }

    /// The whole picture or file at `path`, its shape kept, `size` units
    /// on its longer side: a preview.
    pub fn whole(path: impl Into<PathBuf>, size: f64) -> Key {
        Key {
            path: path.into(),
            area: None,
            side: pixels(size),
            shape: Shape::Whole,
        }
    }

    /// The face at (`x`, `y`, `width`, `height`) in the picture at `path`
    /// (in its pixels the right way up), with some room around it, round
    /// and `size` units wide: a person's picture.
    pub fn face(path: impl Into<PathBuf>, face: [f32; 4], size: f64) -> Key {
        let [x, y, width, height] = face;
        let side = width.max(height).max(1.0) * AROUND_FACE;
        let (cx, cy) = (x + width / 2.0, y + height / 2.0);
        Key {
            path: path.into(),
            area: Some([
                (cx - side / 2.0).max(0.0) as u32,
                (cy - side / 2.0).max(0.0) as u32,
                side as u32,
                side as u32,
            ]),
            side: pixels(size),
            shape: Shape::Circle,
        }
    }

    /// The same cut `size` units wide.
    pub fn sized(mut self, size: f64) -> Key {
        self.side = pixels(size);
        self
    }

    pub fn shaped(mut self, shape: Shape) -> Key {
        self.shape = shape;
        self
    }
}

/// A thumbnail asked for.
#[derive(Clone)]
pub enum Thumb {
    /// Being made: a placeholder shows.
    Loading,
    Ready(Image),
    /// The picture cannot be read.
    Failed,
}

/// What the threads are asked, and what they made.
#[derive(Default)]
struct Queue {
    /// The last asked is made first: what is shown now.
    asked: Vec<Key>,
    done: Vec<(Key, Result<RgbaImage, String>)>,
    closed: bool,
}

#[derive(Default)]
struct Shared {
    queue: Mutex<Queue>,
    wake: Condvar,
}

#[derive(Default)]
struct Kept {
    /// None: it cannot be made.
    ready: HashMap<Key, Option<Image>>,
    /// In the order made, to forget the oldest.
    order: VecDeque<Key>,
    /// Asked for, not made yet.
    pending: HashSet<Key>,
}

/// Thumbnails, made on threads of their own and kept: see the crate's
/// documentation.
pub struct Thumbnails {
    shared: Arc<Shared>,
    kept: RefCell<Kept>,
    /// Where they are kept on disk, if anywhere.
    cache: Option<PathBuf>,
    started: Cell<bool>,
    /// The installed programs, for those that make thumbnails of what
    /// this library does not read itself (read when first needed).
    programs: OnceCell<Arc<Vec<appinfo::App>>>,
}

/// `$XDG_CACHE_HOME/gallery`, else `~/.cache/gallery`.
fn default_cache() -> Option<PathBuf> {
    let cache = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".cache")))?;
    Some(cache.join("gallery"))
}

impl Default for Thumbnails {
    fn default() -> Self {
        Self::new()
    }
}

impl Thumbnails {
    /// Kept on disk under `~/.cache/gallery` too.
    pub fn new() -> Self {
        Self::with_cache(default_cache())
    }

    /// Kept on disk in `cache` too, if given.
    pub fn with_cache(cache: Option<PathBuf>) -> Self {
        Thumbnails {
            shared: Arc::default(),
            kept: RefCell::default(),
            cache,
            started: Cell::new(false),
            programs: OnceCell::new(),
        }
    }

    /// With these programs to make thumbnails (rather than the ones
    /// installed).
    pub fn with_programs(self, programs: Vec<appinfo::App>) -> Self {
        let _ = self.programs.set(Arc::new(programs));
        self
    }

    fn programs(&self) -> &Arc<Vec<appinfo::App>> {
        self.programs.get_or_init(|| Arc::new(appinfo::installed()))
    }

    /// Whether a thumbnail of the file at `path` can be made, told from
    /// its name: a picture this library reads, or a kind a program makes
    /// thumbnails of.
    pub fn may_show(&self, path: &Path) -> bool {
        if reads_itself(path) {
            return true;
        }
        // A kind not known by its name: any data, which a program may
        // still know by the name's ending.
        let Some(kind) = path
            .file_name()
            .and_then(|n| appinfo::kinds::by_name(&n.to_string_lossy()))
            .or_else(|| appinfo::kinds::by_mime("application/octet-stream"))
        else {
            return false;
        };
        !appinfo::thumbnailers(self.programs(), path, kind).is_empty()
    }

    /// The threads start when first asked.
    fn start(&self) {
        if self.started.replace(true) {
            return;
        }
        let programs = self.programs().clone();
        for _ in 0..WORKERS {
            let shared = self.shared.clone();
            let cache = self.cache.clone();
            let programs = programs.clone();
            std::thread::spawn(move || work(&shared, cache.as_deref(), &programs));
        }
    }

    /// The thumbnail `key`, asked for if it is not made yet.
    pub fn get(&self, key: &Key) -> Thumb {
        let mut kept = self.kept.borrow_mut();
        if let Some(made) = kept.ready.get(key) {
            return made.clone().map_or(Thumb::Failed, Thumb::Ready);
        }
        self.start();
        let mut queue = self.shared.queue.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(at) = queue.asked.iter().position(|k| k == key) {
            // Asked again: shown now, so made sooner.
            let again = queue.asked.remove(at);
            queue.asked.push(again);
        } else if !kept.pending.contains(key) {
            queue.asked.push(key.clone());
            kept.pending.insert(key.clone());
            self.shared.wake.notify_one();
        }
        Thumb::Loading
    }

    /// Takes the thumbnails made since; whether there were any (to be
    /// shown).
    pub fn tick(&self) -> bool {
        let done = {
            let mut queue = self.shared.queue.lock().unwrap_or_else(|e| e.into_inner());
            std::mem::take(&mut queue.done)
        };
        if done.is_empty() {
            return false;
        }
        let mut kept = self.kept.borrow_mut();
        for (key, made) in done {
            kept.pending.remove(&key);
            let image = made.ok().map(|rgba| image(&rgba));
            if kept.ready.insert(key.clone(), image).is_none() {
                kept.order.push_back(key);
            }
        }
        while kept.order.len() > KEPT {
            if let Some(old) = kept.order.pop_front() {
                kept.ready.remove(&old);
            }
        }
        true
    }

    /// Whether thumbnails asked for are still being made.
    pub fn busy(&self) -> bool {
        !self.kept.borrow().pending.is_empty()
    }

    /// Waits until every thumbnail asked for is made, or `longest` has
    /// passed (for tests and pictures of the screen).
    pub fn settle(&self, longest: Duration) {
        let start = Instant::now();
        loop {
            self.tick();
            if !self.busy() || start.elapsed() > longest {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

impl Drop for Thumbnails {
    fn drop(&mut self) {
        let mut queue = self.shared.queue.lock().unwrap_or_else(|e| e.into_inner());
        queue.closed = true;
        queue.asked.clear();
        self.shared.wake.notify_all();
    }
}

/// A thread making thumbnails until they are no longer wanted.
fn work(shared: &Shared, cache: Option<&Path>, programs: &[appinfo::App]) {
    loop {
        let key = {
            let mut queue = shared.queue.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                if queue.closed {
                    return;
                }
                if let Some(key) = queue.asked.pop() {
                    break key;
                }
                queue = shared.wake.wait(queue).unwrap_or_else(|e| e.into_inner());
            }
        };
        let made = kept_or_made(&key, cache, programs);
        let mut queue = shared.queue.lock().unwrap_or_else(|e| e.into_inner());
        queue.done.push((key, made));
    }
}

/// Where thumbnail `key` is kept in `cache`: named by the picture's path,
/// size and time of change, and the cut.
fn cache_file(key: &Key, cache: &Path) -> Option<PathBuf> {
    let meta = std::fs::metadata(&key.path).ok()?;
    let changed = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .unwrap_or_default();
    let name = format!(
        "{}\0{}\0{}.{}\0{:?}\0{}\0{:?}",
        key.path.display(),
        meta.len(),
        changed.as_secs(),
        changed.subsec_nanos(),
        key.area,
        key.side,
        key.shape
    );
    let hash = blake3::hash(name.as_bytes()).to_hex();
    Some(cache.join(format!("{}.png", &hash[..32])))
}

/// Thumbnail `key` from `cache`, else made (and kept there).
fn kept_or_made(
    key: &Key,
    cache: Option<&Path>,
    programs: &[appinfo::App],
) -> Result<RgbaImage, String> {
    let file = cache.and_then(|cache| cache_file(key, cache));
    if let Some(file) = &file
        && let Ok(kept) = image::open(file)
    {
        let kept = kept.into_rgba8();
        let longer = kept.width().max(kept.height());
        if longer == key.side || key.shape == Shape::Whole && longer <= key.side {
            return Ok(kept);
        }
    }
    let made = make(key, programs)?;
    if let Some(file) = &file
        && let Some(folder) = file.parent()
        && std::fs::create_dir_all(folder).is_ok()
    {
        // Whole or not at all: another program may read it meanwhile.
        let part = file.with_extension(format!("{}.part", std::process::id()));
        if made
            .save_with_format(&part, image::ImageFormat::Png)
            .is_ok()
        {
            let _ = std::fs::rename(&part, file);
        } else {
            let _ = std::fs::remove_file(&part);
        }
    }
    Ok(made)
}

/// The square to cut for `area` from a picture `width` by `height`: its
/// middle, as large as it is on its longer side, kept inside the picture
/// (smaller if the picture is); x, y and side.
fn square_in(area: [u32; 4], width: u32, height: u32) -> (u32, u32, u32) {
    let [x, y, w, h] = area;
    let side = w.max(h).min(width).min(height).max(1);
    let (cx, cy) = (x + w / 2, y + h / 2);
    let x = cx.saturating_sub(side / 2).min(width.saturating_sub(side));
    let y = cy.saturating_sub(side / 2).min(height.saturating_sub(side));
    (x, y, side)
}

/// Whether this library reads the picture at `path` itself, told from
/// its name.
fn reads_itself(path: &Path) -> bool {
    image::ImageFormat::from_path(path).is_ok_and(|format| format.reading_enabled())
}

/// Makes thumbnail `key`: the picture read the right way up (its EXIF
/// orientation applied), or made by a program that makes thumbnails of
/// its kind; cut, made small and shaped.
pub(crate) fn make(key: &Key, programs: &[appinfo::App]) -> Result<RgbaImage, String> {
    let picture = match read(&key.path) {
        Ok(picture) => picture,
        // A part (a face) is of the picture's own pixels.
        Err(why) if key.area.is_some() => return Err(why),
        Err(why) => from_program(key, programs).map_err(|other| format!("{why}; {other}"))?,
    };
    Ok(cut(picture, key))
}

/// The picture at `path`, read the right way up.
fn read(path: &Path) -> Result<DynamicImage, String> {
    let mut reader = ImageReader::open(path)
        .and_then(ImageReader::with_guessed_format)
        .map_err(|e| e.to_string())?;
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(MAX_BYTES);
    reader.limits(limits);
    let mut decoder = reader.into_decoder().map_err(|e| e.to_string())?;
    if image::ImageDecoder::total_bytes(&decoder) > MAX_BYTES {
        return Err("too large".into());
    }
    let orientation = image::ImageDecoder::orientation(&mut decoder)
        .unwrap_or(image::metadata::Orientation::NoTransforms);
    let mut picture = DynamicImage::from_decoder(decoder).map_err(|e| e.to_string())?;
    picture.apply_orientation(orientation);
    if picture.width() == 0 || picture.height() == 0 {
        return Err("an empty picture".into());
    }
    Ok(picture)
}

/// A thumbnail of the file `key` is of, made by the best fitting program
/// that makes them of its kind (others if it fails).
fn from_program(key: &Key, programs: &[appinfo::App]) -> Result<DynamicImage, String> {
    static MADE: AtomicU64 = AtomicU64::new(0);
    let kind = appinfo::kinds::of(&key.path);
    let found = appinfo::thumbnailers(programs, &key.path, kind);
    if found.is_empty() {
        return Err(format!("nothing makes thumbnails of {}", kind.mime));
    }
    // Shapes cut to a square need more than the side on the shorter one.
    let size = match key.shape {
        Shape::Whole => key.side,
        _ => (key.side * 2).min(2048),
    };
    let path = std::env::var("PATH").unwrap_or_default();
    let mut why = String::new();
    for app in found {
        let Some(thumbnailer) = &app.thumbnailer else {
            continue;
        };
        let out = std::env::temp_dir().join(format!(
            "thumbnail-{}-{}.png",
            std::process::id(),
            MADE.fetch_add(1, Ordering::Relaxed)
        ));
        let program = app
            .program(&path)
            .unwrap_or_else(|| PathBuf::from(&app.exec));
        let made = run(&program, &thumbnailer.arguments(&key.path, &out, size))
            .and_then(|()| image::open(&out).map_err(|e| e.to_string()));
        let _ = std::fs::remove_file(&out);
        match made {
            Ok(picture) if picture.width() > 0 && picture.height() > 0 => return Ok(picture),
            Ok(_) => why = format!("{} made an empty picture", app.name),
            Err(e) => why = format!("{}: {e}", app.name),
        }
    }
    Err(why)
}

/// Runs `program` with `args`, without input or output, for at most
/// [`PROGRAM_TIME`]; whether it ended well.
fn run(program: &Path, args: &[String]) -> Result<(), String> {
    let mut child = std::process::Command::new(program)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|e| e.to_string())?;
    let start = Instant::now();
    loop {
        match child.try_wait().map_err(|e| e.to_string())? {
            Some(status) if status.success() => return Ok(()),
            Some(status) => return Err(format!("it ended with {status}")),
            None if start.elapsed() > PROGRAM_TIME => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("it took too long".into());
            }
            None => std::thread::sleep(Duration::from_millis(10)),
        }
    }
}

/// `picture` cut as `key` says, made small and shaped.
fn cut(picture: DynamicImage, key: &Key) -> RgbaImage {
    let (width, height) = (picture.width(), picture.height());
    if key.shape == Shape::Whole {
        let small = if width.max(height) > key.side {
            picture.resize(key.side, key.side, image::imageops::FilterType::Triangle)
        } else {
            picture
        };
        return small.into_rgba8();
    }
    let area = key.area.unwrap_or([0, 0, width, height]);
    let (x, y, side) = square_in(area, width, height);
    let cut = picture.crop_imm(x, y, side, side);
    let small = if side > key.side * 2 {
        // Quick to a little larger, then smooth to the size.
        cut.thumbnail_exact(key.side * 2, key.side * 2)
            .resize_exact(key.side, key.side, image::imageops::FilterType::Triangle)
    } else {
        cut.resize_exact(key.side, key.side, image::imageops::FilterType::Triangle)
    };
    let mut rgba = small.into_rgba8();
    shape(&mut rgba, key.shape);
    rgba
}

/// Makes what lies outside `shape` transparent, its edge smooth.
fn shape(rgba: &mut RgbaImage, shape: Shape) {
    let side = rgba.width() as f64;
    let radius = shape.radius(side);
    if radius <= 0.0 {
        return;
    }
    for (x, y, pixel) in rgba.enumerate_pixels_mut() {
        // The distance outside the rounded square, from the pixel's
        // middle.
        let (px, py) = (x as f64 + 0.5, y as f64 + 0.5);
        let dx = (radius - px).max(px - (side - radius)).max(0.0);
        let dy = (radius - py).max(py - (side - radius)).max(0.0);
        let outside = (dx * dx + dy * dy).sqrt() - radius;
        let cover = (0.5 - outside).clamp(0.0, 1.0);
        if cover < 1.0 {
            pixel.0[3] = (pixel.0[3] as f64 * cover).round() as u8;
        }
    }
}

/// `rgba` to draw: premultiplied BGRA.
fn image(rgba: &RgbaImage) -> Image {
    let mut bgra = Vec::with_capacity(rgba.as_raw().len());
    let mut opaque = true;
    for pixel in rgba.pixels() {
        let [r, g, b, a] = pixel.0;
        opaque &= a == 255;
        let times = |c: u8| ((c as u16 * a as u16 + 127) / 255) as u8;
        bgra.extend_from_slice(&[times(b), times(g), times(r), a]);
    }
    Image::from_bgra(
        rgba.width() as u16,
        rgba.height() as u16,
        rgba.width() as usize * 4,
        &bgra,
        opaque,
    )
}

#[cfg(test)]
pub(crate) fn square_for_tests(area: [u32; 4], width: u32, height: u32) -> (u32, u32, u32) {
    square_in(area, width, height)
}

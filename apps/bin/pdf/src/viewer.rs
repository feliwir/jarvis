//! What the window shows: which page, how large, where it is scrolled
//! to; the pages drawn on a thread of their own.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};

use gfx::Image;
use ui::{Point, Rect};

use crate::doc::{self, About};

/// The room around a page.
pub const MARGIN: f64 = 16.0;
/// How far zooming goes, from fitting the width.
pub const ZOOM_LEAST: f64 = 0.25;
pub const ZOOM_MOST: f64 = 8.0;
/// Drawn again once the page is shown this much larger or smaller than
/// it was drawn.
const SHARP_ENOUGH: f32 = 0.15;

/// A page drawn: which, how many pixels a point, and the picture.
pub struct Drawn {
    pub page: usize,
    pub scale: f32,
    pub image: Image,
}

type Answer = (usize, f32, Result<(u16, u16, Vec<u8>), String>);

/// The thread that draws pages, the last asked for only.
struct Drawer {
    ask: Sender<(usize, f32)>,
    answers: Receiver<Answer>,
}

impl Drawer {
    fn start(path: PathBuf) -> Self {
        let (ask, asked) = channel::<(usize, f32)>();
        let (tell, answers) = channel();
        std::thread::spawn(move || {
            let pdf = match doc::open(&path) {
                Ok(pdf) => pdf,
                Err(why) => {
                    for (page, scale) in asked {
                        let _ = tell.send((page, scale, Err(why.clone())));
                    }
                    return;
                }
            };
            let cache = hayro::RenderCache::new();
            while let Ok(mut wanted) = asked.recv() {
                // Only the last asked for is still wanted.
                while let Ok(later) = asked.try_recv() {
                    wanted = later;
                }
                let (page, scale) = wanted;
                let drawn = doc::draw(&pdf, &cache, page, scale).ok_or("no such page".to_string());
                if tell.send((page, scale, drawn)).is_err() {
                    return;
                }
            }
        });
        Drawer { ask, answers }
    }
}

pub struct Viewer {
    pub path: Option<PathBuf>,
    pub about: About,
    /// Why the document cannot be shown.
    pub error: Option<String>,
    /// The page shown, from 0.
    pub page: usize,
    /// How large, 1 fitting the width.
    pub zoom: f64,
    /// How far the page is scrolled, in units, from its top left.
    pub scrolled: Point,
    /// Where the page is shown in the window.
    pub area: Rect,
    pub drawn: Option<Drawn>,
    /// The page and scale asked to be drawn, not drawn yet.
    asked: Option<(usize, f32)>,
    drawer: Option<Drawer>,
    /// Where a drag was last.
    pub drag: Option<Point>,
}

impl Default for Viewer {
    fn default() -> Self {
        Self::new()
    }
}

impl Viewer {
    pub fn new() -> Self {
        Viewer {
            path: None,
            about: About::default(),
            error: None,
            page: 0,
            zoom: 1.0,
            scrolled: Point::ZERO,
            area: Rect::new(0.0, 0.0, 800.0, 600.0),
            drawn: None,
            asked: None,
            drawer: None,
            drag: None,
        }
    }

    /// Opens the document at `path` at page `page` (from 0).
    pub fn open(&mut self, path: &Path, page: usize) {
        *self = Viewer {
            area: self.area,
            ..Viewer::new()
        };
        self.path = Some(path.to_path_buf());
        match doc::open(path) {
            Ok(pdf) => {
                self.about = About::of(&pdf);
                if self.about.pages.is_empty() {
                    self.error = Some("It has no pages.".into());
                    return;
                }
                self.page = page.min(self.about.pages.len() - 1);
                self.drawer = Some(Drawer::start(path.to_path_buf()));
            }
            Err(why) => self.error = Some(why),
        }
    }

    pub fn count(&self) -> usize {
        self.about.pages.len()
    }

    /// The page's size in points.
    fn page_size(&self) -> (f64, f64) {
        self.about
            .pages
            .get(self.page)
            .map_or((595.0, 842.0), |&(w, h)| (w as f64, h as f64))
    }

    /// Units a point, fitting the width.
    fn fit_width(&self) -> f64 {
        let (width, _) = self.page_size();
        ((self.area.width() - 2.0 * MARGIN) / width.max(1.0)).max(0.01)
    }

    /// Units a point, as shown.
    pub fn scale(&self) -> f64 {
        self.fit_width() * self.zoom
    }

    /// The zoom that shows the whole page.
    pub fn whole_page(&self) -> f64 {
        let (width, height) = self.page_size();
        let fits = ((self.area.width() - 2.0 * MARGIN) / width.max(1.0))
            .min((self.area.height() - 2.0 * MARGIN) / height.max(1.0));
        (fits / self.fit_width()).clamp(ZOOM_LEAST, ZOOM_MOST)
    }

    /// How far the page can be scrolled.
    fn most_scrolled(&self) -> Point {
        let (width, height) = self.page_size();
        let s = self.scale();
        Point::new(
            (width * s + 2.0 * MARGIN - self.area.width()).max(0.0),
            (height * s + 2.0 * MARGIN - self.area.height()).max(0.0),
        )
    }

    pub fn clamp(&mut self) {
        let most = self.most_scrolled();
        self.scrolled.x = self.scrolled.x.clamp(0.0, most.x);
        self.scrolled.y = self.scrolled.y.clamp(0.0, most.y);
    }

    /// Where the page is in the window.
    pub fn page_rect(&self) -> Rect {
        let (width, height) = self.page_size();
        let s = self.scale();
        let (w, h) = (width * s, height * s);
        let x = if w + 2.0 * MARGIN <= self.area.width() {
            self.area.x0 + (self.area.width() - w) / 2.0
        } else {
            self.area.x0 + MARGIN - self.scrolled.x
        };
        let y = if h + 2.0 * MARGIN <= self.area.height() {
            self.area.y0 + (self.area.height() - h) / 2.0
        } else {
            self.area.y0 + MARGIN - self.scrolled.y
        };
        Rect::new(x, y, x + w, y + h)
    }

    /// Shows page `page` (from 0), at its top or, `from_end`, its bottom.
    pub fn go(&mut self, page: usize, from_end: bool) {
        if self.count() == 0 {
            return;
        }
        self.page = page.min(self.count() - 1);
        self.scrolled = Point::ZERO;
        if from_end {
            self.scrolled.y = self.most_scrolled().y;
        }
    }

    pub fn step(&mut self, forward: bool) {
        match forward {
            true if self.page + 1 < self.count() => self.go(self.page + 1, false),
            false if self.page > 0 => self.go(self.page - 1, false),
            _ => {}
        }
    }

    /// Scrolls `by` units down (negative: up), going on to the page
    /// after (or before) at the end.
    pub fn scroll(&mut self, by: f64) {
        let most = self.most_scrolled().y;
        if by > 0.0 && self.scrolled.y >= most - 0.5 {
            if self.page + 1 < self.count() {
                self.go(self.page + 1, false);
            }
            return;
        }
        if by < 0.0 && self.scrolled.y <= 0.5 {
            if self.page > 0 {
                self.go(self.page - 1, true);
            }
            return;
        }
        self.scrolled.y = (self.scrolled.y + by).clamp(0.0, most);
    }

    /// Zooms to `zoom`, keeping the middle of what is shown where it is.
    pub fn zoom_to(&mut self, zoom: f64) {
        let zoom = zoom.clamp(ZOOM_LEAST, ZOOM_MOST);
        let rect = self.page_rect();
        let middle = self.area.center();
        let (fx, fy) = (
            (middle.x - rect.x0) / rect.width().max(1.0),
            (middle.y - rect.y0) / rect.height().max(1.0),
        );
        self.zoom = zoom;
        let s = self.scale();
        let (width, height) = self.page_size();
        self.scrolled = Point::new(
            fx * width * s + MARGIN - self.area.width() / 2.0,
            fy * height * s + MARGIN - self.area.height() / 2.0,
        );
        self.clamp();
    }

    pub fn zoom_by(&mut self, steps: f64) {
        self.zoom_to(self.zoom * 1.25f64.powf(steps));
    }

    /// The page is shown in `area`, at `pixels` pixels a unit: asks for
    /// it to be drawn if what is drawn is not sharp enough.
    pub fn want(&mut self, area: Rect, pixels: f64) {
        if self.area != area {
            self.area = area;
            self.clamp();
        }
        let Some(drawer) = &self.drawer else { return };
        let scale = (self.scale() * pixels) as f32;
        let fits = |page: usize, drawn: f32| {
            page == self.page && ((drawn - scale).abs() / scale.max(0.01)) < SHARP_ENOUGH
        };
        if self.drawn.as_ref().is_some_and(|d| fits(d.page, d.scale)) {
            return;
        }
        if self.asked.is_some_and(|(page, s)| fits(page, s)) {
            return;
        }
        if drawer.ask.send((self.page, scale)).is_ok() {
            self.asked = Some((self.page, scale));
        }
    }

    /// Takes the pages drawn since; whether one was.
    pub fn tick(&mut self) -> bool {
        let Some(drawer) = &self.drawer else {
            return false;
        };
        let mut changed = false;
        while let Ok((page, scale, drawn)) = drawer.answers.try_recv() {
            if self.asked == Some((page, scale)) {
                self.asked = None;
            }
            match drawn {
                Ok((width, height, rgba)) => {
                    let mut bgra = rgba;
                    for pixel in bgra.as_chunks_mut::<4>().0 {
                        pixel.swap(0, 2);
                    }
                    let image = Image::from_bgra(width, height, width as usize * 4, &bgra, true);
                    self.drawn = Some(Drawn { page, scale, image });
                }
                Err(why) => self.error = Some(why),
            }
            changed = true;
        }
        changed
    }

    /// Whether a page asked for is still being drawn.
    pub fn busy(&self) -> bool {
        self.asked.is_some()
    }
}

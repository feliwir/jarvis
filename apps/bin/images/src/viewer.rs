//! The viewer without its window: the picture, how it is edited, where
//! the view is, and the work on threads (reading, drawing, saving).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use gfx::{Point, Rect};
use ui::keys::Modifiers;

use crate::edit::{Edit, History};
use crate::load::{self, Loading, Picture};
use crate::orient::{Area, Turn};
use crate::render::{self, Renderer};
use crate::save::{self, Saved, Saving};

/// How long the view stays still before what is on screen is drawn
/// sharp.
const SETTLE: Duration = Duration::from_millis(120);
/// The closest and farthest it zooms, in screen units a pixel.
const MOST_ZOOM: f64 = 32.0;
const LEAST_ZOOM: f64 = 0.01;
/// The smallest crop, in pixels.
const LEAST_CROP: f64 = 8.0;

/// The shapes a crop can be held to.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Aspect {
    Free,
    /// As the picture is.
    Original,
    /// Width over height.
    Ratio(f64),
}

pub const ASPECTS: [(&str, Aspect); 6] = [
    ("Free", Aspect::Free),
    ("Original", Aspect::Original),
    ("Square", Aspect::Ratio(1.0)),
    ("4:3", Aspect::Ratio(4.0 / 3.0)),
    ("3:2", Aspect::Ratio(1.5)),
    ("16:9", Aspect::Ratio(16.0 / 9.0)),
];

/// Which part of the crop the pointer holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Handle {
    /// Moving the whole.
    Inside,
    Left,
    Right,
    Top,
    Bottom,
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

/// Cropping, before it is applied: the rectangle in pixels of the picture
/// as shown.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Crop {
    pub x0: f64,
    pub y0: f64,
    pub x1: f64,
    pub y1: f64,
    pub aspect: Aspect,
    /// The ratio turned on its side (portrait).
    pub upright: bool,
}

/// What the pointer drags.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Drag {
    None,
    /// The picture, from where it was pressed and where it was then.
    Pan {
        from: Point,
        center: (f64, f64),
    },
    /// The crop's handle, from where it was pressed and the crop then.
    Crop {
        handle: Handle,
        from: Point,
        then: Crop,
    },
}

pub struct Viewer {
    pub picture: Option<Picture>,
    pub loading: Option<Loading>,
    /// Why the picture could not be read.
    pub error: Option<String>,
    /// The file shown or being read.
    pub path: Option<PathBuf>,
    pub history: History,
    /// Screen units a pixel; `None` fits the picture to the window.
    pub zoom: Option<f64>,
    /// The pixel (of the picture as shown) at the view's centre.
    pub center: (f64, f64),
    /// Where the picture is drawn, in the window.
    pub area: Rect,
    /// The whole picture as shown, from the preview, and the edit it was
    /// made for.
    pub whole: Option<(gfx::Image, Edit)>,
    /// The part on screen drawn sharp: its area, picture and edit.
    pub detail: Option<(Area, gfx::Image, Edit)>,
    renderer: Renderer,
    /// The view last asked for, and the one waiting to settle.
    asked: Option<u64>,
    waiting: Option<(u64, Instant)>,
    pub crop: Option<Crop>,
    pub drag: Drag,
    /// The pictures in the folder, by name, for going to the next.
    pub folder: Vec<PathBuf>,
    /// An animation's frames as drawn, and which shows since when.
    pub frames: Vec<gfx::Image>,
    pub frame: usize,
    frame_since: Instant,
    pub saving: Option<Saving>,
    /// Whether, once saved, the picture is read again (it was saved over).
    reload_after_save: bool,
    pub notice: Option<String>,
    pub show_info: bool,
    /// Photos to go through instead of the picture's folder (a person's),
    /// and what they are.
    pub album: Option<(String, Vec<PathBuf>)>,
    /// The faces found, drawn over the picture when `show_faces`.
    pub face_boxes: Vec<crate::people::FaceBox>,
    pub show_faces: bool,
    /// A text field outside the picture has the keys (a face's name).
    pub typing: bool,
    pub modifiers: Modifiers,
    /// Going elsewhere was asked with unsaved edits: once more goes.
    pub discard: bool,
    /// The last press, for telling a double one.
    last_press: Option<(Instant, Point)>,
}

impl Default for Viewer {
    fn default() -> Self {
        Self::new()
    }
}

impl Viewer {
    pub fn new() -> Self {
        Viewer {
            picture: None,
            loading: None,
            error: None,
            path: None,
            history: History::default(),
            zoom: None,
            center: (0.0, 0.0),
            area: Rect::new(0.0, 0.0, 800.0, 600.0),
            whole: None,
            detail: None,
            renderer: Renderer::start(),
            asked: None,
            waiting: None,
            crop: None,
            drag: Drag::None,
            folder: Vec::new(),
            frames: Vec::new(),
            frame: 0,
            frame_since: Instant::now(),
            saving: None,
            reload_after_save: false,
            notice: None,
            show_info: false,
            album: None,
            face_boxes: Vec::new(),
            show_faces: false,
            typing: false,
            modifiers: Modifiers::default(),
            discard: false,
            last_press: None,
        }
    }

    // ---- reading ----

    /// Starts reading `path`.
    pub fn open(&mut self, path: &Path) {
        let path = path.to_path_buf();
        self.path = Some(path.clone());
        self.loading = Some(Loading::start(path));
        self.error = None;
    }

    /// Whether going elsewhere would lose edits; says so the first time.
    fn may_leave(&mut self) -> bool {
        if self.history.now().is_none() || self.discard {
            self.discard = false;
            return true;
        }
        self.notice = Some("The edits are not saved: do it again to let them go.".into());
        self.discard = true;
        false
    }

    /// The picture after (or before) this one in its folder.
    pub fn step(&mut self, forward: bool) {
        if self.crop.is_some() || self.saving.is_some() {
            return;
        }
        let Some(path) = self.path.clone() else {
            return;
        };
        if self.folder.len() < 2 || !self.may_leave() {
            return;
        }
        let at = self.folder.iter().position(|p| *p == path).unwrap_or(0);
        let next = if forward {
            (at + 1) % self.folder.len()
        } else {
            (at + self.folder.len() - 1) % self.folder.len()
        };
        let next = self.folder[next].clone();
        self.notice = None;
        self.open(&next);
    }

    /// Where this picture is among its folder's, from 1, and how many.
    pub fn position(&self) -> Option<(usize, usize)> {
        let path = self.path.as_ref()?;
        let at = self.folder.iter().position(|p| p == path)?;
        Some((at + 1, self.folder.len()))
    }

    fn read_folder(&mut self, path: &Path) {
        if let Some((_, photos)) = &self.album
            && photos.iter().any(|p| p == path)
        {
            self.folder = photos.clone();
            return;
        }
        // Somewhere else: its folder again.
        self.album = None;
        let Some(folder) = path.parent() else { return };
        let mut pictures: Vec<PathBuf> = std::fs::read_dir(folder)
            .map(|entries| {
                entries
                    .flatten()
                    .map(|e| e.path())
                    .filter(|p| load::is_picture(p) && p.is_file())
                    .collect()
            })
            .unwrap_or_default();
        if !pictures.iter().any(|p| p == path) {
            pictures.push(path.to_path_buf());
        }
        pictures.sort_by_key(|p| {
            p.file_name()
                .map(|n| n.to_string_lossy().to_lowercase())
                .unwrap_or_default()
        });
        self.folder = pictures;
    }

    fn shown(&mut self, picture: Picture) {
        self.read_folder(&picture.path.clone());
        self.frames = picture
            .frames
            .iter()
            .filter_map(|(pixels, _)| render::to_image(pixels))
            .collect();
        self.frame = 0;
        self.frame_since = Instant::now();
        self.path = Some(picture.path.clone());
        self.picture = Some(picture);
        self.history = History::default();
        self.crop = None;
        self.zoom = None;
        self.whole = None;
        self.detail = None;
        self.asked = None;
        self.error = None;
        self.discard = false;
        self.refresh_whole();
        self.clamp();
    }

    // ---- the view ----

    /// The picture's size as shown (edited).
    pub fn size(&self) -> (u32, u32) {
        match &self.picture {
            Some(picture) => self.history.now().size(picture.width(), picture.height()),
            None => (1, 1),
        }
    }

    /// The zoom that fits the picture in the window, at most 1.
    pub fn fit(&self) -> f64 {
        let (width, height) = self.size();
        let across = self.area.width() / width as f64;
        let down = self.area.height() / height as f64;
        across.min(down).clamp(LEAST_ZOOM, 1.0)
    }

    /// Screen units a pixel now.
    pub fn scale(&self) -> f64 {
        self.zoom.unwrap_or_else(|| self.fit())
    }

    /// Where the picture is drawn, in the window.
    pub fn picture_rect(&self) -> Rect {
        let scale = self.scale();
        let (width, height) = self.size();
        let middle = self.area.center();
        let x0 = middle.x - self.center.0 * scale;
        let y0 = middle.y - self.center.1 * scale;
        Rect::new(
            x0,
            y0,
            x0 + width as f64 * scale,
            y0 + height as f64 * scale,
        )
    }

    /// The pixel at `point` in the window.
    pub fn to_picture(&self, point: Point) -> (f64, f64) {
        let scale = self.scale();
        let middle = self.area.center();
        (
            self.center.0 + (point.x - middle.x) / scale,
            self.center.1 + (point.y - middle.y) / scale,
        )
    }

    pub fn to_window(&self, x: f64, y: f64) -> Point {
        let scale = self.scale();
        let middle = self.area.center();
        Point::new(
            middle.x + (x - self.center.0) * scale,
            middle.y + (y - self.center.1) * scale,
        )
    }

    /// Keeps the picture on screen: centred where it is smaller than the
    /// window, its edges at the window's where larger.
    pub fn clamp(&mut self) {
        let scale = self.scale();
        let (width, height) = self.size();
        let keep = |center: f64, size: f64, room: f64| {
            let half = room / 2.0 / scale;
            if size * scale <= room {
                size / 2.0
            } else {
                center.clamp(half, size - half)
            }
        };
        self.center = (
            keep(self.center.0, width as f64, self.area.width()),
            keep(self.center.1, height as f64, self.area.height()),
        );
    }

    /// The window gave the picture `area`.
    pub fn set_area(&mut self, area: Rect) {
        if area != self.area {
            self.area = area;
            self.clamp();
        }
    }

    /// Zooms to `zoom` (`None`: to fit), keeping the pixel at `around`
    /// (in the window) where it is.
    pub fn zoom_to(&mut self, zoom: Option<f64>, around: Option<Point>) {
        let around = around.unwrap_or_else(|| self.area.center());
        let fixed = self.to_picture(around);
        self.zoom = zoom.map(|z| z.clamp(LEAST_ZOOM.min(self.fit()), MOST_ZOOM));
        if self.zoom.is_some_and(|z| (z - self.fit()).abs() < 1e-9) && self.fit() < 1.0 {
            self.zoom = None;
        }
        let scale = self.scale();
        let middle = self.area.center();
        self.center = (
            fixed.0 - (around.x - middle.x) / scale,
            fixed.1 - (around.y - middle.y) / scale,
        );
        self.clamp();
    }

    /// Zooms in (`steps` > 0) or out by steps of a quarter.
    pub fn zoom_by(&mut self, steps: f64, around: Option<Point>) {
        let zoom = self.scale() * 1.25f64.powf(steps);
        // Passing the fit, it stops there.
        let fit = self.fit();
        let zoom = if (self.scale() > fit && zoom < fit) || (self.scale() < fit && zoom > fit) {
            fit
        } else {
            zoom
        };
        self.zoom_to(Some(zoom), around);
    }

    /// Moves the view by `dx`, `dy` screen units.
    pub fn pan_to(&mut self, from: Point, center: (f64, f64), to: Point) {
        let scale = self.scale();
        self.center = (
            center.0 - (to.x - from.x) / scale,
            center.1 - (to.y - from.y) / scale,
        );
        self.clamp();
    }

    /// Makes the whole picture's image again, for the edit now.
    fn refresh_whole(&mut self) {
        let Some(picture) = &self.picture else { return };
        let edit = self.history.now();
        let ratio = picture.preview_scale();
        let turned = edit.turn.apply(&picture.preview);
        let pixels = match edit.crop {
            Some(crop) => {
                let x = ((crop.x as f64 * ratio).floor() as u32).min(turned.width() - 1);
                let y = ((crop.y as f64 * ratio).floor() as u32).min(turned.height() - 1);
                let w = ((crop.width as f64 * ratio).ceil() as u32).clamp(1, turned.width() - x);
                let h = ((crop.height as f64 * ratio).ceil() as u32).clamp(1, turned.height() - y);
                turned.crop_imm(x, y, w, h).into_rgba8()
            }
            None => turned.into_rgba8(),
        };
        self.whole = render::to_image(&pixels).map(|image| (image, edit));
        if self.detail.as_ref().is_some_and(|(_, _, e)| *e != edit) {
            self.detail = None;
        }
    }

    // ---- editing ----

    fn edited(&mut self, edit: Edit) {
        self.history.push(edit);
        self.after_edit();
    }

    fn after_edit(&mut self) {
        self.zoom = None;
        self.crop = None;
        self.refresh_whole();
        self.clamp();
    }

    /// Whether it may be edited now; says why not.
    fn editable(&mut self) -> bool {
        match &self.picture {
            None => false,
            Some(_) if self.saving.is_some() => false,
            Some(picture) if !picture.frames.is_empty() => {
                self.notice = Some("Animations are shown, not edited.".into());
                false
            }
            Some(_) => true,
        }
    }

    pub fn turn(&mut self, turn: Turn) {
        if !self.editable() {
            return;
        }
        let Some(picture) = &self.picture else { return };
        let (width, height) = (picture.width(), picture.height());
        if let Some(crop) = self.crop {
            // Cropping: the crop turns with the picture.
            let (w, h) = self.size();
            let area = turn.area(
                Area {
                    x: crop.x0.round() as u32,
                    y: crop.y0.round() as u32,
                    width: (crop.x1 - crop.x0).round().max(1.0) as u32,
                    height: (crop.y1 - crop.y0).round().max(1.0) as u32,
                },
                w,
                h,
            );
            let aspect = crop.aspect;
            let upright = if turn.swaps() {
                !crop.upright
            } else {
                crop.upright
            };
            self.history
                .push(self.history.now().turned(turn, width, height));
            self.refresh_whole();
            self.zoom = None;
            self.clamp();
            self.crop = Some(Crop {
                x0: area.x as f64,
                y0: area.y as f64,
                x1: (area.x + area.width) as f64,
                y1: (area.y + area.height) as f64,
                aspect,
                upright,
            });
            return;
        }
        let edit = self.history.now().turned(turn, width, height);
        self.edited(edit);
    }

    pub fn undo(&mut self) {
        if self.saving.is_none() && self.history.can_undo() {
            self.history.undo();
            self.after_edit();
        }
    }

    pub fn redo(&mut self) {
        if self.saving.is_none() && self.history.can_redo() {
            self.history.redo();
            self.after_edit();
        }
    }

    /// Back to the picture as it was read.
    pub fn reset(&mut self) {
        if self.saving.is_none() && !self.history.now().is_none() {
            self.edited(Edit::default());
        }
    }

    // ---- cropping ----

    pub fn start_crop(&mut self) {
        if !self.editable() || self.crop.is_some() {
            return;
        }
        let (width, height) = self.size();
        self.zoom = None;
        self.clamp();
        self.crop = Some(Crop {
            x0: 0.0,
            y0: 0.0,
            x1: width as f64,
            y1: height as f64,
            aspect: Aspect::Free,
            upright: false,
        });
    }

    pub fn cancel_crop(&mut self) {
        self.crop = None;
    }

    pub fn apply_crop(&mut self) {
        let Some(crop) = self.crop.take() else { return };
        let Some(picture) = &self.picture else { return };
        let area = Area {
            x: crop.x0.round().max(0.0) as u32,
            y: crop.y0.round().max(0.0) as u32,
            width: (crop.x1 - crop.x0).round().max(1.0) as u32,
            height: (crop.y1 - crop.y0).round().max(1.0) as u32,
        };
        let edit = self
            .history
            .now()
            .cropped(area, picture.width(), picture.height());
        self.edited(edit);
    }

    /// The ratio a crop is held to (width over height), if one.
    fn ratio(&self, crop: &Crop) -> Option<f64> {
        let ratio = match crop.aspect {
            Aspect::Free => return None,
            Aspect::Original => {
                let (width, height) = self.size();
                width as f64 / height as f64
            }
            Aspect::Ratio(ratio) => ratio,
        };
        Some(if crop.upright { 1.0 / ratio } else { ratio })
    }

    /// Holds the crop to `aspect` (on its side if `upright`): the largest
    /// rectangle of that shape around the crop's centre, inside it.
    pub fn set_aspect(&mut self, aspect: Aspect, upright: bool) {
        let Some(mut crop) = self.crop else { return };
        crop.aspect = aspect;
        crop.upright = upright;
        if let Some(ratio) = self.ratio(&crop) {
            let (cx, cy) = ((crop.x0 + crop.x1) / 2.0, (crop.y0 + crop.y1) / 2.0);
            let (mut w, mut h) = (crop.x1 - crop.x0, crop.y1 - crop.y0);
            if w / h > ratio {
                w = h * ratio;
            } else {
                h = w / ratio;
            }
            crop.x0 = cx - w / 2.0;
            crop.x1 = cx + w / 2.0;
            crop.y0 = cy - h / 2.0;
            crop.y1 = cy + h / 2.0;
        }
        self.crop = Some(crop);
    }

    /// The handle at `point`, if one (`reach`: how near, in screen units).
    pub fn handle_at(&self, point: Point, reach: f64) -> Option<Handle> {
        let crop = self.crop?;
        let a = self.to_window(crop.x0, crop.y0);
        let b = self.to_window(crop.x1, crop.y1);
        let near = |v: f64, edge: f64| (v - edge).abs() <= reach;
        let within_x = point.x > a.x - reach && point.x < b.x + reach;
        let within_y = point.y > a.y - reach && point.y < b.y + reach;
        let (left, right) = (
            near(point.x, a.x) && within_y,
            near(point.x, b.x) && within_y,
        );
        let (top, bottom) = (
            near(point.y, a.y) && within_x,
            near(point.y, b.y) && within_x,
        );
        Some(match (left, right, top, bottom) {
            (true, _, true, _) => Handle::TopLeft,
            (_, true, true, _) => Handle::TopRight,
            (true, _, _, true) => Handle::BottomLeft,
            (_, true, _, true) => Handle::BottomRight,
            (true, ..) => Handle::Left,
            (_, true, ..) => Handle::Right,
            (_, _, true, _) => Handle::Top,
            (.., true) => Handle::Bottom,
            _ if point.x > a.x && point.x < b.x && point.y > a.y && point.y < b.y => Handle::Inside,
            _ => return None,
        })
    }

    /// The crop dragged by `handle` from `from` to `to` (in the window),
    /// starting from `then`.
    pub fn drag_crop(&mut self, handle: Handle, from: Point, to: Point, then: Crop) {
        let scale = self.scale();
        let (dx, dy) = ((to.x - from.x) / scale, (to.y - from.y) / scale);
        let (width, height) = self.size();
        let (width, height) = (width as f64, height as f64);
        let mut crop = then;
        if handle == Handle::Inside {
            let (w, h) = (crop.x1 - crop.x0, crop.y1 - crop.y0);
            crop.x0 = (then.x0 + dx).clamp(0.0, width - w);
            crop.y0 = (then.y0 + dy).clamp(0.0, height - h);
            crop.x1 = crop.x0 + w;
            crop.y1 = crop.y0 + h;
            self.crop = Some(crop);
            return;
        }
        let (moves_left, moves_right, moves_top, moves_bottom) = match handle {
            Handle::Left => (true, false, false, false),
            Handle::Right => (false, true, false, false),
            Handle::Top => (false, false, true, false),
            Handle::Bottom => (false, false, false, true),
            Handle::TopLeft => (true, false, true, false),
            Handle::TopRight => (false, true, true, false),
            Handle::BottomLeft => (true, false, false, true),
            Handle::BottomRight => (false, true, false, true),
            Handle::Inside => unreachable!(),
        };
        if moves_left {
            crop.x0 = (then.x0 + dx).clamp(0.0, crop.x1 - LEAST_CROP);
        }
        if moves_right {
            crop.x1 = (then.x1 + dx).clamp(crop.x0 + LEAST_CROP, width);
        }
        if moves_top {
            crop.y0 = (then.y0 + dy).clamp(0.0, crop.y1 - LEAST_CROP);
        }
        if moves_bottom {
            crop.y1 = (then.y1 + dy).clamp(crop.y0 + LEAST_CROP, height);
        }
        if let Some(ratio) = self.ratio(&crop) {
            let horizontal = moves_left || moves_right;
            let vertical = moves_top || moves_bottom;
            let (mut w, mut h) = (crop.x1 - crop.x0, crop.y1 - crop.y0);
            if horizontal {
                h = w / ratio;
            } else {
                w = h * ratio;
            }
            // Inside the picture: smaller, keeping the shape.
            let room_w = if moves_left {
                crop.x1
            } else if moves_right {
                width - crop.x0
            } else {
                width
            };
            let room_h = if moves_top {
                crop.y1
            } else if moves_bottom {
                height - crop.y0
            } else {
                height
            };
            let shrink = (room_w / w).min(room_h / h).min(1.0);
            w *= shrink;
            h *= shrink;
            // From the corner or edge across from the handle.
            if moves_left {
                crop.x0 = crop.x1 - w;
            } else if moves_right {
                crop.x1 = crop.x0 + w;
            } else {
                let cx = ((then.x0 + then.x1) / 2.0).clamp(w / 2.0, width - w / 2.0);
                crop.x0 = cx - w / 2.0;
                crop.x1 = cx + w / 2.0;
            }
            if moves_top {
                crop.y0 = crop.y1 - h;
            } else if moves_bottom {
                crop.y1 = crop.y0 + h;
            } else if horizontal && !vertical {
                let cy = ((then.y0 + then.y1) / 2.0).clamp(h / 2.0, height - h / 2.0);
                crop.y0 = cy - h / 2.0;
                crop.y1 = cy + h / 2.0;
            }
        }
        self.crop = Some(crop);
    }

    // ---- the pointer ----

    /// Pressed at `point`.
    pub fn press(&mut self, point: Point) {
        let now = Instant::now();
        let double = self.last_press.is_some_and(|(at, where_)| {
            now.duration_since(at) < Duration::from_millis(400)
                && (where_.x - point.x).abs() < 6.0
                && (where_.y - point.y).abs() < 6.0
        });
        self.last_press = Some((now, point));
        if let Some(crop) = self.crop {
            if let Some(handle) = self.handle_at(point, 10.0) {
                self.drag = Drag::Crop {
                    handle,
                    from: point,
                    then: crop,
                };
            }
            return;
        }
        if double {
            // Twice: the pixels as they are, or back to fitting.
            if self.zoom.is_none() && self.fit() < 1.0 {
                self.zoom_to(Some(1.0), Some(point));
            } else {
                self.zoom_to(None, Some(point));
            }
            self.last_press = None;
            return;
        }
        self.drag = Drag::Pan {
            from: point,
            center: self.center,
        };
    }

    pub fn move_to(&mut self, point: Point) -> bool {
        match self.drag {
            Drag::None => false,
            Drag::Pan { from, center } => {
                self.pan_to(from, center, point);
                true
            }
            Drag::Crop { handle, from, then } => {
                self.drag_crop(handle, from, point, then);
                true
            }
        }
    }

    // ---- saving ----

    /// Saves the edits: over the file, or as a copy beside it.
    pub fn save(&mut self, copy: bool) {
        if self.saving.is_some() {
            return;
        }
        if self.crop.is_some() {
            self.apply_crop();
        }
        let Some(picture) = &self.picture else { return };
        if !picture.frames.is_empty() {
            self.notice = Some("Animations are shown, not edited.".into());
            return;
        }
        let edit = self.history.now();
        if edit.is_none() && !copy {
            self.notice = Some("Nothing to save: it is as it was.".into());
            return;
        }
        let to = if copy {
            save::copy_name(&picture.path)
        } else {
            picture.path.clone()
        };
        self.reload_after_save = !copy;
        self.notice = None;
        self.saving = Some(Saving::start(save::Job {
            from: picture.path.clone(),
            to,
            format: picture.format,
            source: Arc::clone(&picture.source),
            stored: picture.stored,
            edit,
            exif: picture.exif.clone(),
            icc: picture.icc.clone(),
        }));
    }

    // ---- between frames ----

    /// The sharp part the view wants now, and its key.
    fn wanted(&self) -> Option<(render::Job, u64)> {
        let picture = self.picture.as_ref()?;
        if !picture.frames.is_empty() {
            return None;
        }
        let edit = self.history.now();
        let (width, height) = self.size();
        let shown = self.picture_rect().intersect(self.area);
        if shown.is_zero_area() {
            return None;
        }
        let (x0, y0) = self.to_picture(shown.origin());
        let (x1, y1) = self.to_picture(Point::new(shown.x1, shown.y1));
        let x0 = (x0.floor().max(0.0) as u32).min(width - 1);
        let y0 = (y0.floor().max(0.0) as u32).min(height - 1);
        let x1 = (x1.ceil().max(0.0) as u32).clamp(x0 + 1, width);
        let y1 = (y1.ceil().max(0.0) as u32).clamp(y0 + 1, height);
        let pixels = self.scale() * ui::scale();
        let out_w = (((x1 - x0) as f64 * pixels).round() as u32).clamp(1, 8192);
        let out_h = (((y1 - y0) as f64 * pixels).round() as u32).clamp(1, 8192);
        let area = Area {
            x: x0,
            y: y0,
            width: x1 - x0,
            height: y1 - y0,
        };
        let key = {
            use std::hash::{Hash, Hasher};
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            (
                edit,
                area,
                out_w,
                out_h,
                Arc::as_ptr(&picture.source) as usize,
            )
                .hash(&mut hasher);
            hasher.finish()
        };
        Some((
            render::Job {
                source: Arc::clone(&picture.source),
                preview: Arc::clone(&picture.preview),
                edit,
                area,
                width: out_w,
                height: out_h,
                key,
            },
            key,
        ))
    }

    /// Looks at the work going on; returns whether anything changed.
    pub fn tick(&mut self) -> bool {
        let mut changed = false;
        if let Some(loading) = &self.loading
            && let Some(result) = loading.poll()
        {
            let path = loading.path.clone();
            self.loading = None;
            match result {
                Ok(picture) => self.shown(picture),
                Err(error) => {
                    self.error = Some(error);
                    self.picture = None;
                    self.whole = None;
                    self.detail = None;
                    self.frames.clear();
                    self.read_folder(&path);
                }
            }
            changed = true;
        }
        if let Some(saving) = &self.saving
            && let Some(result) = saving.poll()
        {
            let to = saving.to.clone();
            self.saving = None;
            match result {
                Ok(how) => {
                    let name = to
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    self.notice = Some(match how {
                        Saved::Losslessly => format!(
                            "Saved {name}, turned by its orientation tag: no pixel changed."
                        ),
                        Saved::Encoded => format!("Saved {name}."),
                    });
                    if self.reload_after_save {
                        self.open(&to);
                    } else if let Some(path) = self.path.clone() {
                        self.read_folder(&path);
                    }
                }
                Err(error) => self.notice = Some(error),
            }
            changed = true;
        }
        if let Some(detail) = self.renderer.poll()
            && self.asked == Some(detail.key)
            && let Some(image) = render::to_image(&detail.pixels)
        {
            self.detail = Some((detail.area, image, self.history.now()));
            changed = true;
        }
        if let Some((job, key)) = self.wanted()
            && self.asked != Some(key)
            && self.drag == Drag::None
        {
            match self.waiting {
                Some((waiting, since)) if waiting == key => {
                    if since.elapsed() >= SETTLE {
                        self.renderer.ask(job);
                        self.asked = Some(key);
                        self.waiting = None;
                    }
                }
                _ => self.waiting = Some((key, Instant::now())),
            }
        }
        if let Some(picture) = &self.picture
            && !picture.frames.is_empty()
        {
            let delay = picture.frames[self.frame % picture.frames.len()].1;
            if self.frame_since.elapsed() >= delay {
                self.frame = (self.frame + 1) % picture.frames.len();
                self.frame_since = Instant::now();
                changed = true;
            }
        }
        changed || self.loading.is_some() || self.saving.is_some()
    }
}

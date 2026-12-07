//! Drawing the picture, and the pointer and keys on it.

use std::cell::RefCell;
use std::rc::Rc;

use gfx::palette::*;
use ui::*;

use crate::orient::Area;
use crate::people::FaceBox;
use crate::viewer::{Crop, Drag, Viewer};

/// The squares behind a picture's transparent parts.
const CHECKER: f64 = 12.0;
/// A crop handle's size.
const HANDLE: f64 = 10.0;

pub struct PictureView<M> {
    viewer: Rc<RefCell<Viewer>>,
    /// Sent after the viewer changed, so the rest of the window follows.
    changed: M,
    rect: Rect,
}

impl<M> PictureView<M> {
    pub fn new(viewer: Rc<RefCell<Viewer>>, changed: M) -> Self {
        PictureView {
            viewer,
            changed,
            rect: Rect::ZERO,
        }
    }
}

fn checkerboard(canvas: &mut Canvas, rect: Rect) {
    canvas.fill_rect(rect, ZINC[6]);
    let light = ZINC[5];
    let mut y = (rect.y0 / CHECKER).floor() * CHECKER;
    while y < rect.y1 {
        let row = (y / CHECKER).round() as i64;
        let mut x = (rect.x0 / CHECKER).floor() * CHECKER;
        while x < rect.x1 {
            let column = (x / CHECKER).round() as i64;
            if (row + column) % 2 == 0 {
                let cell = Rect::new(x, y, x + CHECKER, y + CHECKER).intersect(rect);
                canvas.fill_rect(cell, light);
            }
            x += CHECKER;
        }
        y += CHECKER;
    }
}

fn paint_crop(canvas: &mut Canvas, viewer: &Viewer, crop: &Crop, shown: Rect) {
    let a = viewer.to_window(crop.x0, crop.y0);
    let b = viewer.to_window(crop.x1, crop.y1);
    let inner = Rect::new(a.x, a.y, b.x, b.y);
    // Dim what goes.
    let dim = Color::rgba(0, 0, 0, 150);
    canvas.fill_rect(Rect::new(shown.x0, shown.y0, shown.x1, inner.y0), dim);
    canvas.fill_rect(Rect::new(shown.x0, inner.y1, shown.x1, shown.y1), dim);
    canvas.fill_rect(Rect::new(shown.x0, inner.y0, inner.x0, inner.y1), dim);
    canvas.fill_rect(Rect::new(inner.x1, inner.y0, shown.x1, inner.y1), dim);
    // Thirds, then the edge and the handles.
    let third = Color::rgba(255, 255, 255, 70);
    for i in 1..3 {
        let x = inner.x0 + inner.width() * i as f64 / 3.0;
        let y = inner.y0 + inner.height() * i as f64 / 3.0;
        canvas.fill_rect(Rect::new(x - 0.5, inner.y0, x + 0.5, inner.y1), third);
        canvas.fill_rect(Rect::new(inner.x0, y - 0.5, inner.x1, y + 0.5), third);
    }
    canvas.stroke_rounded(inner, 0.0, 1.5, Color::WHITE);
    let (mx, my) = ((inner.x0 + inner.x1) / 2.0, (inner.y0 + inner.y1) / 2.0);
    for (x, y) in [
        (inner.x0, inner.y0),
        (inner.x1, inner.y0),
        (inner.x0, inner.y1),
        (inner.x1, inner.y1),
        (mx, inner.y0),
        (mx, inner.y1),
        (inner.x0, my),
        (inner.x1, my),
    ] {
        let handle = Rect::new(
            x - HANDLE / 2.0,
            y - HANDLE / 2.0,
            x + HANDLE / 2.0,
            y + HANDLE / 2.0,
        );
        canvas.fill_rect(handle, Color::WHITE);
        canvas.stroke_rounded(handle, 0.0, 1.0, ZINC[9]);
    }
}

/// Where face `face` (in the picture's pixels the right way up) shows in
/// the window, as the picture is edited now; none if cropped away.
pub fn face_rect(viewer: &Viewer, face: &FaceBox) -> Option<Rect> {
    let picture = viewer.picture.as_ref()?;
    let (width, height) = (picture.width(), picture.height());
    let x0 = (face.x.max(0.0) as u32).min(width.saturating_sub(1));
    let y0 = (face.y.max(0.0) as u32).min(height.saturating_sub(1));
    let x1 = ((face.x + face.width).ceil().max(0.0) as u32).clamp(x0 + 1, width);
    let y1 = ((face.y + face.height).ceil().max(0.0) as u32).clamp(y0 + 1, height);
    let edit = viewer.history.now();
    let turned = edit.turn.area(
        Area {
            x: x0,
            y: y0,
            width: x1 - x0,
            height: y1 - y0,
        },
        width,
        height,
    );
    let (turned_width, turned_height) = edit.turn.size(width, height);
    let crop = edit
        .crop
        .unwrap_or(Area::whole(turned_width, turned_height));
    let left = turned.x.max(crop.x);
    let top = turned.y.max(crop.y);
    let right = (turned.x + turned.width).min(crop.x + crop.width);
    let bottom = (turned.y + turned.height).min(crop.y + crop.height);
    if left >= right || top >= bottom {
        return None;
    }
    let a = viewer.to_window((left - crop.x) as f64, (top - crop.y) as f64);
    let b = viewer.to_window((right - crop.x) as f64, (bottom - crop.y) as f64);
    Some(Rect::new(a.x, a.y, b.x, b.y))
}

/// The faces' boxes, and who they are below them.
fn paint_faces(canvas: &mut Canvas, fonts: &mut Fonts, viewer: &Viewer) {
    for (n, face) in viewer.face_boxes.iter().enumerate() {
        let Some(rect) = face_rect(viewer, face) else {
            continue;
        };
        let color = match face.state {
            library::faces::State::Confirmed => GREEN[4],
            library::faces::State::Suggested => AMBER[4],
            library::faces::State::Unknown => Color::WHITE,
        };
        canvas.stroke_rounded(rect, 4.0, 2.0, Color::rgba(0, 0, 0, 120));
        let inner = Rect::new(rect.x0 + 1.5, rect.y0 + 1.5, rect.x1 - 1.5, rect.y1 - 1.5);
        canvas.stroke_rounded(inner, 3.0, 1.5, color);
        let label = face.label.clone().unwrap_or_else(|| format!("{}", n + 1));
        let laid = fonts.layout(&label, &TextStyle::sans(LABEL).semibold(), None);
        let size = laid.size();
        let (w, h) = (size.width + 12.0, size.height + 4.0);
        let x = (rect.x0 + rect.x1) / 2.0 - w / 2.0;
        let pill = Rect::new(x, rect.y1 + 4.0, x + w, rect.y1 + 4.0 + h);
        canvas.fill_rounded(pill, h / 2.0, Color::rgba(0, 0, 0, 170));
        canvas.text(&laid, Point::new(x + 6.0, pill.y0 + 2.0), color);
    }
}

impl<M: Clone + 'static> Widget<M> for PictureView<M> {
    fn layout(&mut self, cx: &mut Context<M>, path: &Path, max: Size) -> Size {
        let width = if max.width.is_finite() {
            max.width
        } else {
            640.0
        };
        let height = if max.height.is_finite() {
            max.height
        } else {
            480.0
        };
        self.rect = Rect::new(0.0, 0.0, width, height);
        if cx.state.focus.is_none() {
            cx.state.focus = Some(path.clone());
        }
        Size::new(width, height)
    }

    fn place(&mut self, origin: Point) {
        self.rect = Rect::from_origin_size(origin, self.rect.size());
        self.viewer.borrow_mut().set_area(self.rect);
    }

    fn grow(&self) -> f64 {
        1.0
    }

    fn paint(&mut self, canvas: &mut Canvas, cx: &mut Context<M>, _path: &Path) {
        let viewer = self.viewer.borrow();
        canvas.fill_rect(self.rect, BACKGROUND);
        canvas.push_clip(self.rect);
        let shown = viewer.picture_rect();
        let edit = viewer.history.now();
        if let Some(picture) = &viewer.picture {
            let opaque = viewer
                .whole
                .as_ref()
                .is_none_or(|(image, _)| image.opaque());
            if !opaque || !viewer.frames.is_empty() {
                checkerboard(canvas, shown.intersect(self.rect));
            }
            if !viewer.frames.is_empty() {
                let frame = &viewer.frames[viewer.frame % viewer.frames.len()];
                canvas.image_in(frame, shown);
            } else if let Some((image, _)) = &viewer.whole {
                canvas.image_in(image, shown);
            }
            if let Some((area, image, made_for)) = &viewer.detail
                && *made_for == edit
                && picture.frames.is_empty()
            {
                let a = viewer.to_window(area.x as f64, area.y as f64);
                let b =
                    viewer.to_window((area.x + area.width) as f64, (area.y + area.height) as f64);
                canvas.image_in(image, Rect::new(a.x, a.y, b.x, b.y));
            }
            if let Some(crop) = &viewer.crop {
                paint_crop(canvas, &viewer, crop, shown);
            } else if viewer.show_faces && picture.frames.is_empty() {
                paint_faces(canvas, cx.fonts, &viewer);
            }
        }
        canvas.pop_clip();
    }

    fn event(&mut self, event: &Event, cx: &mut Context<M>, path: &Path) -> bool {
        let mut viewer = self.viewer.borrow_mut();
        match event {
            Event::PointerDown(at) if self.rect.contains(*at) => {
                cx.state.focus = Some(path.clone());
                viewer.press(*at);
            }
            Event::PointerMove(at) => {
                if !viewer.move_to(*at) {
                    return false;
                }
            }
            Event::PointerUp(_) if viewer.drag != Drag::None => viewer.drag = Drag::None,
            Event::Scroll(at, pixels) if self.rect.contains(*at) && viewer.picture.is_some() => {
                // A wheel's notch is about 30 units: a quarter's zoom.
                viewer.zoom_by(-pixels / 30.0, Some(*at));
            }
            _ => return false,
        }
        cx.messages.push(self.changed.clone());
        cx.repaint = true;
        true
    }
}

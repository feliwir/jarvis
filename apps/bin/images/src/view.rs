//! Drawing the picture, and the pointer and keys on it.

use std::cell::RefCell;
use std::rc::Rc;

use gfx::palette::*;
use ui::*;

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

    fn paint(&mut self, canvas: &mut Canvas, _cx: &mut Context<M>, _path: &Path) {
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

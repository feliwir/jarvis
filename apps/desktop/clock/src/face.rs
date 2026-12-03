//! The clock's dial: minute marks, the hours' numbers, three hands.

use std::f64::consts::TAU;

use gfx::palette::*;
use gfx::{TextStyle, Vec2};
use ui::*;

/// The dial at `hour:minute:second`, as large as its room allows.
pub fn face<M: 'static>(hour: u32, minute: u32, second: u32) -> Element<M> {
    Element::new(Face {
        hour,
        minute,
        second,
        rect: Rect::ZERO,
    })
}

struct Face {
    hour: u32,
    minute: u32,
    second: u32,
    rect: Rect,
}

/// The point at `turn` (0 at twelve o'clock, 1 a full turn, clockwise)
/// and `distance` from `centre`.
fn at(centre: Point, turn: f64, distance: f64) -> Point {
    let angle = turn * TAU;
    centre + Vec2::new(angle.sin() * distance, -angle.cos() * distance)
}

impl<M: 'static> Widget<M> for Face {
    fn layout(&mut self, _cx: &mut Context<M>, _path: &Path, max: Size) -> Size {
        let width = if max.width.is_finite() {
            max.width
        } else {
            240.0
        };
        let height = if max.height.is_finite() {
            max.height
        } else {
            240.0
        };
        self.rect = Rect::new(0.0, 0.0, width, height);
        Size::new(width, height)
    }

    fn place(&mut self, origin: Point) {
        self.rect = Rect::from_origin_size(origin, self.rect.size());
    }

    fn grow(&self) -> f64 {
        1.0
    }

    fn paint(&mut self, canvas: &mut Canvas, cx: &mut Context<M>, _path: &Path) {
        let centre = self.rect.center();
        let radius = (self.rect.width().min(self.rect.height()) / 2.0 - 4.0).max(20.0);
        let dial = Rect::from_center_size(centre, Size::new(2.0 * radius, 2.0 * radius));
        canvas.fill_rounded(dial, radius, SURFACE);
        canvas.stroke_rounded(dial, radius, 1.0, BORDER);
        // Minute marks, longer and brighter at the hours.
        for mark in 0..60 {
            let turn = mark as f64 / 60.0;
            let hour = mark % 5 == 0;
            let (length, width, color) = if hour {
                (radius * 0.09, 2.5, TEXT)
            } else {
                (radius * 0.04, 1.0, TEXT_MUTED)
            };
            let outer = radius * 0.94;
            canvas.line(
                at(centre, turn, outer - length),
                at(centre, turn, outer),
                width,
                color,
            );
        }
        // The hours' numbers, if there is room for them.
        if radius > 70.0 {
            let style = TextStyle::sans((radius * 0.13) as f32).semibold();
            for hour in 1..=12 {
                let text = cx.fonts.layout(&hour.to_string(), &style, None);
                let size = text.size();
                let middle = at(centre, hour as f64 / 12.0, radius * 0.7);
                let corner = middle - Vec2::new(size.width / 2.0, size.height / 2.0);
                canvas.text(&text, corner, TEXT_MUTED);
            }
        }
        let seconds = self.second as f64;
        let minutes = self.minute as f64 + seconds / 60.0;
        let hours = (self.hour % 12) as f64 + minutes / 60.0;
        let hand = |canvas: &mut Canvas, turn: f64, length: f64, width: f64, color| {
            let back = at(centre, turn + 0.5, radius * 0.08);
            canvas.line(back, at(centre, turn, length), width, color);
        };
        hand(canvas, hours / 12.0, radius * 0.5, 6.0, TEXT);
        hand(canvas, minutes / 60.0, radius * 0.75, 4.0, TEXT);
        hand(canvas, seconds / 60.0, radius * 0.85, 1.5, RED[5]);
        let pin = Rect::from_center_size(centre, Size::new(10.0, 10.0));
        canvas.fill_rounded(pin, 5.0, RED[5]);
    }
}

//! The next 24 hours as one strip: every third hour's time, sky and
//! temperature over a curve of all of them, with the chance of rain
//! below; and the bar that spans a day's low and high.

use gfx::palette::*;
use gfx::{Color, Point, Rect, Size, TextStyle};
use ui::*;

use crate::sky;

/// One hour, as the strip shows it.
#[derive(Clone, Debug, PartialEq)]
pub struct Slot {
    /// "Now", "18".
    pub label: String,
    /// In the unit shown.
    pub temperature: f64,
    pub code: u8,
    pub day: bool,
    pub chance: Option<f64>,
}

/// Every hour of `slots` along a curve; their labels every third hour.
pub fn strip<M: 'static>(slots: Vec<Slot>) -> Element<M> {
    Element::new(Strip {
        slots,
        rect: Rect::ZERO,
    })
}

struct Strip {
    slots: Vec<Slot>,
    rect: Rect,
}

const HEIGHT: f64 = 150.0;
const ICON: f64 = 28.0;
/// Every how many hours a label is shown.
const EVERY: usize = 3;
/// The least chance of rain shown, in percent.
pub const MENTION: f64 = 10.0;

impl<M: 'static> Widget<M> for Strip {
    fn layout(&mut self, _cx: &mut Context<M>, _path: &Path, max: Size) -> Size {
        let width = if max.width.is_finite() {
            max.width
        } else {
            480.0
        };
        // Room for the chances of rain only if there are any to show.
        let height = if self
            .slots
            .iter()
            .step_by(EVERY)
            .any(|s| s.chance.is_some_and(|c| c >= MENTION))
        {
            HEIGHT
        } else {
            HEIGHT - 26.0
        };
        self.rect = Rect::new(0.0, 0.0, width, height);
        self.rect.size()
    }

    fn place(&mut self, origin: Point) {
        self.rect = Rect::from_origin_size(origin, self.rect.size());
    }

    fn paint(&mut self, canvas: &mut Canvas, cx: &mut Context<M>, _path: &Path) {
        let n = self.slots.len();
        if n == 0 {
            return;
        }
        let r = self.rect;
        // One column per hour; the labelled ones centred on theirs.
        let step = r.width() / n as f64;
        let x = |i: usize| r.x0 + step * (i as f64 + 0.5);
        let (low, high) = self.slots.iter().fold((f64::MAX, f64::MIN), |(lo, hi), s| {
            (lo.min(s.temperature), hi.max(s.temperature))
        });
        let span = (high - low).max(4.0);
        let middle = (high + low) / 2.0;
        // The curve's band, under the icons and above the chances.
        let (top, bottom) = (r.y0 + 76.0, r.y0 + 112.0);
        let y = |t: f64| (top + bottom) / 2.0 - (t - middle) / span * (bottom - top);
        let points: Vec<Point> = (0..n)
            .map(|i| Point::new(x(i), y(self.slots[i].temperature)))
            .collect();
        // A smooth curve through the points (Catmull-Rom), drawn as short
        // lines whose round ends join them.
        for i in 1..n {
            let before = points[i.saturating_sub(2)];
            let (from, to) = (points[i - 1], points[i]);
            let after = points[(i + 1).min(n - 1)];
            let (c1, c2) = (from + (to - before) / 6.0, to - (after - from) / 6.0);
            let mut last = from;
            for k in 1..=6 {
                let t = k as f64 / 6.0;
                let u = 1.0 - t;
                let next = (from.to_vec2() * (u * u * u)
                    + c1.to_vec2() * (3.0 * u * u * t)
                    + c2.to_vec2() * (3.0 * u * t * t)
                    + to.to_vec2() * (t * t * t))
                    .to_point();
                canvas.line(last, next, 2.0, AMBER[4]);
                last = next;
            }
        }

        let label = TextStyle::sans(LABEL);
        let value = TextStyle::sans(BODY).semibold();
        let centred = |canvas: &mut Canvas,
                       fonts: &mut Fonts,
                       text: &str,
                       style: &TextStyle,
                       centre_x: f64,
                       top: f64,
                       color: Color| {
            let laid = fonts.layout(text, style, None);
            let size = laid.size();
            canvas.text(&laid, Point::new(centre_x - size.width / 2.0, top), color);
        };
        for i in (0..n).step_by(EVERY) {
            let slot = &self.slots[i];
            let cx_ = x(i);
            centred(canvas, cx.fonts, &slot.label, &label, cx_, r.y0, TEXT_MUTED);
            let icon = Rect::from_origin_size(
                Point::new(cx_ - ICON / 2.0, r.y0 + 20.0),
                Size::new(ICON, ICON),
            );
            sky::draw(canvas, slot.code, slot.day, icon);
            let point = points[i];
            centred(
                canvas,
                cx.fonts,
                &crate::degrees(slot.temperature),
                &value,
                cx_,
                point.y - 24.0,
                TEXT,
            );
            let dot = Rect::from_center_size(point, Size::new(7.0, 7.0));
            canvas.fill_rounded(dot, 3.5, AMBER[4]);
            if let Some(chance) = slot.chance.filter(|c| *c >= MENTION) {
                centred(
                    canvas,
                    cx.fonts,
                    &format!("{chance:.0}%"),
                    &label,
                    cx_,
                    r.y0 + 126.0,
                    BLUE[4],
                );
            }
        }
    }
}

/// A bar for a day from `low` to `high`, placed within the week's
/// `range`, coloured by how warm it gets.
pub fn range_bar<M: 'static>(
    low: f64,
    high: f64,
    range: (f64, f64),
    celsius_high: f64,
) -> Element<M> {
    Element::new(RangeBar {
        low,
        high,
        range,
        color: warmth(celsius_high),
        rect: Rect::ZERO,
    })
}

/// The colour of a temperature (in °C): blue when it freezes, green when
/// mild, amber when warm, red when hot.
pub fn warmth(celsius: f64) -> Color {
    match celsius {
        t if t < 0.0 => BLUE[3],
        t if t < 10.0 => BLUE[5],
        t if t < 20.0 => GREEN[5],
        t if t < 28.0 => AMBER[4],
        _ => RED[5],
    }
}

struct RangeBar {
    low: f64,
    high: f64,
    range: (f64, f64),
    color: Color,
    rect: Rect,
}

impl<M: 'static> Widget<M> for RangeBar {
    fn layout(&mut self, _cx: &mut Context<M>, _path: &Path, max: Size) -> Size {
        let width = if max.width.is_finite() {
            max.width
        } else {
            120.0
        };
        self.rect = Rect::new(0.0, 0.0, width, 20.0);
        self.rect.size()
    }

    fn place(&mut self, origin: Point) {
        self.rect = Rect::from_origin_size(origin, self.rect.size());
    }

    fn grow(&self) -> f64 {
        1.0
    }

    fn paint(&mut self, canvas: &mut Canvas, _cx: &mut Context<M>, _path: &Path) {
        let r = self.rect;
        let track = Rect::new(r.x0, r.center().y - 3.0, r.x1, r.center().y + 3.0);
        canvas.fill_rounded(track, 3.0, ZINC[8]);
        let (from, to) = self.range;
        let span = (to - from).max(1.0);
        let at = |t: f64| track.x0 + ((t - from) / span).clamp(0.0, 1.0) * track.width();
        let mut fill = Rect::new(at(self.low), track.y0, at(self.high), track.y1);
        if fill.width() < 6.0 {
            let centre = fill.center().x;
            fill.x0 = centre - 3.0;
            fill.x1 = centre + 3.0;
        }
        canvas.fill_rounded(fill, 3.0, self.color);
    }
}

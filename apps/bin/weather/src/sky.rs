//! What the sky does, from the World Meteorological Organization's codes
//! that Open-Meteo gives (table 4677, as Open-Meteo uses it), and its
//! icons, drawn with vector shapes.

use gfx::palette::*;
use gfx::{BezPath, Color, Point, Rect, Size, Vec2};
use ui::*;

/// The kinds of weather an icon shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sky {
    Clear,
    PartlyCloudy,
    Cloudy,
    Fog,
    Drizzle,
    Rain,
    FreezingRain,
    Snow,
    Showers,
    SnowShowers,
    Thunderstorm,
}

/// The kind of weather a WMO code stands for, and how to say it.
pub fn describe(code: u8) -> (Sky, &'static str) {
    match code {
        0 => (Sky::Clear, "Clear sky"),
        1 => (Sky::PartlyCloudy, "Mainly clear"),
        2 => (Sky::PartlyCloudy, "Partly cloudy"),
        3 => (Sky::Cloudy, "Overcast"),
        45 => (Sky::Fog, "Fog"),
        48 => (Sky::Fog, "Freezing fog"),
        51 => (Sky::Drizzle, "Light drizzle"),
        53 => (Sky::Drizzle, "Drizzle"),
        55 => (Sky::Drizzle, "Heavy drizzle"),
        56 | 57 => (Sky::FreezingRain, "Freezing drizzle"),
        61 => (Sky::Rain, "Light rain"),
        63 => (Sky::Rain, "Rain"),
        65 => (Sky::Rain, "Heavy rain"),
        66 | 67 => (Sky::FreezingRain, "Freezing rain"),
        71 => (Sky::Snow, "Light snow"),
        73 => (Sky::Snow, "Snow"),
        75 => (Sky::Snow, "Heavy snow"),
        77 => (Sky::Snow, "Snow grains"),
        80 => (Sky::Showers, "Light showers"),
        81 => (Sky::Showers, "Showers"),
        82 => (Sky::Showers, "Violent showers"),
        85 | 86 => (Sky::SnowShowers, "Snow showers"),
        95 => (Sky::Thunderstorm, "Thunderstorm"),
        96 | 99 => (Sky::Thunderstorm, "Thunderstorm with hail"),
        // Codes Open-Meteo does not use; the nearest group.
        _ => match code / 10 {
            0..=3 => (Sky::Cloudy, "Cloudy"),
            4 => (Sky::Fog, "Fog"),
            5 => (Sky::Drizzle, "Drizzle"),
            6 => (Sky::Rain, "Rain"),
            7 => (Sky::Snow, "Snow"),
            8 => (Sky::Showers, "Showers"),
            _ => (Sky::Thunderstorm, "Thunderstorm"),
        },
    }
}

/// The icon for WMO `code`, `size` pixels square; at night clear skies
/// show the moon.
pub fn icon<M: 'static>(code: u8, day: bool, size: f64) -> Element<M> {
    Element::new(Icon {
        sky: describe(code).0,
        day,
        size,
        rect: Rect::ZERO,
    })
}

struct Icon {
    sky: Sky,
    day: bool,
    size: f64,
    rect: Rect,
}

const SUN: Color = AMBER[4];
const MOON: Color = ZINC[2];
const CLOUD: Color = ZINC[3];
const DARK_CLOUD: Color = ZINC[5];
const RAIN: Color = BLUE[4];
const SNOW: Color = ZINC[0];
const BOLT: Color = AMBER[3];

/// A disc of `radius` around `centre`.
fn disc(canvas: &mut Canvas, centre: Point, radius: f64, color: Color) {
    let rect = Rect::from_center_size(centre, Size::new(2.0 * radius, 2.0 * radius));
    canvas.fill_rounded(rect, radius, color);
}

fn sun(canvas: &mut Canvas, centre: Point, radius: f64) {
    disc(canvas, centre, radius * 0.55, SUN);
    for ray in 0..8 {
        let angle = ray as f64 * std::f64::consts::TAU / 8.0;
        let way = Vec2::new(angle.cos(), angle.sin());
        canvas.line(
            centre + way * radius * 0.75,
            centre + way * radius * 0.98,
            (radius * 0.12).max(1.0),
            SUN,
        );
    }
}

/// A crescent moon in a circle of `radius`, lit on the left.
fn moon(canvas: &mut Canvas, centre: Point, radius: f64) {
    // Bézier quarter circles: the outer edge round the left, the inner
    // back as a flatter curve.
    const K: f64 = 0.5523;
    let r = radius * 0.8;
    let inner = r * 0.45;
    let (top, bottom) = (centre - Vec2::new(0.0, r), centre + Vec2::new(0.0, r));
    let mut path = BezPath::new();
    path.move_to(top);
    path.curve_to(
        top - Vec2::new(r * K, 0.0),
        centre - Vec2::new(r, r * K),
        centre - Vec2::new(r, 0.0),
    );
    path.curve_to(
        centre - Vec2::new(r, -r * K),
        bottom - Vec2::new(r * K, 0.0),
        bottom,
    );
    path.curve_to(
        bottom - Vec2::new(inner * K, 0.0),
        centre - Vec2::new(inner, -r * K),
        centre - Vec2::new(inner, 0.0),
    );
    path.curve_to(
        centre - Vec2::new(inner, r * K),
        top - Vec2::new(inner * K, 0.0),
        top,
    );
    path.close_path();
    canvas.fill_path(&path, MOON);
}

/// A cloud as wide as `width`, its flat bottom at `bottom`'s height and
/// centred on it.
fn cloud(canvas: &mut Canvas, bottom: Point, width: f64, color: Color) {
    let unit = width / 4.0;
    let base = Rect::new(
        bottom.x - 2.0 * unit,
        bottom.y - 1.4 * unit,
        bottom.x + 2.0 * unit,
        bottom.y,
    );
    canvas.fill_rounded(base, 0.7 * unit, color);
    disc(
        canvas,
        Point::new(bottom.x - 0.8 * unit, bottom.y - 1.3 * unit),
        0.85 * unit,
        color,
    );
    disc(
        canvas,
        Point::new(bottom.x + 0.4 * unit, bottom.y - 1.7 * unit),
        1.2 * unit,
        color,
    );
}

impl<M: 'static> Widget<M> for Icon {
    fn layout(&mut self, _cx: &mut Context<M>, _path: &Path, _max: Size) -> Size {
        self.rect = Rect::new(0.0, 0.0, self.size, self.size);
        self.rect.size()
    }

    fn place(&mut self, origin: Point) {
        self.rect = Rect::from_origin_size(origin, self.rect.size());
    }

    fn paint(&mut self, canvas: &mut Canvas, _cx: &mut Context<M>, _path: &Path) {
        paint(canvas, self.sky, self.day, self.rect);
    }
}

/// Draws the icon for WMO `code` into `rect` (a square).
pub fn draw(canvas: &mut Canvas, code: u8, day: bool, rect: Rect) {
    paint(canvas, describe(code).0, day, rect);
}

fn paint(canvas: &mut Canvas, sky: Sky, day: bool, r: Rect) {
    let s = r.width();
    let at = |x: f64, y: f64| Point::new(r.x0 + x * s, r.y0 + y * s);
    let light = |canvas: &mut Canvas, centre: Point, radius: f64| {
        if day {
            sun(canvas, centre, radius);
        } else {
            moon(canvas, centre, radius);
        }
    };
    // Precipitation below a cloud: `drop` draws one at a point.
    let below = |canvas: &mut Canvas, color: Color, drop: &dyn Fn(&mut Canvas, Point)| {
        cloud(canvas, at(0.5, 0.6), s * 0.78, color);
        for (x, y) in [(0.32, 0.74), (0.5, 0.82), (0.68, 0.74)] {
            drop(canvas, at(x, y));
        }
    };
    let streak = |canvas: &mut Canvas, p: Point| {
        canvas.line(
            p,
            p + Vec2::new(-0.05 * s, 0.13 * s),
            (0.045 * s).max(1.0),
            RAIN,
        )
    };
    let dot = |canvas: &mut Canvas, p: Point| disc(canvas, p, 0.035 * s, RAIN);
    let flake = |canvas: &mut Canvas, p: Point| {
        let p = p + Vec2::new(0.0, 0.05 * s);
        for turn in 0..3 {
            let angle = turn as f64 * std::f64::consts::PI / 3.0;
            let way = Vec2::new(angle.cos(), angle.sin()) * 0.055 * s;
            canvas.line(p - way, p + way, (0.03 * s).max(1.0), SNOW);
        }
    };
    match sky {
        Sky::Clear => light(canvas, at(0.5, 0.5), 0.45 * s),
        Sky::PartlyCloudy => {
            light(canvas, at(0.62, 0.36), 0.3 * s);
            cloud(canvas, at(0.44, 0.8), s * 0.7, CLOUD);
        }
        Sky::Cloudy => {
            cloud(canvas, at(0.6, 0.62), s * 0.55, DARK_CLOUD);
            cloud(canvas, at(0.45, 0.8), s * 0.75, CLOUD);
        }
        Sky::Fog => {
            cloud(canvas, at(0.5, 0.55), s * 0.7, CLOUD);
            for (y, from, to) in [(0.68, 0.2, 0.8), (0.8, 0.28, 0.72), (0.92, 0.2, 0.8)] {
                canvas.line(at(from, y), at(to, y), (0.05 * s).max(1.0), ZINC[4]);
            }
        }
        Sky::Drizzle => below(canvas, CLOUD, &dot),
        Sky::Rain => below(canvas, DARK_CLOUD, &streak),
        Sky::FreezingRain => below(canvas, DARK_CLOUD, &|canvas, p| {
            streak(canvas, p);
            flake(canvas, p + Vec2::new(0.09 * s, -0.05 * s));
        }),
        Sky::Snow => below(canvas, CLOUD, &flake),
        Sky::Showers | Sky::SnowShowers => {
            light(canvas, at(0.68, 0.3), 0.24 * s);
            let drop: &dyn Fn(&mut Canvas, Point) =
                if sky == Sky::Showers { &streak } else { &flake };
            below(canvas, CLOUD, drop);
        }
        Sky::Thunderstorm => {
            cloud(canvas, at(0.5, 0.6), s * 0.8, DARK_CLOUD);
            let mut bolt = BezPath::new();
            bolt.move_to(at(0.52, 0.52));
            bolt.line_to(at(0.38, 0.76));
            bolt.line_to(at(0.5, 0.76));
            bolt.line_to(at(0.42, 0.98));
            bolt.line_to(at(0.64, 0.68));
            bolt.line_to(at(0.52, 0.68));
            bolt.line_to(at(0.6, 0.52));
            bolt.close_path();
            canvas.fill_path(&bolt, BOLT);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_say_what_the_sky_does() {
        assert_eq!(describe(0), (Sky::Clear, "Clear sky"));
        assert_eq!(describe(2).0, Sky::PartlyCloudy);
        assert_eq!(describe(3), (Sky::Cloudy, "Overcast"));
        assert_eq!(describe(45).0, Sky::Fog);
        assert_eq!(describe(53).0, Sky::Drizzle);
        assert_eq!(describe(57).0, Sky::FreezingRain);
        assert_eq!(describe(63), (Sky::Rain, "Rain"));
        assert_eq!(describe(75), (Sky::Snow, "Heavy snow"));
        assert_eq!(describe(81).0, Sky::Showers);
        assert_eq!(describe(86).0, Sky::SnowShowers);
        assert_eq!(describe(99), (Sky::Thunderstorm, "Thunderstorm with hail"));
        // Every code has some description.
        for code in 0..=u8::MAX {
            assert!(!describe(code).1.is_empty());
        }
    }
}

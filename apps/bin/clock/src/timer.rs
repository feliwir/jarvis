//! The timer: counts down from a length, and says when the time is up.

use std::f64::consts::TAU;
use std::time::{Duration, Instant};

use gfx::palette::*;
use gfx::{TextStyle, Vec2};
use ui::*;

/// A length as people write it: `30m`, `1h30m`, `90s`, `1.5h`,
/// `25 min`, `1 hour 20 minutes`, `1:30` (minutes and seconds),
/// `1:30:00`, or a bare number of minutes.
pub fn parse_duration(text: &str) -> Result<Duration, String> {
    let text = text.trim().to_lowercase();
    let bad = || format!("{text:?} is not a length of time; write it like 30m, 1h30m, 90s or 1:30");
    if text.is_empty() {
        return Err(bad());
    }
    let seconds = if text.contains(':') {
        // h:mm:ss or m:ss
        let parts: Vec<&str> = text.split(':').collect();
        if parts.len() > 3 || parts.iter().any(|p| p.is_empty()) {
            return Err(bad());
        }
        let mut total = 0.0;
        for part in parts {
            let value: f64 = part.parse().map_err(|_| bad())?;
            total = total * 60.0 + value;
        }
        total
    } else if let Ok(minutes) = text.parse::<f64>() {
        minutes * 60.0
    } else {
        let mut total = 0.0;
        let mut rest = text.as_str();
        loop {
            rest = rest
                .trim_start_matches([' ', ','])
                .trim_start_matches("and ");
            if rest.is_empty() {
                break;
            }
            let number_end = rest
                .find(|c: char| !(c.is_ascii_digit() || c == '.'))
                .unwrap_or(rest.len());
            let value: f64 = rest[..number_end].parse().map_err(|_| bad())?;
            rest = rest[number_end..].trim_start();
            let unit_end = rest
                .find(|c: char| !c.is_ascii_alphabetic())
                .unwrap_or(rest.len());
            let unit = match &rest[..unit_end] {
                "h" | "hr" | "hrs" | "hour" | "hours" => 3600.0,
                "m" | "min" | "mins" | "minute" | "minutes" => 60.0,
                "s" | "sec" | "secs" | "second" | "seconds" => 1.0,
                _ => return Err(bad()),
            };
            total += value * unit;
            rest = &rest[unit_end..];
        }
        total
    };
    if !seconds.is_finite() || seconds < 1.0 || seconds > 100.0 * 3600.0 {
        return Err(format!(
            "a timer runs from a second to 100 hours, not {text:?}"
        ));
    }
    Ok(Duration::from_secs_f64(seconds.round()))
}

/// `m:ss`, or `h:mm:ss` with hours; whole seconds, rounded up, so a
/// timer shows 0:00 only once it is up.
pub fn timer_text(left: Duration) -> String {
    let seconds = left.as_millis().div_ceil(1000);
    let (hours, minutes, seconds) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    }
}

/// Short words for a length: "30 min", "1 h 30 min", "45 s".
pub fn length_text(length: Duration) -> String {
    let seconds = length.as_secs();
    let (hours, minutes, seconds) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    let mut parts = Vec::new();
    if hours > 0 {
        parts.push(format!("{hours} h"));
    }
    if minutes > 0 {
        parts.push(format!("{minutes} min"));
    }
    if seconds > 0 || parts.is_empty() {
        parts.push(format!("{seconds} s"));
    }
    parts.join(" ")
}

#[derive(Debug)]
pub struct Timer {
    /// What it was set to.
    pub length: Duration,
    /// When it is up, while it runs.
    pub ends: Option<Instant>,
    /// What is left, while it is paused.
    pub paused: Duration,
}

impl Default for Timer {
    fn default() -> Self {
        Self::new(Duration::from_secs(5 * 60))
    }
}

impl Timer {
    pub fn new(length: Duration) -> Self {
        Self {
            length,
            ends: None,
            paused: length,
        }
    }

    /// Set to `length` and running.
    pub fn started(length: Duration) -> Self {
        let mut timer = Self::new(length);
        timer.start_pause();
        timer
    }

    pub fn left(&self) -> Duration {
        match self.ends {
            Some(ends) => ends.saturating_duration_since(Instant::now()),
            None => self.paused,
        }
    }

    pub fn running(&self) -> bool {
        self.ends.is_some()
    }

    /// Ran down to nothing (it keeps "running" until reset, so it can
    /// say so).
    pub fn up(&self) -> bool {
        self.left().is_zero()
    }

    /// Whether it was started and not reset.
    pub fn set_going(&self) -> bool {
        self.running() || self.paused < self.length
    }

    pub fn start_pause(&mut self) {
        match self.ends.take() {
            Some(ends) => self.paused = ends.saturating_duration_since(Instant::now()),
            None if self.paused.is_zero() => {}
            None => self.ends = Some(Instant::now() + self.paused),
        }
    }

    pub fn reset(&mut self) {
        *self = Self::new(self.length);
    }
}

/// A ring that empties as `left` runs out of `length`, with the time left
/// in its middle and `below` under it.
pub fn ring<M: 'static>(left: Duration, length: Duration, up: bool, below: String) -> Element<M> {
    Element::new(Ring {
        fraction: if length.is_zero() {
            0.0
        } else {
            left.as_secs_f64() / length.as_secs_f64()
        },
        text: if up {
            "Time's up".into()
        } else {
            timer_text(left)
        },
        up,
        below,
        rect: Rect::ZERO,
    })
}

struct Ring {
    fraction: f64,
    text: String,
    up: bool,
    below: String,
    rect: Rect,
}

impl<M: 'static> Widget<M> for Ring {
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
        let width = 10.0;
        let radius = (self.rect.width().min(self.rect.height()) / 2.0 - width).max(30.0);
        // An arc from twelve o'clock clockwise, `fraction` of a turn, in
        // short straight pieces.
        let arc = |canvas: &mut Canvas, fraction: f64, color| {
            let point = |turn: f64| {
                let angle = turn * TAU;
                centre + Vec2::new(angle.sin() * radius, -angle.cos() * radius)
            };
            let steps = (fraction * 180.0).ceil().max(1.0) as usize;
            for step in 0..steps {
                let from = fraction * step as f64 / steps as f64;
                let to = fraction * (step + 1) as f64 / steps as f64;
                canvas.line(point(from), point(to), width, color);
            }
        };
        arc(canvas, 1.0, SURFACE_HOVER);
        if self.up {
            arc(canvas, 1.0, AMBER[4]);
        } else if self.fraction > 0.0 {
            arc(canvas, self.fraction, ACCENT);
        }
        let size = if self.up {
            radius * 0.26
        } else {
            radius * 0.36
        };
        let style = TextStyle::mono(size as f32).semibold();
        let text = cx.fonts.layout(&self.text, &style, None);
        let text_size = text.size();
        let corner = centre - Vec2::new(text_size.width / 2.0, text_size.height * 0.6);
        canvas.text(&text, corner, if self.up { AMBER[4] } else { TEXT });
        let below = cx.fonts.layout(&self.below, &TextStyle::sans(BODY), None);
        let below_size = below.size();
        let corner = centre + Vec2::new(-below_size.width / 2.0, text_size.height * 0.5);
        canvas.text(&below, corner, TEXT_MUTED);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lengths_are_read() {
        let secs = |text: &str| parse_duration(text).map(|d| d.as_secs());
        assert_eq!(secs("30m"), Ok(1800));
        assert_eq!(secs("30 min"), Ok(1800));
        assert_eq!(secs("30"), Ok(1800));
        assert_eq!(secs("1h30m"), Ok(5400));
        assert_eq!(secs("1 hour and 20 minutes"), Ok(4800));
        assert_eq!(secs("1.5h"), Ok(5400));
        assert_eq!(secs("90s"), Ok(90));
        assert_eq!(secs("1:30"), Ok(90));
        assert_eq!(secs("1:00:00"), Ok(3600));
        assert!(secs("PT30M").is_err());
        assert!(parse_duration("").is_err());
        assert!(parse_duration("0").is_err());
        assert!(parse_duration("soon").is_err());
        assert!(parse_duration("1000h").is_err());
    }

    #[test]
    fn times_are_shown() {
        assert_eq!(timer_text(Duration::from_secs(1800)), "30:00");
        assert_eq!(timer_text(Duration::from_millis(1_799_100)), "30:00");
        assert_eq!(timer_text(Duration::from_millis(100)), "0:01");
        assert_eq!(timer_text(Duration::ZERO), "0:00");
        assert_eq!(timer_text(Duration::from_secs(3725)), "1:02:05");
        assert_eq!(length_text(Duration::from_secs(5400)), "1 h 30 min");
        assert_eq!(length_text(Duration::from_secs(45)), "45 s");
    }

    #[test]
    fn it_counts_down_pauses_and_resets() {
        let mut timer = Timer::started(Duration::from_secs(60));
        assert!(timer.running() && !timer.up());
        timer.start_pause();
        assert!(!timer.running() && timer.set_going());
        let left = timer.left();
        assert!(left <= Duration::from_secs(60) && left > Duration::from_secs(59));
        timer.reset();
        assert!(!timer.set_going());
        assert_eq!(timer.left(), Duration::from_secs(60));
    }
}

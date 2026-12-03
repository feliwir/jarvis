//! A clock in a window: the time on a dial and in digits, the date and
//! the time zone (`TZ`; UTC without it), and a stopwatch with laps.
//!
//! The stopwatch answers the keyboard too: Space starts and stops it,
//! L takes a lap, R resets it.

mod cli;
mod face;

use std::time::{Duration, Instant};

use clap::Parser;
use gfx::TextStyle;
use gfx::palette::*;
use ui::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Clock,
    Stopwatch,
}

#[derive(Clone, Debug)]
enum Message {
    Show(Mode),
    StartStop,
    Lap,
    Reset,
}

/// The local time, broken down.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Now {
    hour: u32,
    minute: u32,
    second: u32,
    weekday: usize,
    day: u32,
    month: usize,
    year: i32,
    zone: String,
}

impl Now {
    fn read() -> Self {
        // SAFETY: `time` with a null pointer only returns the time;
        // `localtime_r` fills `tm`, plain data, and its zone name points
        // to static storage of the C library.
        unsafe {
            let seconds = libc::time(std::ptr::null_mut());
            let mut tm: libc::tm = std::mem::zeroed();
            libc::localtime_r(&seconds, &mut tm);
            let zone = if tm.tm_zone.is_null() {
                "UTC".to_string()
            } else {
                std::ffi::CStr::from_ptr(tm.tm_zone)
                    .to_string_lossy()
                    .into_owned()
            };
            Now {
                hour: tm.tm_hour as u32,
                minute: tm.tm_min as u32,
                second: tm.tm_sec as u32,
                weekday: tm.tm_wday as usize % 7,
                day: tm.tm_mday as u32,
                month: tm.tm_mon as usize % 12,
                year: tm.tm_year + 1900,
                zone,
            }
        }
    }

    fn date(&self) -> String {
        const DAYS: [&str; 7] = [
            "Sunday",
            "Monday",
            "Tuesday",
            "Wednesday",
            "Thursday",
            "Friday",
            "Saturday",
        ];
        const MONTHS: [&str; 12] = [
            "January",
            "February",
            "March",
            "April",
            "May",
            "June",
            "July",
            "August",
            "September",
            "October",
            "November",
            "December",
        ];
        format!(
            "{}, {} {} {}",
            DAYS[self.weekday], self.day, MONTHS[self.month], self.year
        )
    }
}

#[derive(Default)]
struct Stopwatch {
    /// Since when it runs, if it does.
    started: Option<Instant>,
    /// What it counted before it was last started.
    before: Duration,
    /// Each lap's total time.
    laps: Vec<Duration>,
}

impl Stopwatch {
    fn elapsed(&self) -> Duration {
        self.before + self.started.map_or(Duration::ZERO, |start| start.elapsed())
    }
}

/// `m:ss.t`, with hours in front once there are any.
fn stopwatch_text(time: Duration) -> String {
    let tenths = time.as_millis() / 100;
    let (hours, minutes, seconds, tenth) = (
        tenths / 36_000,
        tenths / 600 % 60,
        tenths / 10 % 60,
        tenths % 10,
    );
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}.{tenth}")
    } else {
        format!("{minutes:02}:{seconds:02}.{tenth}")
    }
}

struct Clock {
    mode: Mode,
    now: Now,
    stopwatch: Stopwatch,
    /// What the stopwatch showed when last drawn.
    shown: String,
}

impl App for Clock {
    type Message = Message;

    fn title(&self) -> String {
        match self.mode {
            Mode::Clock => "Clock".into(),
            Mode::Stopwatch => "Stopwatch".into(),
        }
    }

    fn size(&self) -> (u32, u32) {
        (380, 540)
    }

    fn update(&mut self, message: Message) {
        let watch = &mut self.stopwatch;
        match message {
            Message::Show(mode) => self.mode = mode,
            Message::StartStop => match watch.started.take() {
                Some(start) => watch.before += start.elapsed(),
                None => watch.started = Some(Instant::now()),
            },
            Message::Lap => {
                if watch.started.is_some() {
                    let elapsed = watch.elapsed();
                    watch.laps.push(elapsed);
                }
            }
            Message::Reset => {
                if watch.started.is_none() {
                    *watch = Stopwatch::default();
                }
            }
        }
    }

    fn tick(&mut self) -> bool {
        let now = Now::read();
        let mut changed = now != self.now;
        self.now = now;
        let shown = stopwatch_text(self.stopwatch.elapsed());
        if self.mode == Mode::Stopwatch && shown != self.shown {
            changed = true;
        }
        self.shown = shown;
        changed
    }

    fn view(&self) -> Element<Message> {
        let tab = |text: &str, mode: Mode| {
            pressable(
                text_line(text, TextStyle::sans(BODY).semibold(), TEXT)
                    .padding_xy(SPACE_4, SPACE_2)
                    .align_x(0.5),
                Some(Message::Show(mode)),
            )
            .selected(self.mode == mode)
            .radius(RADIUS_PILL)
            .el()
            .grow(1.0)
        };
        let tabs = row(
            SPACE_2,
            vec![tab("Clock", Mode::Clock), tab("Stopwatch", Mode::Stopwatch)],
        )
        .el()
        .padding_xy(SPACE_4, SPACE_2);
        let body = match self.mode {
            Mode::Clock => self.clock(),
            Mode::Stopwatch => self.stopwatch(),
        };
        on_keys(
            column(0.0, vec![title_bar(self.title()), tabs, body.grow(1.0)]).el(),
            |event| match event {
                Event::Text(text) => match text.as_str() {
                    " " => Some(Message::StartStop),
                    "l" | "L" => Some(Message::Lap),
                    "r" | "R" => Some(Message::Reset),
                    _ => None,
                },
                _ => None,
            },
        )
    }
}

impl Clock {
    fn clock(&self) -> Element<Message> {
        let now = &self.now;
        column(
            SPACE_2,
            vec![
                face::face(now.hour, now.minute, now.second).grow(1.0),
                text_line(
                    format!("{:02}:{:02}:{:02}", now.hour, now.minute, now.second),
                    TextStyle::sans(DISPLAY).semibold(),
                    TEXT,
                )
                .align_x(0.5),
                text_styled(
                    format!("{} · {}", now.date(), now.zone),
                    TextStyle::sans(BODY),
                    TEXT_MUTED,
                )
                .align_x(0.5),
            ],
        )
        .el()
        .padding(SPACE_4)
    }

    fn stopwatch(&self) -> Element<Message> {
        let watch = &self.stopwatch;
        let running = watch.started.is_some();
        let time = text_line(
            stopwatch_text(watch.elapsed()),
            TextStyle::mono(DISPLAY * 1.4),
            TEXT,
        )
        .align_x(0.5)
        .padding_xy(0.0, SPACE_6);
        let buttons = row(
            SPACE_3,
            vec![
                if running {
                    button("Lap", Some(Message::Lap)).el().grow(1.0)
                } else {
                    button(
                        "Reset",
                        (watch.elapsed() > Duration::ZERO).then_some(Message::Reset),
                    )
                    .el()
                    .grow(1.0)
                },
                button(
                    if running { "Stop" } else { "Start" },
                    Some(Message::StartStop),
                )
                .kind(if running {
                    ButtonKind::Danger
                } else {
                    ButtonKind::Primary
                })
                .el()
                .grow(1.0),
            ],
        )
        .el();
        // Laps, newest first: each one's own time and the total.
        let mut laps: Vec<Element<Message>> = Vec::new();
        for (index, total) in watch.laps.iter().enumerate().rev() {
            let previous = index
                .checked_sub(1)
                .map_or(Duration::ZERO, |i| watch.laps[i]);
            laps.push(
                row(
                    SPACE_3,
                    vec![
                        text_styled(
                            format!("Lap {}", index + 1),
                            TextStyle::sans(BODY),
                            TEXT_MUTED,
                        )
                        .grow(1.0),
                        text_styled(
                            stopwatch_text(*total - previous),
                            TextStyle::mono(BODY),
                            TEXT,
                        ),
                        text_styled(stopwatch_text(*total), TextStyle::mono(BODY), TEXT_MUTED),
                    ],
                )
                .el()
                .padding_xy(SPACE_2, SPACE_1),
            );
        }
        if laps.is_empty() {
            laps.push(
                text_styled(
                    "Space starts and stops, L takes a lap, R resets.",
                    TextStyle::sans(LABEL),
                    TEXT_MUTED,
                )
                .align_x(0.5),
            );
        }
        column(
            SPACE_3,
            vec![time, buttons, scroll(column(0.0, laps).el()).el().grow(1.0)],
        )
        .el()
        .padding(SPACE_4)
    }
}

fn main() {
    let cli = cli::Cli::parse();
    let now = Now::read();
    let mut app = Clock {
        mode: Mode::Clock,
        now,
        stopwatch: Stopwatch::default(),
        shown: String::new(),
    };
    if cli.stopwatch {
        app.mode = Mode::Stopwatch;
        app.stopwatch.started = Some(Instant::now());
    }
    if let Err(error) = ui::wayland::run(app) {
        eprintln!("clock: {error:?}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stopwatch_times() {
        assert_eq!(stopwatch_text(Duration::from_millis(0)), "00:00.0");
        assert_eq!(stopwatch_text(Duration::from_millis(83_456)), "01:23.4");
        assert_eq!(
            stopwatch_text(Duration::from_secs(3 * 3600 + 5)),
            "3:00:05.0"
        );
    }

    #[test]
    fn the_clock_is_drawn() {
        let app = Clock {
            mode: Mode::Clock,
            now: Now {
                hour: 10,
                minute: 9,
                second: 30,
                weekday: 4,
                day: 3,
                month: 11,
                year: 2026,
                zone: "UTC".into(),
            },
            stopwatch: Stopwatch::default(),
            shown: String::new(),
        };
        assert_eq!(app.now.date(), "Thursday, 3 December 2026");
        let (width, height) = app.size();
        let mut fonts = Fonts::new();
        let mut state = State::default();
        let pixels = render(
            &app,
            Size::new(width as f64, height as f64),
            &mut fonts,
            &mut state,
        );
        if let Ok(path) = std::env::var("UI_PNG") {
            let file = std::fs::File::create(path).unwrap();
            let mut encoder = png::Encoder::new(file, width, height);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            encoder
                .write_header()
                .unwrap()
                .write_image_data(&pixels)
                .unwrap();
        }
        // The second hand is red.
        let red = pixels
            .chunks(4)
            .filter(|p| p[..3] == [0xef, 0x44, 0x44])
            .count();
        assert!(red > 20, "{red} red pixels");
    }
}

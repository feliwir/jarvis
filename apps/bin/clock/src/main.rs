//! A clock in a window: the time on a dial and in digits, the date and
//! the time zone (`TZ`; UTC without it), a timer, and a stopwatch with
//! laps.
//!
//! The timer and the stopwatch answer the keyboard too: Space starts and
//! stops them, R resets them, L takes a lap.

mod cli;
mod face;
mod report;
mod timer;

use std::time::{Duration, Instant};

use clap::Parser;
use gfx::TextStyle;
use gfx::palette::*;
use ui::*;

use timer::Timer;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Clock,
    Timer,
    Stopwatch,
}

#[derive(Clone, Debug)]
enum Message {
    Show(Mode),
    StartStop,
    Lap,
    Reset,
    /// The timer set to a length, not running.
    SetTimer(Duration),
    TypeLength(String),
    SetTyped,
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
        Self::at(unix_time())
    }

    /// The local time at `seconds` since 1970 (UTC).
    fn at(seconds: i64) -> Self {
        let seconds = seconds as libc::time_t;
        // SAFETY: `localtime_r` fills `tm`, plain data, and its zone name
        // points to static storage of the C library.
        unsafe {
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

/// Seconds since 1970 (UTC), now.
fn unix_time() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_secs() as i64)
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
    timer: Timer,
    /// Whether the timer has run out (and the window was shown it).
    rang: bool,
    /// A length being typed for the timer, and what is wrong with it.
    typed: String,
    typed_problem: Option<String>,
    /// What the stopwatch and timer showed when last drawn.
    shown: String,
}

impl App for Clock {
    type Message = Message;

    fn title(&self) -> String {
        match self.mode {
            Mode::Clock => "Clock".into(),
            Mode::Timer if self.timer.running() && self.timer.up() => "Time's up — Timer".into(),
            Mode::Timer if self.timer.set_going() => {
                format!("{} — Timer", timer::timer_text(self.timer.left()))
            }
            Mode::Timer => "Timer".into(),
            Mode::Stopwatch => "Stopwatch".into(),
        }
    }

    fn size(&self) -> (u32, u32) {
        (380, 540)
    }

    fn embedded_size(&self) -> (u32, u32) {
        (440, 180)
    }

    fn update(&mut self, message: Message) {
        let watch = &mut self.stopwatch;
        match message {
            Message::Show(mode) => self.mode = mode,
            Message::StartStop if self.mode == Mode::Timer => {
                if self.timer.up() {
                    self.timer.reset();
                } else {
                    self.timer.start_pause();
                }
            }
            Message::Reset if self.mode == Mode::Timer => self.timer.reset(),
            Message::Lap if self.mode == Mode::Timer => {}
            Message::SetTimer(length) => {
                self.timer = Timer::new(length);
                self.typed_problem = None;
            }
            Message::TypeLength(text) => {
                self.typed = text;
                self.typed_problem = None;
            }
            Message::SetTyped => match timer::parse_duration(&self.typed) {
                Ok(length) => {
                    self.timer = Timer::started(length);
                    self.typed.clear();
                    self.typed_problem = None;
                }
                Err(why) => self.typed_problem = Some(why),
            },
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
        // A timer that ran out is shown, whatever was.
        if self.timer.running() && self.timer.up() && self.mode != Mode::Timer && !self.rang {
            self.mode = Mode::Timer;
            changed = true;
        }
        self.rang = self.timer.running() && self.timer.up();
        let shown = match self.mode {
            Mode::Clock => String::new(),
            // Blinks once it is up.
            Mode::Timer if self.rang => format!("{}", self.now.second % 2),
            Mode::Timer => timer::timer_text(self.timer.left()),
            Mode::Stopwatch => stopwatch_text(self.stopwatch.elapsed()),
        };
        if shown != self.shown {
            changed = true;
        }
        self.shown = shown;
        changed
    }

    fn view(&self) -> Element<Message> {
        if ui::embedded() {
            return self.compact();
        }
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
            vec![
                tab("Clock", Mode::Clock),
                tab("Timer", Mode::Timer),
                tab("Stopwatch", Mode::Stopwatch),
            ],
        )
        .el()
        .padding_xy(SPACE_4, SPACE_2);
        let body = match self.mode {
            Mode::Clock => self.clock(),
            Mode::Timer => self.timer(),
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
    fn new(now: Now) -> Self {
        Self {
            mode: Mode::Clock,
            now,
            stopwatch: Stopwatch::default(),
            timer: Timer::default(),
            rang: false,
            typed: String::new(),
            typed_problem: None,
            shown: String::new(),
        }
    }

    /// Shown inside the assistant's chat: the timer or the stopwatch if
    /// it was opened with one, else the time, small. Moved to the
    /// desktop, the same timer goes on in the full view.
    fn compact(&self) -> Element<Message> {
        let big = |text: String, color| {
            text_line(text, TextStyle::mono(DISPLAY * 1.4).semibold(), color).align_x(0.5)
        };
        let muted = |text: String| text_line(text, TextStyle::sans(BODY), TEXT_MUTED).align_x(0.5);
        // Side by side, in the middle.
        let centred = |buttons: Vec<Element<Message>>| {
            let mut items = vec![spacer()];
            items.extend(buttons);
            items.push(spacer());
            row(SPACE_3, items).el()
        };
        let items = match self.mode {
            Mode::Timer => {
                let timer = &self.timer;
                let up = timer.running() && timer.up();
                let length = timer::length_text(timer.length);
                let (time, below) = if up {
                    // Blinking, as in the window.
                    let color = if self.now.second % 2 == 1 {
                        TEXT_MUTED
                    } else {
                        AMBER[4]
                    };
                    (
                        text_line(
                            "Time's up",
                            TextStyle::sans(DISPLAY * 1.2).semibold(),
                            color,
                        )
                        .align_x(0.5),
                        format!("{length} are over"),
                    )
                } else {
                    let below = if timer.running() {
                        let ends = Now::at(unix_time() + timer.left().as_secs() as i64);
                        format!(
                            "Timer of {length} · ends at {:02}:{:02}",
                            ends.hour, ends.minute
                        )
                    } else if timer.set_going() {
                        format!("Timer of {length} · paused")
                    } else {
                        format!("Timer of {length}")
                    };
                    (big(timer::timer_text(timer.left()), TEXT), below)
                };
                let buttons = centred(vec![
                    button("Reset", timer.set_going().then_some(Message::Reset)).el(),
                    button(
                        if up {
                            "Done"
                        } else if timer.running() {
                            "Pause"
                        } else if timer.set_going() {
                            "Resume"
                        } else {
                            "Start"
                        },
                        Some(Message::StartStop),
                    )
                    .kind(if timer.running() && !up {
                        ButtonKind::Regular
                    } else {
                        ButtonKind::Primary
                    })
                    .el(),
                ]);
                vec![time, muted(below), buttons]
            }
            Mode::Stopwatch => {
                let watch = &self.stopwatch;
                let running = watch.started.is_some();
                let laps = match watch.laps.len() {
                    0 => "Stopwatch".to_string(),
                    1 => "Stopwatch · 1 lap".to_string(),
                    n => format!("Stopwatch · {n} laps"),
                };
                let buttons = centred(vec![
                    if running {
                        button("Lap", Some(Message::Lap)).el()
                    } else {
                        button(
                            "Reset",
                            (watch.elapsed() > Duration::ZERO).then_some(Message::Reset),
                        )
                        .el()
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
                    .el(),
                ]);
                vec![
                    big(stopwatch_text(watch.elapsed()), TEXT),
                    muted(laps),
                    buttons,
                ]
            }
            Mode::Clock => {
                let now = &self.now;
                vec![
                    big(
                        format!("{:02}:{:02}:{:02}", now.hour, now.minute, now.second),
                        TEXT,
                    ),
                    muted(format!("{} · {}", now.date(), now.zone)),
                ]
            }
        };
        let (_, height) = self.embedded_size();
        column(SPACE_3, items)
            .el()
            .center()
            .padding(SPACE_4)
            .height(height as f64)
            .background(SURFACE)
            .el()
    }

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

    fn timer(&self) -> Element<Message> {
        let timer = &self.timer;
        let up = timer.running() && timer.up();
        let below = if up {
            format!("{} are over", timer::length_text(timer.length))
        } else if timer.running() {
            format!("of {}", timer::length_text(timer.length))
        } else if timer.set_going() {
            "Paused".into()
        } else {
            format!("Set to {}", timer::length_text(timer.length))
        };
        // Blinking once it is up: the ring is drawn every other second.
        let ring = if up && self.now.second % 2 == 1 {
            timer::ring(Duration::ZERO, timer.length, false, below)
        } else {
            timer::ring(timer.left(), timer.length, up, below)
        };
        let buttons = row(
            SPACE_3,
            vec![
                spacer(),
                button("Reset", timer.set_going().then_some(Message::Reset)).el(),
                button(
                    if up {
                        "Done"
                    } else if timer.running() {
                        "Pause"
                    } else if timer.set_going() {
                        "Resume"
                    } else {
                        "Start"
                    },
                    Some(Message::StartStop),
                )
                .kind(if timer.running() && !up {
                    ButtonKind::Regular
                } else {
                    ButtonKind::Primary
                })
                .el(),
                spacer(),
            ],
        )
        .el();
        let preset = |label: &str, minutes: u64| {
            button(
                label,
                Some(Message::SetTimer(Duration::from_secs(minutes * 60))),
            )
            .kind(ButtonKind::Subtle)
            .el()
            .grow(1.0)
        };
        let presets = row(
            SPACE_1,
            vec![
                preset("1 min", 1),
                preset("5 min", 5),
                preset("10 min", 10),
                preset("30 min", 30),
                preset("1 h", 60),
            ],
        )
        .el();
        let typed = text_input(&self.typed, "Or type a length: 25m, 1h30m, 1:30", |text| {
            Message::TypeLength(text)
        })
        .on_submit(Message::SetTyped)
        .el();
        let mut items = vec![ring.grow(1.0), buttons];
        if !timer.set_going() {
            items.push(presets);
            items.push(typed);
            if let Some(problem) = &self.typed_problem {
                items.push(text_styled(problem.clone(), TextStyle::sans(LABEL), RED[4]));
            }
        }
        column(SPACE_3, items).el().padding(SPACE_4)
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
    if cli.print {
        std::process::exit(report::run(cli.timer));
    }
    let mut app = Clock::new(Now::read());
    if cli.stopwatch {
        app.mode = Mode::Stopwatch;
        app.stopwatch.started = Some(Instant::now());
    }
    if let Some(length) = cli.timer {
        match timer::parse_duration(&length) {
            Ok(length) => {
                app.mode = Mode::Timer;
                app.timer = Timer::started(length);
            }
            Err(why) => {
                eprintln!("clock: {why}");
                std::process::exit(2);
            }
        }
    }
    if let Err(error) = ui::wayland::run(app) {
        eprintln!("clock: {error:?}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Whether views are embedded is the whole program's: drawing tests
    /// take turns.
    static DRAWING: std::sync::Mutex<()> = std::sync::Mutex::new(());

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
        let _turn = DRAWING.lock().unwrap_or_else(|e| e.into_inner());
        let mut app = Clock::new(Now {
            hour: 10,
            minute: 9,
            second: 30,
            weekday: 4,
            day: 3,
            month: 11,
            year: 2026,
            zone: "UTC".into(),
        });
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

        // A 30 minute timer, as `clock --timer 30m` starts it.
        app.mode = Mode::Timer;
        app.timer = Timer::started(timer::parse_duration("30m").unwrap());
        app.timer.start_pause();
        assert_eq!(app.title(), "30:00 — Timer");
        let pixels = render(
            &app,
            Size::new(width as f64, height as f64),
            &mut fonts,
            &mut state,
        );
        let idle = Clock {
            mode: Mode::Timer,
            ..Clock::new(app.now.clone())
        };
        if let Ok(path) = std::env::var("UI_PNG_IDLE") {
            let pixels = render(
                &idle,
                Size::new(width as f64, height as f64),
                &mut fonts,
                &mut state,
            );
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
        if let Ok(path) = std::env::var("UI_PNG_TIMER") {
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
        // The full ring, in the accent colour.
        let accent = pixels
            .chunks(4)
            .filter(|p| p[..3] == [0x3b, 0x82, 0xf6])
            .count();
        assert!(accent > 500, "{accent} accent pixels");
    }

    /// Small, as the assistant's chat shows it: the time, a running
    /// timer, one that is up, and the stopwatch.
    #[test]
    fn the_compact_views_are_drawn() {
        let _turn = DRAWING.lock().unwrap_or_else(|e| e.into_inner());
        let mut app = Clock::new(Now {
            hour: 17,
            minute: 5,
            second: 30,
            weekday: 5,
            day: 4,
            month: 11,
            year: 2026,
            zone: "CET".into(),
        });
        let (width, height) = app.embedded_size();
        let mut fonts = Fonts::new();
        let mut state = State::default();
        let mut draw = |app: &Clock, name: &str| {
            ui::set_embedded(true);
            let pixels = render(
                app,
                Size::new(width as f64, height as f64),
                &mut fonts,
                &mut state,
            );
            ui::set_embedded(false);
            if let Ok(dir) = std::env::var("UI_PNG_DIR") {
                let file = std::fs::File::create(format!("{dir}/clock-{name}.png")).unwrap();
                let mut encoder = png::Encoder::new(file, width, height);
                encoder.set_color(png::ColorType::Rgba);
                encoder.set_depth(png::BitDepth::Eight);
                encoder
                    .write_header()
                    .unwrap()
                    .write_image_data(&pixels)
                    .unwrap();
            }
            pixels
        };
        let count = |pixels: &[u8], [r, g, b]: [u8; 3]| {
            pixels.chunks(4).filter(|p| p[..3] == [r, g, b]).count()
        };
        draw(&app, "compact-clock");

        // `clock --timer=5m`, as the chat starts it: the Pause button is
        // there, Reset in the accent's absence.
        app.mode = Mode::Timer;
        app.timer = Timer::started(Duration::from_secs(5 * 60));
        let pixels = draw(&app, "compact-timer");
        let paused = draw(
            &Clock {
                mode: Mode::Timer,
                timer: {
                    let mut timer = Timer::started(Duration::from_secs(25 * 60));
                    timer.start_pause();
                    timer
                },
                ..Clock::new(app.now.clone())
            },
            "compact-paused",
        );
        // Paused, Resume is the main action: filled with the accent.
        assert!(count(&paused, [0x3b, 0x82, 0xf6]) > count(&pixels, [0x3b, 0x82, 0xf6]) + 500);

        // Run out: in amber, on even seconds.
        app.now.second = 30;
        app.timer.ends = Some(Instant::now());
        let pixels = draw(&app, "compact-up");
        let amber = AMBER[4];
        assert!(count(&pixels, [amber.r, amber.g, amber.b]) > 100);

        app.mode = Mode::Stopwatch;
        app.stopwatch.before = Duration::from_millis(83_456);
        app.stopwatch.laps = vec![Duration::from_secs(40)];
        draw(&app, "compact-stopwatch");
    }
}

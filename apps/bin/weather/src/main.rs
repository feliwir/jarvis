//! The weather in a window: now, the next 24 hours and the coming week for
//! a place chosen by name, from Open-Meteo over the network.
//!
//! Requests run on threads of their own, so the window never waits on the
//! network; their answers are picked up between frames. The place and the
//! unit are remembered (see `settings`), and the forecast is fetched again
//! every 20 minutes while the window is open.

mod api;
mod cli;
mod report;
mod settings;
mod sky;
mod strip;

use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use clap::Parser;
use gfx::TextStyle;
use gfx::palette::*;
use ui::*;

use api::{Forecast, Place, Problem};
use settings::Settings;

/// How often the forecast is fetched again.
const REFRESH: Duration = Duration::from_secs(20 * 60);

#[derive(Clone, Debug)]
enum Message {
    Type(String),
    Search,
    /// One of the places found.
    Choose(usize),
    /// Look for another place.
    ChangePlace,
    /// Back to the place there was.
    KeepPlace,
    Refresh,
    Fahrenheit(bool),
}

/// Work for a thread.
#[derive(Clone, Debug, PartialEq)]
enum Job {
    /// Places with this name; the best one is chosen at once if `first`.
    Search {
        name: String,
        first: bool,
    },
    Forecast(Place),
}

/// A thread's answer.
#[derive(Debug)]
enum Reply {
    Found(Result<Vec<Place>, Problem>),
    Forecast(Result<Forecast, Problem>),
}

/// A thread's answer, with its job's ticket.
type Answer = (u64, Reply);

/// Looking for a place.
#[derive(Default)]
struct Search {
    typed: String,
    /// What was last searched for, once its answer came.
    asked: Option<String>,
    found: Vec<Place>,
    busy: bool,
    problem: Option<Problem>,
    /// Choose the best match as soon as it comes (`--place`).
    first: bool,
}

struct Weather {
    settings: Settings,
    /// Where the settings are kept; none in tests.
    store: Option<PathBuf>,
    /// Shown instead of the weather while a place is being chosen.
    choosing: bool,
    search: Search,
    forecast: Option<Forecast>,
    /// Waiting for a forecast, and what went wrong with the last.
    loading: bool,
    problem: Option<Problem>,
    /// When the forecast was last asked for.
    asked_at: Option<Instant>,
    /// Jobs not yet given to a thread, with their tickets; replies with an
    /// older ticket than the newest of their kind are stale.
    outbox: Vec<(u64, Job)>,
    ticket: u64,
    search_ticket: u64,
    forecast_ticket: u64,
    sender: Sender<Answer>,
    replies: Receiver<Answer>,
}

impl Weather {
    fn new(settings: Settings, store: Option<PathBuf>) -> Self {
        let (sender, replies) = channel();
        Self {
            choosing: settings.place.is_none(),
            settings,
            store,
            search: Search::default(),
            forecast: None,
            loading: false,
            problem: None,
            asked_at: None,
            outbox: Vec::new(),
            ticket: 0,
            search_ticket: 0,
            forecast_ticket: 0,
            sender,
            replies,
        }
    }

    fn ask(&mut self, job: Job) {
        self.ticket += 1;
        match &job {
            Job::Search { .. } => {
                self.search_ticket = self.ticket;
                self.search.busy = true;
                self.search.problem = None;
            }
            Job::Forecast(_) => {
                self.forecast_ticket = self.ticket;
                self.loading = true;
                self.asked_at = Some(Instant::now());
            }
        }
        self.outbox.push((self.ticket, job));
    }

    fn fetch(&mut self) {
        if let Some(place) = self.settings.place.clone() {
            self.ask(Job::Forecast(place));
        }
    }

    /// Starts the jobs waiting, each on a thread of its own.
    fn send(&mut self) {
        for (ticket, job) in self.outbox.drain(..) {
            let replies = self.sender.clone();
            std::thread::spawn(move || {
                let reply = match job {
                    Job::Search { name, .. } => Reply::Found(api::search(&name)),
                    Job::Forecast(place) => Reply::Forecast(api::forecast(&place)),
                };
                let _ = replies.send((ticket, reply));
            });
        }
    }

    fn receive(&mut self, ticket: u64, reply: Reply) {
        match reply {
            Reply::Found(_) if ticket != self.search_ticket => {}
            Reply::Forecast(_) if ticket != self.forecast_ticket => {}
            Reply::Found(result) => {
                let search = &mut self.search;
                search.busy = false;
                match result {
                    Ok(found) => {
                        search.asked = Some(search.typed.trim().to_string());
                        search.found = found;
                        if search.first && !search.found.is_empty() {
                            self.choose(0);
                        }
                    }
                    Err(problem) => search.problem = Some(problem),
                }
                self.search.first = false;
            }
            Reply::Forecast(result) => {
                self.loading = false;
                match result {
                    Ok(forecast) => {
                        self.forecast = Some(forecast);
                        self.problem = None;
                    }
                    Err(problem) => self.problem = Some(problem),
                }
            }
        }
    }

    fn choose(&mut self, index: usize) {
        let Some(place) = self.search.found.get(index).cloned() else {
            return;
        };
        self.settings.place = Some(place);
        // Shown in the assistant's chat, it shows what was asked about;
        // the place kept for the window stays.
        if !ui::embedded() {
            self.settings.save(self.store.as_ref());
        }
        self.search = Search::default();
        self.choosing = false;
        self.forecast = None;
        self.problem = None;
        self.fetch();
    }

    fn degrees(&self, celsius: f64) -> String {
        degrees(self.temperature(celsius))
    }

    /// `celsius` in the unit shown.
    fn temperature(&self, celsius: f64) -> f64 {
        if self.settings.fahrenheit {
            celsius * 9.0 / 5.0 + 32.0
        } else {
            celsius
        }
    }

    fn wind(&self, km_h: f64) -> String {
        if self.settings.fahrenheit {
            format!("{:.0} mph", km_h * 0.621_371)
        } else {
            format!("{km_h:.0} km/h")
        }
    }
}

/// A temperature, rounded: "21°", "−3°".
fn degrees(value: f64) -> String {
    let value = value.round();
    if value < 0.0 {
        format!("−{:.0}°", -value)
    } else {
        format!("{:.0}°", value.abs())
    }
}

/// Where the wind comes from, as a compass point.
fn compass(degrees: f64) -> &'static str {
    const POINTS: [&str; 8] = ["N", "NE", "E", "SE", "S", "SW", "W", "NW"];
    POINTS[((degrees.rem_euclid(360.0) + 22.5) / 45.0) as usize % 8]
}

/// "15:45" from a local time like `2026-12-04T15:45`.
fn clock(time: &str) -> &str {
    time.split('T').nth(1).unwrap_or(time)
}

/// "Today", or the weekday of a date like `2026-12-04`, shortened.
fn day_name(date: &str, index: usize) -> String {
    if index == 0 {
        return "Today".into();
    }
    let mut parts = date.split('-').map(|p| p.parse::<i64>().unwrap_or(1));
    let (year, month, day) = (
        parts.next().unwrap_or(1970),
        parts.next().unwrap_or(1),
        parts.next().unwrap_or(1),
    );
    // Days since 1970-01-01, a Thursday (H. Hinnant's days_from_civil).
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let year_of_era = y - era * 400;
    let day_of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    let days = era * 146_097 + day_of_era - 719_468;
    const NAMES: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    format!("{} {day}", NAMES[(days + 4).rem_euclid(7) as usize])
}

impl App for Weather {
    type Message = Message;

    fn title(&self) -> String {
        match &self.settings.place {
            Some(place) if !self.choosing => format!("{} — Weather", place.name),
            _ => "Weather".into(),
        }
    }

    fn size(&self) -> (u32, u32) {
        (560, 720)
    }

    fn embedded_size(&self) -> (u32, u32) {
        (440, 250)
    }

    fn update(&mut self, message: Message) {
        match message {
            Message::Type(text) => self.search.typed = text,
            Message::Search => {
                let name = self.search.typed.trim().to_string();
                if !name.is_empty() {
                    self.ask(Job::Search { name, first: false });
                }
            }
            Message::Choose(index) => self.choose(index),
            Message::ChangePlace => {
                self.choosing = true;
                self.search = Search::default();
            }
            Message::KeepPlace => {
                if self.settings.place.is_some() {
                    self.choosing = false;
                }
            }
            Message::Refresh => self.fetch(),
            Message::Fahrenheit(on) => {
                self.settings.fahrenheit = on;
                self.settings.save(self.store.as_ref());
            }
        }
    }

    fn tick(&mut self) -> bool {
        let mut changed = false;
        while let Ok((ticket, reply)) = self.replies.try_recv() {
            self.receive(ticket, reply);
            changed = true;
        }
        let due = self.asked_at.is_none_or(|at| at.elapsed() >= REFRESH);
        if due && !self.loading && self.settings.place.is_some() {
            self.fetch();
            changed = true;
        }
        self.send();
        changed
    }

    fn view(&self) -> Element<Message> {
        // Shown in the chat, the place it was given is looked up first;
        // if that finds nothing, the places to choose from.
        if ui::embedded() && (!self.choosing || self.search.first) {
            return self.compact();
        }
        let body = if self.choosing {
            self.chooser()
        } else {
            self.weather()
        };
        on_keys(
            column(0.0, vec![title_bar(self.title()), body.grow(1.0)]).el(),
            |event| match event {
                Event::Key(Key::Escape) => Some(Message::KeepPlace),
                Event::Key(Key::Function(5)) => Some(Message::Refresh),
                _ => None,
            },
        )
    }
}

impl Weather {
    /// Shown inside the assistant's chat: the weather now and over the
    /// next hours, small.
    fn compact(&self) -> Element<Message> {
        if self.choosing {
            return text_styled(
                format!("Looking up {}…", self.search.typed.trim()),
                TextStyle::sans(BODY),
                TEXT_MUTED,
            )
            .padding(SPACE_4);
        }
        let Some(place) = &self.settings.place else {
            return spacer();
        };
        let Some(forecast) = &self.forecast else {
            let text = match &self.problem {
                Some(problem) if !self.loading => format!("No weather to show: {problem}"),
                _ => format!("Getting the weather for {}…", place.name),
            };
            return text_styled(text, TextStyle::sans(BODY), TEXT_MUTED).padding(SPACE_4);
        };
        let now = &forecast.current;
        let (_, sky_text) = sky::describe(now.code);
        let whereabouts = place.whereabouts();
        let current = row(
            SPACE_3,
            vec![
                sky::icon(now.code, now.day, 64.0),
                column(
                    0.0,
                    vec![
                        text_line(
                            if whereabouts.is_empty() {
                                place.name.clone()
                            } else {
                                format!("{} · {whereabouts}", place.name)
                            },
                            TextStyle::sans(LABEL),
                            TEXT_MUTED,
                        ),
                        text_line(
                            self.degrees(now.temperature),
                            TextStyle::sans(DISPLAY).semibold(),
                            TEXT,
                        ),
                        text_line(
                            format!(
                                "{sky_text} · Feels like {} · Wind {}",
                                self.degrees(now.feels_like),
                                self.wind(now.wind_speed)
                            ),
                            TextStyle::sans(BODY),
                            TEXT,
                        ),
                    ],
                )
                .el(),
            ],
        )
        .cross(Cross::Center)
        .el();
        let slots = forecast
            .hours
            .iter()
            .take(12)
            .enumerate()
            .map(|(i, hour)| strip::Slot {
                label: if i == 0 {
                    "Now".into()
                } else {
                    clock(&hour.time).get(..2).unwrap_or("").to_string()
                },
                temperature: self.temperature(hour.temperature),
                code: hour.code,
                day: hour.day,
                chance: hour.precipitation_chance,
            })
            .collect();
        let (_, height) = self.embedded_size();
        column(SPACE_3, vec![current, strip::strip(slots)])
            .el()
            .padding(SPACE_3)
            .height(height as f64)
            .background(SURFACE)
            .el()
    }

    /// Asking where: a field, and the places found.
    fn chooser(&self) -> Element<Message> {
        let search = &self.search;
        let mut items: Vec<Element<Message>> = Vec::new();
        if self.settings.place.is_none() {
            items.push(sky::icon(2, true, 96.0).align_x(0.5));
            items.push(
                text_line("Where are you?", TextStyle::sans(HEADLINE).semibold(), TEXT)
                    .align_x(0.5),
            );
            items.push(
                text_styled(
                    "Type a town or city and press Enter to see its weather.",
                    TextStyle::sans(BODY),
                    TEXT_MUTED,
                )
                .align_x(0.5),
            );
        } else {
            items.push(text_line(
                "Choose a place",
                TextStyle::sans(TITLE).semibold(),
                TEXT,
            ));
        }
        items.push(
            row(
                SPACE_2,
                vec![
                    text_input(&search.typed, "Berlin, or Paris, Texas", Message::Type)
                        .on_submit(Message::Search)
                        .autofocus()
                        .el()
                        .grow(1.0),
                    button(
                        "Search",
                        (!search.typed.trim().is_empty()).then_some(Message::Search),
                    )
                    .kind(ButtonKind::Primary)
                    .el(),
                ],
            )
            .el(),
        );
        let note = |text: String, color| text_styled(text, TextStyle::sans(BODY), color);
        if search.busy {
            items.push(note("Searching…".into(), TEXT_MUTED));
        } else if let Some(problem) = &search.problem {
            items.push(note(problem.to_string(), RED[4]));
        } else if let Some(asked) = &search.asked
            && search.found.is_empty()
        {
            items.push(note(
                format!("No place called “{asked}” was found. Check the spelling, or try a larger town nearby."),
                TEXT_MUTED,
            ));
        }
        for (index, place) in search.found.iter().enumerate() {
            items.push(
                pressable(
                    column(
                        SPACE_1,
                        vec![
                            text_line(&place.name, TextStyle::sans(BODY).semibold(), TEXT),
                            text_line(place.whereabouts(), TextStyle::sans(LABEL), TEXT_MUTED),
                        ],
                    )
                    .el()
                    .padding_xy(SPACE_3, SPACE_2),
                    Some(Message::Choose(index)),
                )
                .radius(RADIUS_SMALL)
                .el(),
            );
        }
        if self.settings.place.is_some() {
            items.push(
                row(
                    0.0,
                    vec![
                        spacer(),
                        button("Cancel", Some(Message::KeepPlace))
                            .kind(ButtonKind::Subtle)
                            .el(),
                    ],
                )
                .el(),
            );
        }
        let centred = self.settings.place.is_none();
        let column = column(SPACE_3, items).el().padding(SPACE_6);
        if centred {
            column.align(0.5, 0.35)
        } else {
            column
        }
    }

    /// The place's weather, or why there is none yet.
    fn weather(&self) -> Element<Message> {
        let Some(place) = &self.settings.place else {
            return spacer();
        };
        let unit = |text: &str, fahrenheit: bool| {
            pressable(
                text_line(text, TextStyle::sans(LABEL).semibold(), TEXT)
                    .padding_xy(SPACE_2, SPACE_1),
                Some(Message::Fahrenheit(fahrenheit)),
            )
            .selected(self.settings.fahrenheit == fahrenheit)
            .radius(RADIUS_PILL)
            .el()
        };
        let header = row(
            SPACE_2,
            vec![
                column(
                    0.0,
                    vec![
                        text_line(&place.name, TextStyle::sans(HEADLINE).semibold(), TEXT),
                        text_line(place.whereabouts(), TextStyle::sans(LABEL), TEXT_MUTED),
                    ],
                )
                .el()
                .grow(1.0),
                unit("°C", false),
                unit("°F", true),
                button("Refresh", (!self.loading).then_some(Message::Refresh))
                    .kind(ButtonKind::Subtle)
                    .el(),
                button("Change place", Some(Message::ChangePlace))
                    .kind(ButtonKind::Subtle)
                    .el(),
            ],
        )
        .cross(Cross::Center)
        .el();
        let Some(forecast) = &self.forecast else {
            // Nothing to show yet: waiting, or why not.
            let mut items = vec![header, spacer()];
            match &self.problem {
                Some(problem) if !self.loading => {
                    items.push(
                        text_line(
                            "No weather to show",
                            TextStyle::sans(TITLE).semibold(),
                            TEXT,
                        )
                        .align_x(0.5),
                    );
                    items.push(
                        text_styled(problem.to_string(), TextStyle::sans(BODY), TEXT_MUTED)
                            .align_x(0.5),
                    );
                    items.push(
                        button("Try again", Some(Message::Refresh))
                            .kind(ButtonKind::Primary)
                            .el()
                            .align_x(0.5),
                    );
                }
                _ => items.push(
                    text_line(
                        format!("Getting the weather for {}…", place.name),
                        TextStyle::sans(BODY),
                        TEXT_MUTED,
                    )
                    .align_x(0.5),
                ),
            }
            items.push(spacer());
            return column(SPACE_3, items).el().padding(SPACE_4);
        };
        let now = &forecast.current;
        let (_, sky_text) = sky::describe(now.code);
        let current = row(
            SPACE_4,
            vec![
                sky::icon(now.code, now.day, 104.0),
                column(
                    SPACE_1,
                    vec![
                        text_line(
                            self.degrees(now.temperature),
                            TextStyle::sans(DISPLAY * 1.6).semibold(),
                            TEXT,
                        ),
                        text_line(sky_text, TextStyle::sans(TITLE), TEXT),
                    ],
                )
                .el(),
            ],
        )
        .cross(Cross::Center)
        .el();
        let details = text_styled(
            format!(
                "Feels like {} · Wind {} from the {} · Humidity {:.0}%",
                self.degrees(now.feels_like),
                self.wind(now.wind_speed),
                compass(now.wind_direction),
                now.humidity
            ),
            TextStyle::sans(BODY),
            TEXT_MUTED,
        );
        let panel = |title: &str, content: Element<Message>| {
            column(
                SPACE_2,
                vec![
                    text_line(title, TextStyle::sans(LABEL).semibold(), TEXT_MUTED),
                    content,
                ],
            )
            .el()
            .padding(SPACE_4)
            .background(SURFACE)
            .radius(RADIUS_PANEL)
            .el()
        };
        let slots = forecast
            .hours
            .iter()
            .enumerate()
            .map(|(i, hour)| strip::Slot {
                label: if i == 0 {
                    "Now".into()
                } else {
                    clock(&hour.time).get(..2).unwrap_or("").to_string()
                },
                temperature: self.temperature(hour.temperature),
                code: hour.code,
                day: hour.day,
                chance: hour.precipitation_chance,
            })
            .collect();
        let hours = panel("NEXT 24 HOURS", strip::strip(slots));
        let range = forecast
            .days
            .iter()
            .fold((f64::MAX, f64::MIN), |(lo, hi), d| {
                (lo.min(d.low), hi.max(d.high))
            });
        let days = forecast
            .days
            .iter()
            .enumerate()
            .map(|(i, day)| {
                let chance = day
                    .precipitation_chance
                    .filter(|c| *c >= strip::MENTION)
                    .map_or(String::new(), |c| format!("{c:.0}%"));
                row(
                    SPACE_3,
                    vec![
                        text_line(day_name(&day.date, i), TextStyle::sans(BODY), TEXT).width(64.0),
                        sky::icon(day.code, true, 28.0),
                        text_line(chance, TextStyle::sans(LABEL), BLUE[4]).width(36.0),
                        text_line(self.degrees(day.low), TextStyle::sans(BODY), TEXT_MUTED)
                            .align_x(1.0)
                            .width(40.0),
                        strip::range_bar(day.low, day.high, range, day.high),
                        text_line(
                            self.degrees(day.high),
                            TextStyle::sans(BODY).semibold(),
                            TEXT,
                        )
                        .width(40.0),
                    ],
                )
                .cross(Cross::Center)
                .el()
            })
            .collect();
        let week = panel("7 DAYS", column(SPACE_2, days).el());
        let today = forecast.days.first();
        let mut status = format!("At {} local time", clock(&now.time));
        if let Some(today) = today {
            status.push_str(&format!(
                " · Sunrise {} · Sunset {}",
                clock(&today.sunrise),
                clock(&today.sunset)
            ));
        }
        status.push_str(" · Weather data by Open-Meteo.com");
        if self.loading {
            status = "Updating…".into();
        }
        let mut items = vec![header];
        if let Some(problem) = self.problem.as_ref().filter(|_| !self.loading) {
            items.push(
                row(
                    SPACE_3,
                    vec![
                        text_styled(
                            format!("Not updated: {problem}"),
                            TextStyle::sans(LABEL),
                            AMBER[3],
                        )
                        .grow(1.0),
                        button("Try again", Some(Message::Refresh))
                            .kind(ButtonKind::Subtle)
                            .el(),
                    ],
                )
                .cross(Cross::Center)
                .el()
                .padding_xy(SPACE_3, SPACE_1)
                .background(AMBER[10])
                .radius(RADIUS_SMALL)
                .el(),
            );
        }
        items.extend([
            current,
            details,
            hours,
            week,
            text_styled(status, TextStyle::sans(LABEL), TEXT_MUTED),
        ]);
        scroll(column(SPACE_4, items).el().padding(SPACE_4))
            .el()
            .grow(1.0)
    }
}

fn main() {
    let cli = cli::Cli::parse();
    let store = settings::path();
    if cli.report {
        let settings = Settings::load(store.as_ref());
        std::process::exit(report::run(cli.place, settings.place, settings.fahrenheit));
    }
    let mut app = Weather::new(Settings::load(store.as_ref()), store);
    if let Some(place) = cli.place.filter(|p| !p.trim().is_empty()) {
        app.choosing = true;
        app.search.typed = place.clone();
        app.search.first = true;
        app.ask(Job::Search {
            name: place,
            first: true,
        });
    }
    if let Err(error) = ui::wayland::run(app) {
        eprintln!("weather: {error:?}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use api::tests::{FORECAST_JSON, SEARCH_JSON};

    fn draw(app: &Weather, name: &str) -> Vec<u8> {
        let (width, height) = app.size();
        let mut fonts = Fonts::new();
        let mut state = State::default();
        let pixels = render(
            app,
            Size::new(width as f64, height as f64),
            &mut fonts,
            &mut state,
        );
        if let Ok(dir) = std::env::var("UI_PNG_DIR") {
            let file = std::fs::File::create(format!("{dir}/weather-{name}.png")).unwrap();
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
    }

    fn count(pixels: &[u8], color: gfx::Color) -> usize {
        pixels
            .chunks(4)
            .filter(|p| p[..3] == [color.r, color.g, color.b])
            .count()
    }

    #[test]
    fn little_things_are_said_right() {
        assert_eq!(degrees(21.4), "21°");
        assert_eq!(degrees(-0.4), "0°");
        assert_eq!(degrees(-3.6), "−4°");
        assert_eq!(compass(7.0), "N");
        assert_eq!(compass(350.0), "N");
        assert_eq!(compass(100.0), "E");
        assert_eq!(compass(225.0), "SW");
        assert_eq!(clock("2026-12-04T15:45"), "15:45");
        assert_eq!(day_name("2026-12-04", 0), "Today");
        assert_eq!(day_name("2026-12-05", 1), "Sat 5");
        assert_eq!(day_name("2024-02-29", 3), "Thu 29");
        assert_eq!(day_name("2000-01-01", 2), "Sat 1");
    }

    /// `--place`: the search goes out, the best match is chosen and kept,
    /// and its forecast is asked for; stale answers are dropped.
    #[test]
    fn a_place_is_found_chosen_and_its_weather_fetched() {
        let mut app = Weather::new(Settings::default(), None);
        assert!(app.choosing);
        app.search.typed = "Paris, Texas".into();
        app.search.first = true;
        app.ask(Job::Search {
            name: "Paris, Texas".into(),
            first: true,
        });
        let (ticket, job) = app.outbox.pop().unwrap();
        assert!(matches!(job, Job::Search { .. }));
        // An older search's answer changes nothing.
        app.receive(ticket - 1, Reply::Found(Ok(vec![])));
        assert!(app.search.busy);
        let found = api::parse_search(SEARCH_JSON, "Paris, Texas").unwrap();
        app.receive(ticket, Reply::Found(Ok(found)));
        assert!(!app.choosing);
        let place = app.settings.place.clone().unwrap();
        assert_eq!(place.region.as_deref(), Some("Texas"));
        assert_eq!(app.title(), "Paris — Weather");
        let (ticket, job) = app.outbox.pop().unwrap();
        assert_eq!(job, Job::Forecast(place));
        assert!(app.loading);
        app.receive(ticket, Reply::Forecast(Err(Problem::Offline)));
        assert_eq!(app.problem, Some(Problem::Offline));
        app.update(Message::Refresh);
        let (ticket, _) = app.outbox.pop().unwrap();
        let forecast = api::parse_forecast(FORECAST_JSON).unwrap();
        app.receive(ticket, Reply::Forecast(Ok(forecast)));
        assert!(app.forecast.is_some() && app.problem.is_none() && !app.loading);
    }

    #[test]
    fn the_weather_is_drawn() {
        // Nothing chosen yet: asked where.
        let mut app = Weather::new(Settings::default(), None);
        let pixels = draw(&app, "empty");
        // The partly cloudy icon's sun.
        assert!(count(&pixels, AMBER[4]) > 200);

        // Places found.
        app.search.typed = "Paris".into();
        app.search.asked = Some("Paris".into());
        app.search.found = api::parse_search(SEARCH_JSON, "Paris").unwrap();
        draw(&app, "found");

        // A place, but no network.
        app.search.found.truncate(1);
        app.choose(0);
        app.outbox.clear();
        app.loading = false;
        app.problem = Some(Problem::Offline);
        draw(&app, "offline");

        // The forecast, in °C and in °F.
        app.problem = None;
        app.forecast = Some(api::parse_forecast(FORECAST_JSON).unwrap());
        let pixels = draw(&app, "forecast");
        // The hourly curve and its dots.
        assert!(count(&pixels, AMBER[4]) > 300);
        // The week's bars, coloured for days below 10 °C.
        assert!(count(&pixels, BLUE[5]) > 300);
        app.settings.fahrenheit = true;
        draw(&app, "fahrenheit");

        // Small, as the assistant's chat shows it.
        app.settings.fahrenheit = false;
        ui::set_embedded(true);
        let (width, height) = app.embedded_size();
        let pixels = render(
            &app,
            Size::new(width as f64, height as f64),
            &mut Fonts::new(),
            &mut State::default(),
        );
        ui::set_embedded(false);
        if let Ok(dir) = std::env::var("UI_PNG_DIR") {
            let file = std::fs::File::create(format!("{dir}/weather-compact.png")).unwrap();
            let mut encoder = png::Encoder::new(file, width, height);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            encoder
                .write_header()
                .unwrap()
                .write_image_data(&pixels)
                .unwrap();
        }
        // The icon's sun and the hours' curve, in the small view too.
        assert!(count(&pixels, AMBER[4]) > 100);
        // A failed update over an older forecast.
        app.problem = Some(Problem::Status(502));
        draw(&app, "stale");
    }
}

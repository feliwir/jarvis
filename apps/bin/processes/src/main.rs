//! A process manager in a window.
//!
//! The programs that run, in a list that is read again every second
//! (the selection and the place in the list stay), with how long the
//! machine has been up and how much memory is free. A column's heading
//! sorts by it; the filter narrows the list by name or process id. The
//! selected program is ended with End process (or Delete) once that is
//! confirmed; init, which every other program depends on, is not offered.
//! See `cli.rs` for how it is started, also by the assistant (the
//! recipe's `[app]` actions and tool), `report.rs` for the list as text,
//! and `source.rs` for where the list comes from.

mod cli;
mod report;
mod source;

use std::collections::HashMap;
use std::time::{Duration, Instant};

use clap::Parser;
use gfx::TextStyle;
use gfx::palette::*;
use ui::*;

use source::{Process, Reader, Snapshot};

/// How often the list is read again.
const REFRESH: Duration = Duration::from_secs(1);
/// Rows a page key moves.
const PAGE: i32 = 10;

const PID_WIDTH: f64 = 72.0;
const USER_WIDTH: f64 = 96.0;
const PARENT_WIDTH: f64 = 180.0;
/// Programs the assistant's chat shows; the rest are counted.
const COMPACT_ROWS: usize = 6;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Column {
    Name,
    Pid,
    User,
    Parent,
}

#[derive(Clone, Debug)]
enum Message {
    EditFilter(String),
    SortBy(Column),
    /// Select the program with this process id.
    Select(u64),
    /// The arrows and page keys: rows down (+) or up (−).
    Move(i32),
    First,
    Last,
    /// Ask whether to end the selected program.
    AskEnd,
    ConfirmEnd,
    Cancel,
}

/// What the bottom line says after something was done.
enum Note {
    Done(String),
    Failed(String),
}

struct Processes {
    read: Reader,
    snapshot: Snapshot,
    /// Why the list could not be read.
    problem: Option<String>,
    last_read: Instant,
    users: HashMap<u32, String>,
    filter: String,
    sort: Column,
    descending: bool,
    /// Kept by process id, so it survives a refresh that reorders.
    selected: Option<u64>,
    /// The program whose ending waits for a confirmation.
    confirming: Option<u64>,
    note: Option<Note>,
}

impl Processes {
    fn new(read: Reader, users: HashMap<u32, String>) -> Self {
        let mut app = Processes {
            read,
            snapshot: Snapshot::default(),
            problem: None,
            last_read: Instant::now(),
            users,
            filter: String::new(),
            sort: Column::Name,
            descending: false,
            selected: None,
            confirming: None,
            note: None,
        };
        app.refresh();
        app
    }

    /// Reads the list again; a selected program that ended is no longer
    /// selected.
    fn refresh(&mut self) {
        self.last_read = Instant::now();
        match (self.read)() {
            Ok(snapshot) => {
                self.snapshot = snapshot;
                self.problem = None;
            }
            Err(problem) => self.problem = Some(problem),
        }
        let running = |pid: Option<u64>| pid.filter(|&pid| self.process(pid).is_some());
        (self.selected, self.confirming) = (running(self.selected), running(self.confirming));
    }

    fn process(&self, pid: u64) -> Option<&Process> {
        self.snapshot.processes.iter().find(|p| p.pid == pid)
    }

    fn user(&self, uid: u32) -> String {
        self.users
            .get(&uid)
            .cloned()
            .unwrap_or_else(|| uid.to_string())
    }

    fn parent_text(&self, process: &Process) -> String {
        match self.process(process.parent) {
            Some(parent) => format!("{} ({})", parent.name, parent.pid),
            None if process.parent == 0 => String::new(),
            None => process.parent.to_string(),
        }
    }

    /// The programs the list shows, filtered and sorted.
    fn shown(&self) -> Vec<&Process> {
        let filter = self.filter.trim().to_lowercase();
        let mut shown: Vec<&Process> = self
            .snapshot
            .processes
            .iter()
            .filter(|p| {
                filter.is_empty()
                    || p.name.to_lowercase().contains(&filter)
                    || p.pid.to_string().starts_with(&filter)
            })
            .collect();
        shown.sort_by(|a, b| {
            let order = match self.sort {
                Column::Name => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
                Column::Pid => a.pid.cmp(&b.pid),
                Column::User => self.user(a.uid).cmp(&self.user(b.uid)),
                Column::Parent => self.parent_text(a).cmp(&self.parent_text(b)),
            };
            let order = order
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
                .then(a.pid.cmp(&b.pid));
            if self.descending {
                order.reverse()
            } else {
                order
            }
        });
        shown
    }

    /// Whether `pid` may be ended from here: not init.
    fn endable(pid: u64) -> bool {
        pid != source::INIT && pid != 0
    }

    fn move_selection(&mut self, step: i32) {
        let shown: Vec<u64> = self.shown().iter().map(|p| p.pid).collect();
        if shown.is_empty() {
            return;
        }
        let at = self
            .selected
            .and_then(|pid| shown.iter().position(|&p| p == pid));
        let next = match at {
            Some(at) => (at as i64 + step as i64).clamp(0, shown.len() as i64 - 1) as usize,
            None if step > 0 => 0,
            None => shown.len() - 1,
        };
        self.select(Some(shown[next]));
    }

    fn select(&mut self, pid: Option<u64>) {
        if self.selected != pid {
            self.confirming = None;
        }
        self.selected = pid;
    }

    fn end_confirmed(&mut self) {
        let Some(pid) = self.confirming.take() else {
            return;
        };
        let name = self
            .process(pid)
            .map_or_else(|| pid.to_string(), |p| p.name.clone());
        self.note = Some(match source::end(pid) {
            Ok(()) => Note::Done(format!("Ended {name} (process {pid}).")),
            Err(why) => Note::Failed(format!("Could not end {name} (process {pid}): {why}.")),
        });
        self.refresh();
    }
}

impl App for Processes {
    type Message = Message;

    fn title(&self) -> String {
        "Processes".into()
    }

    fn size(&self) -> (u32, u32) {
        (780, 560)
    }

    fn embedded_size(&self) -> (u32, u32) {
        (440, 260)
    }

    fn tick(&mut self) -> bool {
        if self.last_read.elapsed() < REFRESH {
            return false;
        }
        self.refresh();
        true
    }

    fn update(&mut self, message: Message) {
        match message {
            Message::EditFilter(text) => self.filter = text,
            Message::SortBy(column) => {
                if self.sort == column {
                    self.descending = !self.descending;
                } else {
                    self.sort = column;
                    self.descending = false;
                }
            }
            Message::Select(pid) => self.select(Some(pid)),
            Message::Move(step) => self.move_selection(step),
            Message::First => self.move_selection(i32::MIN / 2),
            Message::Last => self.move_selection(i32::MAX / 2),
            Message::AskEnd => {
                if let Some(pid) = self.selected.filter(|&pid| Self::endable(pid)) {
                    self.confirming = Some(pid);
                    self.note = None;
                }
            }
            Message::ConfirmEnd => self.end_confirmed(),
            Message::Cancel => {
                if self.confirming.is_some() {
                    self.confirming = None;
                } else {
                    self.select(None);
                }
            }
        }
    }

    fn view(&self) -> Element<Message> {
        if ui::embedded() {
            return self.compact();
        }
        let confirming = self.confirming.is_some();
        on_keys(
            column(
                0.0,
                vec![
                    title_bar(self.title()),
                    self.toolbar(),
                    self.list().grow(1.0),
                    self.bottom(),
                ],
            )
            .el(),
            move |event| match event {
                Event::Key(Key::Down) => Some(Message::Move(1)),
                Event::Key(Key::Up) => Some(Message::Move(-1)),
                Event::Key(Key::PageDown) => Some(Message::Move(PAGE)),
                Event::Key(Key::PageUp) => Some(Message::Move(-PAGE)),
                Event::Key(Key::Home) => Some(Message::First),
                Event::Key(Key::End) => Some(Message::Last),
                Event::Key(Key::Delete) => Some(Message::AskEnd),
                Event::Key(Key::Enter) if confirming => Some(Message::ConfirmEnd),
                Event::Key(Key::Escape) => Some(Message::Cancel),
                _ => None,
            },
        )
    }
}

impl Processes {
    /// How long the machine has been up, its free memory, its processors
    /// and how many programs run, as far as they are known.
    fn facts(&self) -> Vec<String> {
        let mut facts = Vec::new();
        if let Some(uptime) = self.snapshot.uptime {
            facts.push(format!("Up {}", duration_text(uptime)));
        }
        if let Some(free) = self.snapshot.free_memory {
            facts.push(format!("{} free", size_text(free)));
        }
        if let Some(cpus) = self.snapshot.cpus {
            facts.push(format!(
                "{cpus} processor{}",
                if cpus == 1 { "" } else { "s" }
            ));
        }
        facts.push(report::programs(self.snapshot.processes.len()));
        facts
    }

    /// Shown inside the assistant's chat: the machine's facts and the
    /// first programs the filter keeps, small. Nothing is ended here; the
    /// chat's "Open in Processes" makes this the window, which can.
    fn compact(&self) -> Element<Message> {
        let mut lines = vec![text_line(
            self.facts().join("  ·  "),
            TextStyle::sans(LABEL),
            TEXT_MUTED,
        )];
        let shown = self.shown();
        if let Some(problem) = &self.problem {
            lines.push(text_styled(
                format!("Cannot read the list: {problem}"),
                TextStyle::sans(BODY),
                RED[4],
            ));
        } else if shown.is_empty() {
            lines.push(text_styled(
                format!("No program’s name contains “{}”.", self.filter.trim()),
                TextStyle::sans(BODY),
                TEXT_MUTED,
            ));
        }
        // The window's columns, without the parent's, which does not fit.
        let cells = |name, pid, user, style: TextStyle| {
            row(
                SPACE_3,
                vec![
                    text_line(name, style, TEXT).grow(1.0),
                    text_line(pid, style, TEXT_MUTED)
                        .align_x(1.0)
                        .width(PID_WIDTH),
                    text_line(user, style, TEXT_MUTED).width(USER_WIDTH),
                ],
            )
            .el()
        };
        if !shown.is_empty() {
            let heading = TextStyle::sans(LABEL).semibold();
            lines.push(cells(
                "Name".into(),
                "Process".into(),
                "User".into(),
                heading,
            ));
        }
        for process in shown.iter().take(COMPACT_ROWS) {
            lines.push(cells(
                process.name.clone(),
                process.pid.to_string(),
                self.user(process.uid),
                TextStyle::sans(BODY),
            ));
        }
        if shown.len() > COMPACT_ROWS {
            lines.push(text_line(
                format!("…and {} more", shown.len() - COMPACT_ROWS),
                TextStyle::sans(LABEL),
                TEXT_MUTED,
            ));
        }
        let (_, height) = self.embedded_size();
        column(SPACE_2, lines)
            .el()
            .padding(SPACE_3)
            .height(height as f64)
            .background(SURFACE)
            .el()
    }

    fn toolbar(&self) -> Element<Message> {
        let facts = self.facts();
        row(
            SPACE_3,
            vec![
                text_input(
                    self.filter.clone(),
                    "Filter by name or id…",
                    Message::EditFilter,
                )
                .el()
                .width(260.0),
                spacer(),
                text_styled(facts.join("  ·  "), TextStyle::sans(LABEL), TEXT_MUTED),
            ],
        )
        .cross(Cross::Center)
        .el()
        .padding_xy(SPACE_4, SPACE_2)
    }

    fn heading(&self, name: &str, column: Column, right: bool) -> Element<Message> {
        let arrow = match (self.sort == column, self.descending) {
            (false, _) => "",
            (true, false) => " ↑",
            (true, true) => " ↓",
        };
        let color = if self.sort == column {
            TEXT
        } else {
            TEXT_MUTED
        };
        let text = text_styled(
            format!("{name}{arrow}"),
            TextStyle::sans(LABEL).semibold(),
            color,
        )
        .align_x(if right { 1.0 } else { 0.0 });
        pressable(text.padding_xy(0.0, SPACE_1), Some(Message::SortBy(column))).el()
    }

    fn list(&self) -> Element<Message> {
        let header = row(
            SPACE_3,
            vec![
                self.heading("Name", Column::Name, false).grow(1.0),
                self.heading("Process", Column::Pid, true).width(PID_WIDTH),
                self.heading("User", Column::User, false).width(USER_WIDTH),
                self.heading("Started by", Column::Parent, false)
                    .width(PARENT_WIDTH),
            ],
        )
        .el()
        .padding_xy(SPACE_4, 0.0);
        let shown = self.shown();
        let mut rows: Vec<Element<Message>> = Vec::new();
        if let Some(problem) = &self.problem {
            rows.push(
                text_styled(
                    format!("Cannot read the list: {problem}"),
                    TextStyle::sans(BODY),
                    RED[4],
                )
                .padding(SPACE_4),
            );
        } else if shown.is_empty() {
            rows.push(
                text_styled(
                    format!("No program’s name contains “{}”.", self.filter.trim()),
                    TextStyle::sans(BODY),
                    TEXT_MUTED,
                )
                .padding(SPACE_4),
            );
        }
        for process in shown {
            let cell = |text: String, color| text_styled(text, TextStyle::sans(BODY), color);
            let name = if Self::endable(process.pid) {
                cell(process.name.clone(), TEXT)
            } else {
                cell(format!("{}  ·  cannot be ended", process.name), TEXT_MUTED)
            };
            rows.push(
                pressable(
                    row(
                        SPACE_3,
                        vec![
                            name.grow(1.0),
                            cell(process.pid.to_string(), TEXT_MUTED)
                                .align_x(1.0)
                                .width(PID_WIDTH),
                            cell(self.user(process.uid), TEXT_MUTED).width(USER_WIDTH),
                            cell(self.parent_text(process), TEXT_MUTED).width(PARENT_WIDTH),
                        ],
                    )
                    .el()
                    .padding_xy(SPACE_2, 6.0),
                    Some(Message::Select(process.pid)),
                )
                .selected(self.selected == Some(process.pid))
                .el(),
            );
        }
        column(
            SPACE_1,
            vec![
                header,
                scroll(column(1.0, rows).el().padding_xy(SPACE_2, 0.0))
                    .el()
                    .grow(1.0),
            ],
        )
        .el()
    }

    /// The selected program and what can be done with it, or the
    /// question whether to end it, or what happened.
    fn bottom(&self) -> Element<Message> {
        let line = if let Some(process) = self.confirming.and_then(|pid| self.process(pid)) {
            row(
                SPACE_2,
                vec![
                    text_styled(
                        format!(
                            "End {} (process {})? What it has not saved is lost.",
                            process.name, process.pid
                        ),
                        TextStyle::sans(BODY).semibold(),
                        TEXT,
                    )
                    .grow(1.0),
                    button("Cancel", Some(Message::Cancel))
                        .kind(ButtonKind::Regular)
                        .el(),
                    button("End process", Some(Message::ConfirmEnd))
                        .kind(ButtonKind::Danger)
                        .el(),
                ],
            )
        } else {
            let selected = self.selected.and_then(|pid| self.process(pid));
            let (text, color) = match (&self.note, selected) {
                (Some(Note::Failed(text)), _) => (text.clone(), RED[4]),
                (Some(Note::Done(text)), _) => (text.clone(), GREEN[4]),
                (None, Some(process)) if !Self::endable(process.pid) => (
                    format!(
                        "{} keeps the system running and cannot be ended.",
                        process.name
                    ),
                    TEXT_MUTED,
                ),
                (None, Some(process)) => (
                    format!("{} (process {}) is selected.", process.name, process.pid),
                    TEXT_MUTED,
                ),
                (None, None) => ("Select a program to end it.".into(), TEXT_MUTED),
            };
            let can_end = selected.is_some_and(|p| Self::endable(p.pid));
            row(
                SPACE_2,
                vec![
                    text_styled(text, TextStyle::sans(LABEL), color).grow(1.0),
                    button("End process", can_end.then_some(Message::AskEnd))
                        .kind(ButtonKind::Regular)
                        .el(),
                ],
            )
        };
        line.cross(Cross::Center)
            .el()
            .padding_xy(SPACE_4, SPACE_2)
            .background(SURFACE)
            .el()
    }
}

/// A duration as people say it: "3 min", "2 h 05 min", "4 days 3 h".
fn duration_text(duration: Duration) -> String {
    let minutes = duration.as_secs() / 60;
    let (days, hours, minutes) = (minutes / 1440, minutes / 60 % 24, minutes % 60);
    match (days, hours) {
        (0, 0) if duration.as_secs() < 60 => format!("{} s", duration.as_secs()),
        (0, 0) => format!("{minutes} min"),
        (0, _) => format!("{hours} h {minutes:02} min"),
        (1, _) => format!("1 day {hours} h"),
        _ => format!("{days} days {hours} h"),
    }
}

/// Bytes in the largest unit that keeps a number of at least one.
fn size_text(bytes: u64) -> String {
    const MIB: u64 = 1024 * 1024;
    if bytes >= 1024 * MIB {
        format!("{:.1} GiB", bytes as f64 / (1024 * MIB) as f64)
    } else {
        format!("{} MiB", bytes / MIB)
    }
}

fn main() {
    let cli = cli::Cli::parse();
    let mut app = Processes::new(source::read, source::users());
    if let Some(filter) = cli.filter {
        app.filter = filter;
    }
    if cli.list {
        std::process::exit(report::run(&app));
    }
    if let Err(error) = ui::wayland::run(app) {
        eprintln!("processes: {error:?}");
        std::process::exit(1);
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::sync::Mutex;

    /// What the fake machine runs; tests change it between refreshes.
    static RUNNING: Mutex<Vec<(u64, u64, &str, u32)>> = Mutex::new(Vec::new());
    /// Tests that use [`RUNNING`] take turns.
    pub(crate) static TURN: Mutex<()> = Mutex::new(());

    fn fake() -> Result<Snapshot, String> {
        Ok(Snapshot {
            processes: RUNNING
                .lock()
                .unwrap()
                .iter()
                .map(|&(pid, parent, name, uid)| Process {
                    pid,
                    parent,
                    name: name.into(),
                    uid,
                })
                .collect(),
            uptime: Some(Duration::from_secs(2 * 3600 + 5 * 60)),
            free_memory: Some(3 * 1024 * 1024 * 1024 / 2),
            cpus: Some(16),
        })
    }

    pub(crate) fn machine(running: &[(u64, u64, &'static str, u32)]) {
        *RUNNING.lock().unwrap() = running.to_vec();
    }

    pub(crate) const USUAL: &[(u64, u64, &str, u32)] = &[
        (1, 0, "init", 0),
        (7, 1, "desktop", 0),
        (12, 7, "terminal", 1000),
        (13, 12, "jsh", 1000),
        (20, 7, "vkcube", 1000),
    ];

    pub(crate) fn app() -> Processes {
        let users = HashMap::from([(0, "root".to_string()), (1000, "user".to_string())]);
        Processes::new(fake, users)
    }

    fn names(app: &Processes) -> Vec<&str> {
        app.shown().iter().map(|p| p.name.as_str()).collect()
    }

    #[test]
    fn the_filter_finds_names_and_ids() {
        let _turn = TURN.lock().unwrap();
        machine(USUAL);
        let mut app = app();
        assert_eq!(
            names(&app),
            ["desktop", "init", "jsh", "terminal", "vkcube"]
        );
        app.update(Message::EditFilter("CUB".into()));
        assert_eq!(names(&app), ["vkcube"]);
        app.update(Message::EditFilter("1".into()));
        assert_eq!(names(&app), ["init", "jsh", "terminal"]);
    }

    #[test]
    fn headings_sort_and_sort_back() {
        let _turn = TURN.lock().unwrap();
        machine(USUAL);
        let mut app = app();
        app.update(Message::SortBy(Column::Pid));
        assert_eq!(
            names(&app),
            ["init", "desktop", "terminal", "jsh", "vkcube"]
        );
        app.update(Message::SortBy(Column::Pid));
        assert_eq!(
            names(&app),
            ["vkcube", "jsh", "terminal", "desktop", "init"]
        );
        app.update(Message::SortBy(Column::User));
        assert_eq!(
            names(&app),
            ["desktop", "init", "jsh", "terminal", "vkcube"]
        );
        app.update(Message::SortBy(Column::Parent));
        assert_eq!(names(&app)[0], "init", "init was started by nobody");
    }

    #[test]
    fn the_selection_stays_across_a_refresh() {
        let _turn = TURN.lock().unwrap();
        machine(USUAL);
        let mut app = app();
        app.update(Message::Move(1));
        app.update(Message::Move(1));
        assert_eq!(app.selected, Some(1), "desktop, then init");
        // A program starts and sorts in before it: init stays selected.
        machine(&[USUAL, &[(30, 7, "calculator", 1000)]].concat());
        app.refresh();
        assert_eq!(app.selected, Some(1));
        app.update(Message::Move(1));
        assert_eq!(app.selected, Some(13), "jsh comes after init");
        // jsh ends: nothing is selected, nothing waits for a confirmation.
        app.update(Message::AskEnd);
        assert_eq!(app.confirming, Some(13));
        machine(
            USUAL
                .iter()
                .filter(|p| p.0 != 13)
                .copied()
                .collect::<Vec<_>>()
                .as_slice(),
        );
        app.refresh();
        assert_eq!((app.selected, app.confirming), (None, None));
    }

    #[test]
    fn init_cannot_be_ended() {
        let _turn = TURN.lock().unwrap();
        machine(USUAL);
        let mut app = app();
        app.update(Message::Select(1));
        app.update(Message::AskEnd);
        assert_eq!(app.confirming, None);
        app.update(Message::Select(20));
        app.update(Message::AskEnd);
        assert_eq!(app.confirming, Some(20));
        app.update(Message::Cancel);
        assert_eq!((app.selected, app.confirming), (Some(20), None));
    }

    #[test]
    fn a_program_is_ended() {
        let _turn = TURN.lock().unwrap();
        // A child of the test's own, ended through the app.
        let mut child = std::process::Command::new("sleep")
            .arg("60")
            .spawn()
            .unwrap();
        let pid = child.id() as u64;
        let mut app = Processes::new(source::read, HashMap::new());
        app.update(Message::Select(pid));
        app.update(Message::AskEnd);
        app.update(Message::ConfirmEnd);
        assert!(matches!(app.note, Some(Note::Done(_))));
        assert!(!child.wait().unwrap().success());
    }

    #[test]
    fn texts() {
        assert_eq!(duration_text(Duration::from_secs(42)), "42 s");
        assert_eq!(duration_text(Duration::from_secs(3 * 60)), "3 min");
        assert_eq!(
            duration_text(Duration::from_secs(2 * 3600 + 5 * 60)),
            "2 h 05 min"
        );
        assert_eq!(duration_text(Duration::from_secs(26 * 3600)), "1 day 2 h");
        assert_eq!(size_text(512 * 1024 * 1024), "512 MiB");
        assert_eq!(size_text(3 * 1024 * 1024 * 1024 / 2), "1.5 GiB");
    }

    #[test]
    fn the_window_is_drawn() {
        let _turn = TURN.lock().unwrap();
        machine(USUAL);
        let mut app = app();
        app.update(Message::Select(20));
        app.update(Message::AskEnd);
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
        // The confirmation's red End process button.
        let red = pixels
            .chunks(4)
            .filter(|p| p[..3] == [0xef, 0x44, 0x44])
            .count();
        assert!(red > 500, "{red} red pixels");
    }

    #[test]
    fn the_compact_view_is_drawn() {
        let _turn = TURN.lock().unwrap();
        let mut running = USUAL.to_vec();
        running.extend([
            (30, 7, "calculator", 1000),
            (31, 7, "files", 1000),
            (32, 12, "editor", 1000),
        ]);
        machine(&running);
        let app = app();
        // Small, as the assistant's chat shows it.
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
            let file = std::fs::File::create(format!("{dir}/processes-compact.png")).unwrap();
            let mut encoder = png::Encoder::new(file, width, height);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            encoder
                .write_header()
                .unwrap()
                .write_image_data(&pixels)
                .unwrap();
        }
        // Text over the surface, and no confirmation's red button.
        assert!(
            pixels
                .chunks(4)
                .filter(|p| p[..3] == [0xef, 0x44, 0x44])
                .count()
                == 0
        );
        let background = &pixels[..4];
        let ink = pixels.chunks(4).filter(|p| *p != background).count();
        assert!(ink > 2000, "{ink} pixels of text");
    }
}

//! An archive manager in a window.
//!
//! An archive's path is typed (there is no file chooser) or given on the
//! command line; its folders are browsed like a file explorer's, with a
//! summary and where it would be extracted beside them. Files and
//! folders marked are extracted alone; otherwise all is. "New archive"
//! packs a file or folder. Reading, extracting and packing run on their
//! own thread, shown with how far they got, and can be stopped. See
//! `cli.rs` for how it is started, also by the assistant (the recipe's
//! `[app]` actions).

mod cli;
mod contents;
mod extract;
mod format;
mod job;
mod listing;
mod pack;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

use clap::Parser;
use gfx::TextStyle;
use gfx::palette::*;
use ui::*;

use extract::Plan;
use format::{Format, WRITABLE};
use job::Job;
use listing::{Child, Kind, Listing, size_text, time_text};

#[derive(Clone, Debug)]
enum Message {
    EditPath(String),
    OpenTyped,
    /// Go into a folder of the archive ("" for its top).
    Enter(String),
    Up,
    /// Mark or unmark an entry (a path inside) for extracting.
    Toggle(String),
    ClearMarks,
    EditTarget(String),
    Extract,
    /// Stop the work under way.
    Stop,
    NewArchive,
    EditSource(String),
    EditInto(String),
    /// A format for the new archive, by its index in `WRITABLE`.
    Choose(usize),
    Pack,
    ClosePack,
    /// Open a folder in the file explorer.
    Show(PathBuf),
    Dismiss,
}

/// Work under way.
enum Work {
    Reading(Job<Listing>, PathBuf),
    Extracting(Job<extract::Report>),
    Packing(Job<pack::Report>),
}

impl Work {
    fn progress(&self) -> &job::Progress {
        match self {
            Work::Reading(job, _) => &job.progress,
            Work::Extracting(job) => &job.progress,
            Work::Packing(job) => &job.progress,
        }
    }

    fn doing(&self) -> &'static str {
        match self {
            Work::Reading(..) => "Reading",
            Work::Extracting(_) => "Extracting",
            Work::Packing(_) => "Packing",
        }
    }
}

/// What the last work came to.
struct Notice {
    text: String,
    error: bool,
    /// Where its results are, to show them.
    folder: Option<PathBuf>,
    /// What was left out, with why.
    details: Vec<String>,
}

/// The "New archive" form.
struct PackForm {
    source: String,
    into: String,
}

struct Archives {
    typed_path: String,
    archive: Option<PathBuf>,
    listing: Option<Listing>,
    /// The folder of the archive shown ("" for its top), and its rows.
    folder: String,
    shown: Vec<Child>,
    marked: BTreeSet<String>,
    /// Where extracting goes when nobody says, and what is typed.
    plan: Option<Plan>,
    target: String,
    work: Option<Work>,
    notice: Option<Notice>,
    pack: Option<PackForm>,
    /// Extract once read (the command line's --extract), there.
    extract_when_read: Option<Option<PathBuf>>,
}

impl Archives {
    fn new() -> Self {
        Archives {
            typed_path: String::new(),
            archive: None,
            listing: None,
            folder: String::new(),
            shown: Vec::new(),
            marked: BTreeSet::new(),
            plan: None,
            target: String::new(),
            work: None,
            notice: None,
            pack: None,
            extract_when_read: None,
        }
    }

    fn busy(&self) -> bool {
        self.work.is_some()
    }

    /// Starts reading the archive at `path`.
    fn open(&mut self, path: &Path) {
        if self.busy() {
            return;
        }
        let path = absolute(path);
        self.typed_path = path.display().to_string();
        self.pack = None;
        self.notice = None;
        let reading = path.clone();
        let job = Job::start(move |progress| {
            let format = format::detect(&reading)?;
            listing::read(&reading, format, progress)
        });
        self.work = Some(Work::Reading(job, path));
    }

    fn opened(&mut self, path: PathBuf, listing: Listing) {
        let plan = extract::default_plan(&path, &listing);
        self.target = plan.target.display().to_string();
        self.plan = Some(plan);
        self.archive = Some(path);
        self.listing = Some(listing);
        self.marked.clear();
        self.enter(String::new());
    }

    fn enter(&mut self, folder: String) {
        if let Some(listing) = &self.listing {
            self.shown = listing.children(&folder);
            self.folder = folder;
        }
    }

    /// Starts extracting what is marked, or everything, where the target
    /// field says.
    fn extract(&mut self, target: Option<PathBuf>) {
        if self.busy() {
            return;
        }
        let (Some(archive), Some(listing), Some(default)) = (
            self.archive.clone(),
            self.listing.clone(),
            self.plan.clone(),
        ) else {
            return;
        };
        let typed = target.unwrap_or_else(|| PathBuf::from(self.target.trim()));
        let mut plan = if typed == default.target || typed.as_os_str().is_empty() {
            default
        } else {
            Plan {
                target: absolute(&typed),
                strip: None,
                rename: None,
            }
        };
        let marked: Vec<String> = self.marked.iter().cloned().collect();
        if !marked.is_empty() && !self.folder.is_empty() {
            // Part of a folder: its insides, without the folders above.
            plan.strip = Some(self.folder.clone());
        }
        self.notice = None;
        let job = Job::start(move |progress| {
            let wanted = |path: &str| {
                marked.is_empty()
                    || marked.iter().any(|m| {
                        path == m
                            || (path.len() > m.len()
                                && path.starts_with(m.as_str())
                                && path.as_bytes()[m.len()] == b'/')
                    })
            };
            extract::extract(&archive, &listing, &wanted, &plan, progress)
        });
        self.work = Some(Work::Extracting(job));
    }

    fn start_pack(&mut self, source: PathBuf, into: PathBuf) {
        if self.busy() {
            return;
        }
        self.notice = None;
        let job = Job::start(move |progress| pack::pack(&[source], &into, progress));
        self.work = Some(Work::Packing(job));
    }

    /// Takes the work's result once it ended.
    fn poll(&mut self) -> bool {
        let Some(work) = &mut self.work else {
            return false;
        };
        let stopped = |error: &str| error == job::CANCELLED;
        match work {
            Work::Reading(job, path) => {
                let Some(result) = job.finished() else {
                    return true;
                };
                let path = path.clone();
                self.work = None;
                match result {
                    Ok(listing) => {
                        self.opened(path, listing);
                        if let Some(target) = self.extract_when_read.take() {
                            self.extract(target);
                        }
                    }
                    Err(error) if stopped(&error) => {}
                    Err(error) => {
                        self.notice = Some(Notice {
                            text: format!("Cannot open {}: {error}", file_name(&path)),
                            error: true,
                            folder: None,
                            details: Vec::new(),
                        });
                    }
                }
            }
            Work::Extracting(job) => {
                let Some(result) = job.finished() else {
                    return true;
                };
                self.work = None;
                self.notice = Some(match result {
                    Ok(report) => {
                        // A second time goes beside the first.
                        if let (Some(archive), Some(listing)) = (&self.archive, &self.listing) {
                            let plan = extract::default_plan(archive, listing);
                            if self
                                .plan
                                .as_ref()
                                .is_some_and(|p| p.target.display().to_string() == self.target)
                            {
                                self.target = plan.target.display().to_string();
                            }
                            self.plan = Some(plan);
                        }
                        Notice {
                            text: report.summary(),
                            error: false,
                            folder: Some(report.target.clone()),
                            details: report
                                .skipped
                                .iter()
                                .map(|(path, why)| format!("{path}: {why}"))
                                .collect(),
                        }
                    }
                    Err(error) => Notice {
                        text: if stopped(&error) {
                            "Extracting stopped; what was extracted is kept.".into()
                        } else {
                            format!("Extracting failed: {error}")
                        },
                        error: !stopped(&error),
                        folder: None,
                        details: Vec::new(),
                    },
                });
            }
            Work::Packing(job) => {
                let Some(result) = job.finished() else {
                    return true;
                };
                self.work = None;
                match result {
                    Ok(report) => {
                        let archive = report.archive.clone();
                        let folder = archive.parent().map(Path::to_path_buf);
                        self.pack = None;
                        self.open(&archive);
                        self.notice = Some(Notice {
                            text: format!(
                                "Packed {} file{} into {}",
                                report.files,
                                if report.files == 1 { "" } else { "s" },
                                file_name(&archive)
                            ),
                            error: false,
                            folder,
                            details: report
                                .skipped
                                .iter()
                                .map(|(path, why)| format!("{path}: {why}"))
                                .collect(),
                        });
                    }
                    Err(error) => {
                        self.notice = Some(Notice {
                            text: if stopped(&error) {
                                "Packing stopped; nothing was made.".into()
                            } else {
                                format!("Packing failed: {error}")
                            },
                            error: !stopped(&error),
                            folder: None,
                            details: Vec::new(),
                        });
                    }
                }
            }
        }
        true
    }
}

fn absolute(path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|here| here.join(path))
            .unwrap_or_else(|_| path.to_path_buf())
    }
}

fn file_name(path: &Path) -> String {
    path.file_name().map_or_else(
        || path.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    )
}

/// `into`'s name with `ending` instead of an archive's ending.
fn with_ending(into: &str, ending: &str) -> String {
    let path = Path::new(into.trim());
    let name = file_name(path);
    let stem = format::stem(&name);
    let base = if stem == name {
        // Not an archive's name yet: all of it.
        name.as_str()
    } else {
        stem
    };
    path.with_file_name(format!("{base}{ending}"))
        .display()
        .to_string()
}

impl App for Archives {
    type Message = Message;

    fn title(&self) -> String {
        match (&self.pack, &self.archive) {
            (Some(_), _) => "New archive".into(),
            (None, Some(archive)) => file_name(archive),
            (None, None) => "Archives".into(),
        }
    }

    fn size(&self) -> (u32, u32) {
        (920, 580)
    }

    fn embedded_size(&self) -> (u32, u32) {
        (440, 250)
    }

    fn tick(&mut self) -> bool {
        self.poll()
    }

    fn update(&mut self, message: Message) {
        match message {
            Message::EditPath(text) => self.typed_path = text,
            Message::OpenTyped => {
                let typed = self.typed_path.trim().to_string();
                if !typed.is_empty() {
                    self.open(Path::new(&typed));
                }
            }
            Message::Enter(folder) => self.enter(folder),
            Message::Up => {
                if !self.folder.is_empty() {
                    let up = self
                        .folder
                        .rsplit_once('/')
                        .map(|(up, _)| up.to_string())
                        .unwrap_or_default();
                    self.enter(up);
                }
            }
            Message::Toggle(path) => {
                if !self.marked.remove(&path) {
                    // Marks are in one folder at a time.
                    self.marked
                        .retain(|m| m.rsplit_once('/').map_or("", |(f, _)| f) == self.folder);
                    self.marked.insert(path);
                }
            }
            Message::ClearMarks => self.marked.clear(),
            Message::EditTarget(text) => self.target = text,
            Message::Extract => self.extract(None),
            Message::Stop => {
                if let Some(work) = &self.work {
                    work.progress().cancel.store(true, Ordering::Relaxed);
                }
            }
            Message::NewArchive => {
                if self.pack.is_none() {
                    let source = self
                        .archive
                        .as_ref()
                        .and_then(|a| a.parent())
                        .map(|p| p.display().to_string())
                        .or_else(|| std::env::var("HOME").ok())
                        .unwrap_or_else(|| "/".into());
                    let into = format!("{}.zip", source.trim_end_matches('/'));
                    self.pack = Some(PackForm { source, into });
                    self.notice = None;
                }
            }
            Message::EditSource(text) => {
                if let Some(form) = &mut self.pack {
                    // The archive follows what is packed until edited.
                    let follows = Format::for_new(&form.into).is_some()
                        && format::stem(&file_name(Path::new(&form.into)))
                            == file_name(Path::new(form.source.trim_end_matches('/')));
                    if follows {
                        let ending = WRITABLE
                            .iter()
                            .flat_map(|(endings, _)| endings.iter())
                            .find(|e| form.into.to_lowercase().ends_with(*e))
                            .copied()
                            .unwrap_or(".zip");
                        form.into = format!("{}{ending}", text.trim_end_matches('/'));
                    }
                    form.source = text;
                }
            }
            Message::EditInto(text) => {
                if let Some(form) = &mut self.pack {
                    form.into = text;
                }
            }
            Message::Choose(index) => {
                if let Some(form) = &mut self.pack {
                    form.into = with_ending(&form.into, WRITABLE[index].0[0]);
                }
            }
            Message::Pack => {
                if let Some(form) = &self.pack {
                    let source = absolute(Path::new(form.source.trim()));
                    let into = absolute(Path::new(form.into.trim()));
                    self.start_pack(source, into);
                }
            }
            Message::ClosePack => self.pack = None,
            Message::Show(folder) => {
                if let Err(error) = std::process::Command::new("files")
                    .arg("--")
                    .arg(&folder)
                    .spawn()
                {
                    self.notice = Some(Notice {
                        text: format!("Cannot open the file explorer: {error}"),
                        error: true,
                        folder: None,
                        details: Vec::new(),
                    });
                }
            }
            Message::Dismiss => self.notice = None,
        }
    }

    fn view(&self) -> Element<Message> {
        // Shown in the assistant's chat: the archive asked about, small.
        if ui::embedded() {
            return self.compact();
        }
        let body = if self.pack.is_some() {
            self.pack_form()
        } else if self.listing.is_some() {
            row(0.0, vec![self.list().grow(1.0), self.side()])
                .cross(Cross::Stretch)
                .el()
        } else {
            self.start()
        };
        on_keys(
            column(
                0.0,
                vec![
                    title_bar(self.title()),
                    self.toolbar(),
                    body.grow(1.0),
                    self.footer(),
                ],
            )
            .el(),
            |event| match event {
                Event::Key(Key::Backspace) => Some(Message::Up),
                Event::Key(Key::Escape) => Some(Message::Stop),
                _ => None,
            },
        )
    }
}

/// The summary pane's width.
const SIDE: f64 = 280.0;

/// A column's or a field's heading.
fn heading() -> TextStyle {
    TextStyle::sans(LABEL).semibold()
}

/// What comes before a row's name: its check box (16 and 6 around), the
/// gap, the row's padding, its icon (18) and the gap after it.
const ROW_LEAD: f64 = 28.0 + SPACE_1 + SPACE_2 + 18.0 + SPACE_3 - SPACE_2;

/// How many entries the compact view lists; it shows the top of them.
const COMPACT_ROWS: usize = 8;

impl Archives {
    /// Shown inside the assistant's chat: the archive's name, what it
    /// holds, and the first of its entries; while reading, how far.
    fn compact(&self) -> Element<Message> {
        let (width, height) = self.embedded_size();
        let muted = |text: String| text_styled(text, TextStyle::sans(BODY), TEXT_MUTED);
        let body = if let Some(work) = &self.work {
            let mut text = format!("{} {}…", work.doing(), self.typed_path_name());
            if let Some(fraction) = work.progress().fraction() {
                text.push_str(&format!(" {:.0}%", fraction * 100.0));
            }
            muted(text)
        } else if let (Some(archive), Some(listing)) = (&self.archive, &self.listing) {
            let name = file_name(archive);
            let entries = contents::sorted(listing);
            let mut parts = vec![
                row(
                    SPACE_2,
                    vec![
                        archive_icon_small(),
                        text_line(
                            shortened(&name, 40),
                            TextStyle::sans(TITLE).semibold(),
                            TEXT,
                        ),
                    ],
                )
                .cross(Cross::Center)
                .el(),
                text_styled(contents::facts(listing), TextStyle::sans(LABEL), TEXT_MUTED),
            ];
            if entries.is_empty() {
                parts.push(muted("This archive is empty.".into()));
            }
            // Keeps a line for "more" when they do not all fit.
            let rows = if entries.len() > COMPACT_ROWS {
                COMPACT_ROWS - 1
            } else {
                COMPACT_ROWS
            };
            let mut lines = Vec::new();
            for entry in entries.iter().take(rows) {
                let folder = entry.kind == Kind::Folder;
                let size = match entry.kind {
                    Kind::File => size_text(entry.size),
                    Kind::Folder => String::new(),
                    _ => "link".into(),
                };
                lines.push(
                    row(
                        SPACE_2,
                        vec![
                            icon(folder, &entry.kind),
                            text_line(shortened(&entry.path, 44), TextStyle::sans(LABEL), TEXT)
                                .grow(1.0),
                            text_line(size, TextStyle::sans(LABEL), TEXT_MUTED)
                                .align_x(1.0)
                                .width(64.0),
                        ],
                    )
                    .cross(Cross::Center)
                    .el(),
                );
            }
            if entries.len() > rows {
                lines.push(
                    text_line(
                        format!("and {} more", entries.len() - rows),
                        TextStyle::sans(LABEL),
                        TEXT_MUTED,
                    )
                    .padding_xy(18.0 + SPACE_2, 0.0),
                );
            }
            parts.push(column(2.0, lines).cross(Cross::Stretch).el());
            column(SPACE_2, parts).cross(Cross::Stretch).el()
        } else if let Some(notice) = &self.notice {
            muted(notice.text.clone())
        } else {
            muted("No archive to show.".into())
        };
        body.padding(SPACE_3)
            .width(width as f64)
            .height(height as f64)
            .background(SURFACE)
            .el()
    }

    /// The archive being read's name, from its path.
    fn typed_path_name(&self) -> String {
        file_name(Path::new(self.typed_path.trim()))
    }

    fn toolbar(&self) -> Element<Message> {
        let idle = !self.busy();
        row(
            SPACE_2,
            vec![
                text_input(
                    self.typed_path.clone(),
                    "The archive's path, like /home/user/photos.zip",
                    Message::EditPath,
                )
                .on_submit(Message::OpenTyped)
                .el()
                .grow(1.0),
                button("Open", idle.then_some(Message::OpenTyped))
                    .kind(ButtonKind::Regular)
                    .el(),
                button(
                    "New archive",
                    (idle && self.pack.is_none()).then_some(Message::NewArchive),
                )
                .kind(ButtonKind::Subtle)
                .el(),
            ],
        )
        .el()
        .padding_xy(SPACE_3, SPACE_2)
    }

    /// Before an archive is open.
    fn start(&self) -> Element<Message> {
        column(
            SPACE_3,
            vec![
                archive_icon(),
                text_line(
                    "Open an archive",
                    TextStyle::sans(HEADLINE).semibold(),
                    TEXT,
                ),
                text_styled(
                    "Type its path above and press Enter. Zip, 7z and tar archives are read, \
                     plain or compressed with gzip, bzip2, xz or zstd, and single compressed files.",
                    TextStyle::sans(BODY),
                    TEXT_MUTED,
                )
                .width(420.0),
                button("Pack files into a new archive", (!self.busy()).then_some(Message::NewArchive))
                    .kind(ButtonKind::Regular)
                    .el(),
            ],
        )
        .cross(Cross::Center)
        .el()
        .center()
    }

    fn list(&self) -> Element<Message> {
        let Some(archive) = &self.archive else {
            return spacer();
        };
        // Where we are: the archive, then its folders.
        let mut crumbs = vec![
            button("↑", (!self.folder.is_empty()).then_some(Message::Up))
                .kind(ButtonKind::Subtle)
                .el(),
            crumb(file_name(archive), String::new(), self.folder.is_empty()),
        ];
        if !self.folder.is_empty() {
            let mut path = String::new();
            let parts: Vec<&str> = self.folder.split('/').collect();
            for (index, part) in parts.iter().enumerate() {
                if !path.is_empty() {
                    path.push('/');
                }
                path.push_str(part);
                crumbs.push(text_line("›", TextStyle::sans(BODY), TEXT_MUTED));
                crumbs.push(crumb(
                    part.to_string(),
                    path.clone(),
                    index + 1 == parts.len(),
                ));
            }
        }
        let breadcrumb = row(SPACE_1, crumbs)
            .cross(Cross::Center)
            .el()
            .padding_xy(SPACE_2, SPACE_1);
        // Lined up with the rows: past their check box and icon.
        let header = row(
            SPACE_3,
            vec![
                text_line("", heading(), TEXT_MUTED).width(ROW_LEAD - SPACE_3),
                text_styled("Name", heading(), TEXT_MUTED).grow(1.0),
                text_styled("Size", heading(), TEXT_MUTED)
                    .align_x(1.0)
                    .width(80.0),
                text_styled("Packed", heading(), TEXT_MUTED)
                    .align_x(1.0)
                    .width(80.0),
                text_styled("Modified", heading(), TEXT_MUTED).width(140.0),
            ],
        )
        .el()
        .padding_xy(SPACE_2 + SPACE_2, SPACE_2);
        let mut rows: Vec<Element<Message>> = Vec::new();
        if self.shown.is_empty() {
            rows.push(
                text_styled("This archive is empty.", TextStyle::sans(BODY), TEXT_MUTED)
                    .padding(SPACE_4),
            );
        }
        for child in &self.shown {
            let marked = self.marked.contains(&child.path);
            let size = if child.folder {
                format!(
                    "{} item{}",
                    child.items,
                    if child.items == 1 { "" } else { "s" }
                )
            } else if matches!(child.kind, Kind::Link(_) | Kind::HardLink(_)) {
                "link".to_string()
            } else {
                size_text(child.size)
            };
            let packed = child.packed.map(size_text).unwrap_or_else(|| "—".into());
            let name = match &child.kind {
                Kind::Link(target) if !target.is_empty() => format!("{}  →  {target}", child.name),
                _ => child.name.clone(),
            };
            let open = if child.folder {
                Message::Enter(child.path.clone())
            } else {
                Message::Toggle(child.path.clone())
            };
            rows.push(
                row(
                    SPACE_1,
                    vec![
                        pressable(
                            check(marked).padding(6.0),
                            Some(Message::Toggle(child.path.clone())),
                        )
                        .el(),
                        pressable(
                            row(
                                SPACE_3,
                                vec![
                                    icon(child.folder, &child.kind),
                                    text_styled(name, TextStyle::sans(BODY), TEXT).grow(1.0),
                                    text_styled(size, TextStyle::sans(BODY), TEXT_MUTED)
                                        .align_x(1.0)
                                        .width(80.0),
                                    text_styled(packed, TextStyle::sans(BODY), TEXT_MUTED)
                                        .align_x(1.0)
                                        .width(80.0),
                                    text_styled(
                                        child.modified.map(time_text).unwrap_or_default(),
                                        TextStyle::sans(BODY),
                                        TEXT_MUTED,
                                    )
                                    .width(140.0),
                                ],
                            )
                            .el()
                            .padding_xy(SPACE_2, 6.0),
                            Some(open),
                        )
                        .selected(marked)
                        .el()
                        .grow(1.0),
                    ],
                )
                .cross(Cross::Center)
                .el(),
            );
        }
        column(
            0.0,
            vec![
                breadcrumb,
                header,
                scroll(column(1.0, rows).el().padding_xy(SPACE_2, 0.0))
                    .el()
                    .grow(1.0),
            ],
        )
        .el()
    }

    /// The summary, and extracting.
    fn side(&self) -> Element<Message> {
        let Some(listing) = &self.listing else {
            return spacer();
        };
        let fact = |label: &str, value: String| {
            row(
                SPACE_2,
                vec![
                    text_styled(label, TextStyle::sans(LABEL), TEXT_MUTED).width(72.0),
                    text_styled(value, TextStyle::sans(LABEL), TEXT).grow(1.0),
                ],
            )
            .el()
        };
        let total = listing.total_size();
        let folders = listing.entries.len() - listing.files();
        let mut parts = vec![
            text_line("This archive", TextStyle::sans(TITLE).semibold(), TEXT),
            fact("Kind", listing.format.name()),
            fact(
                "Holds",
                format!(
                    "{} file{}, {} folder{}",
                    listing.files(),
                    if listing.files() == 1 { "" } else { "s" },
                    folders,
                    if folders == 1 { "" } else { "s" }
                ),
            ),
            fact("Size", size_text(total)),
            fact("Packed", size_text(listing.archive_size)),
        ];
        if total > 0 {
            parts.push(fact(
                "Saves",
                format!(
                    "{:.0}%",
                    (1.0 - listing.archive_size as f64 / total as f64).max(0.0) * 100.0
                ),
            ));
        }
        if listing.encrypted() {
            parts.push(text_styled(
                "Some files are protected by a password; they cannot be extracted here.",
                TextStyle::sans(LABEL),
                AMBER[4],
            ));
        }
        parts.push(text_line("Extract into", heading(), TEXT_MUTED).padding_xy(0.0, SPACE_2));
        parts.push(
            text_input(self.target.clone(), "A folder", Message::EditTarget)
                .on_submit(Message::Extract)
                .el()
                .width(SIDE - 2.0 * SPACE_4),
        );
        let marked = self.marked.len();
        let what = if marked == 0 {
            "Extract all".to_string()
        } else {
            format!("Extract {marked} marked")
        };
        parts.push(
            button(what, (!self.busy()).then_some(Message::Extract))
                .kind(ButtonKind::Primary)
                .el(),
        );
        if marked > 0 {
            parts.push(
                button("Unmark all", Some(Message::ClearMarks))
                    .kind(ButtonKind::Subtle)
                    .el(),
            );
        }
        // Down to the bottom, so its background does.
        parts.push(spacer());
        column(SPACE_2, parts)
            .cross(Cross::Stretch)
            .el()
            .padding(SPACE_4)
            .width(SIDE)
            .background(SURFACE)
            .el()
    }

    fn pack_form(&self) -> Element<Message> {
        let Some(form) = &self.pack else {
            return spacer();
        };
        let chosen = Format::for_new(&form.into);
        let mut kinds = Vec::new();
        for (index, (endings, format)) in WRITABLE.iter().enumerate() {
            kinds.push(
                pressable(
                    text_line(&endings[0][1..], TextStyle::sans(BODY), TEXT)
                        .padding_xy(SPACE_3, 6.0),
                    Some(Message::Choose(index)),
                )
                .selected(chosen == Some(*format))
                .radius(RADIUS_PILL)
                .el(),
            );
        }
        let problem = if chosen.is_none() {
            Some(format!(
                "The archive's name must end in {}.",
                pack::endings()
            ))
        } else if Path::new(form.into.trim()).exists() {
            Some("Something by that name is already there.".to_string())
        } else if !Path::new(form.source.trim()).exists() {
            Some("There is nothing at that path to pack.".to_string())
        } else {
            None
        };
        let ready = problem.is_none() && !self.busy();
        let mut parts = vec![
            text_line("New archive", TextStyle::sans(HEADLINE).semibold(), TEXT),
            text_line("Pack this file or folder", heading(), TEXT_MUTED),
            text_input(
                form.source.clone(),
                "/home/user/photos",
                Message::EditSource,
            )
            .el(),
            text_line("Into the archive", heading(), TEXT_MUTED),
            text_input(
                form.into.clone(),
                "/home/user/photos.zip",
                Message::EditInto,
            )
            .on_submit(Message::Pack)
            .el(),
            row(SPACE_1, kinds).el(),
        ];
        if let Some(problem) = problem {
            parts.push(text_styled(problem, TextStyle::sans(LABEL), AMBER[4]));
        }
        parts.push(
            row(
                SPACE_2,
                vec![
                    spacer().grow(1.0),
                    button("Cancel", Some(Message::ClosePack))
                        .kind(ButtonKind::Subtle)
                        .el(),
                    button("Pack", ready.then_some(Message::Pack))
                        .kind(ButtonKind::Primary)
                        .el(),
                ],
            )
            .el(),
        );
        column(SPACE_3, parts)
            .cross(Cross::Stretch)
            .el()
            .padding(SPACE_6)
            .width(520.0)
            .background(SURFACE)
            .radius(RADIUS_PANEL)
            .border(BORDER)
            .el()
            .center()
    }

    /// The work under way, what it came to, or how many are marked.
    fn footer(&self) -> Element<Message> {
        if let Some(work) = &self.work {
            let progress = work.progress();
            let fraction = progress.fraction();
            let current = progress
                .current
                .lock()
                .map(|c| c.clone())
                .unwrap_or_default();
            let mut text = work.doing().to_string();
            if let Some(fraction) = fraction {
                text.push_str(&format!(" {:.0}%", fraction * 100.0));
            }
            if !current.is_empty() {
                text.push_str(&format!("  ·  {current}"));
            }
            let stopping = progress.cancelled();
            return row(
                SPACE_3,
                vec![
                    text_line(text, TextStyle::sans(LABEL), TEXT).width(320.0),
                    bar(fraction).grow(1.0),
                    button(
                        if stopping { "Stopping…" } else { "Stop" },
                        (!stopping).then_some(Message::Stop),
                    )
                    .kind(ButtonKind::Regular)
                    .el(),
                ],
            )
            .cross(Cross::Center)
            .el()
            .padding_xy(SPACE_4, SPACE_2)
            .background(SURFACE)
            .el();
        }
        if let Some(notice) = &self.notice {
            let mut items = vec![
                dot(if notice.error { RED[4] } else { GREEN[4] }),
                text_styled(notice.text.clone(), TextStyle::sans(LABEL), TEXT).grow(1.0),
            ];
            if let Some(folder) = &notice.folder {
                items.push(
                    button("Show in Files", Some(Message::Show(folder.clone())))
                        .kind(ButtonKind::Subtle)
                        .el(),
                );
            }
            items.push(
                button("Close", Some(Message::Dismiss))
                    .kind(ButtonKind::Subtle)
                    .el(),
            );
            let mut lines = vec![row(SPACE_2, items).cross(Cross::Center).el()];
            for detail in notice.details.iter().take(4) {
                lines.push(
                    text_styled(
                        format!("Left out: {detail}"),
                        TextStyle::sans(LABEL),
                        TEXT_MUTED,
                    )
                    .padding_xy(SPACE_4, 0.0),
                );
            }
            if notice.details.len() > 4 {
                lines.push(
                    text_styled(
                        format!("and {} more left out", notice.details.len() - 4),
                        TextStyle::sans(LABEL),
                        TEXT_MUTED,
                    )
                    .padding_xy(SPACE_4, 0.0),
                );
            }
            return column(SPACE_1, lines)
                .el()
                .padding_xy(SPACE_4, SPACE_2)
                .background(SURFACE)
                .el();
        }
        let text = match &self.listing {
            _ if self.pack.is_some() => String::new(),
            Some(_) if !self.marked.is_empty() => format!(
                "{} items here, {} marked. Backspace goes up a folder.",
                self.shown.len(),
                self.marked.len()
            ),
            Some(_) => format!(
                "{} items here. Click a file to mark it; marked files are extracted alone.",
                self.shown.len()
            ),
            None => String::new(),
        };
        text_styled(text, TextStyle::sans(LABEL), TEXT_MUTED).padding_xy(SPACE_4, SPACE_2)
    }
}

/// `text` cut to `most` characters, keeping its end (a path's file name)
/// after an ellipsis: labels do not cut themselves.
fn shortened(text: &str, most: usize) -> String {
    let count = text.chars().count();
    if count <= most {
        return text.to_string();
    }
    let end: String = text.chars().skip(count - (most - 1)).collect();
    format!("…{end}")
}

/// A part of the breadcrumb: the folder `path` of the archive.
fn crumb(name: String, path: String, here: bool) -> Element<Message> {
    pressable(
        text_line(
            name,
            if here {
                TextStyle::sans(BODY).semibold()
            } else {
                TextStyle::sans(BODY)
            },
            if here { TEXT } else { TEXT_MUTED },
        )
        .padding_xy(SPACE_2, SPACE_1),
        (!here).then_some(Message::Enter(path)),
    )
    .el()
}

/// Small drawn things: icons, a check box, a progress bar, a dot.
struct Drawn {
    what: Drawing,
    size: Size,
    rect: Rect,
}

enum Drawing {
    Folder,
    File,
    Link,
    Archive,
    Check(bool),
    /// How far, if known.
    Bar(Option<f64>),
    Dot(Color),
}

fn drawn<M: 'static>(what: Drawing, width: f64, height: f64) -> Element<M> {
    Element::new(Drawn {
        what,
        size: Size::new(width, height),
        rect: Rect::ZERO,
    })
}

fn icon<M: 'static>(folder: bool, kind: &Kind) -> Element<M> {
    let what = match (folder, kind) {
        (true, _) => Drawing::Folder,
        (false, Kind::Link(_) | Kind::HardLink(_)) => Drawing::Link,
        _ => Drawing::File,
    };
    drawn(what, 18.0, 18.0)
}

fn archive_icon<M: 'static>() -> Element<M> {
    drawn(Drawing::Archive, 56.0, 56.0)
}

fn archive_icon_small<M: 'static>() -> Element<M> {
    drawn(Drawing::Archive, 32.0, 32.0)
}

fn check<M: 'static>(on: bool) -> Element<M> {
    drawn(Drawing::Check(on), 16.0, 16.0)
}

fn bar<M: 'static>(fraction: Option<f64>) -> Element<M> {
    drawn(Drawing::Bar(fraction), 0.0, 6.0)
}

fn dot<M: 'static>(color: Color) -> Element<M> {
    drawn(Drawing::Dot(color), 8.0, 8.0)
}

impl<M: 'static> Widget<M> for Drawn {
    fn layout(&mut self, _cx: &mut Context<M>, _path: &ui::Path, max: Size) -> Size {
        let mut size = self.size;
        if let Drawing::Bar(_) = self.what {
            // As wide as it may be.
            size.width = if max.width.is_finite() {
                max.width
            } else {
                120.0
            };
        }
        self.rect = Rect::from_origin_size(Point::ORIGIN, size);
        size
    }

    fn place(&mut self, origin: Point) {
        self.rect = Rect::from_origin_size(origin, self.rect.size());
    }

    fn paint(&mut self, canvas: &mut Canvas, _cx: &mut Context<M>, _path: &ui::Path) {
        let r = self.rect;
        match self.what {
            Drawing::Folder => {
                // A tab on top, the body below.
                canvas.fill_rounded(
                    Rect::new(r.x0 + 1.0, r.y0 + 3.0, r.x0 + 9.0, r.y0 + 7.0),
                    1.5,
                    AMBER[5],
                );
                canvas.fill_rounded(
                    Rect::new(r.x0 + 1.0, r.y0 + 5.0, r.x1 - 1.0, r.y1 - 2.0),
                    2.0,
                    AMBER[4],
                );
            }
            Drawing::File | Drawing::Link => {
                let page = Rect::new(r.x0 + 3.0, r.y0 + 1.0, r.x1 - 3.0, r.y1 - 1.0);
                let color = if matches!(self.what, Drawing::Link) {
                    BLUE[4]
                } else {
                    TEXT_MUTED
                };
                canvas.stroke_rounded(page, 2.0, 1.5, color);
                for line in 0..3 {
                    let y = page.y0 + 5.0 + line as f64 * 3.5;
                    canvas.fill_rect(Rect::new(page.x0 + 3.0, y, page.x1 - 3.0, y + 1.0), color);
                }
            }
            Drawing::Archive => {
                // A box with a zip running down its middle.
                let body = r.inset(-4.0);
                canvas.fill_rounded(body, 8.0, VIOLET[5]);
                canvas.fill_rounded(
                    Rect::new(body.x0, body.y0, body.x1, body.y0 + 12.0),
                    8.0,
                    VIOLET[4],
                );
                let middle = body.center().x;
                let mut y = body.y0 + 4.0;
                let mut left = true;
                while y + 4.0 < body.y1 - 10.0 {
                    let x = if left { middle - 4.0 } else { middle };
                    canvas.fill_rect(Rect::new(x, y, x + 4.0, y + 3.0), ZINC[1]);
                    y += 4.0;
                    left = !left;
                }
                canvas.fill_rounded(
                    Rect::new(middle - 5.0, y, middle + 5.0, y + 9.0),
                    2.0,
                    ZINC[1],
                );
            }
            Drawing::Check(on) => {
                if on {
                    canvas.fill_rounded(r, 4.0, ACCENT);
                    let c = |x: f64, y: f64| Point::new(r.x0 + x, r.y0 + y);
                    canvas.line(c(4.0, 8.5), c(7.0, 11.5), 2.0, TEXT);
                    canvas.line(c(7.0, 11.5), c(12.5, 5.0), 2.0, TEXT);
                } else {
                    canvas.stroke_rounded(r.inset(-0.75), 4.0, 1.5, ZINC[5]);
                }
            }
            Drawing::Bar(fraction) => {
                canvas.fill_rounded(r, 3.0, ZINC[8]);
                let width = r.width() * fraction.unwrap_or(0.0);
                if width > 0.5 {
                    canvas.fill_rounded(
                        Rect::new(r.x0, r.y0, r.x0 + width.max(6.0), r.y1),
                        3.0,
                        ACCENT,
                    );
                }
            }
            Drawing::Dot(color) => canvas.fill_rounded(r, 4.0, color),
        }
    }
}

/// The command line's work, without a window: extracting or packing.
fn run_here(cli: &cli::Cli) -> Option<i32> {
    // Only with no screen to show it on.
    if std::env::var_os("WAYLAND_DISPLAY").is_some() {
        return None;
    }
    let report = |result: Result<String, String>| match result {
        Ok(text) => {
            println!("{text}");
            0
        }
        Err(error) => {
            eprintln!("archives: {error}");
            1
        }
    };
    if let Some(into) = &cli.pack {
        let sources: Vec<PathBuf> = cli.paths.iter().map(PathBuf::from).collect();
        let into = PathBuf::from(into);
        let job = Job::start(move |progress| pack::pack(&sources, &into, progress));
        return Some(report(job.wait().map(|r| {
            format!("packed {} files into {}", r.files, r.archive.display())
        })));
    }
    if cli.extract || cli.extract_to.is_some() {
        let archive = absolute(Path::new(cli.paths.first()?));
        let target = cli.extract_to.as_deref().map(|t| absolute(Path::new(t)));
        let job = Job::start(move |progress| {
            let format = format::detect(&archive)?;
            let listing = listing::read(&archive, format, progress)?;
            let plan = match target {
                Some(target) => Plan {
                    target,
                    strip: None,
                    rename: None,
                },
                None => extract::default_plan(&archive, &listing),
            };
            extract::extract(&archive, &listing, &|_| true, &plan, progress)
        });
        return Some(report(job.wait().map(|r| {
            let mut text = r.summary();
            for (path, why) in &r.skipped {
                text.push_str(&format!("\nleft out {path}: {why}"));
            }
            text
        })));
    }
    None
}

fn main() {
    let cli = cli::Cli::parse();
    if cli.list {
        let Some(archive) = cli.paths.first() else {
            eprintln!("archives: --list needs the archive");
            std::process::exit(2);
        };
        std::process::exit(contents::run(&absolute(Path::new(archive))));
    }
    if let Some(code) = run_here(&cli) {
        std::process::exit(code);
    }
    let mut app = Archives::new();
    if let Some(into) = &cli.pack {
        match cli.paths.first() {
            Some(source) => app.start_pack(absolute(Path::new(source)), absolute(Path::new(into))),
            None => {
                eprintln!("archives: --pack needs what to pack");
                std::process::exit(2);
            }
        }
    } else if let Some(path) = cli.paths.first() {
        if cli.extract || cli.extract_to.is_some() {
            app.extract_when_read = Some(cli.extract_to.as_ref().map(|t| absolute(Path::new(t))));
        }
        app.open(Path::new(path));
    }
    if let Err(error) = ui::wayland::run(app) {
        eprintln!("archives: {error:?}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests;

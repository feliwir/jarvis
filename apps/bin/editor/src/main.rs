//! A text and hex editor for files of any size (see `cli` for how it is
//! used, and `document`, `index` and `layout` for how it copes with a
//! file of gigabytes, or of one line, or of no text at all).

mod cli;
mod document;
mod draft;
mod editor;
mod index;
mod layout;
mod search;
mod view;

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant, SystemTime};

use clap::Parser;
use gfx::palette::*;
use ui::*;

use crate::editor::{Editor, Mode};
use crate::view::{EditorView, TextCache, shortcuts};

/// A bar under the toolbar, for what is typed besides the text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Bar {
    Find,
    GoTo,
    Versions,
}

#[derive(Clone, Debug)]
enum Message {
    /// The editor changed (the view shows it again).
    Changed,
    EditPath(String),
    Open,
    Save,
    ToggleMode,
    ShowBar(Bar),
    CloseBar,
    Query(String),
    FindNext,
    Target(String),
    GoTo,
    Undo,
    Redo,
    /// Let the unsaved changes go; the file as it is saved.
    Discard,
    /// Bring the discarded changes back.
    UndoDiscard,
    /// Make the text the version at this place in the list, newest first.
    BringBack(usize),
}

/// How long typing pauses before the draft is kept.
const DRAFT_AFTER: Duration = Duration::from_secs(1);
/// The largest file a version is kept of when it is opened or saved.
const VERSION_MOST: u64 = 4 << 20;

struct App {
    editor: Rc<RefCell<Editor>>,
    cache: Rc<RefCell<TextCache>>,
    /// The path in the toolbar's field.
    path: String,
    bar: Option<Bar>,
    query: String,
    target: String,
    /// Where unsaved changes are kept (see `draft`).
    drafts: ui::keep::Drafts,
    /// The document's version when its draft was last kept or let go,
    /// and since when it differs.
    drafted: u64,
    changed_since: Option<Instant>,
    /// The text came back from a draft: say so until it is saved or let
    /// go. True when the file also changed elsewhere.
    from_draft: Option<bool>,
    /// The changes last discarded, as a draft, for Undo.
    discarded: Option<Vec<u8>>,
    toasts: ui::toast::Toasts<Message>,
    /// A file was asked for on the command line: it is shown, not the
    /// one open last time.
    from_command_line: bool,
}

/// "5 minutes ago", for a version.
fn ago(at: SystemTime) -> String {
    let seconds = at.elapsed().map_or(0, |d| d.as_secs());
    let (n, unit) = match seconds {
        0..60 => return "Just now".into(),
        60..3600 => (seconds / 60, "minute"),
        3600..86_400 => (seconds / 3600, "hour"),
        _ => (seconds / 86_400, "day"),
    };
    format!("{n} {unit}{} ago", if n == 1 { "" } else { "s" })
}

/// `path` made absolute, against the working folder.
fn absolute(path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().map_or_else(|_| path.to_path_buf(), |dir| dir.join(path))
    }
}

/// Keeps `path`'s contents as a version, if it is a file small enough.
fn keep_version(path: &Path) {
    let small = std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() <= VERSION_MOST);
    if small && let Ok(bytes) = std::fs::read(path) {
        let _ = ui::keep::Versions::new().keep(path, &bytes);
    }
}

/// A size for people: 1.5 MB.
fn size_text(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["bytes", "KB", "MB", "GB", "TB"];
    if bytes < 1000 {
        return format!("{bytes} {}", if bytes == 1 { "byte" } else { "bytes" });
    }
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1000.0 && unit < UNITS.len() - 1 {
        value /= 1000.0;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS[unit])
}

impl App {
    fn new(editor: Editor) -> Self {
        let path = editor
            .path
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_default();
        App {
            editor: Rc::new(RefCell::new(editor)),
            cache: Rc::default(),
            path,
            bar: None,
            query: String::new(),
            target: String::new(),
            drafts: ui::keep::Drafts::of("editor"),
            drafted: 0,
            changed_since: None,
            from_draft: None,
            discarded: None,
            toasts: ui::toast::Toasts::new(),
            from_command_line: false,
        }
    }

    /// The name the open text's draft is kept under.
    fn draft_key(&self) -> PathBuf {
        self.editor
            .borrow()
            .path
            .clone()
            .unwrap_or_else(draft::unnamed)
    }

    /// Keeps the unsaved changes as a draft, or lets the draft go when
    /// there are none.
    fn keep_draft(&mut self) {
        let key = self.draft_key();
        let editor = self.editor.borrow();
        if editor.save.is_some() {
            return;
        }
        if editor.document.modified() {
            match draft::encode(&editor.document, editor.path.as_deref()) {
                Ok(bytes) => {
                    if let Err(error) = self.drafts.keep(&key, &bytes) {
                        eprintln!("editor: cannot keep the draft: {error}");
                    }
                }
                Err(error) => eprintln!("editor: cannot read the text for its draft: {error}"),
            }
        } else {
            self.drafts.clear(&key);
        }
        self.drafted = editor.document.version;
        self.changed_since = None;
    }

    /// Puts `editor` in place, with its draft if it has one, and keeps a
    /// version of its file as it is now.
    fn adopt(&mut self, editor: Editor) {
        let modifiers = self.editor.borrow().modifiers;
        let path = editor.path.clone();
        *self.editor.borrow_mut() = editor;
        self.editor.borrow_mut().modifiers = modifiers;
        self.path = path
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_default();
        self.from_draft = None;
        let key = self.draft_key();
        if let Some(bytes) = self.drafts.get(&key) {
            match draft::decode(&bytes)
                .ok_or_else(|| "The unsaved changes kept for it could not be read.".to_string())
                .and_then(|kept| draft::bring_back(&kept, path.as_deref()))
            {
                Ok((document, back)) => {
                    let read_only = self.editor.borrow().read_only;
                    let mut editor = Editor::new(document, path.clone());
                    editor.read_only = read_only;
                    editor.modifiers = modifiers;
                    *self.editor.borrow_mut() = editor;
                    self.from_draft = Some(back == draft::Back::ChangedElsewhere);
                }
                Err(why) => {
                    self.drafts.clear(&key);
                    self.editor.borrow_mut().notice = Some(why);
                }
            }
        }
        if let Some(path) = &path {
            keep_version(path);
        }
        self.drafted = self.editor.borrow().document.version;
        self.changed_since = None;
    }

    fn open(&mut self) {
        let typed = self.path.trim();
        if typed.is_empty() {
            self.editor.borrow_mut().notice = Some("Type the file's path first.".into());
            return;
        }
        let path = absolute(Path::new(typed));
        {
            let mut editor = self.editor.borrow_mut();
            if editor.save.is_some() {
                editor.notice = Some("Saving: open another file once it is saved.".into());
                return;
            }
        }
        // Nothing is lost: what was not saved stays as a draft.
        let unsaved = self.editor.borrow().document.modified();
        let name = ui::App::title(self);
        self.keep_draft();
        match Editor::open(&path) {
            Ok(editor) => {
                self.adopt(editor);
                if unsaved {
                    self.toasts.show(format!(
                        "Unsaved changes to {} are kept. Open it again to go on",
                        name.trim_end_matches(" •")
                    ));
                }
            }
            Err(error) => self.editor.borrow_mut().notice = Some(error),
        }
    }

    /// Lets the unsaved changes go, with Undo.
    fn discard(&mut self) {
        let path = self.editor.borrow().path.clone();
        let kept = {
            let editor = self.editor.borrow();
            draft::encode(&editor.document, None).ok()
        };
        let fresh = match &path {
            Some(path) => Editor::open(path),
            None => Ok(Editor::empty()),
        };
        match fresh {
            Ok(mut editor) => {
                editor.modifiers = self.editor.borrow().modifiers;
                *self.editor.borrow_mut() = editor;
                self.from_draft = None;
                self.keep_draft();
                self.discarded = kept;
                self.toasts
                    .show_with("Unsaved changes discarded", "Undo", Message::UndoDiscard);
            }
            Err(error) => self.editor.borrow_mut().notice = Some(error),
        }
    }

    fn undo_discard(&mut self) {
        self.toasts.clear();
        let Some(bytes) = self.discarded.take() else {
            return;
        };
        let path = self.editor.borrow().path.clone();
        let Some(Ok((document, _))) =
            draft::decode(&bytes).map(|kept| draft::bring_back(&kept, None))
        else {
            return;
        };
        let read_only = self.editor.borrow().read_only;
        let modifiers = self.editor.borrow().modifiers;
        let mut editor = Editor::new(document, path);
        editor.read_only = read_only;
        editor.modifiers = modifiers;
        *self.editor.borrow_mut() = editor;
        self.keep_draft();
    }

    /// Makes the text the `index`th version, newest first: one step to
    /// undo.
    fn bring_back(&mut self, index: usize) {
        let Some(path) = self.editor.borrow().path.clone() else {
            return;
        };
        let versions = ui::keep::Versions::new().of(&path);
        let Some(version) = versions.get(index) else {
            return;
        };
        match version.read() {
            Ok(bytes) => {
                let mut editor = self.editor.borrow_mut();
                editor.select_all();
                editor.type_bytes(&bytes, false);
                editor.move_to(0, false);
                editor.notice = Some(format!(
                    "The text as it was {}. Undo goes back.",
                    ago(version.at).to_lowercase()
                ));
            }
            Err(error) => {
                self.editor.borrow_mut().notice = Some(format!("Cannot read that version: {error}"))
            }
        }
        self.bar = None;
    }

    fn save(&mut self) {
        let typed = self.path.trim();
        let mut editor = self.editor.borrow_mut();
        if typed.is_empty() {
            editor.notice = Some("Type where to save it in the path field first.".into());
            return;
        }
        let path = absolute(Path::new(typed));
        if std::fs::metadata(&path).is_ok_and(|m| m.is_dir()) {
            editor.notice = Some("That is a folder: type a file's path.".into());
            return;
        }
        // What is there now stays to go back to.
        keep_version(&path);
        editor.save_to(path);
    }

    fn toolbar(&self) -> Element<Message> {
        let editor = self.editor.borrow();
        let idle = editor.save.is_none();
        row(
            SPACE_2,
            vec![
                text_input(
                    self.path.clone(),
                    "The file's path, like /home/user/notes.txt",
                    Message::EditPath,
                )
                .on_submit(Message::Open)
                .el()
                .grow(1.0),
                button("Open", idle.then_some(Message::Open))
                    .kind(ButtonKind::Regular)
                    .el(),
                button("Save", idle.then_some(Message::Save))
                    .kind(if editor.document.modified() {
                        ButtonKind::Primary
                    } else {
                        ButtonKind::Regular
                    })
                    .el(),
                button(
                    match editor.mode {
                        Mode::Text => "Hex",
                        Mode::Hex => "Text",
                    },
                    Some(Message::ToggleMode),
                )
                .kind(ButtonKind::Subtle)
                .el(),
                button("Undo", editor.document.can_undo().then_some(Message::Undo))
                    .kind(ButtonKind::Subtle)
                    .el(),
                button("Redo", editor.document.can_redo().then_some(Message::Redo))
                    .kind(ButtonKind::Subtle)
                    .el(),
                button("Find", Some(Message::ShowBar(Bar::Find)))
                    .kind(ButtonKind::Subtle)
                    .el(),
                button(
                    "Versions…",
                    editor
                        .path
                        .is_some()
                        .then_some(Message::ShowBar(Bar::Versions)),
                )
                .kind(ButtonKind::Subtle)
                .el(),
                button("Go to", Some(Message::ShowBar(Bar::GoTo)))
                    .kind(ButtonKind::Subtle)
                    .el(),
            ],
        )
        .cross(Cross::Center)
        .el()
        .padding_xy(SPACE_3, SPACE_2)
    }

    /// The file's earlier versions, newest first, each to bring back.
    fn versions(&self) -> Element<Message> {
        let path = self.editor.borrow().path.clone();
        let versions = path.map_or_else(Vec::new, |p| ui::keep::Versions::new().of(&p));
        let mut rows: Vec<Element<Message>> = versions
            .iter()
            .take(8)
            .enumerate()
            .map(|(index, version)| {
                let size = std::fs::metadata(&version.file).map_or(0, |m| m.len());
                row(
                    SPACE_3,
                    vec![
                        text_line(
                            format!("{}   ·   {}", ago(version.at), size_text(size)),
                            TextStyle::sans(BODY),
                            TEXT,
                        ),
                        spacer(),
                        button("Bring back", Some(Message::BringBack(index)))
                            .kind(ButtonKind::Subtle)
                            .el(),
                    ],
                )
                .cross(Cross::Center)
                .el()
            })
            .collect();
        if rows.is_empty() {
            rows.push(text_line(
                "No earlier versions yet. One is kept when the file is opened and before each save.",
                TextStyle::sans(BODY),
                TEXT_MUTED,
            ));
        }
        rows.push(
            button("Close", Some(Message::CloseBar))
                .kind(ButtonKind::Subtle)
                .el()
                .align_x(1.0),
        );
        column(SPACE_1, rows)
            .el()
            .padding_xy(SPACE_3, SPACE_2)
            .background(SURFACE)
            .el()
    }

    /// Says that the text has changes not saved to its file, kept from
    /// before, with Save and Discard.
    fn banner(&self) -> Option<Element<Message>> {
        let elsewhere = self.from_draft?;
        let editor = self.editor.borrow();
        if !editor.document.modified() {
            return None;
        }
        let text = if elsewhere {
            "Changes not saved to this file. It also changed elsewhere since: saving replaces that."
        } else {
            "Changes not saved to this file."
        };
        Some(
            row(
                SPACE_2,
                vec![
                    text_line(text, TextStyle::sans(BODY), TEXT).grow(1.0),
                    button("Discard", Some(Message::Discard))
                        .kind(ButtonKind::Subtle)
                        .el(),
                    button("Save", editor.save.is_none().then_some(Message::Save))
                        .kind(ButtonKind::Primary)
                        .el(),
                ],
            )
            .cross(Cross::Center)
            .el()
            .padding_xy(SPACE_3, SPACE_2)
            .background(AMBER[9])
            .el(),
        )
    }

    fn bar(&self, bar: Bar) -> Element<Message> {
        if bar == Bar::Versions {
            return self.versions();
        }
        let editor = self.editor.borrow();
        let (field, action) = match bar {
            Bar::Find => {
                let hint = match editor.mode {
                    Mode::Text => "Find text",
                    Mode::Hex => "Find bytes in hex (de ad be ef) or text",
                };
                (
                    text_input(self.query.clone(), hint, Message::Query)
                        .on_submit(Message::FindNext)
                        .autofocus()
                        .el(),
                    button("Next", Some(Message::FindNext))
                        .kind(ButtonKind::Regular)
                        .el(),
                )
            }
            Bar::Versions => unreachable!("shown above"),
            Bar::GoTo => {
                let hint = match editor.mode {
                    Mode::Text => "Line number",
                    Mode::Hex => "Offset in hex",
                };
                (
                    text_input(self.target.clone(), hint, Message::Target)
                        .on_submit(Message::GoTo)
                        .autofocus()
                        .el(),
                    button("Go", Some(Message::GoTo))
                        .kind(ButtonKind::Regular)
                        .el(),
                )
            }
        };
        let mut children = vec![field.grow(1.0), action];
        if let (Bar::Find, Some(search)) = (bar, &editor.search) {
            children.insert(
                1,
                text_line(
                    format!("Looking… {:.0}%", search.progress() * 100.0),
                    TextStyle::sans(LABEL),
                    TEXT_MUTED,
                ),
            );
        }
        children.push(
            button("Close", Some(Message::CloseBar))
                .kind(ButtonKind::Subtle)
                .el(),
        );
        row(SPACE_2, children)
            .cross(Cross::Center)
            .el()
            .padding_xy(SPACE_3, SPACE_1)
    }

    /// Where the cursor is, what is selected, and about the file.
    fn status(&self) -> Element<Message> {
        let editor = self.editor.borrow();
        let len = editor.len();
        let mut left = Vec::new();
        match editor.mode {
            Mode::Text => {
                let (line, column) = editor.position();
                let line = line.map_or("…".to_string(), |l| l.to_string());
                let column = column.map_or("…".to_string(), |c| c.to_string());
                left.push(format!("Line {line}, column {column}"));
            }
            Mode::Hex => {
                let byte = editor
                    .document
                    .byte(editor.cursor)
                    .map(|b| format!(", byte 0x{b:02x} ({b})"))
                    .unwrap_or_default();
                left.push(format!("Offset 0x{:x}{byte}", editor.cursor));
            }
        }
        if let Some((start, end)) = editor.selection() {
            left.push(format!("{} selected", size_text(end - start)));
        }
        let mut right = Vec::new();
        if let Some(save) = &editor.save {
            let done = save.done.load(std::sync::atomic::Ordering::Relaxed);
            right.push(format!(
                "Saving {:.0}%",
                done as f64 * 100.0 / save.len.max(1) as f64
            ));
        } else if editor.index.version == editor.document.version && !editor.index.done() {
            right.push(format!(
                "Counting lines {:.0}%",
                editor.index.counted() as f64 * 100.0 / editor.index.len.max(1) as f64
            ));
        } else if editor.index.version == editor.document.version && editor.mode == Mode::Text {
            let lines = editor.index.lines();
            right.push(format!(
                "{lines} {}",
                if lines == 1 { "line" } else { "lines" }
            ));
        }
        right.push(size_text(len));
        if editor.mode == Mode::Text {
            right.push(if editor.crlf { "CRLF" } else { "LF" }.into());
        } else {
            right.push(
                if editor.overwrite {
                    "Typing over"
                } else {
                    "Inserting"
                }
                .into(),
            );
        }
        if editor.read_only {
            right.push("Read-only".into());
        }
        if editor.document.modified() {
            right.push("Modified".into());
        }
        let notice = editor.notice.clone();
        let style = TextStyle::sans(LABEL);
        let mut children = vec![text_line(left.join("   ·   "), style, TEXT_MUTED)];
        if let Some(notice) = notice {
            children.push(text_line(notice, style, AMBER[3]));
        }
        children.push(spacer());
        children.push(text_line(right.join("   ·   "), style, TEXT_MUTED));
        row(SPACE_4, children)
            .cross(Cross::Center)
            .el()
            .padding_xy(SPACE_3, SPACE_1)
            .background(SURFACE)
            .el()
    }
}

impl ui::App for App {
    type Message = Message;

    fn title(&self) -> String {
        let editor = self.editor.borrow();
        let name = editor
            .path
            .as_ref()
            .and_then(|p| p.file_name())
            .map_or("New file".to_string(), |n| n.to_string_lossy().into_owned());
        if editor.document.modified() {
            format!("{name} •")
        } else {
            name
        }
    }

    fn size(&self) -> (u32, u32) {
        (900, 620)
    }

    fn embedded_size(&self) -> (u32, u32) {
        (440, 260)
    }

    fn update(&mut self, message: Message) {
        match message {
            Message::Changed => {}
            Message::EditPath(path) => self.path = path,
            Message::Open => self.open(),
            Message::Save => self.save(),
            Message::ToggleMode => self.editor.borrow_mut().toggle_mode(),
            Message::ShowBar(bar) => self.bar = Some(bar),
            Message::CloseBar => self.bar = None,
            Message::Query(query) => {
                self.query = query;
                self.editor.borrow_mut().find(&self.query, false);
            }
            Message::FindNext => {
                let query = self.query.clone();
                self.editor.borrow_mut().find(&query, true);
            }
            Message::Target(target) => self.target = target,
            Message::GoTo => {
                let target = self.target.clone();
                self.editor.borrow_mut().go_to(&target);
            }
            Message::Undo => self.editor.borrow_mut().undo(),
            Message::Redo => self.editor.borrow_mut().redo(),
            Message::Discard => self.discard(),
            Message::UndoDiscard => self.undo_discard(),
            Message::BringBack(index) => self.bring_back(index),
        }
    }

    fn view(&self) -> Element<Message> {
        let text = Element::new(EditorView::new(
            self.editor.clone(),
            self.cache.clone(),
            Message::Changed,
        ));
        if ui::embedded() {
            return column(0.0, vec![text.grow(1.0), self.status()]).el();
        }
        let mut children = vec![title_bar(self.title()), self.toolbar()];
        children.extend(self.banner());
        if let Some(bar) = self.bar {
            children.push(self.bar(bar));
        }
        children.push(text.grow(1.0));
        children.push(self.status());
        let bar_open = self.bar.is_some();
        shortcuts(
            self.toasts.over(column(0.0, children).el()),
            self.editor.clone(),
            move |event, _editor| match event {
                Event::Chord {
                    modifiers,
                    character,
                } if modifiers.control && !modifiers.alt => match character.to_ascii_lowercase() {
                    's' => Some((Message::Save, false)),
                    'f' => Some((Message::ShowBar(Bar::Find), true)),
                    'g' => Some((Message::ShowBar(Bar::GoTo), true)),
                    'h' => Some((Message::ToggleMode, false)),
                    'o' => Some((Message::Open, false)),
                    _ => None,
                },
                Event::Key(Key::Function(3)) => Some((Message::FindNext, false)),
                Event::Key(Key::Escape) if bar_open => Some((Message::CloseBar, true)),
                _ => None,
            },
        )
    }

    fn tick(&mut self) -> bool {
        let mut changed = self.editor.borrow_mut().tick();
        changed |= self.toasts.tick();
        // The draft follows the text a second after typing pauses.
        let version = self.editor.borrow().document.version;
        if version != self.drafted {
            let since = *self.changed_since.get_or_insert_with(Instant::now);
            if since.elapsed() >= DRAFT_AFTER {
                self.keep_draft();
                changed = true;
            }
        }
        changed
    }

    fn closing(&mut self) {
        self.keep_draft();
    }

    /// The file open, where the cursor was, and how it was shown.
    fn kept(&self) -> Option<String> {
        let editor = self.editor.borrow();
        let path = editor
            .path
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_default();
        let mode = match editor.mode {
            Mode::Text => "text",
            Mode::Hex => "hex",
        };
        Some(format!(
            "path\t{path}\ncursor\t{}\nmode\t{mode}\n",
            editor.cursor
        ))
    }

    fn restore(&mut self, kept: &str) {
        // A file asked for on the command line wins.
        if self.from_command_line {
            return;
        }
        let field = |name: &str| {
            kept.lines()
                .find_map(|line| line.strip_prefix(name)?.strip_prefix('\t'))
                .unwrap_or_default()
        };
        let path = field("path");
        if !path.is_empty() {
            match Editor::open(Path::new(path)) {
                Ok(editor) => self.adopt(editor),
                Err(error) => {
                    self.editor.borrow_mut().notice =
                        Some(format!("{error}. It was open last time."));
                    return;
                }
            }
        } else {
            // A text never named: its draft, if any.
            self.adopt(Editor::empty());
        }
        let mut editor = self.editor.borrow_mut();
        if (field("mode") == "hex") != (editor.mode == Mode::Hex) {
            editor.toggle_mode();
        }
        if let Ok(cursor) = field("cursor").parse::<u64>() {
            let end = editor.len();
            editor.move_to(cursor.min(end), false);
        }
    }
}

fn main() {
    let cli = cli::Cli::parse();
    let mut editor = match &cli.file {
        Some(file) => match Editor::open(&absolute(Path::new(file))) {
            Ok(editor) => editor,
            Err(error) => {
                eprintln!("editor: {error}");
                let mut editor = Editor::empty();
                editor.notice = Some(error);
                editor
            }
        },
        None => Editor::empty(),
    };
    if cli.hex && editor.mode == Mode::Text {
        editor.toggle_mode();
    }
    if let Some(line) = cli.line {
        editor.go_to(&line.to_string());
    }
    let mut app = App::new(Editor::empty());
    app.from_command_line = cli.file.is_some();
    app.adopt(editor);
    if app.path.is_empty()
        && let Some(file) = &cli.file
    {
        app.path = absolute(Path::new(file)).display().to_string();
    }
    if let Err(error) = ui::wayland::run(app) {
        eprintln!("editor: {error:?}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests;

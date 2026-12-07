//! A text and hex editor for files of any size (see `cli` for how it is
//! used, and `document`, `index` and `layout` for how it copes with a
//! file of gigabytes, or of one line, or of no text at all).

mod cli;
mod document;
mod editor;
mod index;
mod layout;
mod search;
mod view;

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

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
}

struct App {
    editor: Rc<RefCell<Editor>>,
    cache: Rc<RefCell<TextCache>>,
    /// The path in the toolbar's field.
    path: String,
    bar: Option<Bar>,
    query: String,
    target: String,
    /// Open was pressed with unsaved changes: once more opens anyway.
    discard: bool,
}

/// `path` made absolute, against the working folder.
fn absolute(path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().map_or_else(|_| path.to_path_buf(), |dir| dir.join(path))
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
            discard: false,
        }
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
            if editor.document.modified() && !self.discard {
                editor.notice =
                    Some("There are unsaved changes: Open again to let them go.".into());
                self.discard = true;
                return;
            }
        }
        match Editor::open(&path) {
            Ok(mut editor) => {
                editor.modifiers = self.editor.borrow().modifiers;
                *self.editor.borrow_mut() = editor;
                self.path = path.display().to_string();
            }
            Err(error) => self.editor.borrow_mut().notice = Some(error),
        }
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
                button("Go to", Some(Message::ShowBar(Bar::GoTo)))
                    .kind(ButtonKind::Subtle)
                    .el(),
            ],
        )
        .cross(Cross::Center)
        .el()
        .padding_xy(SPACE_3, SPACE_2)
    }

    fn bar(&self, bar: Bar) -> Element<Message> {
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
        if !matches!(message, Message::Open | Message::Changed) {
            self.discard = false;
        }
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
        if let Some(bar) = self.bar {
            children.push(self.bar(bar));
        }
        children.push(text.grow(1.0));
        children.push(self.status());
        let bar_open = self.bar.is_some();
        shortcuts(
            column(0.0, children).el(),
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
        self.editor.borrow_mut().tick()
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
    let mut app = App::new(editor);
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

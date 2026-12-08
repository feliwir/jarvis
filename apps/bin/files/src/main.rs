//! A file explorer in a window.
//!
//! Places on the left, the folder's files and folders in the middle, the
//! selected one's details and the start of its text on the right. The
//! path can be typed; a search looks for names under the folder. A file
//! opens in the programs whose descriptions say they open its kind (see
//! the `appinfo` library), through the desktop. See
//! `cli.rs` for how it is started, also by the assistant (the recipe's
//! `[app]` actions and tools; `report.rs` for the text the tools print).
//!
//! Pictures, and files a program makes thumbnails of (see the `gallery`
//! library and `appinfo::thumbnailers`), show a small one in the list
//! and a larger one in their details.
//!
//! Deleting moves to the bin at once, with Undo; the bin is a place of
//! its own, where things are put back or, after asking, deleted for good
//! (`docs/behaviour.md`, "Files").

mod cli;
mod listing;
mod report;

use std::path::{Path, PathBuf};

use clap::Parser;
use gfx::TextStyle;
use gfx::palette::*;
use ui::settings::thumbnails;
use ui::*;

use appinfo::kinds::{self, Kind};
use listing::Entry;

#[derive(Clone, Debug)]
enum Message {
    /// Show a folder (or a file's folder, with the file selected).
    Go(PathBuf),
    Select(usize),
    Back,
    Forward,
    Up,
    EditPath(String),
    GoToTyped,
    EditQuery(String),
    Search,
    EndSearch,
    ToggleHidden,
    /// The arrows: one down (+1) or up (−1).
    Move(i32),
    OpenSelected,
    /// Open the selected file in the program of this index among those
    /// that open it.
    OpenWith(usize),
    /// Nothing is selected any more: in a narrow window, back from a
    /// file's details to the list.
    Deselect,
    /// In a narrow window: show the places, or the list again.
    Places,
    /// Move the selected file or folder to the bin.
    ToBin,
    /// Take back the last change to files (Ctrl+Z, or a message's Undo).
    Undo,
    StartRename,
    EditName(String),
    Rename,
    CancelRename,
    /// Show what is in the bin.
    ShowBin,
    /// Put the selected thing in the bin back where it was.
    PutBack,
    /// Ask before deleting the selected thing in the bin for good.
    AskDelete,
    /// Ask before emptying the bin.
    AskEmpty,
    /// Select every file and folder shown.
    SelectAll,
    /// The keys to the path (Ctrl+L) or the search (Ctrl+F).
    FocusPath,
    FocusSearch,
    /// Read the folder again (F5).
    Reload,
    /// Thumbnails a step larger (+1), smaller (−1), or as they were (0):
    /// Ctrl+Plus, Ctrl+Minus, Ctrl+0.
    Thumbnails(i32),
    /// The question asked was answered yes.
    Confirmed,
    /// Or no.
    Cancelled,
}

/// A change to files that Undo takes back.
#[derive(Debug)]
enum Done {
    Binned(Vec<wastebin::Binned>),
    Renamed { from: PathBuf, to: PathBuf },
    PutBack(Vec<PathBuf>),
}

/// What is asked before it is done, being a change that cannot be undone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Asking {
    DeleteForGood,
    EmptyBin,
}

/// A search's results.
struct Search {
    text: String,
    results: Vec<Entry>,
    /// It stopped at the most it collects.
    more: bool,
    /// It stopped after the longest it looks.
    unfinished: bool,
}

struct Files {
    folder: PathBuf,
    entries: Vec<Entry>,
    /// Why the folder could not be read.
    problem: Option<String>,
    selected: Option<usize>,
    /// Everything selected, where Ctrl and Shift clicks chose more than
    /// one: `selected` (the one shown in the details) and the others.
    marked: std::collections::BTreeSet<usize>,
    /// The selected file's start, if it is text.
    preview: Option<String>,
    back: Vec<PathBuf>,
    forward: Vec<PathBuf>,
    typed_path: String,
    query: String,
    search: Option<Search>,
    hidden: bool,
    /// The installed programs, for those that open a file.
    apps: Vec<appinfo::App>,
    /// The kind of the file last asked about (the selected one): told
    /// from its first bytes, so read once, not for every row.
    kind: std::cell::RefCell<Option<(PathBuf, &'static Kind)>>,
    /// What opening a file did, or why it could not.
    notice: Option<String>,
    /// A narrow window shows the places instead of the list.
    places_open: bool,
    /// The bin is shown, with what is in it (`entries` follows it).
    bin: Option<Vec<wastebin::Binned>>,
    /// Changes Undo takes back, the last last.
    done: Vec<Done>,
    /// The new name being typed for the selected one.
    renaming: Option<String>,
    asking: Option<Asking>,
    toasts: ui::toast::Toasts<Message>,
    /// A folder or a search was asked for when it started: that, and not
    /// where it was left.
    asked_for: bool,
    thumbs: gallery::Thumbnails,
    /// The system's settings: the size of thumbnails, which Settings
    /// changes too.
    settings: ui::settings::Store,
}

/// Most changes Undo goes back through.
const UNDO_MOST: usize = 50;

/// Where people usually go.
fn places() -> Vec<(&'static str, PathBuf)> {
    let home = std::env::var("HOME").unwrap_or_else(|_| "/".into());
    [
        ("Home", PathBuf::from(home)),
        ("Computer", PathBuf::from("/")),
        ("Data disk", PathBuf::from("/mnt/data")),
        ("Programs", PathBuf::from("/bin")),
        ("Temporary", PathBuf::from("/tmp")),
    ]
    .into_iter()
    .filter(|(_, path)| path.is_dir())
    .collect()
}

impl Files {
    fn new(start: &Path) -> Self {
        let mut files = Files {
            folder: PathBuf::new(),
            entries: Vec::new(),
            problem: None,
            selected: None,
            marked: Default::default(),
            preview: None,
            back: Vec::new(),
            forward: Vec::new(),
            typed_path: String::new(),
            query: String::new(),
            search: None,
            hidden: false,
            apps: appinfo::installed(),
            kind: Default::default(),
            notice: None,
            places_open: false,
            bin: None,
            done: Vec::new(),
            renaming: None,
            asking: None,
            toasts: ui::toast::Toasts::new(),
            asked_for: false,
            thumbs: gallery::Thumbnails::new(),
            settings: ui::settings::Store::system(),
        };
        files.go(start);
        files.back.clear();
        files
    }

    /// What the list shows: the search's results, or the folder's
    /// entries (without hidden ones unless asked).
    fn shown(&self) -> Vec<&Entry> {
        match &self.search {
            Some(search) => search.results.iter().collect(),
            None if self.bin.is_some() => self.entries.iter().collect(),
            None => self
                .entries
                .iter()
                .filter(|entry| self.hidden || !entry.hidden())
                .collect(),
        }
    }

    /// Shows `path`: a folder, or a file in its folder, selected.
    fn go(&mut self, path: &Path) {
        let path = if path.is_relative() {
            self.folder.join(path)
        } else {
            path.to_path_buf()
        };
        let (folder, file) = if path.is_dir() {
            (path.clone(), None)
        } else {
            match path.parent() {
                Some(parent) if parent.is_dir() => (parent.to_path_buf(), Some(path.clone())),
                _ => (path.clone(), None),
            }
        };
        if !self.folder.as_os_str().is_empty() && self.folder != folder {
            self.back.push(self.folder.clone());
            self.forward.clear();
        }
        self.show_folder(folder);
        if let Some(file) = file {
            self.hidden |= file
                .file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with('.'));
            let index = self.shown().iter().position(|entry| entry.path == file);
            if let Some(index) = index {
                self.select(index);
            }
        }
    }

    fn show_folder(&mut self, folder: PathBuf) {
        self.search = None;
        self.bin = None;
        self.selected = None;
        self.preview = None;
        self.renaming = None;
        self.asking = None;
        match listing::list(&folder) {
            Ok(entries) => {
                self.entries = entries;
                self.problem = None;
            }
            Err(problem) => {
                self.entries.clear();
                self.problem = Some(problem);
            }
        }
        self.typed_path = folder.display().to_string();
        self.folder = folder;
    }

    fn select(&mut self, index: usize) {
        self.marked = [index].into();
        self.point_at(index);
    }

    /// Shows `index`'s details, leaving what else is selected.
    fn point_at(&mut self, index: usize) {
        self.notice = None;
        self.renaming = None;
        self.asking = None;
        let entry = self.shown().get(index).map(|entry| (*entry).clone());
        self.selected = entry.as_ref().map(|_| index);
        self.preview = entry
            .filter(|entry| !entry.folder)
            .and_then(|entry| listing::preview(&entry.path, 40));
    }

    fn open(&mut self, index: usize) {
        let Some(entry) = self.shown().get(index).map(|entry| (*entry).clone()) else {
            return;
        };
        if entry.folder {
            self.go(&entry.path);
        } else if self.search.is_some() {
            // A file found: shown in its folder.
            self.go(&entry.path);
        } else {
            self.select(index);
            // In the first program that opens it, if one does.
            if !self.openers(&entry.path).is_empty() {
                self.open_with(0);
            }
        }
    }
    /// Which of the sizes of thumbnails the settings say.
    fn thumbnail(&self) -> usize {
        thumbnails::index(self.settings.number(thumbnails::NAME, thumbnails::DEFAULT))
    }

    /// Whether `entry` shows a thumbnail.
    fn has_thumbnail(&self, entry: &Entry) -> bool {
        !entry.folder && self.thumbs.may_show(&entry.path)
    }

    /// `entry`'s icon, or its thumbnail once made, in a square `room`
    /// wide.
    fn entry_icon(&self, entry: &Entry, room: f64) -> Element<Message> {
        let size = (room * ICON_IN_ROOM).max(ICON);
        let plain = sized_icon(entry.folder, entry.mode & 0o111 != 0, size)
            .center()
            .width(room)
            .height(room);
        if !self.has_thumbnail(entry) {
            return plain;
        }
        // Its whole shape (an upright page, a wide photo), fitted into
        // the square the icons take, so the names stay in line.
        let key = gallery::Key::whole(&entry.path, room);
        match self.thumbs.get(&key) {
            gallery::Thumb::Ready(_) => gallery::thumbnail(&self.thumbs, &key, room)
                .center()
                .width(room)
                .height(room),
            gallery::Thumb::Loading | gallery::Thumb::Failed => plain,
        }
    }

    /// The kind of the file at `path`, read once while it is the one
    /// asked about.
    fn kind_of(&self, path: &Path) -> &'static Kind {
        let mut known = self.kind.borrow_mut();
        match &*known {
            Some((at, kind)) if at == path => kind,
            _ => {
                let kind = kinds::of(path);
                *known = Some((path.to_path_buf(), kind));
                kind
            }
        }
    }

    /// The programs that open the file at `path`, the first the usual one.
    fn openers(&self, path: &Path) -> Vec<appinfo::Opener<'_>> {
        appinfo::openers_of(&self.apps, path, self.kind_of(path))
    }

    /// What `entry` is, for people: a file's kind by its content.
    fn kind_name(&self, entry: &Entry) -> String {
        if entry.folder || entry.link {
            return entry.kind().into();
        }
        let kind = self.kind_of(&entry.path);
        if std::ptr::eq(kind, kinds::DATA) && entry.kind() == "Program" {
            return "Program".into();
        }
        kind.name.into()
    }

    /// Opens the selected file in the program `which` of those that open
    /// it, through the desktop.
    fn open_with(&mut self, which: usize) {
        let shown = self.shown();
        let Some(entry) = self.selected.and_then(|index| shown.get(index)) else {
            return;
        };
        let path = entry.path.clone();
        let openers = self.openers(&path);
        let Some(opener) = openers.get(which) else {
            return;
        };
        let name = opener.app.name.clone();
        let sent = appinfo::desktop::send(&opener.request(&path));
        self.notice = Some(match sent {
            Ok(_) => format!("Opened in {name}."),
            Err(why) => format!("Could not open it in {name}: {why}"),
        });
    }

    /// The bins there are: the home's, and those of the disks among the
    /// places.
    fn bins() -> Vec<PathBuf> {
        let tops: Vec<PathBuf> = places().into_iter().map(|(_, path)| path).collect();
        wastebin::bins(&tops)
    }

    /// Shows what is in the bin, newest first.
    fn show_bin(&mut self) {
        self.search = None;
        self.selected = None;
        self.preview = None;
        self.renaming = None;
        self.asking = None;
        self.problem = None;
        let binned = wastebin::list_in(&Self::bins());
        // Each as it was named, and when it was deleted.
        self.entries = binned
            .iter()
            .filter_map(|b| {
                let mut entry = Entry::read(&b.path())?;
                entry.name = b.original_name();
                entry.modified = Some(b.deleted);
                Some(entry)
            })
            .collect();
        self.bin = Some(binned);
    }

    /// Reads the folder (or the bin) again after a change, keeping the
    /// search's results that are still there, and selects `path` if
    /// given, else what is now where the selection was.
    fn refresh(&mut self, path: Option<&Path>) {
        let was = self.selected;
        if self.bin.is_some() {
            self.show_bin();
        } else if let Some(search) = &mut self.search {
            search.results.retain(|entry| entry.path.exists());
            if let Some(path) = path
                && !search.results.iter().any(|entry| entry.path == path)
                && let Some(entry) = Entry::read(path)
            {
                search.results.push(entry);
            }
        } else {
            self.show_folder(self.folder.clone());
        }
        self.selected = None;
        self.preview = None;
        let shown = self.shown();
        let index = match path {
            Some(path) => shown.iter().position(|entry| entry.path == path),
            None => was.map(|index| index.min(shown.len().saturating_sub(1))),
        };
        if let Some(index) = index.filter(|_| !shown.is_empty()) {
            self.select(index);
        }
    }

    /// The indices selected: several, or the one, or none.
    fn chosen(&self) -> Vec<usize> {
        match self.selected {
            Some(index) if self.marked.len() > 1 && self.marked.contains(&index) => {
                self.marked.iter().copied().collect()
            }
            Some(index) => vec![index],
            None => Vec::new(),
        }
    }

    fn is_chosen(&self, index: usize) -> bool {
        self.selected == Some(index) || (self.marked.contains(&index) && self.chosen().len() > 1)
    }

    /// The entries selected, and in the bin what each is there.
    fn chosen_entries(&self) -> Vec<(Entry, Option<wastebin::Binned>)> {
        let shown = self.shown();
        self.chosen()
            .into_iter()
            .filter_map(|index| {
                let entry = (*shown.get(index)?).clone();
                let binned = match &self.bin {
                    Some(bin) => Some(bin.iter().find(|b| b.path() == entry.path)?.clone()),
                    None => None,
                };
                Some((entry, binned))
            })
            .collect()
    }

    /// A Ctrl click: `index` is selected too, or no longer.
    fn toggle(&mut self, index: usize) {
        let mut marked: std::collections::BTreeSet<usize> = self.chosen().into_iter().collect();
        if !marked.remove(&index) {
            marked.insert(index);
        }
        let next = if marked.contains(&index) {
            Some(index)
        } else {
            marked.iter().next_back().copied()
        };
        self.marked = marked;
        match next {
            Some(next) => self.point_at(next),
            None => {
                self.selected = None;
                self.preview = None;
            }
        }
    }

    /// A Shift click: everything from the selected one to `index`.
    fn extend(&mut self, index: usize) {
        let from = self.selected.unwrap_or(index);
        self.marked = (from.min(index)..=from.max(index)).collect();
        self.point_at(index);
    }

    fn select_all(&mut self) {
        let count = self.shown().len();
        if count == 0 {
            return;
        }
        self.marked = (0..count).collect();
        let index = self.selected.unwrap_or(0);
        self.point_at(index);
    }

    /// The selected entry, and, in the bin, what it is there.
    fn selection(&self) -> Option<(Entry, Option<wastebin::Binned>)> {
        let index = self.selected?;
        let entry = (*self.shown().get(index)?).clone();
        let binned = match &self.bin {
            Some(bin) => Some(bin.iter().find(|b| b.path() == entry.path)?.clone()),
            None => None,
        };
        Some((entry, binned))
    }

    fn did(&mut self, done: Done) {
        self.done.push(done);
        if self.done.len() > UNDO_MOST {
            self.done.remove(0);
        }
    }

    /// Moves what is selected to the bin, at once, with a way to take it
    /// back.
    fn move_to_bin(&mut self) {
        let chosen: Vec<Entry> = self
            .chosen_entries()
            .into_iter()
            .filter(|(_, binned)| binned.is_none())
            .map(|(entry, _)| entry)
            .collect();
        if chosen.is_empty() {
            return;
        }
        let mut binned = Vec::new();
        let mut problem = None;
        for entry in &chosen {
            match wastebin::move_to_bin(&entry.path) {
                Ok(done) => binned.push(done),
                Err(error) => {
                    problem = Some(format!(
                        "Could not move “{}” to the bin: {error}.",
                        entry.name
                    ))
                }
            }
        }
        if !binned.is_empty() {
            let text = match binned.as_slice() {
                [one] => format!("“{}” moved to the bin", one.original_name()),
                many => format!("{} items moved to the bin", many.len()),
            };
            self.toasts.show_with(text, "Undo", Message::Undo);
            self.did(Done::Binned(binned));
            self.refresh(None);
        }
        self.notice = problem;
    }

    /// Takes back the last change to files.
    fn undo(&mut self) {
        self.toasts.clear();
        let Some(done) = self.done.pop() else {
            self.toasts.show("Nothing to undo");
            return;
        };
        let back = match &done {
            // The last binned first, so a name taken twice comes back as
            // it was.
            Done::Binned(binned) => binned
                .iter()
                .rev()
                .map(wastebin::put_back)
                .collect::<Result<Vec<_>, _>>()
                .map(|back| back.into_iter().next_back().unwrap_or_default()),
            Done::Renamed { from, to } => {
                if from.exists() {
                    Err(std::io::Error::other(format!(
                        "there is already “{}”",
                        folder_name(from)
                    )))
                } else {
                    std::fs::rename(to, from).map(|_| from.clone())
                }
            }
            Done::PutBack(paths) => paths
                .iter()
                .map(|path| wastebin::move_to_bin(path).map(|binned| binned.path()))
                .collect::<Result<Vec<_>, _>>()
                .map(|back| back.into_iter().next_back().unwrap_or_default()),
        };
        match back {
            Ok(path) => {
                // Back in the bin: shown where it is now if the bin is.
                let show = match done {
                    Done::PutBack(_) => self.bin.is_some().then_some(path),
                    _ => Some(path),
                };
                self.refresh(show.as_deref());
            }
            Err(error) => {
                self.notice = Some(format!("Could not undo: {error}."));
            }
        }
    }

    /// Gives the selected one the name typed, if it can have it.
    fn rename(&mut self) {
        let Some(name) = self.renaming.take() else {
            return;
        };
        let Some((entry, None)) = self.selection() else {
            return;
        };
        let name = name.trim();
        if name == entry.name || name.is_empty() {
            return;
        }
        let problem = if name.contains('/') {
            Some("A name cannot have / in it.".to_string())
        } else if name == "." || name == ".." {
            Some(format!("“{name}” is not a name a file can have."))
        } else {
            None
        };
        let to = entry.path.with_file_name(name);
        let problem = problem.or_else(|| {
            std::fs::symlink_metadata(&to)
                .is_ok()
                .then(|| format!("There is already “{name}” here."))
        });
        if let Some(problem) = problem {
            // The name stays, to be put right.
            self.renaming = Some(name.to_string());
            self.notice = Some(problem);
            return;
        }
        match std::fs::rename(&entry.path, &to) {
            Ok(()) => {
                self.did(Done::Renamed {
                    from: entry.path.clone(),
                    to: to.clone(),
                });
                if name.starts_with('.') {
                    self.hidden = true;
                }
                self.refresh(Some(&to));
            }
            Err(error) => {
                self.renaming = Some(name.to_string());
                self.notice = Some(format!("Could not rename it: {error}."));
            }
        }
    }

    fn put_back(&mut self) {
        let mut back = Vec::new();
        let mut problem = None;
        for (entry, binned) in self.chosen_entries() {
            let Some(binned) = binned else { continue };
            match wastebin::put_back(&binned) {
                Ok(to) => back.push(to),
                Err(error) => {
                    problem = Some(format!("Could not put “{}” back: {error}.", entry.name));
                }
            }
        }
        if !back.is_empty() {
            let text = match back.as_slice() {
                [to] => format!(
                    "“{}” put back in {}",
                    folder_name(to),
                    to.parent().map(folder_name).unwrap_or_default()
                ),
                many => format!("{} items put back", many.len()),
            };
            self.toasts.show_with(text, "Undo", Message::Undo);
            self.did(Done::PutBack(back));
            self.refresh(None);
        }
        self.notice = problem;
    }

    /// Does what was asked about, now that the answer is yes.
    fn confirmed(&mut self) {
        let asked = self.asking.take();
        match asked {
            Some(Asking::DeleteForGood) => {
                let mut gone = Vec::new();
                let mut problem = None;
                for (entry, binned) in self.chosen_entries() {
                    let deleted = match &binned {
                        Some(binned) => wastebin::delete_for_good(binned),
                        // Shift+Delete: not into the bin.
                        None if entry.folder && !entry.link => std::fs::remove_dir_all(&entry.path),
                        None => std::fs::remove_file(&entry.path),
                    };
                    match deleted {
                        Ok(()) => gone.push((entry.name, binned)),
                        Err(error) => {
                            problem = Some(format!("Could not delete “{}”: {error}.", entry.name));
                        }
                    }
                }
                // What is gone cannot be put back by Undo either.
                for done in &mut self.done {
                    if let Done::Binned(binned) = done {
                        binned.retain(|b| !gone.iter().any(|(_, g)| g.as_ref() == Some(b)));
                    }
                }
                self.done
                    .retain(|done| !matches!(done, Done::Binned(b) if b.is_empty()));
                match gone.as_slice() {
                    [] => {}
                    [(name, _)] => self.toasts.show(format!("“{name}” deleted")),
                    many => self.toasts.show(format!("{} items deleted", many.len())),
                }
                self.refresh(None);
                self.notice = problem;
            }
            Some(Asking::EmptyBin) => {
                let all = wastebin::list_in(&Self::bins());
                let failed = all
                    .iter()
                    .filter(|b| wastebin::delete_for_good(b).is_err())
                    .count();
                // What was undone from the bin can be no more.
                self.done.retain(|done| !matches!(done, Done::Binned(_)));
                self.toasts.show(if failed == 0 {
                    "The bin is empty".to_string()
                } else {
                    format!("{failed} could not be deleted")
                });
                self.refresh(None);
            }
            None => {}
        }
    }

    fn search_for(&mut self, text: &str) {
        let text = text.trim();
        if text.is_empty() {
            self.search = None;
            return;
        }
        let found = listing::search(&self.folder, text, self.hidden);
        self.query = text.to_string();
        self.search = Some(Search {
            text: text.to_string(),
            results: found.entries,
            more: found.more,
            unfinished: found.unfinished,
        });
        self.selected = None;
        self.preview = None;
    }
}

impl App for Files {
    type Message = Message;

    fn title(&self) -> String {
        if self.bin.is_some() {
            return "Bin".into();
        }
        match &self.search {
            Some(search) => format!("“{}” in {}", search.text, folder_name(&self.folder)),
            None => folder_name(&self.folder),
        }
    }

    fn size(&self) -> (u32, u32) {
        (920, 580)
    }

    fn embedded_size(&self) -> (u32, u32) {
        (440, 260)
    }

    fn update(&mut self, message: Message) {
        match message {
            Message::Go(path) => {
                self.places_open = false;
                self.go(&path);
            }
            Message::Deselect => {
                self.selected = None;
                self.preview = None;
                self.notice = None;
            }
            Message::Places => self.places_open = !self.places_open,
            // Ctrl and Shift clicks choose more than one.
            Message::Select(index) if ui::modifiers().control && !ui::embedded() => {
                self.toggle(index)
            }
            Message::Select(index) if ui::modifiers().shift && !ui::embedded() => {
                self.extend(index)
            }
            Message::SelectAll => self.select_all(),
            Message::FocusPath => ui::focus("path"),
            Message::FocusSearch => ui::focus("search"),
            Message::Reload => self.refresh(None),
            Message::Select(index) if self.bin.is_some() => self.select(index),
            Message::Select(index) => {
                if self.selected == Some(index) {
                    self.open(index);
                } else {
                    let folder = self.shown().get(index).is_some_and(|entry| entry.folder);
                    if folder && self.search.is_none() {
                        self.open(index);
                    } else {
                        self.select(index);
                    }
                }
            }
            // Out of the bin: to the folder shown before it.
            Message::Back | Message::Up if self.bin.is_some() => {
                self.show_folder(self.folder.clone());
            }
            Message::Back => {
                if let Some(folder) = self.back.pop() {
                    self.forward.push(self.folder.clone());
                    self.show_folder(folder);
                }
            }
            Message::Forward => {
                if let Some(folder) = self.forward.pop() {
                    self.back.push(self.folder.clone());
                    self.show_folder(folder);
                }
            }
            Message::Up => {
                if self.search.is_some() {
                    self.search = None;
                } else if let Some(parent) = self.folder.parent().map(Path::to_path_buf) {
                    let from = self.folder.clone();
                    self.go(&parent);
                    // The folder we came from stays selected.
                    if let Some(index) = self.shown().iter().position(|e| e.path == from) {
                        self.select(index);
                    }
                }
            }
            Message::EditPath(text) => self.typed_path = text,
            Message::GoToTyped => {
                let typed = PathBuf::from(self.typed_path.trim());
                self.go(&typed);
            }
            Message::EditQuery(text) => {
                if text.is_empty() {
                    self.search = None;
                }
                self.query = text;
            }
            Message::Search => {
                let text = self.query.clone();
                self.search_for(&text);
            }
            Message::EndSearch => {
                self.search = None;
                self.query.clear();
                self.selected = None;
                self.preview = None;
            }
            Message::ToggleHidden => {
                self.hidden = !self.hidden;
                self.selected = None;
                self.preview = None;
            }
            Message::Move(step) => {
                let count = self.shown().len();
                if count == 0 {
                    return;
                }
                let next = match self.selected {
                    Some(index) => (index as i64 + step as i64).clamp(0, count as i64 - 1),
                    None if step > 0 => 0,
                    None => count as i64 - 1,
                };
                self.select(next as usize);
            }
            Message::OpenSelected => {
                if let Some(index) = self.selected {
                    self.open(index);
                }
            }
            Message::OpenWith(which) => self.open_with(which),
            Message::ToBin => self.move_to_bin(),
            Message::Undo => self.undo(),
            Message::StartRename => {
                if self.chosen().len() == 1
                    && let Some((entry, None)) = self.selection()
                {
                    self.asking = None;
                    self.renaming = Some(entry.name);
                }
            }
            Message::EditName(name) => {
                self.notice = None;
                self.renaming = Some(name);
            }
            Message::Rename => self.rename(),
            Message::CancelRename => {
                self.renaming = None;
                self.notice = None;
            }
            Message::ShowBin => {
                self.places_open = false;
                self.show_bin();
            }
            Message::PutBack => self.put_back(),
            // In the bin, or (Shift+Delete) without it.
            Message::AskDelete => {
                if !self.chosen().is_empty() {
                    self.asking = Some(Asking::DeleteForGood);
                }
            }
            Message::AskEmpty => {
                if self.bin.as_ref().is_some_and(|bin| !bin.is_empty()) {
                    self.asking = Some(Asking::EmptyBin);
                }
            }
            Message::Thumbnails(step) => {
                let index = match step {
                    0 => thumbnails::index(thumbnails::DEFAULT),
                    _ => self
                        .thumbnail()
                        .saturating_add_signed(step as isize)
                        .min(thumbnails::SIZES.len() - 1),
                };
                let size = thumbnails::SIZES[index].0.to_string();
                if let Err(error) = self.settings.set(thumbnails::NAME, &size) {
                    self.notice = Some(format!("Cannot change the setting: {error}"));
                }
            }
            Message::Confirmed => self.confirmed(),
            Message::Cancelled => self.asking = None,
        }
    }

    fn tick(&mut self) -> bool {
        // Settings may have changed the size of thumbnails.
        self.toasts.tick() | self.thumbs.tick() | self.settings.changed()
    }

    /// The folder shown, whether hidden files are, and the one selected.
    fn kept(&self) -> Option<String> {
        let selected = self
            .selection()
            .filter(|(_, binned)| binned.is_none() && self.search.is_none())
            .map(|(entry, _)| entry.name)
            .unwrap_or_default();
        Some(format!(
            "folder\t{}\nhidden\t{}\nselected\t{selected}\n",
            self.folder.display(),
            u8::from(self.hidden)
        ))
    }

    fn restore(&mut self, kept: &str) {
        if self.asked_for {
            return;
        }
        let field = |name: &str| {
            kept.lines()
                .find_map(|line| line.strip_prefix(name)?.strip_prefix('\t'))
                .unwrap_or_default()
        };
        let folder = PathBuf::from(field("folder"));
        if !folder.is_dir() {
            return;
        }
        self.hidden = field("hidden") == "1";
        let selected = field("selected");
        if selected.is_empty() {
            self.go(&folder);
        } else {
            self.go(&folder.join(selected));
        }
        self.back.clear();
        self.forward.clear();
    }

    fn view(&self) -> Element<Message> {
        if ui::embedded() {
            return self.compact();
        }
        // How many panes fit side by side: the places, the list and the
        // selected file's details in a wide window; two of them in a
        // middling one; one in a narrow or a low one, each over the last
        // (the places, or the details, or the list).
        let panes = match (ui::width_class(), ui::height_class()) {
            (_, HeightClass::Short) | (WidthClass::Compact, _) => 1,
            (WidthClass::Medium, _) => 2,
            (WidthClass::Expanded, _) => 3,
        };
        let selected = self.selected.is_some();
        let body = match panes {
            1 if self.places_open => vec![self.sidebar(None).grow(1.0)],
            1 if selected => vec![self.details(None).grow(1.0)],
            1 => vec![self.list(false).grow(1.0)],
            2 if selected => vec![self.list(false).grow(1.0), self.details(Some(280.0))],
            2 => vec![self.sidebar(Some(180.0)), self.list(false).grow(1.0)],
            _ => {
                let mut all = vec![self.sidebar(Some(180.0)), self.list(true).grow(1.0)];
                if selected {
                    all.push(self.details(Some(280.0)));
                }
                all
            }
        };
        let body = row(0.0, body).cross(Cross::Stretch).el().grow(1.0);
        // Escape goes back a step where the details lie over the list.
        let over = panes == 1 && selected;
        let many = self.chosen().len() > 1;
        let in_bin = self.bin.is_some();
        let asking = self.asking.is_some();
        let mut parts = vec![title_bar(self.title()), self.toolbar(panes == 1), body];
        parts.extend(self.question());
        parts.push(self.status());
        on_keys(
            self.toasts.over(column(0.0, parts).el()),
            move |event| match event {
                Event::Key(Key::Down) => Some(Message::Move(1)),
                Event::Key(Key::Up) => Some(Message::Move(-1)),
                // A question asked waits for its answer: Return is not it,
                // the answer being one that cannot be undone.
                Event::Key(Key::Escape) if asking => Some(Message::Cancelled),
                Event::Key(Key::Enter) if !asking => Some(Message::OpenSelected),
                Event::Key(Key::Backspace) => Some(Message::Up),
                Event::Key(Key::Delete) if in_bin || ui::modifiers().shift => {
                    Some(Message::AskDelete)
                }
                Event::Key(Key::Left) if ui::modifiers().alt => Some(Message::Back),
                Event::Key(Key::Right) if ui::modifiers().alt => Some(Message::Forward),
                Event::Key(Key::Function(5)) => Some(Message::Reload),
                Event::Key(Key::Delete) => Some(Message::ToBin),
                Event::Key(Key::Function(2)) if !in_bin => Some(Message::StartRename),
                Event::Key(Key::Escape) if over || many => Some(Message::Deselect),
                Event::Key(Key::Escape) => Some(Message::EndSearch),
                Event::Chord {
                    modifiers,
                    character,
                } if modifiers.alt && matches!(character, 'h' | 'H') => Some(Message::ToggleHidden),
                Event::Chord {
                    modifiers,
                    character,
                } if modifiers.control && matches!(character, 'z' | 'Z') => Some(Message::Undo),
                Event::Chord {
                    modifiers,
                    character,
                } if modifiers.control && matches!(character, '+' | '=') => {
                    Some(Message::Thumbnails(1))
                }
                Event::Chord {
                    modifiers,
                    character,
                } if modifiers.control && matches!(character, '-' | '_') => {
                    Some(Message::Thumbnails(-1))
                }
                Event::Chord {
                    modifiers,
                    character,
                } if modifiers.control && *character == '0' => Some(Message::Thumbnails(0)),
                Event::Chord {
                    modifiers,
                    character,
                } if modifiers.control && matches!(character, 'a' | 'A') => {
                    Some(Message::SelectAll)
                }
                Event::Chord {
                    modifiers,
                    character,
                } if modifiers.control && matches!(character, 'l' | 'L') => {
                    Some(Message::FocusPath)
                }
                Event::Chord {
                    modifiers,
                    character,
                } if modifiers.control && matches!(character, 'f' | 'F') => {
                    Some(Message::FocusSearch)
                }
                _ => None,
            },
        )
    }
}

fn folder_name(folder: &Path) -> String {
    folder.file_name().map_or_else(
        || folder.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    )
}

impl Files {
    /// Shown inside the assistant's chat: what the search found, each
    /// with the folder it is in, small. Not searching (after opening a
    /// folder there), the folder's files and folders the same way.
    fn compact(&self) -> Element<Message> {
        let shown = self.shown();
        let where_ = self.folder.display();
        let heading = if let Some(problem) = &self.problem {
            format!("Cannot open {where_}: {problem}")
        } else {
            match &self.search {
                Some(search) if shown.is_empty() => {
                    format!("Nothing below {where_} is called “{}”.", search.text)
                }
                Some(search) => format!(
                    "{}{} found below {where_} for “{}”",
                    if search.more { "More than " } else { "" },
                    shown.len(),
                    search.text
                ),
                None if shown.is_empty() => format!("{where_} is empty."),
                None => format!("{} in {where_}", shown.len()),
            }
        };
        let searching = self.search.is_some();
        let rows = shown
            .iter()
            .enumerate()
            .map(|(index, entry)| {
                // Where a result is, below the folder searched; in a
                // folder, how big a file is.
                let place = if searching {
                    entry
                        .path
                        .parent()
                        .and_then(|p| p.strip_prefix(&self.folder).ok())
                        .map(|p| p.display().to_string())
                        .filter(|p| !p.is_empty())
                        .unwrap_or_else(|| folder_name(&self.folder))
                } else {
                    entry.kind().to_string()
                };
                let about = if entry.folder {
                    place
                } else {
                    format!("{place}  ·  {}", listing::size_text(entry.size))
                };
                let color = if entry.hidden() { TEXT_MUTED } else { TEXT };
                pressable(
                    row(
                        SPACE_3,
                        vec![
                            icon(entry.folder, entry.mode & 0o111 != 0),
                            column(
                                0.0,
                                vec![
                                    text_line(entry.name.clone(), TextStyle::sans(BODY), color),
                                    text_line(about, TextStyle::sans(LABEL), TEXT_MUTED),
                                ],
                            )
                            .el()
                            .grow(1.0),
                        ],
                    )
                    .cross(Cross::Center)
                    .el()
                    .padding_xy(SPACE_2, SPACE_1),
                    Some(Message::Select(index)),
                )
                .selected(self.is_chosen(index))
                .el()
            })
            .collect();
        let (_, height) = self.embedded_size();
        let mut parts = vec![
            text_line(heading, TextStyle::sans(LABEL), TEXT_MUTED).padding_xy(SPACE_2, 0.0),
            scroll(column(1.0, rows).el()).el().grow(1.0),
        ];
        // The selected file, opened from the chat in the programs that
        // open it.
        if let Some(entry) = self.selected.and_then(|index| shown.get(index))
            && !entry.folder
        {
            let mut actions: Vec<Element<Message>> = self
                .openers(&entry.path)
                .iter()
                .enumerate()
                .map(|(which, opener)| {
                    button(
                        format!("Open in {}", opener.app.name),
                        Some(Message::OpenWith(which)),
                    )
                    .kind(if which == 0 {
                        ButtonKind::Primary
                    } else {
                        ButtonKind::Regular
                    })
                    .el()
                })
                .collect();
            if let Some(notice) = &self.notice {
                actions
                    .push(text_line(notice.clone(), TextStyle::sans(LABEL), TEXT_MUTED).grow(1.0));
            } else if actions.is_empty() {
                actions.push(text_line(
                    format!("No program opens {}.", entry.name),
                    TextStyle::sans(LABEL),
                    TEXT_MUTED,
                ));
            }
            parts.push(row(SPACE_2, actions).cross(Cross::Center).el());
        }
        column(SPACE_2, parts)
            .el()
            .padding(SPACE_3)
            .height(height as f64)
            .background(SURFACE)
            .el()
    }

    /// The ways around and the two fields: in one row, or in two where
    /// the window is `narrow`, with a way to the places, which have no
    /// pane of their own there.
    fn toolbar(&self, narrow: bool) -> Element<Message> {
        let tool = |text: &str, message: Option<Message>| {
            button(text, message).kind(ButtonKind::Subtle).el()
        };
        let mut around = vec![
            tool("←", (!self.back.is_empty()).then_some(Message::Back)),
            tool("→", (!self.forward.is_empty()).then_some(Message::Forward)),
            tool(
                "↑",
                (self.folder.parent().is_some() || self.search.is_some()).then_some(Message::Up),
            ),
            text_input(self.typed_path.clone(), "Path", Message::EditPath)
                .on_submit(Message::GoToTyped)
                .named("path")
                .el()
                .grow(1.0),
        ];
        let search = text_input(self.query.clone(), "Search names…", Message::EditQuery)
            .on_submit(Message::Search)
            .named("search")
            .el();
        let hidden = tool(
            if self.hidden {
                "Hide hidden"
            } else {
                "Show hidden"
            },
            Some(Message::ToggleHidden),
        );
        if !narrow {
            around.extend([search.width(220.0), hidden]);
            return row(SPACE_2, around).el().padding_xy(SPACE_3, SPACE_2);
        }
        let places = button("Places", Some(Message::Places))
            .kind(if self.places_open {
                ButtonKind::Regular
            } else {
                ButtonKind::Subtle
            })
            .el();
        column(
            SPACE_2,
            vec![
                row(SPACE_2, around).el(),
                row(SPACE_2, vec![search.grow(1.0), places, hidden]).el(),
            ],
        )
        .el()
        .padding_xy(SPACE_3, SPACE_2)
    }

    /// The places: a pane `width` wide beside the list, or (`None`) all
    /// there is to see, in a narrow window.
    fn sidebar(&self, width: Option<f64>) -> Element<Message> {
        let mut items = vec![
            text_styled("Places", TextStyle::sans(LABEL).semibold(), TEXT_MUTED)
                .padding_xy(SPACE_2, SPACE_1),
        ];
        for (name, path) in places() {
            let here = self.search.is_none() && self.bin.is_none() && self.folder == path;
            items.push(
                pressable(
                    row(
                        SPACE_2,
                        vec![
                            icon(true, false),
                            text_styled(name, TextStyle::sans(BODY), TEXT),
                        ],
                    )
                    .el()
                    .padding_xy(SPACE_2, 6.0),
                    Some(Message::Go(path)),
                )
                .selected(here)
                .el(),
            );
        }
        items.push(
            pressable(
                row(
                    SPACE_2,
                    vec![bin_icon(), text_styled("Bin", TextStyle::sans(BODY), TEXT)],
                )
                .el()
                .padding_xy(SPACE_2, 6.0),
                Some(Message::ShowBin),
            )
            .selected(self.bin.is_some())
            .el(),
        );
        // Down to the bottom, so its background does.
        items.push(spacer());
        let places = column(2.0, items).el().padding(SPACE_2);
        match width {
            // A pane lies on the window; alone, it is the window.
            Some(width) => places.width(width).background(SURFACE).el(),
            None => places,
        }
    }

    /// The folder's entries, or the search's results: with columns for
    /// size and date where there is room for them (`columns`), else with
    /// both under each name.
    fn list(&self, columns: bool) -> Element<Message> {
        let shown = self.shown();
        let header = row(
            SPACE_3,
            vec![
                text_styled("Name", TextStyle::sans(LABEL).semibold(), TEXT_MUTED).grow(1.0),
                text_styled("Size", TextStyle::sans(LABEL).semibold(), TEXT_MUTED)
                    .align_x(1.0)
                    .width(80.0),
                text_styled(
                    if self.bin.is_some() {
                        "Deleted"
                    } else {
                        "Modified"
                    },
                    TextStyle::sans(LABEL).semibold(),
                    TEXT_MUTED,
                )
                .width(140.0),
            ],
        )
        .el()
        .padding_xy(SPACE_4, SPACE_2);
        let mut rows: Vec<Element<Message>> = Vec::new();
        if let Some(problem) = &self.problem {
            rows.push(
                text_styled(
                    format!("Cannot open this folder: {problem}"),
                    TextStyle::sans(BODY),
                    RED[4],
                )
                .padding(SPACE_4),
            );
        } else if shown.is_empty() {
            let text = match &self.search {
                Some(search) => format!("Nothing here is called “{}”.", search.text),
                None if self.bin.is_some() => "The bin is empty.".to_string(),
                None => "This folder is empty.".to_string(),
            };
            rows.push(text_styled(text, TextStyle::sans(BODY), TEXT_MUTED).padding(SPACE_4));
        }
        let searching = self.search.is_some();
        // Rows grow for thumbnails when any has one. They are asked for
        // from the last, so the first, at the top, are made first.
        let room = if shown.iter().any(|e| self.has_thumbnail(e)) {
            thumbnails::SIZES[self.thumbnail()].0
        } else {
            ICON
        };
        let mut icons: Vec<Element<Message>> = shown
            .iter()
            .rev()
            .map(|entry| self.entry_icon(entry, room))
            .collect();
        icons.reverse();
        let mut icons = icons.into_iter();
        for (index, entry) in shown.iter().enumerate() {
            let entry_icon = icons.next().unwrap_or_else(spacer);
            // Search results show where they are; what is in the bin,
            // where it was.
            let name = if let Some(binned) = self.bin.as_ref().and_then(|bin| bin.get(index)) {
                let from = binned
                    .original
                    .parent()
                    .map(folder_name)
                    .unwrap_or_default();
                format!("{}  ·  from {from}", entry.name)
            } else if searching {
                let place = entry
                    .path
                    .parent()
                    .and_then(|p| p.strip_prefix(&self.folder).ok())
                    .map(|p| p.display().to_string())
                    .filter(|p| !p.is_empty());
                match place {
                    Some(place) => format!("{}  ·  {place}", entry.name),
                    None => entry.name.clone(),
                }
            } else {
                entry.name.clone()
            };
            let muted = if entry.hidden() { TEXT_MUTED } else { TEXT };
            if !columns {
                // Size and date in one line under the name.
                let size = (!entry.folder).then(|| listing::size_text(entry.size));
                let facts: Vec<String> = size
                    .into_iter()
                    .chain(entry.modified.map(listing::time_text))
                    .collect();
                rows.push(
                    pressable(
                        row(
                            SPACE_3,
                            vec![
                                entry_icon,
                                column(
                                    2.0,
                                    vec![
                                        text_styled(name, TextStyle::sans(BODY), muted),
                                        text_styled(
                                            facts.join("  ·  "),
                                            TextStyle::sans(LABEL),
                                            TEXT_MUTED,
                                        ),
                                    ],
                                )
                                .el()
                                .grow(1.0),
                            ],
                        )
                        .cross(Cross::Center)
                        .el()
                        .padding_xy(SPACE_2, SPACE_2),
                        Some(Message::Select(index)),
                    )
                    .selected(self.is_chosen(index))
                    .el(),
                );
                continue;
            }
            rows.push(
                pressable(
                    row(
                        SPACE_3,
                        vec![
                            entry_icon,
                            text_styled(name, TextStyle::sans(BODY), muted).grow(1.0),
                            text_styled(
                                if entry.folder {
                                    String::new()
                                } else {
                                    listing::size_text(entry.size)
                                },
                                TextStyle::sans(BODY),
                                TEXT_MUTED,
                            )
                            .align_x(1.0)
                            .width(80.0),
                            text_styled(
                                entry.modified.map(listing::time_text).unwrap_or_default(),
                                TextStyle::sans(BODY),
                                TEXT_MUTED,
                            )
                            .width(140.0),
                        ],
                    )
                    .el()
                    .padding_xy(SPACE_2, 6.0),
                    Some(Message::Select(index)),
                )
                .selected(self.is_chosen(index))
                .el(),
            );
        }
        let rows = scroll(column(1.0, rows).el().padding_xy(SPACE_2, 0.0))
            .el()
            .grow(1.0);
        // Without columns there is nothing to head.
        column(
            0.0,
            if columns {
                vec![header, rows]
            } else {
                vec![rows]
            },
        )
        .el()
    }

    /// The selected file's details: a pane `width` wide beside the list,
    /// or (`None`) over it in a narrow window, with a way back.
    fn details(&self, width: Option<f64>) -> Element<Message> {
        if self.chosen().len() > 1 {
            return self.details_of_many(width);
        }
        let shown = self.shown();
        let Some(entry) = self.selected.and_then(|index| shown.get(index)) else {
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
        let mut parts = Vec::new();
        if width.is_none() {
            parts.push(
                button("← Back", Some(Message::Deselect))
                    .kind(ButtonKind::Subtle)
                    .el()
                    .align_x(0.0),
            );
        }
        let binned = self
            .bin
            .as_ref()
            .and_then(|bin| bin.iter().find(|b| b.path() == entry.path));
        // Its name, or a field to give it another.
        parts.push(match &self.renaming {
            Some(name) => text_input(name.clone(), "Name", Message::EditName)
                .on_submit(Message::Rename)
                .on_escape(Message::CancelRename)
                .autofocus()
                .el(),
            None => text_styled(entry.name.clone(), TextStyle::sans(TITLE).semibold(), TEXT),
        });
        // A larger thumbnail, once made.
        if self.has_thumbnail(entry) {
            let size = width.map_or(280.0, |w| (w - 2.0 * SPACE_4).clamp(80.0, 400.0));
            let key = gallery::Key::whole(&entry.path, size);
            parts.push(gallery::thumbnail_or(&self.thumbs, &key, size, spacer()));
        }
        parts.push(fact("Kind", self.kind_name(entry)));
        if !entry.folder {
            parts.push(fact(
                "Size",
                if entry.size == 1 {
                    "1 byte".to_string()
                } else {
                    format!("{} ({} bytes)", listing::size_text(entry.size), entry.size)
                },
            ));
        }
        if let Some(modified) = entry.modified {
            let label = if binned.is_some() {
                "Deleted"
            } else {
                "Modified"
            };
            parts.push(fact(label, listing::time_text(modified)));
        }
        parts.push(fact("Access", listing::mode_text(entry.mode)));
        if let Some(binned) = binned {
            parts.push(fact("From", binned.original.display().to_string()));
            parts.push(
                row(
                    SPACE_2,
                    vec![
                        button("Put back", Some(Message::PutBack))
                            .kind(ButtonKind::Primary)
                            .el(),
                        button("Delete for good…", Some(Message::AskDelete))
                            .kind(ButtonKind::Danger)
                            .el(),
                    ],
                )
                .el(),
            );
        } else {
            parts.push(fact("Where", entry.path.display().to_string()));
        }
        // What is in the bin opens once it is put back.
        if binned.is_none() && entry.folder {
            parts.push(
                button("Open", Some(Message::Go(entry.path.clone())))
                    .kind(ButtonKind::Primary)
                    .el(),
            );
        } else if binned.is_none() {
            // The programs that open it; the first is the usual one.
            for (which, opener) in self.openers(&entry.path).iter().enumerate() {
                let kind = if which == 0 {
                    ButtonKind::Primary
                } else {
                    ButtonKind::Regular
                };
                parts.push(
                    button(
                        format!("Open in {}", opener.app.name),
                        Some(Message::OpenWith(which)),
                    )
                    .kind(kind)
                    .el(),
                );
            }
        }
        if binned.is_none() {
            let renaming = self.renaming.is_some();
            parts.push(
                row(
                    SPACE_2,
                    vec![
                        if renaming {
                            button("Rename", Some(Message::Rename))
                                .kind(ButtonKind::Primary)
                                .el()
                        } else {
                            button("Rename…", Some(Message::StartRename))
                                .kind(ButtonKind::Subtle)
                                .el()
                        },
                        if renaming {
                            button("Cancel", Some(Message::CancelRename))
                                .kind(ButtonKind::Subtle)
                                .el()
                        } else {
                            button("Move to bin", Some(Message::ToBin))
                                .kind(ButtonKind::Subtle)
                                .el()
                        },
                    ],
                )
                .el(),
            );
        }
        if let Some(notice) = &self.notice {
            parts.push(text_styled(
                notice.clone(),
                TextStyle::sans(LABEL),
                TEXT_MUTED,
            ));
        }
        if let Some(preview) = &self.preview {
            parts.push(
                text_styled(preview.clone(), TextStyle::mono(LABEL), TEXT)
                    .padding(SPACE_2)
                    .background(BACKGROUND)
                    .radius(RADIUS_SMALL)
                    .border(BORDER)
                    .el(),
            );
        }
        let details = scroll(column(SPACE_2, parts).el().padding(SPACE_4)).el();
        match width {
            // A pane lies on the window; alone, it is the window.
            Some(width) => details.width(width).background(SURFACE).el(),
            None => details,
        }
    }

    /// What is selected, where it is more than one: how many, how big, and
    /// what can be done with all of them.
    fn details_of_many(&self, width: Option<f64>) -> Element<Message> {
        let chosen = self.chosen_entries();
        let count = chosen.len();
        let folders = chosen.iter().filter(|(entry, _)| entry.folder).count();
        let bytes: u64 = chosen
            .iter()
            .filter(|(entry, _)| !entry.folder)
            .map(|(entry, _)| entry.size)
            .sum();
        let what = match (folders, count - folders) {
            (0, files) => format!("{files} files"),
            (folders, 0) => format!("{folders} folders"),
            (1, 1) => "1 folder and 1 file".to_string(),
            (1, files) => format!("1 folder and {files} files"),
            (folders, 1) => format!("{folders} folders and 1 file"),
            (folders, files) => format!("{folders} folders and {files} files"),
        };
        let mut parts = Vec::new();
        if width.is_none() {
            parts.push(
                button("← Back", Some(Message::Deselect))
                    .kind(ButtonKind::Subtle)
                    .el()
                    .align_x(0.0),
            );
        }
        parts.push(text_styled(
            format!("{count} selected"),
            TextStyle::sans(TITLE).semibold(),
            TEXT,
        ));
        parts.push(text_styled(what, TextStyle::sans(LABEL), TEXT_MUTED));
        if count > folders {
            parts.push(text_styled(
                if folders == 0 {
                    listing::size_text(bytes)
                } else {
                    format!(
                        "{} in the files, folders not counted",
                        listing::size_text(bytes)
                    )
                },
                TextStyle::sans(LABEL),
                TEXT_MUTED,
            ));
        }
        let actions = if self.bin.is_some() {
            vec![
                button(format!("Put back {count}"), Some(Message::PutBack))
                    .kind(ButtonKind::Primary)
                    .el(),
                button(
                    format!("Delete {count} for good…"),
                    Some(Message::AskDelete),
                )
                .kind(ButtonKind::Danger)
                .el(),
            ]
        } else {
            vec![
                button(format!("Move {count} to the bin"), Some(Message::ToBin))
                    .kind(ButtonKind::Regular)
                    .el(),
            ]
        };
        parts.push(row(SPACE_2, actions).el());
        if let Some(notice) = &self.notice {
            parts.push(text_styled(
                notice.clone(),
                TextStyle::sans(LABEL),
                TEXT_MUTED,
            ));
        }
        parts.push(text_styled(
            "Ctrl or Shift and a click choose more or fewer; Escape none.",
            TextStyle::sans(LABEL),
            TEXT_MUTED,
        ));
        let details = scroll(column(SPACE_2, parts).el().padding(SPACE_4)).el();
        match width {
            Some(width) => details.width(width).background(SURFACE).el(),
            None => details,
        }
    }

    fn status(&self) -> Element<Message> {
        let count = self.shown().len();
        if self.bin.is_some() {
            let days = wastebin::KEPT_FOR.as_secs() / 86_400;
            let text = match count {
                0 => "Deleted files wait here to be put back.".to_string(),
                1 => format!("1 item. It goes by itself after {days} days."),
                _ => format!("{count} items. Each goes by itself after {days} days."),
            };
            return row(
                SPACE_2,
                vec![
                    text_styled(text, TextStyle::sans(LABEL), TEXT_MUTED).grow(1.0),
                    button("Empty bin…", (count > 0).then_some(Message::AskEmpty))
                        .kind(ButtonKind::Subtle)
                        .el(),
                ],
            )
            .cross(Cross::Center)
            .el()
            .padding_xy(SPACE_4, SPACE_1);
        }
        let text = match &self.search {
            Some(search) if search.more => {
                format!("The first {count} found; there are more. Escape ends the search.")
            }
            Some(search) if search.unfinished => format!(
                "{count} found in {} seconds; there may be more. Escape ends the search.",
                listing::SEARCH_TIME.as_secs()
            ),
            Some(_) => format!("{count} found. Escape ends the search."),
            None => {
                let hidden = self.entries.iter().filter(|e| e.hidden()).count();
                let items = if count == 1 {
                    "1 item".to_string()
                } else {
                    format!("{count} items")
                };
                if self.hidden || hidden == 0 {
                    items
                } else {
                    format!("{items}, {hidden} hidden")
                }
            }
        };
        let text = text_styled(text, TextStyle::sans(LABEL), TEXT_MUTED);
        // Smaller and larger, where some show a thumbnail.
        let shown = self.shown();
        if !shown.iter().any(|e| self.has_thumbnail(e)) {
            return text.padding_xy(SPACE_4, SPACE_2);
        }
        let last = thumbnails::SIZES.len() - 1;
        let now = self.thumbnail();
        row(
            SPACE_1,
            vec![
                text.grow(1.0),
                text_styled("Thumbnails", TextStyle::sans(LABEL), TEXT_MUTED),
                button("−", (now > 0).then_some(Message::Thumbnails(-1)))
                    .kind(ButtonKind::Subtle)
                    .el(),
                button("+", (now < last).then_some(Message::Thumbnails(1)))
                    .kind(ButtonKind::Subtle)
                    .el(),
            ],
        )
        .cross(Cross::Center)
        .el()
        .padding_xy(SPACE_4, SPACE_1)
    }
}

impl Files {
    /// A question about a change that cannot be undone, in a bar above the
    /// status: what will happen, Cancel, and the change named.
    fn question(&self) -> Option<Element<Message>> {
        let (text, action) = match self.asking? {
            Asking::DeleteForGood => {
                let chosen = self.chosen_entries();
                let text = match chosen.as_slice() {
                    [] => return None,
                    [(entry, _)] => {
                        format!("Delete “{}” for good? It cannot be put back.", entry.name)
                    }
                    many => format!(
                        "Delete {} items for good? They cannot be put back.",
                        many.len()
                    ),
                };
                (text, "Delete for good")
            }
            Asking::EmptyBin => {
                let count = self.bin.as_ref().map_or(0, Vec::len);
                let what = if count == 1 {
                    "the 1 item".to_string()
                } else {
                    format!("all {count} items")
                };
                (
                    format!("Delete {what} in the bin for good? They cannot be put back."),
                    "Empty bin",
                )
            }
        };
        Some(
            row(
                SPACE_2,
                vec![
                    text_styled(text, TextStyle::sans(BODY), TEXT).grow(1.0),
                    button("Cancel", Some(Message::Cancelled))
                        .kind(ButtonKind::Regular)
                        .el(),
                    button(action, Some(Message::Confirmed))
                        .kind(ButtonKind::Danger)
                        .el(),
                ],
            )
            .cross(Cross::Center)
            .el()
            .padding_xy(SPACE_4, SPACE_2)
            .background(SURFACE)
            .border(BORDER)
            .el(),
        )
    }
}

/// The bin's place: a pail with a lid.
fn bin_icon<M: 'static>() -> Element<M> {
    Element::new(BinIcon { rect: Rect::ZERO })
}

struct BinIcon {
    rect: Rect,
}

impl<M: 'static> Widget<M> for BinIcon {
    fn layout(&mut self, _cx: &mut Context<M>, _path: &ui::Path, _max: Size) -> Size {
        self.rect = Rect::new(0.0, 0.0, ICON, ICON);
        Size::new(ICON, ICON)
    }

    fn place(&mut self, origin: Point) {
        self.rect = Rect::from_origin_size(origin, self.rect.size());
    }

    fn paint(&mut self, canvas: &mut Canvas, _cx: &mut Context<M>, _path: &ui::Path) {
        let r = self.rect;
        canvas.fill_rounded(
            Rect::new(r.x0 + 2.0, r.y0 + 3.0, r.x1 - 2.0, r.y0 + 5.0),
            1.0,
            TEXT_MUTED,
        );
        canvas.fill_rect(
            Rect::new(r.x0 + 7.0, r.y0 + 1.0, r.x1 - 7.0, r.y0 + 3.0),
            TEXT_MUTED,
        );
        canvas.stroke_rounded(
            Rect::new(r.x0 + 4.0, r.y0 + 6.0, r.x1 - 4.0, r.y1 - 1.0),
            2.0,
            1.5,
            TEXT_MUTED,
        );
    }
}

/// A folder (amber) or a file (an outline; green if it is a program).
fn icon<M: 'static>(folder: bool, program: bool) -> Element<M> {
    sized_icon(folder, program, ICON)
}

/// A folder's or a file's symbol, `size` units square.
fn sized_icon<M: 'static>(folder: bool, program: bool, size: f64) -> Element<M> {
    Element::new(Icon {
        folder,
        program,
        size,
        rect: Rect::ZERO,
    })
}

struct Icon {
    folder: bool,
    program: bool,
    size: f64,
    rect: Rect,
}

/// A symbol's size beside a name; it is drawn for this size, and larger
/// alike.
const ICON: f64 = 18.0;

/// How much of a row's room for a thumbnail a symbol takes, where there
/// is no thumbnail: less than a picture, which fills it.
const ICON_IN_ROOM: f64 = 0.6;

impl<M: 'static> Widget<M> for Icon {
    fn layout(&mut self, _cx: &mut Context<M>, _path: &ui::Path, _max: Size) -> Size {
        self.rect = Rect::new(0.0, 0.0, self.size, self.size);
        Size::new(self.size, self.size)
    }

    fn place(&mut self, origin: Point) {
        self.rect = Rect::from_origin_size(origin, self.rect.size());
    }

    fn paint(&mut self, canvas: &mut Canvas, _cx: &mut Context<M>, _path: &ui::Path) {
        let r = self.rect;
        // Drawn for ICON units, and larger by `k`.
        let k = self.size / ICON;
        if self.folder {
            // A tab on top, the body below.
            canvas.fill_rounded(
                Rect::new(r.x0 + k, r.y0 + 3.0 * k, r.x0 + 9.0 * k, r.y0 + 7.0 * k),
                1.5 * k,
                AMBER[5],
            );
            canvas.fill_rounded(
                Rect::new(r.x0 + k, r.y0 + 5.0 * k, r.x1 - k, r.y1 - 2.0 * k),
                2.0 * k,
                AMBER[4],
            );
        } else {
            let page = Rect::new(r.x0 + 3.0 * k, r.y0 + k, r.x1 - 3.0 * k, r.y1 - k);
            let color = if self.program { GREEN[4] } else { TEXT_MUTED };
            canvas.stroke_rounded(page, 2.0 * k, 1.5 * k, color);
            for line in 0..3 {
                let y = page.y0 + (5.0 + line as f64 * 3.5) * k;
                canvas.fill_rect(
                    Rect::new(page.x0 + 3.0 * k, y, page.x1 - 3.0 * k, y + k),
                    color,
                );
            }
        }
    }
}

fn main() {
    let cli = cli::Cli::parse();
    let home = std::env::var("HOME").unwrap_or_else(|_| "/".into());
    let start = PathBuf::from(cli.path.clone().unwrap_or(home));
    if cli.list {
        std::process::exit(report::run(&start, cli.search.as_deref()));
    }
    let asked_for = cli.path.is_some() || cli.search.is_some();
    let mut app = Files::new(&start);
    app.asked_for = asked_for;
    if let Some(text) = cli.search {
        app.search_for(&text);
    }
    // What has been in the bin long enough goes, out of the window's way.
    std::thread::spawn(|| {
        wastebin::expire(
            &Files::bins(),
            wastebin::KEPT_FOR,
            std::time::SystemTime::now(),
        )
    });
    if let Err(error) = ui::wayland::run(app) {
        eprintln!("files: {error:?}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Whether a view is drawn as a card, and for what size of window,
    /// is the process's to say, not a view's: tests that draw take turns.
    static DRAWING: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn browsing_and_drawing() {
        let _turn = DRAWING
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let root = std::env::temp_dir().join(format!("files-ui-{}", std::process::id()));
        std::fs::create_dir_all(root.join("Documents")).unwrap();
        std::fs::write(
            root.join("Documents/plan.txt"),
            "Milestone 9\n- terminal\n- files\n",
        )
        .unwrap();
        std::fs::write(root.join("notes.md"), "# Notes\n").unwrap();
        std::fs::write(root.join(".secret"), "x").unwrap();
        // Started on a file: its folder, the file selected and previewed.
        let mut app = Files::new(&root.join("Documents/plan.txt"));
        assert_eq!(app.folder, root.join("Documents"));
        assert_eq!(app.selected, Some(0));
        assert!(app.preview.as_deref().unwrap().starts_with("Milestone 9"));
        app.update(Message::Up);
        assert_eq!(app.folder, root);
        assert_eq!(app.shown().len(), 2, "the hidden file is not shown");
        app.update(Message::Back);
        assert_eq!(app.folder, root.join("Documents"));
        app.update(Message::Forward);
        app.search_for("PLAN");
        assert_eq!(app.shown().len(), 1);
        app.update(Message::Select(0));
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

        // The same window narrower: the details beside the list without
        // the places, then over the list, with a way back to it; and the
        // places where the list was.
        let mut draw = |app: &Files, name: &str, size: (u32, u32), scale: f64| {
            let pixels = ui::render_scaled(
                app,
                Size::new(size.0 as f64, size.1 as f64),
                scale,
                &mut fonts,
                &mut state,
            );
            let (width, height) = ui::wayland::pixels(size, scale);
            assert_eq!(pixels.len(), (width * height * 4) as usize);
            if let Ok(dir) = std::env::var("UI_PNG_DIR") {
                let file = std::fs::File::create(format!("{dir}/files-{name}.png")).unwrap();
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
        // The places' pane is the only thing drawn on the surface colour
        // down the left edge: it is there, or not.
        let surface = [0x18, 0x18, 0x1b];
        let left_edge = |pixels: &[u8], width: u32, scale: f64| {
            let row = (300.0 * scale) as usize * width as usize * 4;
            let at = row + (4.0 * scale) as usize * 4;
            pixels[at..at + 3] == surface
        };
        let wide = draw(&app, "wide", (920, 580), 1.0);
        assert!(left_edge(&wide, 920, 1.0), "three panes: the places first");
        let middling = draw(&app, "medium", (700, 580), 1.0);
        assert!(
            !left_edge(&middling, 700, 1.0),
            "two panes: list and details"
        );
        let narrow = draw(&app, "narrow-details", (360, 688), 2.0);
        assert!(!left_edge(&narrow, 720, 2.0), "one pane: the details");
        app.update(Message::Deselect);
        assert_eq!(app.selected, None);
        draw(&app, "narrow-list", (360, 688), 2.0);
        let middling = draw(&app, "medium-list", (700, 580), 1.0);
        assert!(left_edge(&middling, 700, 1.0), "two panes: places and list");
        app.update(Message::Places);
        draw(&app, "narrow-places", (360, 688), 2.0);
        app.update(Message::Go(root.clone()));
        assert!(!app.places_open, "choosing a place shows its list");
        app.update(Message::Go(root.join("Documents")));
        app.search_for("PLAN");
        app.update(Message::Select(0));

        // Small, as the assistant's chat shows it: what the search found.
        std::fs::create_dir_all(root.join("Documents/Old reports")).unwrap();
        std::fs::create_dir_all(root.join("Plans")).unwrap();
        std::fs::write(root.join("Documents/Old reports/plan-2025.txt"), "x").unwrap();
        std::fs::write(root.join("plans.md"), "# Plans\n").unwrap();
        app.update(Message::Go(root.clone()));
        app.search_for("plan");
        assert_eq!(app.shown().len(), 4);
        ui::set_embedded(true);
        let (width, height) = app.embedded_size();
        let small = render(
            &app,
            Size::new(width as f64, height as f64),
            &mut fonts,
            &mut state,
        );
        ui::set_embedded(false);
        if let Ok(dir) = std::env::var("UI_PNG_DIR") {
            let file = std::fs::File::create(format!("{dir}/files-compact.png")).unwrap();
            let mut encoder = png::Encoder::new(file, width, height);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            encoder
                .write_header()
                .unwrap()
                .write_image_data(&small)
                .unwrap();
        }
        std::fs::remove_dir_all(&root).unwrap();
        // The files' outlines are drawn, and the small view is not empty.
        let muted = small.chunks(4).filter(|p| p[..3] != small[..3]).count();
        assert!(muted > 1000, "{muted} pixels drawn");
        // The folder icon is amber.
        let amber = pixels
            .chunks(4)
            .filter(|p| p[..3] == [0xfb, 0xbf, 0x24])
            .count();
        assert!(amber > 20, "{amber} amber pixels");
    }

    #[test]
    fn deleting_renaming_and_the_bin() {
        let _turn = DRAWING
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let root = std::env::temp_dir().join(format!("files-bin-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let folder = root.join("work");
        std::fs::create_dir_all(&folder).unwrap();
        // SAFETY: tests take turns (DRAWING); no other one reads it.
        unsafe { std::env::set_var("XDG_DATA_HOME", root.join("share")) };
        std::fs::write(folder.join("a.txt"), "a").unwrap();
        std::fs::write(folder.join("b.txt"), "b").unwrap();
        let (a, b) = (folder.join("a.txt"), folder.join("b.txt"));
        let mut app = Files::new(&a);
        let mut fonts = Fonts::new();
        let mut state = State::default();
        let mut draw = |app: &Files, name: &str| {
            let pixels = render(app, Size::new(920.0, 580.0), &mut fonts, &mut state);
            if let Ok(dir) = std::env::var("UI_PNG_DIR") {
                let file = std::fs::File::create(format!("{dir}/files-{name}.png")).unwrap();
                let mut encoder = png::Encoder::new(file, 920, 580);
                encoder.set_color(png::ColorType::Rgba);
                encoder.set_depth(png::BitDepth::Eight);
                encoder
                    .write_header()
                    .unwrap()
                    .write_image_data(&pixels)
                    .unwrap();
            }
        };

        // Into the bin at once, with Undo; the next one is selected.
        app.update(Message::ToBin);
        assert!(!a.exists());
        assert_eq!(app.toasts.text(), Some("“a.txt” moved to the bin"));
        assert_eq!(app.selection().unwrap().0.path, b);
        draw(&app, "binned");
        app.update(Message::Undo);
        assert!(a.exists());
        assert_eq!(app.selection().unwrap().0.path, a);

        // Renamed; a name taken is not; Undo takes the name back.
        app.update(Message::StartRename);
        app.update(Message::EditName("b.txt".into()));
        app.update(Message::Rename);
        assert!(app.notice.as_deref().unwrap().contains("already"));
        assert_eq!(app.renaming.as_deref(), Some("b.txt"));
        draw(&app, "renaming");
        app.update(Message::EditName("c.txt".into()));
        app.update(Message::Rename);
        assert!(!a.exists() && folder.join("c.txt").exists());
        assert_eq!(app.selection().unwrap().0.name, "c.txt");
        app.update(Message::Undo);
        assert!(a.exists());

        // In the bin: put back, and back in again with Undo.
        app.update(Message::ToBin);
        app.update(Message::ShowBin);
        assert_eq!(app.title(), "Bin");
        assert_eq!(app.shown().len(), 1);
        assert_eq!(app.shown()[0].name, "a.txt");
        app.update(Message::Select(0));
        draw(&app, "bin");
        app.update(Message::PutBack);
        assert!(a.exists());
        assert!(app.shown().is_empty());
        app.update(Message::Undo);
        assert!(!a.exists());
        assert_eq!(app.shown().len(), 1);

        // Deleting for good asks first; Escape's answer is no.
        app.update(Message::Select(0));
        app.update(Message::AskDelete);
        assert_eq!(app.asking, Some(Asking::DeleteForGood));
        draw(&app, "delete-for-good");
        app.update(Message::Cancelled);
        assert_eq!(app.shown().len(), 1);
        app.update(Message::AskDelete);
        app.update(Message::Confirmed);
        assert!(app.shown().is_empty());
        assert!(wastebin::list_in(&Files::bins()).is_empty());

        // Emptying the bin asks too.
        app.update(Message::Back);
        assert_eq!(app.folder, folder);
        app.update(Message::Select(0));
        app.update(Message::ToBin);
        app.update(Message::ShowBin);
        app.update(Message::AskEmpty);
        draw(&app, "empty-bin");
        app.update(Message::Confirmed);
        assert!(app.shown().is_empty());
        assert!(!b.exists());

        // Coming back to the folder left, unless one was asked for.
        std::fs::write(&b, "b").unwrap();
        app.update(Message::Back);
        app.update(Message::Select(0));
        let kept = ui::App::kept(&app).unwrap();
        let mut again = Files::new(&root);
        ui::App::restore(&mut again, &kept);
        assert_eq!(again.folder, folder);
        assert_eq!(again.selection().unwrap().0.path, b);
        let mut asked = Files::new(&root);
        asked.asked_for = true;
        ui::App::restore(&mut asked, &kept);
        assert_eq!(asked.folder, root);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn pictures_and_files_programs_make_thumbnails_of_show_them() {
        use std::os::unix::fs::PermissionsExt;
        let _turn = DRAWING
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let root = std::env::temp_dir().join(format!("files-thumbs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        // A green picture, wider than high.
        let picture = root.join("green.png");
        let file = std::fs::File::create(&picture).unwrap();
        let mut encoder = png::Encoder::new(file, 120, 80);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        let green: Vec<u8> = (0..120 * 80).flat_map(|_| [40u8, 180, 60]).collect();
        encoder
            .write_header()
            .unwrap()
            .write_image_data(&green)
            .unwrap();
        // A drawing only a program makes thumbnails of (as the green
        // picture), and a text nothing does.
        let program = root.join("xyz-thumbnailer");
        std::fs::write(
            &program,
            format!("#!/bin/sh\ncp '{}' \"$2\"\n", picture.display()),
        )
        .unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::write(root.join("plan.xyz"), "a drawing").unwrap();
        std::fs::write(root.join("notes.txt"), "text").unwrap();
        let xyz = appinfo::App::parse(
            "xyz",
            &format!(
                "name = \"XYZ\"\nexec = \"{}\"\n[thumbnailer]\nfiles = [\"xyz\"]\n\
                 args = [\"{{file}}\", \"{{out}}\"]\n",
                program.display()
            ),
        )
        .unwrap();
        let mut app = Files::new(&root.join("plan.xyz"));
        app.settings = ui::settings::Store::at(root.join("settings"));
        app.thumbs = gallery::Thumbnails::with_cache(None).with_programs(vec![xyz]);
        let entries: Vec<Entry> = app.shown().into_iter().cloned().collect();
        let shows: Vec<(String, bool)> = entries
            .iter()
            .map(|e| (e.name.clone(), app.has_thumbnail(e)))
            .collect();
        assert!(
            shows.contains(&("green.png".to_string(), true)),
            "{shows:?}"
        );
        assert!(shows.contains(&("plan.xyz".to_string(), true)), "{shows:?}");
        assert!(
            shows.contains(&("notes.txt".to_string(), false)),
            "{shows:?}"
        );
        let (width, height) = app.size();
        let size = Size::new(width as f64, height as f64);
        let mut fonts = Fonts::new();
        let mut state = State::default();
        let _ = render(&app, size, &mut fonts, &mut state);
        app.thumbs.settle(std::time::Duration::from_secs(10));
        // Every thumbnail asked for is made: the list's and the details'.
        assert!(!app.thumbs.busy());
        for entry in entries.iter().filter(|e| app.has_thumbnail(e)) {
            let key = gallery::Key::whole(&entry.path, thumbnails::DEFAULT);
            assert!(
                matches!(app.thumbs.get(&key), gallery::Thumb::Ready(_)),
                "{}",
                entry.name
            );
        }
        // Its shape kept: the wide picture is wide in the list too.
        let wide = gallery::Key::whole(root.join("green.png"), thumbnails::DEFAULT);
        let gallery::Thumb::Ready(made) = app.thumbs.get(&wide) else {
            panic!("the picture's thumbnail");
        };
        assert_eq!((made.size().width, made.size().height), (64.0, 43.0));
        let pixels = render(&app, size, &mut fonts, &mut state);
        if let Ok(dir) = std::env::var("UI_PNG_DIR") {
            let file = std::fs::File::create(format!("{dir}/files-thumbnails.png")).unwrap();
            let mut encoder = png::Encoder::new(file, width, height);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            encoder
                .write_header()
                .unwrap()
                .write_image_data(&pixels)
                .unwrap();
        }
        // Larger, the symbols of files without a thumbnail grow too.
        app.settings.set(thumbnails::NAME, "96").unwrap();
        let _ = render(&app, size, &mut fonts, &mut state);
        app.thumbs.settle(std::time::Duration::from_secs(10));
        let pixels = render(&app, size, &mut fonts, &mut state);
        if let Ok(dir) = std::env::var("UI_PNG_DIR") {
            let file = std::fs::File::create(format!("{dir}/files-thumbnails-large.png")).unwrap();
            let mut encoder = png::Encoder::new(file, width, height);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            encoder
                .write_header()
                .unwrap()
                .write_image_data(&pixels)
                .unwrap();
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn thumbnails_grow_and_shrink_as_the_setting_says() {
        let folder = std::env::temp_dir().join(format!("files-settings-{}", std::process::id()));
        let path = folder.join("settings");
        let mut app = Files::new(Path::new("/"));
        app.settings = ui::settings::Store::at(&path);
        let size = |app: &Files| thumbnails::SIZES[app.thumbnail()].0;
        assert_eq!(size(&app), 32.0);
        app.update(Message::Thumbnails(1));
        app.update(Message::Thumbnails(1));
        assert_eq!(size(&app), 64.0);
        for _ in 0..10 {
            app.update(Message::Thumbnails(1));
        }
        assert_eq!(size(&app), 128.0);
        app.update(Message::Thumbnails(0));
        assert_eq!(size(&app), 32.0);
        for _ in 0..10 {
            app.update(Message::Thumbnails(-1));
        }
        assert_eq!(size(&app), 24.0);
        // Settings changes it, and a Files open sees it at its next tick.
        std::thread::sleep(std::time::Duration::from_millis(20));
        ui::settings::Store::at(&path)
            .set(thumbnails::NAME, "96")
            .unwrap();
        assert!(app.tick());
        assert_eq!(size(&app), 96.0);
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[test]
    fn choosing_many_and_acting_on_all() {
        let _turn = DRAWING
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let root = std::env::temp_dir().join(format!("files-many-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let folder = root.join("work");
        std::fs::create_dir_all(&folder).unwrap();
        // SAFETY: tests take turns (DRAWING); no other one reads it.
        unsafe { std::env::set_var("XDG_DATA_HOME", root.join("share")) };
        for name in ["a.txt", "b.txt", "c.txt", "d.txt"] {
            std::fs::write(folder.join(name), name).unwrap();
        }
        let mut app = Files::new(&folder.join("a.txt"));
        let with = |control: bool, shift: bool| {
            ui::set_modifiers(ui::keys::Modifiers {
                control,
                shift,
                ..Default::default()
            })
        };
        // A Ctrl click adds one; a Shift click takes the run to it.
        with(true, false);
        app.update(Message::Select(2));
        assert_eq!(app.chosen(), vec![0, 2]);
        with(false, true);
        app.update(Message::Select(3));
        assert_eq!(app.chosen(), vec![2, 3]);
        with(true, false);
        app.update(Message::Select(0));
        app.update(Message::Select(3));
        assert_eq!(app.chosen(), vec![0, 2]);
        with(false, false);
        let pixels = render(
            &app,
            Size::new(920.0, 580.0),
            &mut Fonts::new(),
            &mut State::default(),
        );
        if let Ok(dir) = std::env::var("UI_PNG_DIR") {
            let file = std::fs::File::create(format!("{dir}/files-many.png")).unwrap();
            let mut encoder = png::Encoder::new(file, 920, 580);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            encoder
                .write_header()
                .unwrap()
                .write_image_data(&pixels)
                .unwrap();
        }

        // All of them into the bin, and back with one Undo.
        app.update(Message::ToBin);
        assert_eq!(app.toasts.text(), Some("2 items moved to the bin"));
        assert!(!folder.join("a.txt").exists() && !folder.join("c.txt").exists());
        app.update(Message::Undo);
        assert!(folder.join("a.txt").exists() && folder.join("c.txt").exists());

        // Everything, then in the bin: put back, and deleted for good.
        app.update(Message::SelectAll);
        assert_eq!(app.chosen().len(), 4);
        app.update(Message::ToBin);
        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 0);
        app.update(Message::ShowBin);
        app.update(Message::SelectAll);
        app.update(Message::PutBack);
        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 4);
        app.update(Message::Undo);
        assert_eq!(app.shown().len(), 4);
        app.update(Message::SelectAll);
        app.update(Message::AskDelete);
        assert_eq!(app.asking, Some(Asking::DeleteForGood));
        app.update(Message::Confirmed);
        assert!(app.shown().is_empty());
        assert!(wastebin::list_in(&Files::bins()).is_empty());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn files_open_in_the_programs_that_say_they_do() {
        let _turn = DRAWING
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let root = std::env::temp_dir().join(format!("files-open-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("photos.zip"), "PK").unwrap();
        std::fs::write(root.join("notes.txt"), "text").unwrap();
        let archives = appinfo::App::parse(
            "archives",
            "name = \"Archives\"\nexec = \"archives\"\nwindow = true\n\
             [actions.open]\ndescription = \"Show what an archive holds\"\n\
             args = [\"--\", \"{archive}\"]\nparameters = { archive = \"The archive\" }\n\
             files = [\"zip\"]\n",
        )
        .unwrap();
        let mut app = Files::new(&root.join("photos.zip"));
        app.apps = vec![archives];
        let zip = root.join("photos.zip");
        let openers = app.openers(&zip);
        assert_eq!(openers.len(), 1);
        assert_eq!(openers[0].app.name, "Archives");
        assert_eq!(
            openers[0].request(&zip).values["archive"],
            zip.display().to_string()
        );
        assert!(app.openers(&root.join("notes.txt")).is_empty());
        // By content: a PNG named wrongly opens in the program for PNGs,
        // and says what it is.
        std::fs::write(root.join("photo.dat"), b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR").unwrap();
        let images = appinfo::App::parse(
            "images",
            "name = \"Images\"\nexec = \"images\"\nwindow = true\n\
             [actions.open]\ndescription = \"Show a picture\"\n\
             args = [\"--\", \"{picture}\"]\nparameters = { picture = \"The picture\" }\n\
             types = [\"image/png\"]\n",
        )
        .unwrap();
        app.apps.push(images);
        let photo = root.join("photo.dat");
        assert_eq!(app.openers(&photo)[0].app.name, "Images");
        let entry = Entry::read(&photo).unwrap();
        assert_eq!(app.kind_name(&entry), "PNG picture");
        app.apps.pop();
        let (width, height) = app.size();
        let pixels = render(
            &app,
            Size::new(width as f64, height as f64),
            &mut Fonts::new(),
            &mut State::default(),
        );
        if let Ok(dir) = std::env::var("UI_PNG_DIR") {
            let file = std::fs::File::create(format!("{dir}/files-open-with.png")).unwrap();
            let mut encoder = png::Encoder::new(file, width, height);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            encoder
                .write_header()
                .unwrap()
                .write_image_data(&pixels)
                .unwrap();
        }
        // In the chat: the selected file's programs under the list.
        ui::set_embedded(true);
        let (width, height) = app.embedded_size();
        let small = render(
            &app,
            Size::new(width as f64, height as f64),
            &mut Fonts::new(),
            &mut State::default(),
        );
        ui::set_embedded(false);
        if let Ok(dir) = std::env::var("UI_PNG_DIR") {
            let file = std::fs::File::create(format!("{dir}/files-open-with-compact.png")).unwrap();
            let mut encoder = png::Encoder::new(file, width, height);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            encoder
                .write_header()
                .unwrap()
                .write_image_data(&small)
                .unwrap();
        }
        // The accent-filled button is there.
        let accent = small.chunks(4).filter(|p| p[2] > 200 && p[0] < 100).count();
        assert!(accent > 500, "{accent} accent pixels");
        std::fs::remove_dir_all(&root).unwrap();
    }
}

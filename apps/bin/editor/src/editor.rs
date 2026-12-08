//! The editor without its window: the document, where the cursor and the
//! view are, and what keys do to them. The window (see `view`) draws it
//! and passes it the keys and the pointer.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use ui::Key;
use ui::keys::Modifiers;

use crate::document::{Document, Piece, Save};
use crate::index::{self, Index};
use crate::layout::{self, Row};
use crate::search::Search;

/// How the text is shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Text,
    /// Bytes as hex digits, with their characters beside them.
    Hex,
}

/// What the pointer is dragging.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Drag {
    None,
    /// Selecting, from where it was pressed.
    Select,
    /// The scroll bar's thumb.
    Bar,
}

/// How much of the start of a file decides whether it is text.
const SAMPLE: usize = 64 * 1024;
/// How long after an edit a large text's lines are counted again.
const RECOUNT: Duration = Duration::from_millis(500);
/// Copied text kept over a save at most; more is let go.
const KEEP_COPIED: u64 = 16 << 20;
/// Most of a copy other programs get, as text.
const SHARED_MOST: u64 = 4 << 20;
/// How far a word is looked for.
const WORD: usize = 4096;

pub struct Editor {
    pub document: Document,
    /// The file it was opened from and is saved to.
    pub path: Option<PathBuf>,
    /// The file cannot be written: it is saved under another name.
    pub read_only: bool,
    pub mode: Mode,
    /// Lines end with `\r\n` (Enter types that).
    pub crlf: bool,
    pub cursor: u64,
    /// The selection's other end.
    pub anchor: Option<u64>,
    /// As hex: the cursor is on the byte's second digit.
    pub low_nibble: bool,
    /// As hex: typing replaces bytes (else inserts them).
    pub overwrite: bool,
    /// Where the first row shown starts.
    pub top: u64,
    /// The rows and columns there is room for, as text.
    pub columns: usize,
    pub rows: usize,
    /// Bytes in a row, as hex.
    pub hex_width: usize,
    /// The column Up and Down keep to.
    goal: Option<usize>,
    /// Text cut or copied (as pieces of the document: copying a gigabyte
    /// copies nothing).
    pub clipboard: Vec<Piece>,
    /// The same, as it went on the desktop's clipboard, if it is text and
    /// not too much: pasted back, it is pasted as the pieces.
    copied: Option<String>,
    pub modifiers: Modifiers,
    /// What to tell (an error, a result).
    pub notice: Option<String>,
    pub index: Index,
    last_edit: Instant,
    pub search: Option<Search>,
    pub save: Option<Save>,
    /// A line to go to once it is counted.
    pub pending_line: Option<u64>,
    pub drag: Drag,
    /// The wheel's distance not yet scrolled, in rows.
    pub wheel: f64,
}

/// Whether `sample`, the start of a file, looks like binary: it has a NUL
/// byte, or bytes that are not UTF-8 (before its end, where a character
/// may be cut off).
pub fn looks_binary(sample: &[u8]) -> bool {
    if sample.contains(&0) {
        return true;
    }
    match std::str::from_utf8(sample) {
        Ok(_) => false,
        Err(error) => error.error_len().is_some() || error.valid_up_to() + 4 < sample.len(),
    }
}

impl Editor {
    /// An editor of `document`, from the file at `path`.
    pub fn new(document: Document, path: Option<PathBuf>) -> Self {
        let index = Index::start(&document);
        let mut editor = Editor {
            document,
            path,
            read_only: false,
            mode: Mode::Text,
            crlf: false,
            cursor: 0,
            anchor: None,
            low_nibble: false,
            overwrite: true,
            top: 0,
            columns: 80,
            rows: 24,
            hex_width: 16,
            goal: None,
            clipboard: Vec::new(),
            copied: None,
            modifiers: Modifiers::default(),
            notice: None,
            index,
            last_edit: Instant::now(),
            search: None,
            save: None,
            pending_line: None,
            drag: Drag::None,
            wheel: 0.0,
        };
        let sample = editor.document.bytes(0, SAMPLE);
        if looks_binary(&sample) {
            editor.mode = Mode::Hex;
        }
        if let Some(at) = memchr::memchr(b'\n', &sample) {
            editor.crlf = at > 0 && sample[at - 1] == b'\r';
        }
        editor
    }

    /// An empty, new document.
    pub fn empty() -> Self {
        Self::new(Document::empty(), None)
    }

    /// The file at `path`; if there is none, a new one to be saved there.
    pub fn open(path: &Path) -> Result<Self, String> {
        match Document::open(path) {
            Ok(document) => {
                let mut editor = Self::new(document, Some(path.to_path_buf()));
                editor.read_only = std::fs::OpenOptions::new().write(true).open(path).is_err();
                Ok(editor)
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                let mut editor = Self::new(Document::empty(), Some(path.to_path_buf()));
                editor.notice = Some("A new file: it is written when you save it.".into());
                Ok(editor)
            }
            Err(error) => Err(format!("Cannot open {}: {error}", path.display())),
        }
    }

    pub fn len(&self) -> u64 {
        self.document.len()
    }

    /// The selection, start and end, if there is one.
    pub fn selection(&self) -> Option<(u64, u64)> {
        let anchor = self.anchor?;
        (anchor != self.cursor).then(|| (anchor.min(self.cursor), anchor.max(self.cursor)))
    }

    /// Whether edits are refused now (a save is under way).
    fn busy(&mut self) -> bool {
        if self.save.is_some() {
            self.notice = Some("Saving: it can be changed again once it is saved.".into());
            return true;
        }
        false
    }

    // ---- the view ----

    /// There is room for `columns` and `rows` as text, `hex_width` bytes
    /// a row as hex.
    pub fn set_view(&mut self, columns: usize, rows: usize, hex_width: usize) {
        let columns = columns.max(1);
        let rows = rows.max(1);
        let hex_width = hex_width.max(1);
        let changed = columns != self.columns || hex_width != self.hex_width;
        self.columns = columns;
        self.rows = rows;
        self.hex_width = hex_width;
        if changed {
            self.realign();
        }
    }

    /// Makes `top` the start of a row again, after the rows changed.
    fn realign(&mut self) {
        self.top = self.top.min(self.len());
        self.top = match self.mode {
            Mode::Text => layout::row_start(&self.document, self.top, self.columns),
            Mode::Hex => self.top / self.hex_width as u64 * self.hex_width as u64,
        };
    }

    /// The rows shown, as text.
    pub fn visible_rows(&self) -> Vec<Row> {
        layout::rows(&self.document, self.top, self.columns, self.rows)
    }

    /// Scrolls so that the cursor shows.
    pub fn reveal(&mut self) {
        let len = self.len();
        self.cursor = self.cursor.min(len);
        match self.mode {
            Mode::Hex => {
                let width = self.hex_width as u64;
                let row = self.cursor / width * width;
                let last = self.top + (self.rows as u64 - 1) * width;
                if row < self.top {
                    self.top = row;
                } else if row > last {
                    self.top = row - (self.rows as u64 - 1) * width;
                }
            }
            Mode::Text => {
                if self.cursor < self.top {
                    self.top = layout::row_start(&self.document, self.cursor, self.columns);
                    return;
                }
                if self
                    .visible_rows()
                    .iter()
                    .any(|r| r.holds(self.cursor, len))
                {
                    return;
                }
                let mut top = layout::row_start(&self.document, self.cursor, self.columns);
                for _ in 1..self.rows {
                    match layout::row_before(&self.document, top, self.columns) {
                        Some(before) => top = before,
                        None => break,
                    }
                }
                self.top = top;
            }
        }
    }

    /// Scrolls `rows` rows down (up if negative); the cursor stays.
    pub fn scroll(&mut self, rows: i64) {
        match self.mode {
            Mode::Hex => {
                let width = self.hex_width as i128;
                let last = (self.len() as i128 / width) * width;
                let top = (self.top as i128 + rows as i128 * width).clamp(0, last.max(0));
                self.top = top as u64;
            }
            Mode::Text if rows > 0 => {
                self.top =
                    layout::rows_after(&self.document, self.top, self.columns, rows as usize).0;
            }
            Mode::Text => {
                for _ in 0..rows.unsigned_abs() {
                    match layout::row_before(&self.document, self.top, self.columns) {
                        Some(before) => self.top = before,
                        None => break,
                    }
                }
            }
        }
    }

    /// Scrolls to `fraction` of the text (the scroll bar).
    pub fn scroll_to(&mut self, fraction: f64) {
        let offset = (fraction.clamp(0.0, 1.0) * self.len() as f64) as u64;
        self.top = offset;
        self.realign();
    }

    /// Switches between text and hex.
    pub fn toggle_mode(&mut self) {
        self.mode = match self.mode {
            Mode::Text => Mode::Hex,
            Mode::Hex => Mode::Text,
        };
        self.low_nibble = false;
        if self.mode == Mode::Text {
            self.cursor = layout::char_start(&self.document, self.cursor);
        }
        self.realign();
        self.reveal();
    }

    // ---- moving ----

    /// Moves the cursor to `offset`, selecting from where it was if
    /// `select`.
    pub fn move_to(&mut self, offset: u64, select: bool) {
        if select {
            self.anchor.get_or_insert(self.cursor);
        } else {
            self.anchor = None;
        }
        self.cursor = offset.min(self.len());
        self.low_nibble = false;
        self.document.seal();
        self.reveal();
    }

    /// Where the character before `offset` starts (`\r\n` is one).
    fn before(&self, offset: u64) -> u64 {
        if offset == 0 {
            return 0;
        }
        if offset >= 2 && self.document.bytes(offset - 2, 2) == b"\r\n" {
            return offset - 2;
        }
        layout::char_start(&self.document, offset - 1)
    }

    /// Where the character after the one at `offset` starts.
    fn after(&self, offset: u64) -> u64 {
        let bytes = self.document.bytes(offset, 4);
        if bytes.is_empty() {
            return offset;
        }
        if bytes.starts_with(b"\r\n") {
            return offset + 2;
        }
        offset + layout::decode(&bytes).map_or(1, |(_, len)| len) as u64
    }

    fn is_word(byte: u8) -> bool {
        byte.is_ascii_alphanumeric() || byte == b'_' || byte >= 0x80
    }

    /// The start of the word before `offset`.
    fn word_before(&self, offset: u64) -> u64 {
        let from = offset.saturating_sub(WORD as u64);
        let bytes = self.document.bytes(from, (offset - from) as usize);
        let mut at = bytes.len();
        while at > 0 && !Self::is_word(bytes[at - 1]) {
            at -= 1;
        }
        while at > 0 && Self::is_word(bytes[at - 1]) {
            at -= 1;
        }
        layout::char_start(&self.document, from + at as u64)
    }

    /// The end of the word after `offset`.
    fn word_after(&self, offset: u64) -> u64 {
        let bytes = self.document.bytes(offset, WORD);
        let mut at = 0;
        while at < bytes.len() && !Self::is_word(bytes[at]) {
            at += 1;
        }
        while at < bytes.len() && Self::is_word(bytes[at]) {
            at += 1;
        }
        let end = offset + at as u64;
        if end >= self.len() {
            end
        } else {
            layout::char_start(&self.document, end)
        }
    }

    /// Moves `count` rows down (up if negative), keeping to a column.
    fn vertical(&mut self, count: i64, select: bool) {
        let len = self.len();
        if self.mode == Mode::Hex {
            let width = self.hex_width as i128;
            let target = self.cursor as i128 + count as i128 * width;
            let target = if target < 0 {
                0
            } else if target > len as i128 {
                len
            } else {
                target as u64
            };
            self.move_to(target, select);
            return;
        }
        self.reveal();
        let rows = self.visible_rows();
        let Some(row) = rows.iter().find(|r| r.holds(self.cursor, len)) else {
            return;
        };
        let column = self.goal.unwrap_or_else(|| row.column_of(self.cursor));
        let target = if count > 0 {
            let (start, gone) =
                layout::rows_after(&self.document, row.start, self.columns, count as usize);
            if gone < count as usize {
                None
            } else {
                Some(start)
            }
        } else {
            let mut start = Some(row.start);
            for _ in 0..count.unsigned_abs() {
                start = start.and_then(|s| layout::row_before(&self.document, s, self.columns));
            }
            start
        };
        let offset = match target {
            Some(start) => layout::rows(&self.document, start, self.columns, 1)
                .first()
                .map_or(start, |r| r.offset_at(column, len)),
            None if count > 0 => len,
            None => 0,
        };
        self.move_to(offset, select);
        self.goal = Some(column);
    }

    /// What a key that is not text does.
    pub fn key(&mut self, key: Key) {
        let select = self.modifiers.shift;
        let control = self.modifiers.control;
        let selection = self.selection();
        let page = self.rows.saturating_sub(1).max(1) as i64;
        let vertical = matches!(key, Key::Up | Key::Down | Key::PageUp | Key::PageDown);
        if !vertical {
            self.goal = None;
        }
        match (key, self.mode) {
            (Key::Left, _) if !select && selection.is_some() => {
                self.move_to(selection.unwrap().0, false)
            }
            (Key::Right, _) if !select && selection.is_some() => {
                self.move_to(selection.unwrap().1, false)
            }
            (Key::Left, Mode::Hex) => self.move_to(self.cursor.saturating_sub(1), select),
            (Key::Right, Mode::Hex) => self.move_to(self.cursor + 1, select),
            (Key::Left, Mode::Text) if control => {
                self.move_to(self.word_before(self.cursor), select)
            }
            (Key::Right, Mode::Text) if control => {
                self.move_to(self.word_after(self.cursor), select)
            }
            (Key::Left, Mode::Text) => self.move_to(self.before(self.cursor), select),
            (Key::Right, Mode::Text) => self.move_to(self.after(self.cursor), select),
            (Key::Up, _) => self.vertical(-1, select),
            (Key::Down, _) => self.vertical(1, select),
            (Key::PageUp, _) => {
                self.scroll(-page);
                self.vertical(-page, select);
            }
            (Key::PageDown, _) => {
                self.scroll(page);
                self.vertical(page, select);
            }
            (Key::Home, _) if control => self.move_to(0, select),
            (Key::End, _) if control => self.move_to(self.len(), select),
            (Key::Home, Mode::Hex) => {
                let width = self.hex_width as u64;
                self.move_to(self.cursor / width * width, select)
            }
            (Key::End, Mode::Hex) => {
                let width = self.hex_width as u64;
                self.move_to(
                    (self.cursor / width * width + width - 1).min(self.len()),
                    select,
                )
            }
            (Key::Home, Mode::Text) => {
                let start = layout::line_start(&self.document, self.cursor).unwrap_or_else(|| {
                    layout::row_start(&self.document, self.cursor, self.columns)
                });
                self.move_to(start, select)
            }
            (Key::End, Mode::Text) => {
                let end =
                    layout::line_end(&self.document, self.cursor, 1 << 20).unwrap_or_else(|| {
                        let start = layout::row_start(&self.document, self.cursor, self.columns);
                        layout::rows(&self.document, start, self.columns, 1)
                            .first()
                            .map_or(self.cursor, |r| r.last_offset(self.len()))
                    });
                self.move_to(end, select)
            }
            (Key::Backspace, _) => self.backspace(),
            (Key::Delete, _) => self.delete(),
            (Key::Enter, Mode::Text) => {
                let ending: &[u8] = if self.crlf { b"\r\n" } else { b"\n" };
                self.type_bytes(ending, false);
            }
            (Key::Tab, Mode::Text) => self.type_bytes(b"\t", true),
            (Key::Insert, Mode::Hex) => {
                self.overwrite = !self.overwrite;
                self.notice = Some(if self.overwrite {
                    "Typing replaces bytes.".into()
                } else {
                    "Typing inserts bytes.".into()
                });
            }
            (Key::Escape, _) => self.anchor = None,
            _ => {}
        }
    }

    // ---- editing ----

    /// Replaces the selection (or nothing, at the cursor) with `bytes`.
    pub fn type_bytes(&mut self, bytes: &[u8], join: bool) {
        if self.busy() {
            return;
        }
        let (start, end) = self.selection().unwrap_or((self.cursor, self.cursor));
        let join = join && start == end;
        self.document
            .replace(start, end - start, bytes, join, self.cursor);
        self.edited(start, end - start, bytes.len() as u64);
        self.cursor = start + bytes.len() as u64;
        self.anchor = None;
        self.reveal();
    }

    /// Text typed.
    pub fn type_text(&mut self, text: &str) {
        match self.mode {
            Mode::Text => {
                let join = !text.contains(char::is_whitespace);
                self.type_bytes(text.as_bytes(), join);
            }
            Mode::Hex => {
                for character in text.chars() {
                    match character.to_digit(16) {
                        Some(digit) => self.type_digit(digit as u8),
                        None => {
                            self.notice =
                                Some("As hex, type hex digits: 0 to 9 and a to f.".into());
                        }
                    }
                }
            }
        }
    }

    /// A hex digit typed, as hex: it replaces the half of the byte the
    /// cursor is on, or starts a new byte.
    fn type_digit(&mut self, digit: u8) {
        if self.busy() {
            return;
        }
        if let Some((start, end)) = self.selection() {
            self.document
                .replace(start, end - start, &[], false, self.cursor);
            self.edited(start, end - start, 0);
            self.cursor = start;
            self.anchor = None;
            self.low_nibble = false;
        }
        let at = self.cursor;
        let existing = if self.overwrite || self.low_nibble {
            self.document.byte(at)
        } else {
            None
        };
        match existing {
            Some(byte) => {
                let byte = if self.low_nibble {
                    (byte & 0xf0) | digit
                } else {
                    (byte & 0x0f) | (digit << 4)
                };
                self.document.replace(at, 1, &[byte], true, self.cursor);
                self.edited(at, 1, 1);
            }
            None => {
                self.document
                    .replace(at, 0, &[digit << 4], true, self.cursor);
                self.edited(at, 0, 1);
                self.low_nibble = false;
            }
        }
        if self.low_nibble {
            self.low_nibble = false;
            self.cursor = at + 1;
        } else {
            self.low_nibble = true;
        }
        self.reveal();
    }

    pub fn backspace(&mut self) {
        if self.busy() {
            return;
        }
        if self.selection().is_some() {
            return self.type_bytes(b"", false);
        }
        let start = match self.mode {
            Mode::Text => self.before(self.cursor),
            Mode::Hex => self.cursor.saturating_sub(1),
        };
        if start == self.cursor {
            return;
        }
        let len = self.cursor - start;
        self.document.replace(start, len, b"", true, self.cursor);
        self.edited(start, len, 0);
        self.cursor = start;
        self.low_nibble = false;
        self.reveal();
    }

    pub fn delete(&mut self) {
        if self.busy() {
            return;
        }
        if self.selection().is_some() {
            return self.type_bytes(b"", false);
        }
        let end = match self.mode {
            Mode::Text => self.after(self.cursor),
            Mode::Hex => (self.cursor + 1).min(self.len()),
        };
        if end == self.cursor {
            return;
        }
        self.document
            .replace(self.cursor, end - self.cursor, b"", true, self.cursor);
        self.edited(self.cursor, end - self.cursor, 0);
        self.low_nibble = false;
        self.reveal();
    }

    pub fn select_all(&mut self) {
        self.anchor = Some(0);
        self.cursor = self.len();
        self.reveal();
    }

    pub fn copy(&mut self) {
        let Some((start, end)) = self.selection() else {
            return;
        };
        self.clipboard = self.document.pieces_of(start, end - start);
        // Other programs get it if it is text and not too much; else
        // nothing, rather than what was copied before (and this editor,
        // pasting nothing, pastes its pieces).
        self.copied = (end - start <= SHARED_MOST)
            .then(|| String::from_utf8(self.document.read_pieces(&self.clipboard)).ok())
            .flatten();
        ui::clipboard::copy(self.copied.clone().unwrap_or_default());
    }

    pub fn cut(&mut self) {
        if self.selection().is_some() && !self.busy() {
            self.copy();
            self.type_bytes(b"", false);
        }
    }

    /// The clipboard's text came (asked for with `ui::clipboard::paste`):
    /// what this editor copied is pasted as its pieces, anything else as
    /// text.
    pub fn paste_text(&mut self, text: &str) {
        if self.copied.as_deref() == Some(text) || (text.is_empty() && self.copied.is_none()) {
            return self.paste();
        }
        if self.busy() {
            return;
        }
        self.type_bytes(text.as_bytes(), false);
    }

    /// Pastes what this editor cut or copied last.
    pub fn paste(&mut self) {
        if self.clipboard.is_empty() || self.busy() {
            return;
        }
        let (start, end) = self.selection().unwrap_or((self.cursor, self.cursor));
        let pieces = self.clipboard.clone();
        let added: u64 = pieces.iter().map(|p| p.len).sum();
        self.document
            .replace_with_pieces(start, end - start, &pieces, self.cursor);
        self.edited(start, end - start, added);
        self.cursor = start + added;
        self.anchor = None;
        self.reveal();
    }

    pub fn undo(&mut self) {
        if self.busy() {
            return;
        }
        match self.document.undo() {
            Some(cursor) => self.after_history(cursor),
            None => self.notice = Some("Nothing to undo.".into()),
        }
    }

    pub fn redo(&mut self) {
        if self.busy() {
            return;
        }
        match self.document.redo() {
            Some(cursor) => self.after_history(cursor),
            None => self.notice = Some("Nothing to redo.".into()),
        }
    }

    fn after_history(&mut self, cursor: u64) {
        self.cursor = cursor;
        self.anchor = None;
        self.low_nibble = false;
        self.after_change();
        self.realign();
        self.reveal();
    }

    /// `removed` bytes at `offset` became `inserted` ones: the view keeps
    /// its place, and the lines are counted again.
    fn edited(&mut self, offset: u64, removed: u64, inserted: u64) {
        if offset < self.top {
            self.top = if offset + removed <= self.top {
                self.top - removed + inserted
            } else {
                offset
            };
        }
        self.after_change();
        self.realign();
    }

    fn after_change(&mut self) {
        self.last_edit = Instant::now();
        self.search = None;
        if self.len() <= index::AT_ONCE {
            self.index = Index::start(&self.document);
        }
    }

    // ---- the pointer ----

    /// Pressed at `offset` (and the half of a byte, as hex).
    pub fn press(&mut self, offset: u64, low_nibble: bool) {
        self.goal = None;
        self.move_to(offset, self.modifiers.shift);
        self.low_nibble = low_nibble && self.mode == Mode::Hex && offset < self.len();
        self.drag = Drag::Select;
    }

    /// Dragged to `offset`, selecting.
    pub fn drag_to(&mut self, offset: u64) {
        self.goal = None;
        self.move_to(offset, true);
    }

    // ---- finding and going ----

    /// The bytes `query` looks for: as hex, hex digits in pairs (spaces
    /// between allowed) are bytes; else its text.
    pub fn needle(&self, query: &str) -> Vec<u8> {
        if self.mode == Mode::Hex {
            let digits: String = query.chars().filter(|c| !c.is_whitespace()).collect();
            if !digits.is_empty()
                && digits.len().is_multiple_of(2)
                && digits.chars().all(|c| c.is_ascii_hexdigit())
            {
                return (0..digits.len())
                    .step_by(2)
                    .filter_map(|i| u8::from_str_radix(&digits[i..i + 2], 16).ok())
                    .collect();
            }
        }
        query.as_bytes().to_vec()
    }

    /// Looks for `query`: from the selection's start, or past it if
    /// `next`.
    pub fn find(&mut self, query: &str, next: bool) {
        let needle = self.needle(query);
        if needle.is_empty() {
            self.search = None;
            return;
        }
        let start = self.selection().map_or(self.cursor, |(start, _)| start);
        let from = if next { start + 1 } else { start };
        self.search = Some(Search::start(
            self.document.content(),
            self.document.version,
            needle,
            from,
        ));
    }

    /// Goes to what `target` names: a line, from 1, as text; an offset
    /// (hex digits) as hex.
    pub fn go_to(&mut self, target: &str) {
        let target = target.trim();
        match self.mode {
            Mode::Hex => {
                let digits = target.trim_start_matches("0x").trim_start_matches("0X");
                match u64::from_str_radix(digits, 16) {
                    Ok(offset) => {
                        self.move_to(offset.min(self.len()), false);
                        self.notice = None;
                    }
                    Err(_) => self.notice = Some("Type an offset in hex, like 1f40.".into()),
                }
            }
            Mode::Text => match target.parse::<u64>() {
                Ok(line) if line >= 1 => {
                    self.pending_line = Some(line);
                    self.notice = None;
                    self.go_to_pending();
                }
                _ => self.notice = Some("Type a line number, from 1.".into()),
            },
        }
    }

    /// Goes to the line waiting to be counted, if it is now.
    fn go_to_pending(&mut self) -> bool {
        let Some(line) = self.pending_line else {
            return false;
        };
        if self.index.version != self.document.version {
            return false;
        }
        match self.index.start_of(&self.document, line - 1) {
            Ok(offset) => {
                self.pending_line = None;
                self.move_to(offset, false);
                // At the top, as glogg does, unless near the end.
                self.top = offset;
                self.realign();
                self.reveal();
                true
            }
            Err(Some(lines)) => {
                self.pending_line = None;
                self.notice = Some(format!("There are only {lines} lines."));
                true
            }
            Err(None) => false,
        }
    }

    /// The line and column the cursor is at, from 1, if known: lines are
    /// counted, and columns where the line starts no more than 64 KiB
    /// before.
    pub fn position(&self) -> (Option<u64>, Option<u64>) {
        let line = (self.index.version == self.document.version)
            .then(|| self.index.line_of(&self.document, self.cursor))
            .flatten()
            .map(|l| l + 1);
        let column = layout::line_start(&self.document, self.cursor).map(|start| {
            let bytes = self.document.bytes(start, (self.cursor - start) as usize);
            let mut column = 0u64;
            let mut at = 0;
            while at < bytes.len() {
                match layout::decode(&bytes[at..]) {
                    Some(('\t', _)) => column += layout::TAB as u64 - column % layout::TAB as u64,
                    Some((_, len)) => {
                        column += 1;
                        at += len - 1;
                    }
                    None => column += 1,
                }
                at += 1;
            }
            column + 1
        });
        (line, column)
    }

    // ---- saving ----

    /// Starts saving to `path`.
    pub fn save_to(&mut self, path: PathBuf) {
        if self.save.is_some() {
            return;
        }
        if self.read_only && self.path.as_deref() == Some(path.as_path()) {
            self.notice = Some("This file cannot be written: save it under another name.".into());
            return;
        }
        self.notice = None;
        self.save = Some(Save::start(self.document.content(), path));
    }

    /// Opens the file just saved, which is the text now.
    fn saved(&mut self, path: PathBuf) {
        let document = match Document::open(&path) {
            Ok(document) => document,
            Err(error) => {
                self.notice = Some(format!("Saved, but cannot read it back: {error}"));
                return;
            }
        };
        let mut document = document;
        document.version = self.document.version + 1;
        // Copied text was pieces of the old sources: kept as bytes, if
        // not too many.
        let copied: u64 = self.clipboard.iter().map(|p| p.len).sum();
        self.clipboard = if copied <= KEEP_COPIED {
            let bytes = self.document.read_pieces(&self.clipboard);
            document.keep(&bytes)
        } else {
            Vec::new()
        };
        self.document = document;
        self.search = None;
        self.index = Index::start(&self.document);
        self.read_only = false;
        self.path = Some(path);
        self.cursor = self.cursor.min(self.len());
        self.anchor = self.anchor.map(|a| a.min(self.len()));
        self.realign();
        self.notice = Some(if copied > KEEP_COPIED {
            "Saved. What was copied was too large to keep.".into()
        } else {
            "Saved.".into()
        });
    }

    // ---- between frames ----

    /// Looks at the work going on; returns whether anything changed.
    pub fn tick(&mut self) -> bool {
        let mut changed = false;
        if let Some(trouble) = self.document.take_trouble() {
            self.notice = Some(format!("Cannot read the file: {trouble}"));
            changed = true;
        }
        if let Some(save) = &mut self.save {
            match save.poll() {
                None => changed = true,
                Some(result) => {
                    let path = save.path.clone();
                    self.save = None;
                    match result {
                        Ok(()) => self.saved(path),
                        Err(error) => self.notice = Some(format!("Cannot save: {error}")),
                    }
                    changed = true;
                }
            }
        }
        if self.index.version != self.document.version && self.last_edit.elapsed() >= RECOUNT {
            self.index = Index::start(&self.document);
            changed = true;
        }
        if self.index.version == self.document.version && !self.index.done() {
            changed = true;
        }
        if self.pending_line.is_some() {
            changed |= self.go_to_pending();
        }
        if let Some(search) = &self.search {
            match search.result() {
                None => changed = true,
                Some(result) => {
                    let (needle, version) = (search.needle.len() as u64, search.version);
                    self.search = None;
                    if version == self.document.version {
                        match result {
                            Ok(Some(at)) => {
                                self.anchor = Some(at);
                                self.cursor = at + needle;
                                self.low_nibble = false;
                                self.reveal();
                                self.notice = None;
                            }
                            Ok(None) => self.notice = Some("Not found.".into()),
                            Err(error) => self.notice = Some(format!("Cannot search: {error}")),
                        }
                    }
                    changed = true;
                }
            }
        }
        changed
    }
}

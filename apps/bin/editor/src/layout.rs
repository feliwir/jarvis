//! How text falls into rows on the screen, worked out from a byte offset
//! and only for what is shown.
//!
//! A row ends after a line break, or where the next character would not
//! fit (lines wrap). Bytes that are not UTF-8 show as `�`, one each;
//! control characters as `·`; a tab reaches the next multiple of
//! [`TAB`] columns; `\r` before `\n` is not shown.
//!
//! Nothing here reads more than the rows asked for need, so a line of a
//! gigabyte costs no more than one of ten bytes. Going back is the hard
//! part: where a row starts depends on where its line starts, which may
//! be anywhere before. That is looked for as far as [`BACK`]; a line that
//! started further back is cut into rows as if it started at a multiple
//! of the row's width, which is exact for plain ASCII and close enough
//! otherwise.

use crate::document::Document;

/// Columns a tab reaches the next multiple of.
pub const TAB: usize = 4;
/// How far back a line's start is looked for.
pub const BACK: u64 = 64 * 1024;

/// How a cell shows its byte or bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A character as it is.
    Plain,
    /// A tab: blank.
    Tab,
    /// A control character, shown as `·`.
    Control,
    /// A byte that is not part of a UTF-8 character, shown as `�`.
    Invalid,
}

/// A character on the screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cell {
    /// What is drawn.
    pub character: char,
    /// Where its bytes start.
    pub offset: u64,
    /// How many bytes it is.
    pub len: u8,
    pub column: u16,
    /// How many columns it takes (a tab, more than one).
    pub width: u16,
    pub kind: Kind,
}

/// A row on the screen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub start: u64,
    /// Where the next row starts.
    pub end: u64,
    pub cells: Vec<Cell>,
    /// Where its line break starts (`\r\n` or `\n`), if it ends with one.
    pub line_break: Option<u64>,
}

impl Row {
    /// The columns it fills.
    pub fn width(&self) -> usize {
        self.cells
            .last()
            .map_or(0, |c| c.column as usize + c.width as usize)
    }

    /// Where the cursor goes at its end: before its line break, else
    /// before its last character (after it would be the next row), or at
    /// its end if it is the last.
    pub fn last_offset(&self, len: u64) -> u64 {
        match self.line_break {
            Some(at) => at,
            None if self.end >= len => self.end,
            None => self.cells.last().map_or(self.start, |c| c.offset),
        }
    }

    /// The column of the cursor at `offset`, which is in this row.
    pub fn column_of(&self, offset: u64) -> usize {
        self.cells
            .iter()
            .find(|c| c.offset + c.len as u64 > offset)
            .map_or(self.width(), |c| c.column as usize)
    }

    /// The offset nearest column `column`.
    pub fn offset_at(&self, column: usize, len: u64) -> u64 {
        for cell in &self.cells {
            let middle = cell.column as usize * 2 + cell.width as usize;
            if column * 2 < middle {
                return cell.offset;
            }
        }
        self.last_offset(len)
    }

    /// Whether the cursor at `offset` shows in this row (`len`: the
    /// text's length).
    pub fn holds(&self, offset: u64, len: u64) -> bool {
        (self.start <= offset && offset < self.end)
            || (offset == len && self.end == len && self.line_break.is_none())
    }
}

/// The character at the start of `bytes`: it and its length, or `None`
/// for a byte that does not start one (or starts one cut off).
pub fn decode(bytes: &[u8]) -> Option<(char, usize)> {
    let first = *bytes.first()?;
    let len = match first {
        0x00..=0x7f => return Some((first as char, 1)),
        0xc2..=0xdf => 2,
        0xe0..=0xef => 3,
        0xf0..=0xf4 => 4,
        _ => return None,
    };
    let piece = bytes.get(..len)?;
    let text = std::str::from_utf8(piece).ok()?;
    text.chars().next().map(|c| (c, len))
}

/// The cell for the bytes at the start of `bytes`, at `column`.
fn cell(bytes: &[u8], offset: u64, column: usize) -> Cell {
    let (character, len, kind) = match decode(bytes) {
        Some(('\t', _)) => (' ', 1, Kind::Tab),
        Some((c, len)) if c.is_control() => ('·', len, Kind::Control),
        Some((c, len)) => (c, len, Kind::Plain),
        None => ('\u{fffd}', 1, Kind::Invalid),
    };
    let width = if kind == Kind::Tab {
        TAB - column % TAB
    } else {
        1
    };
    Cell {
        character,
        offset,
        len: len as u8,
        column: column as u16,
        width: width as u16,
        kind,
    }
}

/// Up to `count` rows `columns` wide, from `start`, which is where a row
/// starts. After a line break at the end of the text, an empty last row
/// (where the cursor can go).
pub fn rows(document: &Document, start: u64, columns: usize, count: usize) -> Vec<Row> {
    let columns = columns.max(1);
    let len = document.len();
    let start = start.min(len);
    // A character takes at most 4 bytes and a column; a row ends with at
    // most 2 more for its break.
    let want = (count * (columns * 4 + 2) + 8).min(16 << 20);
    let buffer = document.bytes(start, want);
    let complete = start + buffer.len() as u64 >= len;
    let mut out = Vec::new();
    let mut at = 0;
    while out.len() < count {
        if at >= buffer.len() {
            // The text ends: one more row only to show where the cursor
            // goes after a last line break (or in an empty text).
            let ended_with_break = out.last().map_or(
                start == len && start == 0 || start == len && ends_line(document, start),
                |r: &Row| r.line_break.is_some(),
            );
            if complete && ended_with_break {
                out.push(Row {
                    start: len,
                    end: len,
                    cells: Vec::new(),
                    line_break: None,
                });
            }
            break;
        }
        let row_start = at;
        let mut cells = Vec::new();
        let mut column = 0;
        let mut line_break = None;
        while at < buffer.len() {
            let rest = &buffer[at..];
            if rest[0] == b'\n' {
                line_break = Some(start + at as u64);
                at += 1;
                break;
            }
            if rest[0] == b'\r' && rest.get(1) == Some(&b'\n') {
                line_break = Some(start + at as u64);
                at += 2;
                break;
            }
            // A character cut off by the end of what was read: the row
            // ends before it, unless the text ends there.
            if !complete && rest.len() < 4 && decode(rest).is_none() {
                break;
            }
            let cell = cell(rest, start + at as u64, column);
            if column > 0 && column + cell.width as usize > columns {
                break;
            }
            let cell = Cell {
                width: cell.width.min((columns - column) as u16).max(1),
                ..cell
            };
            column += cell.width as usize;
            at += cell.len as usize;
            cells.push(cell);
        }
        if at == row_start {
            break;
        }
        out.push(Row {
            start: start + row_start as u64,
            end: start + at as u64,
            cells,
            line_break,
        });
    }
    out
}

/// Whether a line break ends just before `offset`.
fn ends_line(document: &Document, offset: u64) -> bool {
    offset > 0 && document.byte(offset - 1) == Some(b'\n')
}

/// Where the character that `offset` is in starts (it may be in the
/// middle of one).
pub fn char_start(document: &Document, offset: u64) -> u64 {
    let from = offset.saturating_sub(3);
    let bytes = document.bytes(from, (offset - from) as usize + 4);
    for back in 1..=(offset - from) as usize {
        let at = (offset - from) as usize - back;
        if let Some((_, len)) = decode(&bytes[at..]) {
            return if at + len > (offset - from) as usize {
                from + at as u64
            } else {
                offset
            };
        }
        if bytes[at] & 0xc0 != 0x80 {
            break;
        }
    }
    offset
}

/// Where the line `offset` is in starts, if it is no more than [`BACK`]
/// before.
pub fn line_start(document: &Document, offset: u64) -> Option<u64> {
    let from = offset.saturating_sub(BACK);
    let bytes = document.bytes(from, (offset - from) as usize);
    match memchr::memrchr(b'\n', &bytes) {
        Some(at) => Some(from + at as u64 + 1),
        None if from == 0 => Some(0),
        None => None,
    }
}

/// Where the line `offset` is in ends (its line break, or the end of the
/// text), if it is no more than `ahead` after.
pub fn line_end(document: &Document, offset: u64, ahead: u64) -> Option<u64> {
    let mut at = offset;
    let mut buffer = vec![0; 64 * 1024];
    while at - offset <= ahead {
        let n = document.read(at, &mut buffer);
        if n == 0 {
            return Some(document.len());
        }
        if let Some(found) = memchr::memchr(b'\n', &buffer[..n]) {
            let end = at + found as u64;
            // Before a `\r` of a `\r\n`.
            if end > 0 && document.byte(end - 1) == Some(b'\r') {
                return Some(end - 1);
            }
            return Some(end);
        }
        at += n as u64;
    }
    None
}

/// Where the row that `offset` is in starts, rows being `columns` wide.
pub fn row_start(document: &Document, offset: u64, columns: usize) -> u64 {
    let len = document.len();
    let offset = offset.min(len);
    let columns = columns.max(1);
    match line_start(document, offset) {
        Some(mut start) => loop {
            let batch = rows(document, start, columns, 256);
            let Some(last) = batch.last() else {
                return start;
            };
            if let Some(row) = batch.iter().find(|r| r.holds(offset, len)) {
                return row.start;
            }
            if last.end <= start || last.end > offset {
                // The offset is in a line break's middle, between `\r`
                // and `\n`: its row is the one that ends there.
                return batch
                    .iter()
                    .rev()
                    .find(|r| r.start <= offset)
                    .map_or(start, |r| r.start);
            }
            start = last.end;
        },
        // A line longer than we look back: rows as if it started at a
        // multiple of their width.
        None => char_start(document, offset - offset % columns as u64),
    }
}

/// Where the row before the one starting at `start` starts.
pub fn row_before(document: &Document, start: u64, columns: usize) -> Option<u64> {
    if start == 0 {
        return None;
    }
    let before = row_start(document, start - 1, columns);
    Some(if before < start {
        before
    } else {
        start.saturating_sub(1)
    })
}

/// Where the row `count` rows after the one starting at `start` starts,
/// and how many rows it went (fewer at the end of the text).
pub fn rows_after(document: &Document, start: u64, columns: usize, count: usize) -> (u64, usize) {
    let mut at = start;
    let mut gone = 0;
    while gone < count {
        let batch = rows(document, at, columns, (count - gone + 1).min(1024));
        // The last row has none after it.
        if batch.len() <= 1 {
            break;
        }
        let step = (batch.len() - 1).min(count - gone);
        at = batch[step].start;
        gone += step;
    }
    (at, gone)
}

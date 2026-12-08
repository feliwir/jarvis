//! The document: the file as it was opened, read where it is needed and
//! never whole, and the edits made to it, kept apart until it is saved.
//!
//! The text is a *piece table*: a list of pieces, each a stretch of the
//! file or of the bytes typed or pasted since (the *added* bytes, which
//! only grow). An edit splits and splices pieces and copies no text, so it
//! costs the same in a file of a gigabyte as in one of a line; undoing it
//! puts the old pieces back. The file is read with `pread` through a small
//! cache of blocks, so what is shown costs a few reads, wherever it is.
//!
//! [`Content`] is the text alone. It is cheap to copy (the file and the
//! added bytes are shared), so the threads that count lines, find text
//! and save work on a copy while the window goes on.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::fs::File;
use std::io::{self, Write};
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// The added bytes are kept in chunks of this size, so that a copy of
/// the text (see [`Content`]) shares all but the last, and adding to it
/// while a copy is in use copies at most one chunk.
const CHUNK: usize = 1 << 20;

/// What the file is read in, and cached by.
const BLOCK: u64 = 64 * 1024;
/// How many blocks the cache keeps: 4 MiB.
const BLOCKS: usize = 64;

/// The most undo steps kept.
const HISTORY: usize = 1000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// The file, as it was opened.
    File,
    /// The bytes added since.
    Added,
}

/// A stretch of one of the sources.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Piece {
    pub source: Source,
    pub start: u64,
    pub len: u64,
}

/// The text: the pieces, and what they are pieces of.
#[derive(Clone, Default)]
pub struct Content {
    file: Option<Arc<File>>,
    /// The file's length when it was opened: the pieces are of that.
    file_len: u64,
    added: Vec<Arc<Vec<u8>>>,
    added_len: u64,
    pieces: Vec<Piece>,
    /// Where each piece starts in the text.
    starts: Vec<u64>,
    len: u64,
}

/// The file got shorter since it was opened, or could not be read.
fn short() -> io::Error {
    io::Error::new(
        io::ErrorKind::UnexpectedEof,
        "the file changed on disk: it is shorter than when it was opened",
    )
}

/// Reads all of `buffer` from `file` at `offset`.
fn read_file(file: &File, mut offset: u64, mut buffer: &mut [u8]) -> io::Result<()> {
    while !buffer.is_empty() {
        match file.read_at(buffer, offset) {
            Ok(0) => return Err(short()),
            Ok(n) => {
                offset += n as u64;
                buffer = &mut buffer[n..];
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

impl Content {
    /// `file`, whole, `len` bytes long.
    pub fn of_file(file: File, len: u64) -> Self {
        let mut content = Content {
            file: Some(Arc::new(file)),
            file_len: len,
            ..Content::default()
        };
        if len > 0 {
            content.pieces.push(Piece {
                source: Source::File,
                start: 0,
                len,
            });
            content.starts.push(0);
        }
        content.len = len;
        content
    }

    pub fn len(&self) -> u64 {
        self.len
    }

    /// How many pieces the text is in now.
    #[cfg(test)]
    pub fn piece_count(&self) -> usize {
        self.pieces.len()
    }

    /// Reads from `offset` into `buffer`, as much as there is; returns how
    /// much. File bytes come from `file`, which reads all it is asked or
    /// fails.
    fn read_with(
        &self,
        offset: u64,
        buffer: &mut [u8],
        file: &mut dyn FnMut(u64, &mut [u8]) -> io::Result<()>,
    ) -> io::Result<usize> {
        if offset >= self.len || buffer.is_empty() {
            return Ok(0);
        }
        let wanted = (buffer.len() as u64).min(self.len - offset) as usize;
        let mut done = 0;
        let mut index = self.starts.partition_point(|&s| s <= offset) - 1;
        while done < wanted {
            let piece = self.pieces[index];
            let at = offset + done as u64;
            let within = at - self.starts[index];
            let n = ((piece.len - within) as usize).min(wanted - done);
            let out = &mut buffer[done..done + n];
            match piece.source {
                Source::File => file(piece.start + within, out)?,
                Source::Added => self.read_added(piece.start + within, out),
            }
            done += n;
            index += 1;
        }
        Ok(done)
    }

    /// Reads from `offset` into `buffer`, straight from the file: for the
    /// threads, which read in large steps.
    pub fn read(&self, offset: u64, buffer: &mut [u8]) -> io::Result<usize> {
        let file = self.file.clone();
        self.read_with(offset, buffer, &mut |at, out| match &file {
            Some(file) => read_file(file, at, out),
            None => Err(short()),
        })
    }

    fn read_added(&self, mut at: u64, mut out: &mut [u8]) {
        while !out.is_empty() {
            let chunk = &self.added[(at / CHUNK as u64) as usize];
            let within = (at % CHUNK as u64) as usize;
            let n = (chunk.len() - within).min(out.len());
            out[..n].copy_from_slice(&chunk[within..within + n]);
            at += n as u64;
            out = &mut out[n..];
        }
    }

    /// Adds `bytes` to the added bytes; returns the piece of them.
    fn add(&mut self, mut bytes: &[u8]) -> Piece {
        let piece = Piece {
            source: Source::Added,
            start: self.added_len,
            len: bytes.len() as u64,
        };
        while !bytes.is_empty() {
            if self.added.last().is_none_or(|chunk| chunk.len() == CHUNK) {
                self.added.push(Arc::new(Vec::with_capacity(
                    CHUNK.min(bytes.len().max(4096)),
                )));
            }
            let chunk = Arc::make_mut(self.added.last_mut().expect("just pushed"));
            let n = (CHUNK - chunk.len()).min(bytes.len());
            chunk.extend_from_slice(&bytes[..n]);
            bytes = &bytes[n..];
        }
        self.added_len += piece.len;
        piece
    }

    /// Makes a piece start at `offset`; returns the index of the piece
    /// that starts there (the count, at the end).
    fn split(&mut self, offset: u64) -> usize {
        if offset >= self.len {
            return self.pieces.len();
        }
        let index = self.starts.partition_point(|&s| s <= offset) - 1;
        let within = offset - self.starts[index];
        if within == 0 {
            return index;
        }
        let piece = self.pieces[index];
        self.pieces[index].len = within;
        self.pieces.insert(
            index + 1,
            Piece {
                source: piece.source,
                start: piece.start + within,
                len: piece.len - within,
            },
        );
        self.starts.insert(index + 1, offset);
        index + 1
    }

    /// Works out where the pieces from `index` on start.
    fn restart(&mut self, index: usize) {
        self.starts.truncate(index);
        let mut at = match index {
            0 => 0,
            _ => self.starts[index - 1] + self.pieces[index - 1].len,
        };
        for piece in &self.pieces[index..] {
            self.starts.push(at);
            at += piece.len;
        }
        self.len = at;
    }

    /// Takes out `len` bytes at `offset`; returns their pieces.
    pub fn remove(&mut self, offset: u64, len: u64) -> Vec<Piece> {
        let len = len.min(self.len.saturating_sub(offset));
        if len == 0 {
            return Vec::new();
        }
        let first = self.split(offset);
        let end = self.split(offset + len);
        let removed: Vec<Piece> = self.pieces.drain(first..end).collect();
        self.restart(first);
        removed
    }

    /// Puts `pieces` in at `offset`.
    pub fn insert_pieces(&mut self, offset: u64, pieces: &[Piece]) {
        let offset = offset.min(self.len);
        let pieces: Vec<Piece> = pieces.iter().copied().filter(|p| p.len > 0).collect();
        if pieces.is_empty() {
            return;
        }
        let index = self.split(offset);
        // Typing: the piece before is the last of the added bytes and
        // these follow them; it grows instead of a piece being added.
        if let ([one], Some(before)) = (&pieces[..], index.checked_sub(1)) {
            let previous = &mut self.pieces[before];
            if previous.source == Source::Added
                && one.source == Source::Added
                && previous.start + previous.len == one.start
            {
                previous.len += one.len;
                self.restart(before);
                return;
            }
        }
        self.pieces.splice(index..index, pieces);
        self.restart(index);
    }

    /// The pieces of `len` bytes at `offset`, without taking them out.
    pub fn pieces_of(&self, offset: u64, len: u64) -> Vec<Piece> {
        let end = (offset + len).min(self.len);
        let mut out = Vec::new();
        if offset >= end {
            return out;
        }
        let mut index = self.starts.partition_point(|&s| s <= offset) - 1;
        while index < self.pieces.len() && self.starts[index] < end {
            let piece = self.pieces[index];
            let from = offset.max(self.starts[index]) - self.starts[index];
            let to = end.min(self.starts[index] + piece.len) - self.starts[index];
            out.push(Piece {
                source: piece.source,
                start: piece.start + from,
                len: to - from,
            });
            index += 1;
        }
        out
    }

    /// Writes the whole text to `out`, telling `done` how far it got;
    /// stops when `stop` is set.
    pub fn write_to(
        &self,
        out: &mut impl Write,
        done: &AtomicU64,
        stop: &AtomicBool,
    ) -> io::Result<()> {
        let mut buffer = vec![0; 1 << 20];
        let mut offset = 0;
        while offset < self.len {
            if stop.load(Ordering::Relaxed) {
                return Err(io::Error::new(io::ErrorKind::Interrupted, "stopped"));
            }
            let n = self.read(offset, &mut buffer)?;
            out.write_all(&buffer[..n])?;
            offset += n as u64;
            done.store(offset, Ordering::Relaxed);
        }
        Ok(())
    }
}

/// A stretch of a draft (see `draft`): of the file as it was opened, or
/// bytes of its own.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Segment {
    File { start: u64, len: u64 },
    Bytes(Vec<u8>),
}

impl Content {
    /// The text as segments: what was added as bytes; the file's
    /// stretches as references to it, or, `whole`, as bytes too (a draft
    /// that does not need the file).
    pub fn segments(&self, whole: bool) -> io::Result<Vec<Segment>> {
        let mut out = Vec::with_capacity(self.pieces.len());
        for piece in &self.pieces {
            match piece.source {
                Source::File if !whole => out.push(Segment::File {
                    start: piece.start,
                    len: piece.len,
                }),
                Source::File => {
                    let mut bytes = vec![0; piece.len as usize];
                    match &self.file {
                        Some(file) => read_file(file, piece.start, &mut bytes)?,
                        None => return Err(short()),
                    }
                    out.push(Segment::Bytes(bytes));
                }
                Source::Added => {
                    let mut bytes = vec![0; piece.len as usize];
                    self.read_added(piece.start, &mut bytes);
                    out.push(Segment::Bytes(bytes));
                }
            }
        }
        Ok(out)
    }

    /// `file` (`file_len` long, or none) with the text `segments` make.
    /// A segment reaching past the file's end makes it an error.
    pub fn of_segments(
        file: Option<File>,
        file_len: u64,
        segments: &[Segment],
    ) -> io::Result<Self> {
        let mut content = Content {
            file: file.map(Arc::new),
            file_len,
            ..Content::default()
        };
        for segment in segments {
            let piece = match segment {
                Segment::File { start, len } => {
                    if content.file.is_none() || start + len > file_len {
                        return Err(short());
                    }
                    Piece {
                        source: Source::File,
                        start: *start,
                        len: *len,
                    }
                }
                Segment::Bytes(bytes) if bytes.is_empty() => continue,
                Segment::Bytes(bytes) => content.add(bytes),
            };
            content.pieces.push(piece);
        }
        content.restart(0);
        Ok(content)
    }
}

impl Document {
    /// The text as segments (see [`Content::segments`]).
    pub fn segments(&self, whole: bool) -> io::Result<Vec<Segment>> {
        self.content.segments(whole)
    }

    /// A document of `content` that is not what its file holds: changes
    /// kept from before, not saved yet.
    pub fn unsaved(content: Content) -> Self {
        let mut document = Self::of(content);
        document.saved_at = None;
        document
    }
}

/// One change: at `offset`, `removed` went and `inserted` came.
#[derive(Clone, Debug)]
struct Edit {
    offset: u64,
    removed: Vec<Piece>,
    inserted: Vec<Piece>,
}

fn total(pieces: &[Piece]) -> u64 {
    pieces.iter().map(|p| p.len).sum()
}

/// Edits undone as one, with where the cursor was before and after.
#[derive(Clone, Debug)]
struct Step {
    edits: Vec<Edit>,
    before: u64,
    after: u64,
}

/// The cache of the file's blocks.
#[derive(Default)]
struct Blocks {
    blocks: HashMap<u64, (Vec<u8>, u64)>,
    clock: u64,
}

/// The document being edited: its text, the file it came from, and how
/// to undo what was done to it.
pub struct Document {
    content: Content,
    blocks: RefCell<Blocks>,
    /// What went wrong reading the file, last; shown, then forgotten.
    trouble: Cell<Option<String>>,
    undo: Vec<Step>,
    redo: Vec<Step>,
    /// Whether the next edit may join the last step (typing on).
    open_step: bool,
    /// The number of undo steps when it was last saved, if they still go
    /// back that far.
    saved_at: Option<usize>,
    /// Counts the changes, so that what was worked out from the text
    /// (the lines, a search) knows when it is out of date.
    pub version: u64,
}

impl Document {
    /// An empty document.
    pub fn empty() -> Self {
        Self::of(Content::default())
    }

    pub fn of(content: Content) -> Self {
        Document {
            content,
            blocks: RefCell::default(),
            trouble: Cell::new(None),
            undo: Vec::new(),
            redo: Vec::new(),
            open_step: false,
            saved_at: Some(0),
            version: 0,
        }
    }

    /// Opens the file at `path`, without reading it.
    pub fn open(path: &Path) -> io::Result<Self> {
        let file = File::open(path)?;
        let metadata = file.metadata()?;
        if metadata.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::IsADirectory,
                "it is a folder",
            ));
        }
        Ok(Self::of(Content::of_file(file, metadata.len())))
    }

    pub fn len(&self) -> u64 {
        self.content.len
    }

    /// A copy of the text, for a thread.
    pub fn content(&self) -> Content {
        self.content.clone()
    }

    pub fn modified(&self) -> bool {
        self.saved_at != Some(self.undo.len())
    }

    /// What went wrong reading the file since this was last asked.
    pub fn take_trouble(&self) -> Option<String> {
        self.trouble.take()
    }

    /// Reads from `offset` into `buffer`, as much as there is (bytes that
    /// cannot be read are zeros, and the trouble is kept to be told);
    /// returns how much.
    pub fn read(&self, offset: u64, buffer: &mut [u8]) -> usize {
        let mut blocks = self.blocks.borrow_mut();
        let file = self.content.file.clone();
        let file_len = self.content.file_len;
        let mut from_file = |mut at: u64, mut out: &mut [u8]| -> io::Result<()> {
            let Some(file) = &file else {
                return Err(short());
            };
            while !out.is_empty() {
                let block = at / BLOCK;
                let within = (at % BLOCK) as usize;
                blocks.clock += 1;
                let clock = blocks.clock;
                if !blocks.blocks.contains_key(&block) {
                    if blocks.blocks.len() >= BLOCKS {
                        let oldest = blocks
                            .blocks
                            .iter()
                            .min_by_key(|(_, (_, used))| *used)
                            .map(|(&key, _)| key);
                        if let Some(oldest) = oldest {
                            blocks.blocks.remove(&oldest);
                        }
                    }
                    let start = block * BLOCK;
                    let mut data = vec![0; (file_len - start).min(BLOCK) as usize];
                    read_file(file, start, &mut data)?;
                    blocks.blocks.insert(block, (data, clock));
                }
                let entry = blocks.blocks.get_mut(&block).expect("just read");
                entry.1 = clock;
                let data = &entry.0;
                if within >= data.len() {
                    return Err(short());
                }
                let n = (data.len() - within).min(out.len());
                out[..n].copy_from_slice(&data[within..within + n]);
                at += n as u64;
                out = &mut out[n..];
            }
            Ok(())
        };
        let wanted = (buffer.len() as u64).min(self.content.len.saturating_sub(offset)) as usize;
        match self.content.read_with(offset, buffer, &mut from_file) {
            Ok(n) => n,
            Err(error) => {
                buffer[..wanted].fill(0);
                self.trouble.set(Some(error.to_string()));
                wanted
            }
        }
    }

    /// The bytes from `offset`, at most `len`, as a vector.
    pub fn bytes(&self, offset: u64, len: usize) -> Vec<u8> {
        let mut buffer = vec![0; len];
        let n = self.read(offset, &mut buffer);
        buffer.truncate(n);
        buffer
    }

    /// The byte at `offset`, if there is one.
    pub fn byte(&self, offset: u64) -> Option<u8> {
        let mut byte = [0];
        (self.read(offset, &mut byte) == 1).then_some(byte[0])
    }

    /// Replaces `len` bytes at `offset` with `pieces`, as one undo step
    /// with the last if `join` and nothing came between; `cursor` is where
    /// the cursor was before, `after` where it goes.
    fn change(
        &mut self,
        offset: u64,
        len: u64,
        pieces: Vec<Piece>,
        join: bool,
        cursor: u64,
        after: u64,
    ) {
        let offset = offset.min(self.content.len);
        let removed = self.content.remove(offset, len);
        self.content.insert_pieces(offset, &pieces);
        if removed.is_empty() && pieces.is_empty() {
            return;
        }
        self.version += 1;
        self.redo.clear();
        if self.saved_at.is_some_and(|at| at > self.undo.len()) {
            // What was saved was undone, and is now out of reach.
            self.saved_at = None;
        }
        let edit = Edit {
            offset,
            removed,
            inserted: pieces,
        };
        match self.undo.last_mut() {
            Some(step) if join && self.open_step => {
                step.edits.push(edit);
                step.after = after;
            }
            _ => {
                self.undo.push(Step {
                    edits: vec![edit],
                    before: cursor,
                    after,
                });
                if self.undo.len() > HISTORY {
                    self.undo.remove(0);
                    self.saved_at = self.saved_at.and_then(|at| at.checked_sub(1));
                }
            }
        }
        self.open_step = join;
    }

    /// Puts `bytes` in place of `len` bytes at `offset`. `join`: as part
    /// of the last undo step, if that was joinable too (typing on).
    pub fn replace(&mut self, offset: u64, len: u64, bytes: &[u8], join: bool, cursor: u64) {
        let pieces = if bytes.is_empty() {
            Vec::new()
        } else {
            vec![self.content.add(bytes)]
        };
        let after = offset + bytes.len() as u64;
        self.change(offset, len, pieces, join, cursor, after);
    }

    /// Puts `pieces` (of this document's sources) in place of `len`
    /// bytes at `offset`, as an undo step of its own.
    pub fn replace_with_pieces(&mut self, offset: u64, len: u64, pieces: &[Piece], cursor: u64) {
        let after = offset.min(self.content.len) + total(pieces);
        self.change(offset, len, pieces.to_vec(), false, cursor, after);
    }

    /// The pieces of `len` bytes at `offset` (for copying).
    pub fn pieces_of(&self, offset: u64, len: u64) -> Vec<Piece> {
        self.content.pieces_of(offset, len)
    }

    /// Ends the undo step being typed, so the next edit starts another.
    pub fn seal(&mut self) {
        self.open_step = false;
    }

    /// Undoes the last step; returns where the cursor goes.
    pub fn undo(&mut self) -> Option<u64> {
        let step = self.undo.pop()?;
        for edit in step.edits.iter().rev() {
            self.content.remove(edit.offset, total(&edit.inserted));
            self.content.insert_pieces(edit.offset, &edit.removed);
        }
        self.version += 1;
        self.open_step = false;
        let cursor = step.before;
        self.redo.push(step);
        Some(cursor.min(self.content.len))
    }

    /// Does again the last step undone; returns where the cursor goes.
    pub fn redo(&mut self) -> Option<u64> {
        let step = self.redo.pop()?;
        for edit in &step.edits {
            self.content.remove(edit.offset, total(&edit.removed));
            self.content.insert_pieces(edit.offset, &edit.inserted);
        }
        self.version += 1;
        self.open_step = false;
        let cursor = step.after;
        self.undo.push(step);
        Some(cursor.min(self.content.len))
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    /// Bytes for pieces of this document: for keeping copied text when
    /// the document is saved and its sources change.
    pub fn read_pieces(&self, pieces: &[Piece]) -> Vec<u8> {
        let mut copy = Content {
            pieces: pieces.to_vec(),
            ..self.content.clone()
        };
        copy.restart(0);
        let mut out = vec![0; copy.len as usize];
        let n = copy.read(0, &mut out).unwrap_or(0);
        out.truncate(n);
        out
    }

    /// Adds `bytes` to the document's sources, without putting them in
    /// the text; returns their piece (for copied text kept over a save).
    pub fn keep(&mut self, bytes: &[u8]) -> Vec<Piece> {
        if bytes.is_empty() {
            Vec::new()
        } else {
            vec![self.content.add(bytes)]
        }
    }
}

/// A save under way, on a thread of its own: the text is written to a
/// new file next to the old one, which takes its place only once it is
/// all written and on disk, so a failure leaves the old one as it was.
pub struct Save {
    pub path: PathBuf,
    pub len: u64,
    pub done: Arc<AtomicU64>,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<io::Result<()>>>,
}

impl Save {
    /// Starts writing `content` to `path`.
    pub fn start(content: Content, path: PathBuf) -> Self {
        let done = Arc::new(AtomicU64::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let len = content.len;
        let thread = {
            let (done, stop, path) = (done.clone(), stop.clone(), path.clone());
            std::thread::spawn(move || save(&content, &path, &done, &stop))
        };
        Save {
            path,
            len,
            done,
            stop,
            thread: Some(thread),
        }
    }

    /// The result, once it is done.
    pub fn poll(&mut self) -> Option<io::Result<()>> {
        if !self.thread.as_ref()?.is_finished() {
            return None;
        }
        let thread = self.thread.take()?;
        Some(
            thread
                .join()
                .unwrap_or_else(|_| Err(io::Error::other("the save stopped unexpectedly"))),
        )
    }

    /// Gives up, leaving the old file as it was.
    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

impl Drop for Save {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Writes `content` to `path` by way of a new file beside it.
fn save(content: &Content, path: &Path, done: &AtomicU64, stop: &AtomicBool) -> io::Result<()> {
    // A link is followed: the file it leads to is what changes.
    let path = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let folder = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".into());
    let old = std::fs::metadata(&path).ok();
    if old.as_ref().is_some_and(|m| m.is_dir()) {
        return Err(io::Error::new(
            io::ErrorKind::IsADirectory,
            "it is a folder",
        ));
    }
    let mut temporary = None;
    for attempt in 0..100 {
        let candidate = folder.join(format!(".{name}.saving-{}-{attempt}", std::process::id()));
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(file) => {
                temporary = Some((candidate, file));
                break;
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
    }
    let Some((temporary, file)) = temporary else {
        return Err(io::Error::other("no name free for the new file"));
    };
    let result = (|| {
        let mut out = io::BufWriter::with_capacity(1 << 20, &file);
        content.write_to(&mut out, done, stop)?;
        out.flush()?;
        drop(out);
        if let Some(old) = &old {
            file.set_permissions(old.permissions())?;
        }
        file.sync_all()?;
        std::fs::rename(&temporary, &path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    result
}

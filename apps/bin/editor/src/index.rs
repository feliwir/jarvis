//! Where the lines start, worked out on a thread, as glogg does: the
//! text is read in large steps and its line breaks counted with `memchr`,
//! keeping a *mark* (an offset and how many lines come before it) every
//! 256 lines and every megabyte. That is a few megabytes of marks for a
//! file of hundreds of millions of lines, against glogg's every line
//! (which it then has to pack); between marks, a line is found by
//! counting again, which reads at most a megabyte.
//!
//! The window goes on while it counts, showing how far it got; what is
//! counted so far can already be used. An edit makes it out of date: it
//! is counted again (at once, if the text is small).

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use crate::document::{Content, Document};

/// A mark is kept at least this often, in lines...
const MARK_LINES: u64 = 256;
/// ...and in bytes.
const MARK_BYTES: u64 = 1 << 20;
/// What is read at a time.
const STEP: usize = 4 << 20;
/// Texts up to this size are counted at once, on the window's thread.
pub const AT_ONCE: u64 = 8 << 20;

/// Lines before an offset.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Mark {
    offset: u64,
    /// The line breaks before `offset`.
    line: u64,
}

#[derive(Default)]
struct Shared {
    marks: Mutex<Vec<Mark>>,
    /// How far it has counted.
    counted: AtomicU64,
    /// The line breaks in what it counted.
    breaks: AtomicU64,
    done: AtomicBool,
    stop: AtomicBool,
}

/// The lines of a version of the document.
pub struct Index {
    shared: Arc<Shared>,
    /// The document's version it counts.
    pub version: u64,
    pub len: u64,
}

impl Drop for Index {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
    }
}

impl Index {
    /// Counts `document`'s lines: at once if it is small, else on a
    /// thread.
    pub fn start(document: &Document) -> Self {
        let shared = Arc::new(Shared::default());
        let content = document.content();
        let len = content.len();
        if len <= AT_ONCE {
            count(&content, &shared);
        } else {
            let shared = shared.clone();
            std::thread::spawn(move || count(&content, &shared));
        }
        Index {
            shared,
            version: document.version,
            len,
        }
    }

    /// Whether it has counted the whole text.
    pub fn done(&self) -> bool {
        self.shared.done.load(Ordering::Acquire)
    }

    /// How far it has counted.
    pub fn counted(&self) -> u64 {
        self.shared.counted.load(Ordering::Acquire)
    }

    /// How many lines it has found so far (all, once done): line breaks,
    /// plus the one after the last.
    pub fn lines(&self) -> u64 {
        self.shared.breaks.load(Ordering::Acquire) + 1
    }

    /// The line `offset` is on, counting from 0, if counted that far.
    pub fn line_of(&self, document: &Document, offset: u64) -> Option<u64> {
        if offset > self.counted() && !self.done() {
            return None;
        }
        let mark = {
            let marks = self.shared.marks.lock().ok()?;
            let at = marks.partition_point(|m| m.offset <= offset);
            *marks.get(at.checked_sub(1)?)?
        };
        let mut line = mark.line;
        let mut at = mark.offset;
        let mut buffer = vec![0; 64 * 1024];
        while at < offset {
            let want = ((offset - at) as usize).min(buffer.len());
            let n = document.read(at, &mut buffer[..want]);
            if n == 0 {
                break;
            }
            line += memchr::memchr_iter(b'\n', &buffer[..n]).count() as u64;
            at += n as u64;
        }
        Some(line)
    }

    /// Where line `line` (from 0) starts, if counted that far: `Err`
    /// with the lines there are, if it is done and there are fewer.
    pub fn start_of(&self, document: &Document, line: u64) -> Result<u64, Option<u64>> {
        if line == 0 {
            return Ok(0);
        }
        let done = self.done();
        let breaks = self.shared.breaks.load(Ordering::Acquire);
        if line > breaks {
            return Err(done.then_some(breaks + 1));
        }
        // The last mark before the line's break, then count on to it.
        let mark = {
            let marks = self.shared.marks.lock().map_err(|_| None)?;
            let at = marks.partition_point(|m| m.line < line);
            marks
                .get(at.wrapping_sub(1))
                .copied()
                .unwrap_or(Mark { offset: 0, line: 0 })
        };
        let mut line_here = mark.line;
        let mut at = mark.offset;
        let mut buffer = vec![0; 64 * 1024];
        loop {
            let n = document.read(at, &mut buffer);
            if n == 0 {
                return Err(None);
            }
            for found in memchr::memchr_iter(b'\n', &buffer[..n]) {
                line_here += 1;
                if line_here == line {
                    return Ok(at + found as u64 + 1);
                }
            }
            at += n as u64;
        }
    }
}

/// Counts the lines of `content` into `shared`.
fn count(content: &Content, shared: &Shared) {
    let mut buffer = vec![0; STEP.min(content.len() as usize).max(1)];
    let mut offset = 0;
    let mut breaks = 0;
    let mut last = Mark { offset: 0, line: 0 };
    let mut marks = vec![last];
    while offset < content.len() {
        if shared.stop.load(Ordering::Relaxed) {
            return;
        }
        let n = match content.read(offset, &mut buffer) {
            Ok(0) => break,
            Ok(n) => n,
            // The file changed under it: what it counted stands (the
            // window tells of the trouble as it reads).
            Err(_) => break,
        };
        for found in memchr::memchr_iter(b'\n', &buffer[..n]) {
            breaks += 1;
            let start = offset + found as u64 + 1;
            // Megabytes without a mark: marks within, so that no count
            // between marks reads more than one.
            while start - last.offset > MARK_BYTES {
                last = Mark {
                    offset: last.offset + MARK_BYTES,
                    line: breaks - 1,
                };
                marks.push(last);
            }
            if breaks - last.line >= MARK_LINES {
                last = Mark {
                    offset: start,
                    line: breaks,
                };
                marks.push(last);
            }
        }
        offset += n as u64;
        while offset - last.offset > MARK_BYTES {
            last = Mark {
                offset: last.offset + MARK_BYTES,
                line: breaks,
            };
            marks.push(last);
        }
        if let Ok(mut shared_marks) = shared.marks.lock() {
            shared_marks.append(&mut marks);
        }
        shared.breaks.store(breaks, Ordering::Release);
        shared.counted.store(offset, Ordering::Release);
    }
    if let Ok(mut shared_marks) = shared.marks.lock() {
        shared_marks.append(&mut marks);
    }
    shared.done.store(true, Ordering::Release);
}

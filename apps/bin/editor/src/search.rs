//! Finding bytes, on a thread: through the whole text from a place,
//! round past the end to the start, in large steps.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use crate::document::Content;

/// What is read at a time.
const STEP: usize = 4 << 20;

#[derive(Default)]
struct Shared {
    stop: AtomicBool,
    /// How much it has looked through.
    looked: AtomicU64,
    /// Once done: where it found the bytes, if it did; or what went wrong.
    result: Mutex<Option<Result<Option<u64>, String>>>,
}

/// A search under way.
pub struct Search {
    shared: Arc<Shared>,
    pub needle: Vec<u8>,
    /// The document's version it looks through.
    pub version: u64,
    pub len: u64,
}

impl Drop for Search {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
    }
}

impl Search {
    /// Looks for `needle` in `content` from `from` on, then from the start.
    pub fn start(content: Content, version: u64, needle: Vec<u8>, from: u64) -> Self {
        let shared = Arc::new(Shared::default());
        let len = content.len();
        {
            let shared = shared.clone();
            let needle = needle.clone();
            std::thread::spawn(move || {
                let result = find(&content, &needle, from, &shared);
                if let Ok(mut slot) = shared.result.lock() {
                    *slot = Some(result);
                }
            });
        }
        Search {
            shared,
            needle,
            version,
            len,
        }
    }

    /// The result, once it is done.
    pub fn result(&self) -> Option<Result<Option<u64>, String>> {
        self.shared.result.lock().ok()?.clone()
    }

    /// How much of the text it has looked through, as a fraction.
    pub fn progress(&self) -> f64 {
        if self.len == 0 {
            return 1.0;
        }
        self.shared.looked.load(Ordering::Relaxed) as f64 / self.len as f64
    }
}

/// The first `needle` in `content` at or after `from`, else the first
/// before it.
fn find(
    content: &Content,
    needle: &[u8],
    from: u64,
    shared: &Shared,
) -> Result<Option<u64>, String> {
    let len = content.len();
    if needle.is_empty() || (needle.len() as u64) > len {
        return Ok(None);
    }
    let finder = memchr::memmem::Finder::new(needle);
    let from = from.min(len);
    // From `from` to the end, then from the start to where a match would
    // reach `from`.
    let ranges = [(from, len), (0, (from + needle.len() as u64 - 1).min(len))];
    let mut buffer = vec![0; STEP + needle.len()];
    let mut looked = 0;
    for (start, end) in ranges {
        let mut at = start;
        while at + needle.len() as u64 <= end {
            if shared.stop.load(Ordering::Relaxed) {
                return Ok(None);
            }
            // Each step overlaps the next by the needle's length less one,
            // so that no match is cut in two.
            let want = ((end - at) as usize).min(buffer.len());
            let n = content
                .read(at, &mut buffer[..want])
                .map_err(|e| e.to_string())?;
            if n < needle.len() {
                break;
            }
            if let Some(found) = finder.find(&buffer[..n]) {
                return Ok(Some(at + found as u64));
            }
            let advance = (n - (needle.len() - 1)) as u64;
            at += advance;
            looked += advance;
            shared.looked.store(looked, Ordering::Relaxed);
        }
    }
    Ok(None)
}

//! Drafts: changes to a file not saved yet, kept in the editor's own data
//! (`ui::keep::Drafts`) so that closing the window or the program ending
//! loses nothing (`docs/behaviour.md`, "Files other programs read").
//!
//! A draft of a file up to [`WHOLE`] holds all of its text, so it can be
//! brought back even if the file changed meanwhile. A larger one holds the
//! bytes typed and refers to the rest of the file as it was; it is tied
//! to the file's length and time of change, and cannot be brought back
//! once the file changed.

use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use crate::document::{Content, Document, Segment};

/// The largest text a draft holds whole.
pub const WHOLE: u64 = 32 << 20;

const MAGIC: &[u8] = b"jarvis-editor-draft 1\n";

/// The file a draft of an unnamed text is kept under.
pub fn unnamed() -> PathBuf {
    ui::keep::state_home().join("editor").join("unnamed")
}

/// A file's length and time of change, in nanoseconds; zeros for none.
pub fn identity(path: &Path) -> (u64, u64) {
    std::fs::metadata(path)
        .map(|m| {
            let changed = m
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_nanos() as u64);
            (m.len(), changed)
        })
        .unwrap_or((0, 0))
}

/// `document`, the text of `path` (none: unnamed), as a draft.
pub fn encode(document: &Document, path: Option<&Path>) -> io::Result<Vec<u8>> {
    let whole = path.is_none() || document.len() <= WHOLE;
    let (len, changed) = path.map_or((0, 0), identity);
    let mut out = MAGIC.to_vec();
    out.push(u8::from(whole));
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(&changed.to_le_bytes());
    for segment in document.segments(whole)? {
        match segment {
            Segment::File { start, len } => {
                out.push(b'F');
                out.extend_from_slice(&start.to_le_bytes());
                out.extend_from_slice(&len.to_le_bytes());
            }
            Segment::Bytes(bytes) => {
                out.push(b'B');
                out.extend_from_slice(&(bytes.len() as u64).to_le_bytes());
                out.extend_from_slice(&bytes);
            }
        }
    }
    Ok(out)
}

/// What a draft says.
#[derive(Debug, PartialEq, Eq)]
pub struct Draft {
    /// It holds all of the text.
    pub whole: bool,
    /// The file's length and time of change when it was kept.
    pub identity: (u64, u64),
    pub segments: Vec<Segment>,
}

pub fn decode(bytes: &[u8]) -> Option<Draft> {
    let mut rest = bytes.strip_prefix(MAGIC)?;
    let mut take = |n: usize| -> Option<&[u8]> {
        let (head, tail) = rest.split_at_checked(n)?;
        rest = tail;
        Some(head)
    };
    let number = |bytes: &[u8]| u64::from_le_bytes(bytes.try_into().expect("eight bytes"));
    let whole = take(1)?[0] == 1;
    let identity = (number(take(8)?), number(take(8)?));
    let mut segments = Vec::new();
    while let Some(tag) = take(1) {
        match tag[0] {
            b'F' => {
                let start = number(take(8)?);
                let len = number(take(8)?);
                segments.push(Segment::File { start, len });
            }
            b'B' => {
                let len = usize::try_from(number(take(8)?)).ok()?;
                segments.push(Segment::Bytes(take(len)?.to_vec()));
            }
            _ => return None,
        }
    }
    Some(Draft {
        whole,
        identity,
        segments,
    })
}

/// What became of a draft brought back.
#[derive(Debug, PartialEq, Eq)]
pub enum Back {
    /// The text with the draft; the file did not change meanwhile.
    Clean,
    /// The text with the draft; the file changed meanwhile.
    ChangedElsewhere,
}

/// The text of `path` (none: unnamed) as `draft` left it, or why it
/// cannot be brought back.
pub fn bring_back(draft: &Draft, path: Option<&Path>) -> Result<(Document, Back), String> {
    let now = path.map_or((0, 0), identity);
    let changed = now != draft.identity;
    if !draft.whole && changed {
        return Err(
            "The file changed since your unsaved changes were kept, and it is too \
                    large to keep them apart from it: they could not be brought back."
                .into(),
        );
    }
    let (file, len) = match (path, draft.whole) {
        (Some(path), false) => {
            let file = File::open(path).map_err(|e| e.to_string())?;
            (Some(file), now.0)
        }
        _ => (None, 0),
    };
    let content = Content::of_segments(file, len, &draft.segments).map_err(|e| e.to_string())?;
    let back = if changed && path.is_some() {
        Back::ChangedElsewhere
    } else {
        Back::Clean
    };
    Ok((Document::unsaved(content), back))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_draft_comes_back_whole_and_by_reference() {
        let folder = std::env::temp_dir().join(format!("editor-draft-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let path = folder.join("service.conf");
        std::fs::write(&path, b"port = 80\nname = web\n").unwrap();
        let mut document = Document::open(&path).unwrap();
        document.replace(7, 2, b"8080", false, 11);
        let text = |d: &Document| d.bytes(0, d.len() as usize);
        assert_eq!(text(&document), b"port = 8080\nname = web\n");

        // Whole: comes back the same, and knows when the file changed.
        let whole = decode(&encode(&document, Some(&path)).unwrap()).unwrap();
        assert!(whole.whole);
        let (back, how) = bring_back(&whole, Some(&path)).unwrap();
        assert_eq!((text(&back), how), (text(&document), Back::Clean));
        assert!(back.modified());

        // By reference (as for a large file): the typed bytes and the
        // file's stretches.
        let mut by_reference = whole;
        by_reference.whole = false;
        by_reference.segments = document.segments(false).unwrap();
        assert!(
            by_reference
                .segments
                .iter()
                .any(|s| matches!(s, Segment::File { .. }))
        );
        let (back, _) = bring_back(&by_reference, Some(&path)).unwrap();
        assert_eq!(text(&back), text(&document));

        // The file changed: a whole draft (kept before) still comes back,
        // and says so; one by reference cannot.
        let whole = decode(&encode(&document, Some(&path)).unwrap()).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(10));
        std::fs::write(&path, b"port = 443\n").unwrap();
        let (back, how) = bring_back(&whole, Some(&path)).unwrap();
        assert_eq!(
            (text(&back), how),
            (text(&document), Back::ChangedElsewhere)
        );
        assert!(bring_back(&by_reference, Some(&path)).is_err());
        assert_eq!(decode(b"not a draft"), None);
        std::fs::remove_dir_all(&folder).unwrap();
    }
}

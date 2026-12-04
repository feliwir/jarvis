//! What an archive holds, as text, without a window (`archives --list`):
//! for a terminal, and for the assistant, which runs it as a tool. It
//! only reads; nothing is written.

use std::path::Path;

use crate::format::{self, Format};
use crate::job::Progress;
use crate::listing::{self, Entry, Kind, Listing, size_text};

/// How many entries the text lists; the rest are counted. The assistant
/// reads it with a small model, so it is kept short.
pub const SHOWN: usize = 60;

/// Reads and prints what the archive at `path` holds; the exit code.
pub fn run(path: &Path) -> i32 {
    let listing =
        format::detect(path).and_then(|format| listing::read(path, format, &Progress::default()));
    match listing {
        Ok(listing) => {
            print!("{}", text(&crate::file_name(path), &listing));
            0
        }
        Err(error) => {
            eprintln!("archives: cannot read {}: {error}", path.display());
            1
        }
    }
}

/// The archive's kind, as the summary says it.
fn kind(format: Format) -> String {
    match format {
        Format::Single(compression) => format!("one file compressed with {}", compression.name()),
        format => format.name(),
    }
}

fn plural(count: usize, one: &str) -> String {
    format!("{count} {one}{}", if count == 1 { "" } else { "s" })
}

/// `photos.zip (zip, 12 files, 3.4 MB unpacked, 3.1 MB packed)`.
pub fn summary(name: &str, listing: &Listing) -> String {
    format!("{name} ({})", facts(listing))
}

/// What the archive is and holds: `zip, 12 files in 2 folders, 3.4 MB
/// unpacked, 3.1 MB packed`.
pub fn facts(listing: &Listing) -> String {
    let folders = listing.entries.len() - listing.files();
    let mut holds = plural(listing.files(), "file");
    if folders > 0 {
        holds.push_str(&format!(" in {}", plural(folders, "folder")));
    }
    format!(
        "{}, {holds}, {} unpacked, {} packed",
        kind(listing.format),
        size_text(listing.total_size()),
        size_text(listing.archive_size)
    )
}

/// The entries by path, so a folder comes before what is in it.
pub fn sorted(listing: &Listing) -> Vec<&Entry> {
    let mut entries: Vec<&Entry> = listing.entries.iter().collect();
    entries.sort_by(|a, b| a.path.cmp(&b.path));
    entries
}

/// What is said after an entry's path: its size, or what it is.
pub fn about(entry: &Entry) -> String {
    let mut text = match &entry.kind {
        Kind::File => size_text(entry.size),
        Kind::Folder => "folder".into(),
        Kind::Link(target) if !target.is_empty() => format!("link to {target}"),
        Kind::Link(_) => "link".into(),
        Kind::HardLink(target) => format!("same file as {target}"),
        Kind::Other => "device or pipe".into(),
    };
    if entry.encrypted {
        text.push_str(", needs a password");
    }
    text
}

/// The summary, then an entry a line (folders end in `/`), at most
/// `SHOWN` of them.
pub fn text(name: &str, listing: &Listing) -> String {
    let entries = sorted(listing);
    let mut out = format!("{}:\n", summary(name, listing));
    if entries.is_empty() {
        out.push_str("It is empty.\n");
    }
    for entry in entries.iter().take(SHOWN) {
        let slash = if entry.kind == Kind::Folder { "/" } else { "" };
        out.push_str(&format!("{}{slash}  ({})\n", entry.path, about(entry)));
    }
    if entries.len() > SHOWN {
        out.push_str(&format!(
            "… and {} more not listed\n",
            entries.len() - SHOWN
        ));
    }
    if listing.encrypted() {
        out.push_str("Some files are protected by a password.\n");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::format::Compression;

    fn entry(path: &str, kind: Kind, size: u64) -> Entry {
        Entry {
            path: path.into(),
            kind,
            size,
            packed: None,
            modified: None,
            mode: None,
            encrypted: false,
        }
    }

    #[test]
    fn the_text_says_what_is_inside() {
        let listing = Listing {
            format: Format::Tar(Compression::Gzip),
            entries: vec![
                entry("project/src/run.sh", Kind::File, 18),
                entry("project", Kind::Folder, 0),
                entry("project/README.md", Kind::File, 3_500_000),
                entry("project/src", Kind::Folder, 0),
                entry("project/src/readme", Kind::Link("../README.md".into()), 0),
            ],
            archive_size: 40_000,
        };
        let text = text("project.tar.gz", &listing);
        assert_eq!(
            text,
            "project.tar.gz (tar.gz, 3 files in 2 folders, 3.3 MB unpacked, 39 KB packed):\n\
             project/  (folder)\n\
             project/README.md  (3.3 MB)\n\
             project/src/  (folder)\n\
             project/src/readme  (link to ../README.md)\n\
             project/src/run.sh  (18 B)\n"
        );
    }

    #[test]
    fn long_listings_are_cut_short() {
        let mut entries: Vec<Entry> = (0..75)
            .map(|i| entry(&format!("photo-{i:03}.jpg"), Kind::File, 1024))
            .collect();
        entries[3].encrypted = true;
        let listing = Listing {
            format: Format::Zip,
            entries,
            archive_size: 70_000,
        };
        let text = text("photos.zip", &listing);
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(
            lines[0],
            "photos.zip (zip, 75 files, 75 KB unpacked, 68 KB packed):"
        );
        assert_eq!(lines[1], "photo-000.jpg  (1.0 KB)");
        assert_eq!(lines[4], "photo-003.jpg  (1.0 KB, needs a password)");
        assert_eq!(lines.len(), 1 + SHOWN + 2);
        assert_eq!(lines[SHOWN + 1], "… and 15 more not listed");
        assert!(text.ends_with("Some files are protected by a password.\n"));
    }

    #[test]
    fn single_and_empty() {
        let listing = Listing {
            format: Format::Single(Compression::Xz),
            entries: Vec::new(),
            archive_size: 0,
        };
        assert_eq!(
            text("notes.txt.xz", &listing),
            "notes.txt.xz (one file compressed with xz, 0 files, 0 B unpacked, 0 B packed):\nIt is empty.\n"
        );
    }
}

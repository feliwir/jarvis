//! Folders and search results as text, without a window (`files
//! --list`): for a terminal, and for the assistant, which runs it as a
//! tool. It reads it into a small context, so only the first
//! [`SHOWN_MOST`] are printed.

use std::path::Path;

use crate::listing::{self, Entry, Found};

/// Most files and folders printed.
pub const SHOWN_MOST: usize = 50;

/// Prints what is in `folder`, or what `search` finds under it; the exit
/// code.
pub fn run(folder: &Path, search: Option<&str>) -> i32 {
    // Said once, here: a search skips folders it cannot read.
    if let Err(problem) = std::fs::read_dir(folder) {
        eprintln!("files: cannot read {}: {problem}", folder.display());
        return 1;
    }
    match search.map(str::trim).filter(|text| !text.is_empty()) {
        Some(text) => print!(
            "{}",
            found_text(folder, text, &listing::search(folder, text, false))
        ),
        None => match listing::list(folder) {
            Ok(entries) => print!("{}", folder_text(folder, &entries)),
            Err(problem) => {
                eprintln!("files: cannot read {}: {problem}", folder.display());
                return 1;
            }
        },
    }
    0
}

/// What a search under `root` for `text` found.
pub fn found_text(root: &Path, text: &str, found: &Found) -> String {
    let root = root.display();
    let count = found.entries.len();
    let stopped = if found.unfinished {
        format!(
            " (the search stopped after {} seconds; there may be more)",
            listing::SEARCH_TIME.as_secs()
        )
    } else {
        String::new()
    };
    if count == 0 {
        return format!("Nothing below {root} is called \"{text}\"{stopped}.\n");
    }
    let many = if found.more {
        format!("more than {count}")
    } else {
        count.to_string()
    };
    let mut out = format!("Found {many} below {root} for \"{text}\"{stopped}:\n");
    lines(&mut out, found.entries.iter(), found.more);
    out
}

/// What is in the folder `root` (without hidden files, as the window).
pub fn folder_text(root: &Path, entries: &[Entry]) -> String {
    let shown: Vec<&Entry> = entries.iter().filter(|e| !e.hidden()).collect();
    let hidden = entries.len() - shown.len();
    let hidden = if hidden > 0 {
        format!(" and {hidden} hidden")
    } else {
        String::new()
    };
    let root = root.display();
    if shown.is_empty() {
        return format!("{root} holds no files or folders{hidden}.\n");
    }
    let mut out = format!("{root} holds {}{hidden}:\n", shown.len());
    lines(&mut out, shown.into_iter(), false);
    out
}

/// A line for each of the first [`SHOWN_MOST`], and how many are not
/// printed (or, with `more`, that there are others not even counted).
fn lines<'a>(out: &mut String, entries: impl ExactSizeIterator<Item = &'a Entry>, more: bool) {
    let count = entries.len();
    for entry in entries.take(SHOWN_MOST) {
        out.push_str(&line(entry));
        out.push('\n');
    }
    let left = count.saturating_sub(SHOWN_MOST);
    if more {
        out.push_str(&format!("…and {left} more, and others not counted.\n"));
    } else if left > 0 {
        out.push_str(&format!("…and {left} more.\n"));
    }
}

/// `/home/user/report.txt (12 KB)`, or `/home/user/reports/ (folder)`.
fn line(entry: &Entry) -> String {
    let path = entry.path.display();
    if entry.folder {
        format!("{path}/ (folder)")
    } else {
        format!("{path} ({})", listing::size_text(entry.size))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn entry(path: &str, folder: bool, size: u64) -> Entry {
        let path = PathBuf::from(path);
        Entry {
            name: path.file_name().unwrap().to_string_lossy().into_owned(),
            path,
            folder,
            link: false,
            size,
            modified: None,
            mode: 0o644,
        }
    }

    #[test]
    fn what_a_search_found() {
        let root = Path::new("/home/user");
        let found = Found {
            entries: vec![
                entry("/home/user/reports", true, 4096),
                entry("/home/user/report.txt", false, 12 * 1024),
            ],
            ..Found::default()
        };
        assert_eq!(
            found_text(root, "report", &found),
            "Found 2 below /home/user for \"report\":\n\
             /home/user/reports/ (folder)\n\
             /home/user/report.txt (12 KB)\n"
        );
        assert_eq!(
            found_text(root, "nope", &Found::default()),
            "Nothing below /home/user is called \"nope\".\n"
        );
        let unfinished = Found {
            unfinished: true,
            ..Found::default()
        };
        assert!(found_text(root, "x", &unfinished).contains("stopped after 10 seconds"));
    }

    #[test]
    fn many_are_cut_short() {
        let root = Path::new("/");
        let entries: Vec<_> = (0..80)
            .map(|i| entry(&format!("/f{i:02}"), false, 10))
            .collect();
        let mut found = Found {
            entries,
            ..Found::default()
        };
        let text = found_text(root, "f", &found);
        assert_eq!(text.lines().count(), 1 + SHOWN_MOST + 1);
        assert!(text.starts_with("Found 80 below / for \"f\":\n/f00 (10 B)\n"));
        assert!(text.ends_with("/f49 (10 B)\n…and 30 more.\n"));
        found.more = true;
        let text = found_text(root, "f", &found);
        assert!(text.starts_with("Found more than 80 below"));
        assert!(text.ends_with("…and 30 more, and others not counted.\n"));
    }

    #[test]
    fn a_folder() {
        let entries = [
            entry("/home/user/Documents", true, 0),
            entry("/home/user/.profile", false, 100),
            entry("/home/user/notes.md", false, 1536),
        ];
        assert_eq!(
            folder_text(Path::new("/home/user"), &entries),
            "/home/user holds 2 and 1 hidden:\n\
             /home/user/Documents/ (folder)\n\
             /home/user/notes.md (1.5 KB)\n"
        );
        assert_eq!(
            folder_text(Path::new("/empty"), &[]),
            "/empty holds no files or folders.\n"
        );
    }

    #[test]
    fn an_unreadable_folder_fails() {
        assert_eq!(run(Path::new("/no/such/folder"), Some("x")), 1);
    }
}

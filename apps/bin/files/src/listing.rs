//! Reading folders, searching them, and describing what is in them.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

/// Most results a search collects.
pub const SEARCH_MOST: usize = 500;

/// Longest a search looks: searching the whole computer would take
/// long, and the window waits for it (as does the assistant, which gives
/// the program 30 seconds).
pub const SEARCH_TIME: Duration = Duration::from_secs(10);

/// What a search found.
#[derive(Clone, Debug, Default)]
pub struct Found {
    /// Folders first, then by name.
    pub entries: Vec<Entry>,
    /// It stopped at [`SEARCH_MOST`]: there are more.
    pub more: bool,
    /// It stopped after [`SEARCH_TIME`]: there may be more.
    pub unfinished: bool,
}

/// A file or folder.
#[derive(Clone, Debug)]
pub struct Entry {
    pub name: String,
    pub path: PathBuf,
    pub folder: bool,
    pub link: bool,
    pub size: u64,
    pub modified: Option<SystemTime>,
    pub mode: u32,
}

impl Entry {
    pub fn read(path: &Path) -> Option<Self> {
        use std::os::unix::fs::PermissionsExt;
        let link = std::fs::symlink_metadata(path)
            .ok()?
            .file_type()
            .is_symlink();
        // Links are shown as what they lead to.
        let metadata = std::fs::metadata(path)
            .or_else(|_| std::fs::symlink_metadata(path))
            .ok()?;
        Some(Entry {
            name: path.file_name().map_or_else(
                || path.display().to_string(),
                |n| n.to_string_lossy().into_owned(),
            ),
            path: path.to_path_buf(),
            folder: metadata.is_dir(),
            link,
            size: metadata.len(),
            modified: metadata.modified().ok(),
            mode: metadata.permissions().mode(),
        })
    }

    pub fn hidden(&self) -> bool {
        self.name.starts_with('.')
    }

    pub fn kind(&self) -> &'static str {
        let executable = self.mode & 0o111 != 0;
        match (self.folder, self.link) {
            (true, true) => "Link to a folder",
            (true, false) => "Folder",
            (false, true) => "Link",
            (false, false) if executable => "Program",
            (false, false) => "File",
        }
    }
}

/// Folders first, then by name, ignoring case; search results with the
/// same name by where they are.
fn order(a: &Entry, b: &Entry) -> std::cmp::Ordering {
    b.folder
        .cmp(&a.folder)
        .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        .then_with(|| a.path.cmp(&b.path))
}

/// What is in `folder`.
pub fn list(folder: &Path) -> Result<Vec<Entry>, String> {
    let entries = std::fs::read_dir(folder).map_err(|e| e.to_string())?;
    let mut list: Vec<Entry> = entries
        .flatten()
        .filter_map(|entry| Entry::read(&entry.path()))
        .collect();
    list.sort_by(order);
    Ok(list)
}

/// Files and folders under `root` whose names contain `text` (ignoring
/// case), at most [`SEARCH_MOST`] and for at most [`SEARCH_TIME`].
/// Links are not followed, so a search ends.
pub fn search(root: &Path, text: &str, hidden: bool) -> Found {
    let wanted = text.to_lowercase();
    let deadline = Instant::now() + SEARCH_TIME;
    let mut found = Found::default();
    let mut folders = vec![root.to_path_buf()];
    'search: while let Some(folder) = folders.pop() {
        if Instant::now() > deadline {
            found.unfinished = true;
            break;
        }
        let Ok(entries) = std::fs::read_dir(&folder) else {
            continue;
        };
        let mut names: Vec<_> = entries.flatten().collect();
        names.sort_by_key(|e| e.file_name());
        for entry in names {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !hidden && name.starts_with('.') {
                continue;
            }
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if name.to_lowercase().contains(&wanted)
                && let Some(found_entry) = Entry::read(&entry.path())
            {
                if found.entries.len() == SEARCH_MOST {
                    found.more = true;
                    break 'search;
                }
                found.entries.push(found_entry);
            }
            if kind.is_dir() && !kind.is_symlink() {
                folders.push(entry.path());
            }
        }
    }
    found.entries.sort_by(order);
    found
}

/// A size as people read it: `512 B`, `1.5 KB`, `3.2 GB`.
pub fn size_text(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else if value < 10.0 {
        format!("{value:.1} {}", UNITS[unit])
    } else {
        format!("{value:.0} {}", UNITS[unit])
    }
}

/// A time as `3 Dec 2026 15:42`, in the local zone.
pub fn time_text(time: SystemTime) -> String {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let seconds = time
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs()) as libc::time_t;
    // SAFETY: `localtime_r` fills `tm`, plain data.
    let tm = unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&seconds, &mut tm);
        tm
    };
    format!(
        "{} {} {} {:02}:{:02}",
        tm.tm_mday,
        MONTHS[tm.tm_mon.rem_euclid(12) as usize],
        tm.tm_year + 1900,
        tm.tm_hour,
        tm.tm_min
    )
}

/// `rwxr-xr-x`.
pub fn mode_text(mode: u32) -> String {
    let mut text = String::new();
    for shift in [6, 3, 0] {
        let bits = mode >> shift;
        text.push(if bits & 4 != 0 { 'r' } else { '-' });
        text.push(if bits & 2 != 0 { 'w' } else { '-' });
        text.push(if bits & 1 != 0 { 'x' } else { '-' });
    }
    text
}

/// The start of a file, if it is text: at most `lines` lines.
pub fn preview(path: &Path, lines: usize) -> Option<String> {
    use std::io::Read;
    let mut start = vec![0u8; 4096];
    let mut file = std::fs::File::open(path).ok()?;
    let n = file.read(&mut start).ok()?;
    start.truncate(n);
    if start.contains(&0) {
        return None;
    }
    // A character cut at the end is fine; anything else is not text.
    let text = match std::str::from_utf8(&start) {
        Ok(text) => text,
        Err(error) if error.error_len().is_none() => {
            std::str::from_utf8(&start[..error.valid_up_to()]).ok()?
        }
        Err(_) => return None,
    };
    Some(
        text.lines()
            .take(lines)
            .map(|line| line.chars().take(200).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_and_modes() {
        assert_eq!(size_text(512), "512 B");
        assert_eq!(size_text(1536), "1.5 KB");
        assert_eq!(size_text(3 << 30), "3.0 GB");
        assert_eq!(size_text(200 << 20), "200 MB");
        assert_eq!(mode_text(0o755), "rwxr-xr-x");
        assert_eq!(mode_text(0o640), "rw-r-----");
    }

    #[test]
    fn listing_and_searching() {
        let root = std::env::temp_dir().join(format!("files-test-{}", std::process::id()));
        std::fs::create_dir_all(root.join("Notes/deep")).unwrap();
        std::fs::write(root.join("b.txt"), "hello\nworld\n").unwrap();
        std::fs::write(root.join("A.bin"), [0u8, 1, 2]).unwrap();
        std::fs::write(root.join("Notes/deep/note-b.md"), "x").unwrap();
        std::fs::write(root.join(".hidden-b"), "x").unwrap();
        let names: Vec<_> = list(&root).unwrap().into_iter().map(|e| e.name).collect();
        assert_eq!(names, ["Notes", ".hidden-b", "A.bin", "b.txt"]);
        let found = search(&root, "B", false);
        assert!(!found.more && !found.unfinished);
        let found: Vec<_> = found.entries.into_iter().map(|e| e.name).collect();
        assert_eq!(found, ["A.bin", "b.txt", "note-b.md"]);
        assert_eq!(preview(&root.join("b.txt"), 1).as_deref(), Some("hello"));
        assert_eq!(preview(&root.join("A.bin"), 5), None);
        std::fs::remove_dir_all(&root).unwrap();
    }
}

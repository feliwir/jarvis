//! Keeping the user's work, as the behaviour guide has it
//! (`docs/behaviour.md`, "Keeping work" and "Coming back"):
//!
//! - **State**: what a program needs to come back as it was left (the
//!   folder shown, the document open, the scroll), in the program's own
//!   file under `$XDG_STATE_HOME`. The toolkit writes it as it changes
//!   (see [`App::kept`](crate::App::kept)).
//! - **Safe writing**: a file is replaced in one step, never half written,
//!   keeping its owner and permissions.
//! - **Drafts**: changes to a file other programs read, kept in the
//!   program's own data until the user saves.
//! - **Versions**: earlier contents of a file, to look at and bring back.
//!
//! Everything here is plain files, written safely, so it survives the
//! program being ended at any moment.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// The running program's name: its file's name, as `files` or `editor`.
pub fn program() -> String {
    std::env::args_os()
        .next()
        .map(PathBuf::from)
        .and_then(|path| path.file_stem().map(|s| s.to_string_lossy().into_owned()))
        .unwrap_or_else(|| "program".into())
}

/// The user's home, or `/` where there is none.
fn home() -> PathBuf {
    std::env::var_os("HOME").map_or_else(|| PathBuf::from("/"), PathBuf::from)
}

/// `$name` if set, else `fallback` under the home.
fn base(name: &str, fallback: &str) -> PathBuf {
    std::env::var_os(name)
        .filter(|value| !value.is_empty())
        .map_or_else(|| home().join(fallback), PathBuf::from)
}

/// Where programs keep their state: `$XDG_STATE_HOME`, else
/// `~/.local/state`.
pub fn state_home() -> PathBuf {
    base("XDG_STATE_HOME", ".local/state")
}

/// Where data that is the user's lives: `$XDG_DATA_HOME`, else
/// `~/.local/share`.
pub fn data_home() -> PathBuf {
    base("XDG_DATA_HOME", ".local/share")
}

/// The file `program`'s state is kept in.
pub fn state_file(program: &str) -> PathBuf {
    state_home().join(program).join("state")
}

/// What `program` kept last time, if anything.
pub fn read_state(program: &str) -> Option<String> {
    fs::read_to_string(state_file(program)).ok()
}

/// Keeps `text` as `program`'s state.
pub fn write_state(program: &str, text: &str) -> io::Result<()> {
    write_safely(&state_file(program), text.as_bytes())
}

/// Replaces `path`'s contents with `bytes` in one step: written beside
/// it, flushed to the disk, then renamed over it. A crash, a full disk or
/// the program ending leaves either the old contents or the new, whole.
/// An existing file keeps its permissions (and, where the program may,
/// its owner); folders on the way are made.
pub fn write_safely(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let folder = path.parent().filter(|p| !p.as_os_str().is_empty());
    if let Some(folder) = folder {
        fs::create_dir_all(folder)?;
    }
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "no file name"))?;
    let mut part = name.to_os_string();
    part.push(format!(".{}.part", std::process::id()));
    let part = path.with_file_name(part);
    let old = fs::metadata(path).ok();
    let written = (|| {
        let mut file = fs::File::create(&part)?;
        file.write_all(bytes)?;
        if let Some(old) = &old {
            file.set_permissions(old.permissions())?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                // Only root may give a file away; otherwise it stays the
                // writer's, as a new file would be.
                let _ = std::os::unix::fs::fchown(&file, Some(old.uid()), Some(old.gid()));
            }
        }
        file.sync_all()?;
        fs::rename(&part, path)
    })();
    if written.is_err() {
        let _ = fs::remove_file(&part);
    }
    written
}

/// A short, stable name for `path`, to file things about it under: the
/// FNV-1a hash of its bytes, in hex.
fn key(path: &Path) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in path.as_os_str().as_encoded_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{hash:016x}")
}

/// The full path of `path`, as far as it can be found, so the same file
/// has one key wherever it was opened from.
fn absolute(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| {
        if path.is_absolute() {
            path.to_path_buf()
        } else {
            std::env::current_dir()
                .map(|dir| dir.join(path))
                .unwrap_or_else(|_| path.to_path_buf())
        }
    })
}

// ---- drafts ----

/// Unsaved changes to files other programs read, kept in `program`'s own
/// data (never beside the file, where another program would find them).
pub struct Drafts {
    folder: PathBuf,
}

impl Drafts {
    pub fn of(program: &str) -> Self {
        Self {
            folder: state_home().join(program).join("drafts"),
        }
    }

    fn file(&self, path: &Path) -> PathBuf {
        self.folder.join(key(&absolute(path)))
    }

    /// Keeps `bytes` as the draft of `path`.
    pub fn keep(&self, path: &Path, bytes: &[u8]) -> io::Result<()> {
        write_safely(&self.file(path), bytes)
    }

    /// The draft of `path`, if there is one.
    pub fn get(&self, path: &Path) -> Option<Vec<u8>> {
        fs::read(self.file(path)).ok()
    }

    /// Lets the draft of `path` go: it was saved, or discarded.
    pub fn clear(&self, path: &Path) {
        let _ = fs::remove_file(self.file(path));
    }
}

// ---- versions ----

/// One kept version of a file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Version {
    /// When it was kept.
    pub at: SystemTime,
    /// Where its contents are.
    pub file: PathBuf,
}

impl Version {
    pub fn read(&self) -> io::Result<Vec<u8>> {
        fs::read(&self.file)
    }
}

/// Earlier contents of the user's files, under
/// `$XDG_DATA_HOME/versions/<key>/`, each a file named by the time it
/// was kept, in milliseconds. A `path` file beside them says whose they
/// are.
pub struct Versions {
    folder: PathBuf,
}

/// How often a version is kept at most while a file is worked on.
pub const VERSION_EVERY: Duration = Duration::from_secs(10 * 60);
/// After this, versions thin out to one a day.
pub const VERSIONS_IN_FULL: Duration = Duration::from_secs(30 * 24 * 3600);

impl Versions {
    pub fn new() -> Self {
        Self::under(data_home().join("versions"))
    }

    /// Versions kept under `folder` (tests use their own).
    pub fn under(folder: PathBuf) -> Self {
        Self { folder }
    }

    fn folder_of(&self, path: &Path) -> PathBuf {
        self.folder.join(key(&absolute(path)))
    }

    /// The versions of `path`, newest first.
    pub fn of(&self, path: &Path) -> Vec<Version> {
        let mut found: Vec<Version> = fs::read_dir(self.folder_of(path))
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|entry| {
                let millis: u64 = entry.file_name().to_str()?.parse().ok()?;
                Some(Version {
                    at: UNIX_EPOCH + Duration::from_millis(millis),
                    file: entry.path(),
                })
            })
            .collect();
        found.sort_by_key(|version| std::cmp::Reverse(version.at));
        found
    }

    /// Keeps `bytes` as a version of `path` made at `at`, unless the
    /// newest version is the same; then thins the old ones out.
    pub fn keep_at(&self, path: &Path, bytes: &[u8], at: SystemTime) -> io::Result<()> {
        let existing = self.of(path);
        if let Some(newest) = existing.first()
            && newest.read().is_ok_and(|kept| kept == bytes)
        {
            return Ok(());
        }
        let folder = self.folder_of(path);
        fs::create_dir_all(&folder)?;
        let whose = folder.join("path");
        if !whose.exists() {
            let _ = write_safely(&whose, absolute(path).as_os_str().as_encoded_bytes());
        }
        let millis = at
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        write_safely(&folder.join(millis.to_string()), bytes)?;
        self.thin(path, at);
        Ok(())
    }

    /// Keeps `bytes` as a version of `path` now.
    pub fn keep(&self, path: &Path, bytes: &[u8]) -> io::Result<()> {
        self.keep_at(path, bytes, SystemTime::now())
    }

    /// Keeps `bytes` as a version if the newest is older than
    /// [`VERSION_EVERY`] (or there is none): for work in progress.
    pub fn keep_now_and_then(&self, path: &Path, bytes: &[u8]) -> io::Result<()> {
        let due = self.of(path).first().is_none_or(|newest| {
            newest
                .at
                .elapsed()
                .is_ok_and(|since| since >= VERSION_EVERY)
        });
        if due {
            self.keep(path, bytes)?;
        }
        Ok(())
    }

    /// Versions older than [`VERSIONS_IN_FULL`] thin out to the newest
    /// of each day.
    fn thin(&self, path: &Path, now: SystemTime) {
        let mut days_seen = std::collections::HashSet::new();
        for version in self.of(path) {
            let age = now.duration_since(version.at).unwrap_or_default();
            if age < VERSIONS_IN_FULL {
                continue;
            }
            let day = version
                .at
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs()
                / 86_400;
            // Newest first: the first of a day stays.
            if !days_seen.insert(day) {
                let _ = fs::remove_file(&version.file);
            }
        }
    }
}

impl Default for Versions {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let folder = std::env::temp_dir().join(format!("ui-keep-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(&folder).unwrap();
        folder
    }

    #[test]
    fn a_file_is_replaced_whole_and_keeps_its_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let folder = scratch("write");
        let file = folder.join("deep/config.toml");
        write_safely(&file, b"one").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
        write_safely(&file, b"two").unwrap();
        assert_eq!(fs::read(&file).unwrap(), b"two");
        let mode = fs::metadata(&file).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        // Nothing left beside it.
        assert_eq!(fs::read_dir(file.parent().unwrap()).unwrap().count(), 1);
        fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn versions_are_kept_newest_first_and_thin_out() {
        let folder = scratch("versions");
        let versions = Versions::under(folder.join("store"));
        let file = folder.join("notes.txt");
        let day = Duration::from_secs(86_400);
        let now = SystemTime::now();
        // Three versions on one old day, one a week ago, one now.
        let old = now - 40 * day;
        versions.keep_at(&file, b"a", old).unwrap();
        versions
            .keep_at(&file, b"b", old + Duration::from_secs(60))
            .unwrap();
        versions
            .keep_at(&file, b"c", old + Duration::from_secs(120))
            .unwrap();
        versions.keep_at(&file, b"d", now - 7 * day).unwrap();
        // The same as the newest: not kept again.
        versions.keep_at(&file, b"d", now - 6 * day).unwrap();
        versions.keep_at(&file, b"e", now).unwrap();
        let kept: Vec<Vec<u8>> = versions
            .of(&file)
            .iter()
            .map(|v| v.read().unwrap())
            .collect();
        assert_eq!(kept, [b"e".to_vec(), b"d".to_vec(), b"c".to_vec()]);
        fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn a_draft_is_kept_apart_and_let_go() {
        let folder = scratch("drafts");
        let drafts = Drafts {
            folder: folder.join("drafts"),
        };
        let file = folder.join("service.conf");
        assert_eq!(drafts.get(&file), None);
        drafts.keep(&file, b"port = 8").unwrap();
        assert_eq!(drafts.get(&file).as_deref(), Some(&b"port = 8"[..]));
        assert!(!file.exists(), "the file itself is untouched");
        drafts.clear(&file);
        assert_eq!(drafts.get(&file), None);
        fs::remove_dir_all(&folder).unwrap();
    }
}

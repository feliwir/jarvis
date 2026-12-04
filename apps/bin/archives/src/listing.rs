//! What an archive holds, and its folders as a tree to browse.
//!
//! Zip and 7z archives list their entries at their end, so listing them
//! reads only that; a tar archive is a stream, so listing one reads it
//! through (decompressing it), and so does a single compressed file, to
//! learn its size.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, BufReader, Read};
use std::path::Path;
use std::time::{Duration, SystemTime};

use crate::format::{self, Format, damaged, stem};
use crate::job::{Counted, Progress};

/// What an entry is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Kind {
    File,
    Folder,
    /// A symbolic link, to this (empty if not known before extracting).
    Link(String),
    /// A second name for a file earlier in the archive (tar).
    HardLink(String),
    /// A device, a pipe: never extracted.
    Other,
}

/// One entry of an archive.
#[derive(Clone, Debug)]
pub struct Entry {
    /// Its path inside, with `/` between folders and none at the end.
    pub path: String,
    pub kind: Kind,
    pub size: u64,
    /// What it takes in the archive, where the archive says.
    pub packed: Option<u64>,
    pub modified: Option<SystemTime>,
    /// Unix permissions, where the archive keeps them.
    pub mode: Option<u32>,
    /// Encrypted: cannot be read without its password.
    pub encrypted: bool,
}

impl Entry {
    /// Whether this is `path`, or inside the folder `path`.
    pub fn is_in(&self, path: &str) -> bool {
        path.is_empty()
            || self.path == path
            || (self.path.len() > path.len()
                && self.path.starts_with(path)
                && self.path.as_bytes()[path.len()] == b'/')
    }
}

/// An archive's entries and what they add up to.
#[derive(Clone, Debug)]
pub struct Listing {
    pub format: Format,
    pub entries: Vec<Entry>,
    /// The archive file's own size.
    pub archive_size: u64,
}

impl Listing {
    pub fn files(&self) -> usize {
        self.entries
            .iter()
            .filter(|e| e.kind != Kind::Folder)
            .count()
    }

    pub fn total_size(&self) -> u64 {
        self.entries.iter().map(|e| e.size).sum()
    }

    pub fn encrypted(&self) -> bool {
        self.entries.iter().any(|e| e.encrypted)
    }

    /// What is directly in the folder `folder` ("" for the top): entries,
    /// and folders that only appear in their entries' paths. Folders
    /// first, then by name.
    pub fn children(&self, folder: &str) -> Vec<Child> {
        let mut children: BTreeMap<(bool, String), Child> = BTreeMap::new();
        for entry in &self.entries {
            if entry.path == folder || !entry.is_in(folder) {
                continue;
            }
            let rest = if folder.is_empty() {
                &entry.path[..]
            } else {
                &entry.path[folder.len() + 1..]
            };
            let (name, deeper) = match rest.split_once('/') {
                Some((name, _)) => (name, true),
                None => (rest, false),
            };
            let is_folder = deeper || entry.kind == Kind::Folder;
            let path = if folder.is_empty() {
                name.to_string()
            } else {
                format!("{folder}/{name}")
            };
            let child = children
                .entry((!is_folder, name.to_lowercase()))
                .or_insert_with(|| Child {
                    name: name.to_string(),
                    path,
                    folder: is_folder,
                    kind: Kind::Folder,
                    size: 0,
                    packed: Some(0),
                    modified: None,
                    items: 0,
                });
            if deeper {
                child.items += 1;
            }
            child.size += entry.size;
            child.packed = match (child.packed, entry.packed) {
                (Some(a), Some(b)) => Some(a + b),
                _ if entry.kind == Kind::Folder => child.packed,
                _ => None,
            };
            if !deeper {
                child.kind = entry.kind.clone();
                child.modified = entry.modified;
            }
        }
        children.into_values().collect()
    }
}

/// A row of a folder.
#[derive(Clone, Debug)]
pub struct Child {
    pub name: String,
    pub path: String,
    pub folder: bool,
    pub kind: Kind,
    /// A folder's: all that is inside it.
    pub size: u64,
    pub packed: Option<u64>,
    pub modified: Option<SystemTime>,
    /// A folder's entries below it.
    pub items: usize,
}

/// An entry's path as listed: `/` between folders, none at the start or
/// the end, no `./`. Whether it is safe to extract is decided then.
pub fn tidy(path: &str) -> String {
    let path = path.replace('\\', "/");
    let mut path = path.trim_end_matches('/');
    while let Some(rest) = path.strip_prefix("./") {
        path = rest;
    }
    path.to_string()
}

/// Reads what the archive at `path` holds.
pub fn read(path: &Path, format: Format, progress: &Progress) -> Result<Listing, String> {
    let metadata = std::fs::metadata(path).map_err(|e| e.to_string())?;
    let archive_size = metadata.len();
    let entries = match format {
        Format::Zip => read_zip(path)?,
        Format::SevenZip => read_7z(path)?,
        Format::Tar(compression) => {
            progress
                .total
                .store(archive_size, std::sync::atomic::Ordering::Relaxed);
            let file = BufReader::new(File::open(path).map_err(|e| e.to_string())?);
            let stream = format::decompress(
                Counted {
                    inner: file,
                    progress,
                },
                compression,
            )
            .map_err(|e| e.to_string())?;
            read_tar(stream, progress).map_err(|e| failed(e, progress))?
        }
        Format::Single(compression) => {
            progress
                .total
                .store(archive_size, std::sync::atomic::Ordering::Relaxed);
            let file = BufReader::new(File::open(path).map_err(|e| e.to_string())?);
            let mut stream = format::decompress(
                Counted {
                    inner: file,
                    progress,
                },
                compression,
            )
            .map_err(|e| e.to_string())?;
            let size = io::copy(&mut stream, &mut io::sink()).map_err(|e| failed(e, progress))?;
            let name = path
                .file_name()
                .map(|n| stem(&n.to_string_lossy()).to_string())
                .unwrap_or_else(|| "file".into());
            use std::os::unix::fs::PermissionsExt;
            vec![Entry {
                path: name,
                kind: Kind::File,
                size,
                packed: Some(archive_size),
                modified: metadata.modified().ok(),
                mode: Some(metadata.permissions().mode() & 0o7777),
                encrypted: false,
            }]
        }
    };
    Ok(Listing {
        format,
        entries,
        archive_size,
    })
}

/// An error's text; "stopped" if the work was asked to stop.
pub fn failed(error: impl ToString, progress: &Progress) -> String {
    if progress.cancelled() {
        crate::job::CANCELLED.into()
    } else {
        damaged(error.to_string())
    }
}

fn read_zip(path: &Path) -> Result<Vec<Entry>, String> {
    let file = BufReader::new(File::open(path).map_err(|e| e.to_string())?);
    let archive = zip::ZipArchive::new(file).map_err(zip_error)?;
    let mut entries = Vec::new();
    for index in 0..archive.len() {
        let entry = archive.by_index_data(index).map_err(zip_error)?;
        let name = entry
            .name()
            .map(|n| n.into_owned())
            .unwrap_or_else(|_| String::from_utf8_lossy(entry.name_raw()).into_owned());
        let kind = if entry.is_dir() {
            Kind::Folder
        } else if entry.is_symlink() {
            Kind::Link(String::new())
        } else {
            Kind::File
        };
        entries.push(Entry {
            path: tidy(&name),
            kind,
            size: entry.size(),
            packed: Some(entry.compressed_size()),
            modified: entry.last_modified().and_then(from_zip_time),
            mode: entry.unix_mode().map(|m| m & 0o7777),
            encrypted: entry.encrypted(),
        });
    }
    entries.retain(|e| !e.path.is_empty());
    Ok(entries)
}

pub fn zip_error(error: zip::result::ZipError) -> String {
    use zip::result::ZipError;
    match error {
        ZipError::InvalidPassword | ZipError::UnsupportedArchive(ZipError::PASSWORD_REQUIRED) => {
            "it is protected by a password, which this program cannot open".into()
        }
        ZipError::CompressionMethodNotSupported(method) => {
            format!("it is compressed in a way this program cannot read (method {method})")
        }
        ZipError::InvalidArchive(why) => format!("the zip archive is damaged: {why}"),
        ZipError::Io(error) => damaged(error.to_string()),
        other => other.to_string(),
    }
}

fn read_7z(path: &Path) -> Result<Vec<Entry>, String> {
    let mut file = BufReader::new(File::open(path).map_err(|e| e.to_string())?);
    let archive = sevenz_rust2::Archive::read(&mut file, &sevenz_rust2::Password::empty())
        .map_err(sevenz_error)?;
    let mut entries = Vec::new();
    for entry in &archive.files {
        if entry.is_anti_item {
            continue;
        }
        let mode = sevenz_mode(entry);
        let kind = if entry.is_directory {
            Kind::Folder
        } else if mode.is_some_and(|m| m & 0o170000 == 0o120000) {
            Kind::Link(String::new())
        } else {
            Kind::File
        };
        entries.push(Entry {
            path: tidy(&entry.name),
            kind,
            size: entry.size,
            // A solid archive packs files together: theirs is not known.
            packed: (!archive.is_solid && (entry.compressed_size > 0 || entry.size == 0))
                .then_some(entry.compressed_size),
            modified: entry
                .has_last_modified_date
                .then(|| from_nt_time(entry.last_modified_date.into()))
                .flatten(),
            mode: mode.map(|m| m & 0o7777),
            encrypted: false,
        });
    }
    entries.retain(|e| !e.path.is_empty());
    Ok(entries)
}

/// The Unix mode 7-Zip keeps in the attributes' high half.
pub fn sevenz_mode(entry: &sevenz_rust2::ArchiveEntry) -> Option<u32> {
    (entry.has_windows_attributes && entry.windows_attributes & 0x8000 != 0)
        .then_some(entry.windows_attributes >> 16)
}

pub fn sevenz_error(error: sevenz_rust2::Error) -> String {
    use sevenz_rust2::Error;
    match error {
        Error::PasswordRequired | Error::MaybeBadPassword(_) => {
            "it is protected by a password, which this program cannot open".into()
        }
        Error::UnsupportedCompressionMethod(method) if method.to_lowercase().contains("aes") => {
            "it is protected by a password, which this program cannot open".into()
        }
        Error::UnsupportedCompressionMethod(method) => {
            format!("it is compressed in a way this program cannot read ({method})")
        }
        Error::BadSignature(_)
        | Error::NextHeaderCrcMismatch
        | Error::ChecksumVerificationFailed => {
            format!("the 7z archive is damaged: {error}")
        }
        Error::Io(error, _) => damaged(error.to_string()),
        other => other.to_string(),
    }
}

fn read_tar(stream: impl Read, progress: &Progress) -> io::Result<Vec<Entry>> {
    let mut archive = tar::Archive::new(stream);
    let mut entries = Vec::new();
    for entry in archive.entries()? {
        let entry = entry?;
        let header = entry.header();
        let link = || {
            entry
                .link_name_bytes()
                .map(|n| String::from_utf8_lossy(&n).into_owned())
                .unwrap_or_default()
        };
        use tar::EntryType;
        let kind = match header.entry_type() {
            EntryType::Regular | EntryType::Continuous | EntryType::GNUSparse => Kind::File,
            EntryType::Directory => Kind::Folder,
            EntryType::Symlink => Kind::Link(link()),
            EntryType::Link => Kind::HardLink(tidy(&link())),
            // Headers for the next entry, which the reader applied.
            EntryType::XGlobalHeader | EntryType::XHeader => continue,
            EntryType::GNULongName | EntryType::GNULongLink => continue,
            _ => Kind::Other,
        };
        let path = tidy(&String::from_utf8_lossy(&entry.path_bytes()));
        progress.working_on(&path);
        entries.push(Entry {
            path,
            kind,
            size: entry.size(),
            packed: None,
            modified: header
                .mtime()
                .ok()
                .map(|t| SystemTime::UNIX_EPOCH + Duration::from_secs(t)),
            mode: header.mode().ok().map(|m| m & 0o7777),
            encrypted: false,
        });
    }
    entries.retain(|e| !e.path.is_empty());
    Ok(entries)
}

/// A zip time (local, no zone) as a time.
pub fn from_zip_time(time: zip::DateTime) -> Option<SystemTime> {
    if !time.is_valid() {
        return None;
    }
    // SAFETY: `mktime` reads and normalises `tm`, plain data.
    let seconds = unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        tm.tm_year = time.year() as i32 - 1900;
        tm.tm_mon = time.month() as i32 - 1;
        tm.tm_mday = time.day() as i32;
        tm.tm_hour = time.hour() as i32;
        tm.tm_min = time.minute() as i32;
        tm.tm_sec = time.second() as i32;
        tm.tm_isdst = -1;
        libc::mktime(&mut tm)
    };
    (seconds >= 0).then(|| SystemTime::UNIX_EPOCH + Duration::from_secs(seconds as u64))
}

/// A time as a zip time (local; zip can keep 1980 to 2107).
pub fn to_zip_time(time: SystemTime) -> zip::DateTime {
    let tm = local(time);
    zip::DateTime::from_date_and_time(
        (tm.tm_year + 1900).clamp(0, u16::MAX as i32) as u16,
        (tm.tm_mon + 1) as u8,
        tm.tm_mday as u8,
        tm.tm_hour as u8,
        tm.tm_min as u8,
        tm.tm_sec.min(59) as u8,
    )
    .unwrap_or_default()
}

/// Windows' file time (100 ns since 1601) as a time.
pub fn from_nt_time(time: u64) -> Option<SystemTime> {
    const TO_UNIX: u64 = 116_444_736_000_000_000;
    let since = time.checked_sub(TO_UNIX)?;
    Some(SystemTime::UNIX_EPOCH + Duration::from_nanos(since.saturating_mul(100)))
}

fn local(time: SystemTime) -> libc::tm {
    let seconds = time
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs()) as libc::time_t;
    // SAFETY: `localtime_r` fills `tm`, plain data.
    unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&seconds, &mut tm);
        tm
    }
}

/// `1.4 MB`.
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
    let tm = local(time);
    format!(
        "{} {} {} {:02}:{:02}",
        tm.tm_mday,
        MONTHS[tm.tm_mon.rem_euclid(12) as usize],
        tm.tm_year + 1900,
        tm.tm_hour,
        tm.tm_min
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(path: &str, kind: Kind, size: u64) -> Entry {
        Entry {
            path: path.into(),
            kind,
            size,
            packed: Some(size / 2),
            modified: None,
            mode: None,
            encrypted: false,
        }
    }

    #[test]
    fn folders_come_from_paths_too() {
        let listing = Listing {
            format: Format::Zip,
            entries: vec![
                entry("docs", Kind::Folder, 0),
                entry("docs/a.txt", Kind::File, 10),
                entry("src/main.rs", Kind::File, 30),
                entry("src/lib/x.rs", Kind::File, 40),
                entry("README", Kind::File, 5),
            ],
            archive_size: 50,
        };
        let top = listing.children("");
        let names: Vec<_> = top.iter().map(|c| (c.name.as_str(), c.folder)).collect();
        assert_eq!(names, [("docs", true), ("src", true), ("README", false)]);
        assert_eq!(top[1].size, 70);
        assert_eq!(top[1].items, 2);
        let src = listing.children("src");
        let names: Vec<_> = src.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["lib", "main.rs"]);
        assert!(listing.entries[1].is_in("docs"));
        assert!(!entry("docsx/a", Kind::File, 1).is_in("docs"));
    }

    #[test]
    fn paths_are_tidied() {
        assert_eq!(tidy("./a/b/"), "a/b");
        assert_eq!(tidy("a\\b.txt"), "a/b.txt");
        assert_eq!(tidy("././x"), "x");
    }

    #[test]
    fn times_convert() {
        let time = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        assert_eq!(from_zip_time(to_zip_time(time)), Some(time));
        assert_eq!(
            from_nt_time(116_444_736_000_000_000 + 10_000_000),
            Some(SystemTime::UNIX_EPOCH + Duration::from_secs(1))
        );
        assert_eq!(size_text(1536), "1.5 KB");
    }
}

//! Extracting an archive, or part of it, into a folder, safely.
//!
//! Nothing lands outside the folder: an entry whose path is absolute or
//! climbs out of it (`..`) is skipped, as is one that would be written
//! through a symbolic link, and a link is made only if what it points to
//! is inside the folder too. Devices and pipes are never made. Skipped
//! entries are reported with why. Times and the permission bits (not
//! set-user-id and the like) are kept where the archive has them.

use std::fs::File;
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::Ordering;
use std::time::SystemTime;

use crate::format::{self, Format, stem};
use crate::job::{Counted, Progress};
use crate::listing::{Kind, Listing, sevenz_error, sevenz_mode, tidy, zip_error};

/// Where an archive goes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plan {
    /// The folder the entries go into (made if missing).
    pub target: PathBuf,
    /// A leading folder taken off every entry's path: the archive's one
    /// top folder when it is extracted as that folder, or the folder
    /// being looked at when part of it is.
    pub strip: Option<String>,
    /// A single compressed file's name, if it goes under another one.
    pub rename: Option<String>,
}

/// What extracting did.
#[derive(Clone, Debug, Default)]
pub struct Report {
    pub target: PathBuf,
    pub files: usize,
    pub folders: usize,
    pub links: usize,
    /// Entries left out, with why.
    pub skipped: Vec<(String, String)>,
}

impl Report {
    pub fn summary(&self) -> String {
        let mut text = format!(
            "{} file{} extracted into {}",
            self.files,
            if self.files == 1 { "" } else { "s" },
            self.target.display()
        );
        if !self.skipped.is_empty() {
            text.push_str(&format!("; {} left out", self.skipped.len()));
        }
        text
    }
}

/// A name in `folder` that nothing has yet: `name`, else `name (2)`...
/// (before a file's extension).
pub fn free_name(folder: &Path, name: &str) -> String {
    if std::fs::symlink_metadata(folder.join(name)).is_err() {
        return name.to_string();
    }
    let (base, extension) = match name.rfind('.') {
        Some(dot) if dot > 0 => name.split_at(dot),
        _ => (name, ""),
    };
    (2..)
        .map(|n| format!("{base} ({n}){extension}"))
        .find(|candidate| std::fs::symlink_metadata(folder.join(candidate)).is_err())
        .expect("some number is free")
}

/// Where the archive at `archive` goes when nobody says: beside it. One
/// compressed file becomes a file there; an archive whose entries are
/// all in one folder becomes that folder; any other a folder named after
/// the archive. None of them replaces what is there.
pub fn default_plan(archive: &Path, listing: &Listing) -> Plan {
    let beside = archive
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
        .to_path_buf();
    if let Format::Single(_) = listing.format
        && let Some(entry) = listing.entries.first()
    {
        let name = free_name(&beside, &entry.path);
        return Plan {
            target: beside,
            strip: None,
            rename: (name != entry.path).then_some(name),
        };
    }
    let tops: std::collections::BTreeSet<&str> = listing
        .entries
        .iter()
        .map(|e| e.path.split('/').next().unwrap_or(""))
        .collect();
    if let [top] = tops.into_iter().collect::<Vec<_>>()[..]
        && safe_relative(top).is_some()
        && listing
            .entries
            .iter()
            .any(|e| e.path != top || e.kind == Kind::Folder)
    {
        let name = free_name(&beside, top);
        return Plan {
            target: beside.join(name),
            strip: Some(top.to_string()),
            rename: None,
        };
    }
    let name = archive
        .file_name()
        .map(|n| stem(&n.to_string_lossy()).to_string())
        .unwrap_or_else(|| "archive".into());
    Plan {
        target: beside.join(free_name(&beside, &name)),
        strip: None,
        rename: None,
    }
}

/// `path` as a relative path inside the folder, if it stays there.
pub fn safe_relative(path: &str) -> Option<PathBuf> {
    if path.starts_with('/') || path.contains('\0') {
        return None;
    }
    // A Windows drive (`C:`) is not a folder's name.
    if path.len() >= 2 && path.as_bytes()[1] == b':' && path.as_bytes()[0].is_ascii_alphabetic() {
        return None;
    }
    let mut relative = PathBuf::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => return None,
            part => relative.push(part),
        }
    }
    (!relative.as_os_str().is_empty()).then_some(relative)
}

/// Whether a link at `link` (relative, inside the folder) pointing to
/// `target` points inside the folder.
fn link_stays_inside(link: &Path, target: &str) -> bool {
    if target.is_empty() || target.starts_with('/') {
        return false;
    }
    let mut depth: Vec<&std::ffi::OsStr> = link
        .parent()
        .map(|p| {
            p.components()
                .filter_map(|c| match c {
                    Component::Normal(name) => Some(name),
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default();
    for part in Path::new(target).components() {
        match part {
            Component::Normal(name) => depth.push(name),
            Component::CurDir => {}
            Component::ParentDir => {
                if depth.pop().is_none() {
                    return false;
                }
            }
            Component::RootDir | Component::Prefix(_) => return false,
        }
    }
    true
}

/// Extracts the entries of the archive at `archive` that `wanted` picks
/// (by their tidied path) as `plan` says.
pub fn extract(
    archive: &Path,
    listing: &Listing,
    wanted: &dyn Fn(&str) -> bool,
    plan: &Plan,
    progress: &Progress,
) -> Result<Report, String> {
    std::fs::create_dir_all(&plan.target)
        .map_err(|e| format!("cannot make {}: {e}", plan.target.display()))?;
    let mut out = Writer {
        plan,
        report: Report {
            target: plan.target.clone(),
            ..Report::default()
        },
        folders: Vec::new(),
        progress,
        counting: true,
    };
    let total: u64 = listing
        .entries
        .iter()
        .filter(|e| wanted(&e.path))
        .map(|e| e.size)
        .sum();
    match listing.format {
        Format::Zip => {
            progress.total.store(total, Ordering::Relaxed);
            let file = BufReader::new(File::open(archive).map_err(|e| e.to_string())?);
            let mut zip = zip::ZipArchive::new(file).map_err(zip_error)?;
            for index in 0..zip.len() {
                progress.check()?;
                let entry = zip.by_index(index).map_err(zip_error)?;
                let name = entry
                    .name()
                    .map(|n| n.into_owned())
                    .unwrap_or_else(|_| String::from_utf8_lossy(entry.name_raw()).into_owned());
                let path = tidy(&name);
                if path.is_empty() || !wanted(&path) {
                    continue;
                }
                if entry.encrypted() {
                    out.skip(&path, "it is protected by a password");
                    continue;
                }
                let kind = if entry.is_dir() {
                    Kind::Folder
                } else if entry.is_symlink() {
                    Kind::Link(String::new())
                } else {
                    Kind::File
                };
                let modified = entry
                    .last_modified()
                    .and_then(crate::listing::from_zip_time);
                let mode = entry.unix_mode();
                out.entry(&path, kind, modified, mode, entry)?;
            }
        }
        Format::SevenZip => {
            progress.total.store(total, Ordering::Relaxed);
            let file = BufReader::new(File::open(archive).map_err(|e| e.to_string())?);
            let mut reader =
                sevenz_rust2::ArchiveReader::new(file, sevenz_rust2::Password::empty())
                    .map_err(sevenz_error)?;
            let mut failure = None;
            let result = reader.for_each_entries(|entry, data| {
                if progress.cancelled() {
                    return Err(io::Error::other(crate::job::CANCELLED).into());
                }
                let path = tidy(&entry.name);
                if entry.is_anti_item || path.is_empty() || !wanted(&path) {
                    return Ok(true);
                }
                let mode = sevenz_mode(entry);
                let kind = if entry.is_directory {
                    Kind::Folder
                } else if mode.is_some_and(|m| m & 0o170000 == 0o120000) {
                    Kind::Link(String::new())
                } else {
                    Kind::File
                };
                let modified = entry
                    .has_last_modified_date
                    .then(|| crate::listing::from_nt_time(entry.last_modified_date.into()))
                    .flatten();
                match out.entry(&path, kind, modified, mode, data) {
                    Ok(()) => Ok(true),
                    Err(why) => {
                        failure = Some(why);
                        Err(io::Error::other("failed").into())
                    }
                }
            });
            if let Some(why) = failure {
                return Err(why);
            }
            result.map_err(|e| {
                if progress.cancelled() {
                    crate::job::CANCELLED.into()
                } else {
                    sevenz_error(e)
                }
            })?;
        }
        Format::Tar(compression) => {
            let size = std::fs::metadata(archive).map_err(|e| e.to_string())?.len();
            progress.total.store(size, Ordering::Relaxed);
            let file = BufReader::new(File::open(archive).map_err(|e| e.to_string())?);
            let stream = format::decompress(
                Counted {
                    inner: file,
                    progress,
                },
                compression,
            )
            .map_err(|e| e.to_string())?;
            let mut tar = tar::Archive::new(stream);
            let entries = tar
                .entries()
                .map_err(|e| crate::listing::failed(e, progress))?;
            for entry in entries {
                let entry = entry.map_err(|e| crate::listing::failed(e, progress))?;
                let header = entry.header();
                let path = tidy(&String::from_utf8_lossy(&entry.path_bytes()));
                if path.is_empty() || !wanted(&path) {
                    continue;
                }
                let link = entry
                    .link_name_bytes()
                    .map(|n| String::from_utf8_lossy(&n).into_owned())
                    .unwrap_or_default();
                use tar::EntryType;
                let kind = match header.entry_type() {
                    EntryType::Regular | EntryType::Continuous | EntryType::GNUSparse => Kind::File,
                    EntryType::Directory => Kind::Folder,
                    EntryType::Symlink => Kind::Link(link),
                    EntryType::Link => Kind::HardLink(tidy(&link)),
                    EntryType::XGlobalHeader
                    | EntryType::XHeader
                    | EntryType::GNULongName
                    | EntryType::GNULongLink => continue,
                    _ => Kind::Other,
                };
                let modified = header
                    .mtime()
                    .ok()
                    .map(|t| SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(t));
                let mode = header.mode().ok();
                // Progress counts the archive read, not what is written.
                out.counting = false;
                out.entry(&path, kind, modified, mode, entry)?;
            }
        }
        Format::Single(compression) => {
            let size = std::fs::metadata(archive).map_err(|e| e.to_string())?.len();
            progress.total.store(size, Ordering::Relaxed);
            let entry = listing.entries.first().ok_or("the archive is empty")?;
            let file = BufReader::new(File::open(archive).map_err(|e| e.to_string())?);
            let stream = format::decompress(
                Counted {
                    inner: file,
                    progress,
                },
                compression,
            )
            .map_err(|e| e.to_string())?;
            let path = plan.rename.clone().unwrap_or_else(|| entry.path.clone());
            out.counting = false;
            out.entry(&path, Kind::File, entry.modified, entry.mode, stream)?;
        }
    }
    out.finish();
    Ok(out.report)
}

struct Writer<'a> {
    plan: &'a Plan,
    report: Report,
    /// Folders made, with their times and modes, set once all is in
    /// them (writing into a folder changes its time).
    folders: Vec<(PathBuf, Option<SystemTime>, Option<u32>)>,
    progress: &'a Progress,
    counting: bool,
}

impl Writer<'_> {
    fn skip(&mut self, path: &str, why: &str) {
        self.report
            .skipped
            .push((path.to_string(), why.to_string()));
    }

    /// Writes one entry; an error only for what stops everything (no
    /// room, stopped), not for an entry that cannot be extracted.
    fn entry(
        &mut self,
        path: &str,
        kind: Kind,
        modified: Option<SystemTime>,
        mode: Option<u32>,
        mut data: impl Read,
    ) -> Result<(), String> {
        self.progress.check()?;
        self.progress.working_on(path);
        let Some(mut relative) = safe_relative(path) else {
            self.skip(path, "its path leads outside the folder");
            return Ok(());
        };
        if let Some(strip) = self.plan.strip.as_deref().and_then(safe_relative) {
            match relative.strip_prefix(&strip) {
                Ok(rest) if rest.as_os_str().is_empty() => {
                    // The stripped folder itself: the target.
                    if kind == Kind::Folder {
                        self.folders
                            .push((self.plan.target.clone(), modified, mode));
                    }
                    return Ok(());
                }
                Ok(rest) => relative = rest.to_path_buf(),
                Err(_) => {}
            }
        }
        let destination = self.plan.target.join(&relative);
        // Nothing is written through a link, wherever it points.
        let mut folder = self.plan.target.clone();
        let parts: Vec<_> = relative.components().collect();
        for part in &parts[..parts.len() - 1] {
            folder.push(part);
            match std::fs::symlink_metadata(&folder) {
                Ok(m) if m.file_type().is_symlink() => {
                    self.skip(path, "it would be written through a link");
                    return Ok(());
                }
                Ok(m) if !m.is_dir() => {
                    self.skip(path, "a file is where its folder would be");
                    return Ok(());
                }
                _ => {}
            }
        }
        if let Some(parent) = destination.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("cannot make {}: {e}", parent.display()))?;
        }
        let existing = std::fs::symlink_metadata(&destination).ok();
        if existing
            .as_ref()
            .is_some_and(|m| m.file_type().is_symlink())
        {
            self.skip(path, "a link is in the way");
            return Ok(());
        }
        match kind {
            Kind::Folder => {
                if existing.as_ref().is_some_and(|m| !m.is_dir()) {
                    self.skip(path, "a file is in the way");
                    return Ok(());
                }
                std::fs::create_dir_all(&destination)
                    .map_err(|e| format!("cannot make {}: {e}", destination.display()))?;
                self.folders.push((destination, modified, mode));
                self.report.folders += 1;
            }
            Kind::File => {
                if existing.as_ref().is_some_and(|m| m.is_dir()) {
                    self.skip(path, "a folder is in the way");
                    return Ok(());
                }
                let file = File::create(&destination)
                    .map_err(|e| format!("cannot write {}: {e}", destination.display()))?;
                let mut writer = BufWriter::new(file);
                let copied = if self.counting {
                    io::copy(
                        &mut Counted {
                            inner: data,
                            progress: self.progress,
                        },
                        &mut writer,
                    )
                } else {
                    io::copy(&mut data, &mut writer)
                };
                let written = copied
                    .and_then(|_| writer.flush())
                    .and_then(|_| writer.into_inner().map_err(|e| e.into_error()));
                let file = match written {
                    Ok(file) => file,
                    Err(error) => {
                        let _ = std::fs::remove_file(&destination);
                        if self.progress.cancelled() {
                            return Err(crate::job::CANCELLED.into());
                        }
                        // The archive's data is bad, or the disk is full.
                        return Err(format!("cannot extract {path}: {error}"));
                    }
                };
                set_mode(&destination, mode);
                if let Some(time) = modified {
                    let _ = file.set_modified(time);
                }
                self.report.files += 1;
            }
            Kind::Link(mut target) => {
                if target.is_empty() {
                    // Zip and 7z keep where a link points as its data.
                    let mut bytes = Vec::new();
                    if (&mut data).take(4096).read_to_end(&mut bytes).is_err() {
                        self.skip(path, "its data is damaged");
                        return Ok(());
                    }
                    target = String::from_utf8_lossy(&bytes).into_owned();
                }
                if !link_stays_inside(&relative, &target) {
                    self.skip(path, "it is a link to outside the folder");
                    return Ok(());
                }
                if existing.is_some() {
                    self.skip(path, "something is in the way");
                    return Ok(());
                }
                match std::os::unix::fs::symlink(&target, &destination) {
                    Ok(()) => self.report.links += 1,
                    Err(error) => self.skip(path, &format!("the link cannot be made: {error}")),
                }
            }
            Kind::HardLink(target) => {
                // A second copy of a file extracted before.
                let source = safe_relative(&target).map(|t| match self.plan.strip.as_deref() {
                    Some(strip) => t.strip_prefix(strip).map(Path::to_path_buf).unwrap_or(t),
                    None => t,
                });
                let source = source.map(|t| self.plan.target.join(t));
                let usable = source
                    .as_ref()
                    .is_some_and(|s| std::fs::symlink_metadata(s).is_ok_and(|m| m.is_file()));
                if !usable || existing.as_ref().is_some_and(|m| m.is_dir()) {
                    self.skip(path, "the file it names was not extracted");
                    return Ok(());
                }
                std::fs::copy(source.expect("usable"), &destination)
                    .map_err(|e| format!("cannot write {}: {e}", destination.display()))?;
                self.report.files += 1;
            }
            Kind::Other => self.skip(path, "devices and pipes are not extracted"),
        }
        Ok(())
    }

    /// Folders' times and modes, deepest first.
    fn finish(&mut self) {
        for (folder, modified, mode) in self.folders.drain(..).rev() {
            set_mode(&folder, mode.map(|m| m | 0o700));
            if let Some(time) = modified
                && let Ok(handle) = File::open(&folder)
            {
                let _ = handle.set_modified(time);
            }
        }
    }
}

/// The permission bits only: never set-user-id, set-group-id or sticky.
fn set_mode(path: &Path, mode: Option<u32>) {
    use std::os::unix::fs::PermissionsExt;
    if let Some(mode) = mode.map(|m| m & 0o777).filter(|&m| m != 0) {
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_outside_are_refused() {
        assert_eq!(safe_relative("a/./b"), Some(PathBuf::from("a/b")));
        assert_eq!(safe_relative("../x"), None);
        assert_eq!(safe_relative("a/../../x"), None);
        assert_eq!(safe_relative("a/.."), None);
        assert_eq!(safe_relative("/etc/passwd"), None);
        assert_eq!(safe_relative("C:/x"), None);
        assert_eq!(safe_relative("."), None);
        assert!(link_stays_inside(Path::new("a/b/link"), "../c"));
        assert!(link_stays_inside(Path::new("a/link"), "../c"));
        assert!(!link_stays_inside(Path::new("a/link"), "../../c"));
        assert!(!link_stays_inside(Path::new("link"), "/etc"));
    }
}

//! The bin (`docs/behaviour.md`, "Files"): deleting moves a file here at
//! once, to be put back or emptied; what has been in the bin for
//! [`KEPT_FOR`] goes by itself.
//!
//! The layout is freedesktop.org's trash, so other programs see the same
//! bin: a file goes to `files/` under its name (made unique), and an
//! `info/<name>.trashinfo` beside says where it came from and when. Each
//! disk has a bin of its own, so moving there is a rename and never a
//! copy: the home's under `$XDG_DATA_HOME/Trash`, another disk's in
//! `.Trash-<uid>` at its top.

use std::fs;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// How long something stays in the bin before it goes by itself.
pub const KEPT_FOR: Duration = Duration::from_secs(30 * 24 * 3600);

/// Something in the bin.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Binned {
    /// The bin it is in (holding `files` and `info`).
    pub bin: PathBuf,
    /// Its name there.
    pub name: String,
    /// Where it was.
    pub original: PathBuf,
    /// When it was put in the bin.
    pub deleted: SystemTime,
    pub folder: bool,
}

impl Binned {
    /// Where it is now.
    pub fn path(&self) -> PathBuf {
        self.bin.join("files").join(&self.name)
    }

    fn info(&self) -> PathBuf {
        self.bin
            .join("info")
            .join(format!("{}.trashinfo", self.name))
    }

    /// Its name as it was: the last part of where it was.
    pub fn original_name(&self) -> String {
        self.original
            .file_name()
            .map_or_else(|| self.name.clone(), |n| n.to_string_lossy().into_owned())
    }
}

/// The home's bin.
pub fn home_bin() -> PathBuf {
    let data = std::env::var_os("XDG_DATA_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            std::env::var_os("HOME")
                .map_or_else(|| PathBuf::from("/"), PathBuf::from)
                .join(".local/share")
        });
    data.join("Trash")
}

fn uid() -> u32 {
    // SAFETY: getuid has no preconditions and cannot fail.
    unsafe { libc::getuid() }
}

/// The top of the disk `path` is on: the highest folder above it on the
/// same device.
fn top_of(path: &Path) -> io::Result<PathBuf> {
    let device = fs::symlink_metadata(path)?.dev();
    let mut top = path.parent().unwrap_or(path).to_path_buf();
    while let Some(parent) = top.parent() {
        match fs::metadata(parent) {
            Ok(meta) if meta.dev() == device => top = parent.to_path_buf(),
            _ => break,
        }
    }
    Ok(top)
}

/// The bin for `path`: the home's if it is on the home bin's disk, else
/// its own disk's.
pub fn bin_for(path: &Path) -> io::Result<PathBuf> {
    let home = home_bin();
    let device = fs::symlink_metadata(path)?.dev();
    // The home bin's disk: where it is, or would be made.
    let home_device = home
        .ancestors()
        .find_map(|p| fs::metadata(p).ok())
        .map(|m| m.dev());
    if home_device == Some(device) {
        return Ok(home);
    }
    Ok(top_of(path)?.join(format!(".Trash-{}", uid())))
}

/// Puts `path` (a file or a folder) in the bin at `at`.
pub fn move_to_bin_at(path: &Path, at: SystemTime) -> io::Result<Binned> {
    // The info file keeps whole seconds; so does what is returned.
    let at =
        UNIX_EPOCH + Duration::from_secs(at.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs()));
    let original = std::path::absolute(path)?;
    let meta = fs::symlink_metadata(&original)?;
    let bin = bin_for(&original)?;
    if original.starts_with(&bin) {
        return Err(io::Error::other("it is in the bin already"));
    }
    fs::create_dir_all(bin.join("files"))?;
    fs::create_dir_all(bin.join("info"))?;
    let base = original
        .file_name()
        .ok_or_else(|| io::Error::other("it has no name"))?
        .to_string_lossy()
        .into_owned();
    // A unique name: the info file is made first, alone, so two programs
    // binning the same name at once do not take the same one.
    let mut name = base.clone();
    for n in 2.. {
        let info = bin.join("info").join(format!("{name}.trashinfo"));
        let taken = bin.join("files").join(&name).exists();
        if !taken
            && let Ok(mut file) = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&info)
        {
            use std::io::Write;
            let written = write!(
                file,
                "[Trash Info]\nPath={}\nDeletionDate={}\n",
                encode(&original),
                date_text(at)
            );
            if let Err(error) = written.and_then(|_| file.sync_all()) {
                let _ = fs::remove_file(&info);
                return Err(error);
            }
            break;
        }
        name = numbered(&base, n);
    }
    let binned = Binned {
        bin,
        name,
        original: original.clone(),
        deleted: at,
        folder: meta.is_dir(),
    };
    if let Err(error) = fs::rename(&original, binned.path()) {
        let _ = fs::remove_file(binned.info());
        return Err(error);
    }
    Ok(binned)
}

/// Puts `path` in the bin now.
pub fn move_to_bin(path: &Path) -> io::Result<Binned> {
    move_to_bin_at(path, SystemTime::now())
}

/// "name (2).txt": `name` with a number before its extension.
pub fn numbered(name: &str, n: u32) -> String {
    match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => format!("{stem} ({n}).{ext}"),
        _ => format!("{name} ({n})"),
    }
}

/// Puts `binned` back where it was; if something else is there now, beside
/// it with a number. Returns where it went.
pub fn put_back(binned: &Binned) -> io::Result<PathBuf> {
    let mut to = binned.original.clone();
    let name = binned.original_name();
    let mut n = 2;
    while fs::symlink_metadata(&to).is_ok() {
        to = binned.original.with_file_name(numbered(&name, n));
        n += 1;
    }
    if let Some(parent) = to.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::rename(binned.path(), &to)?;
    let _ = fs::remove_file(binned.info());
    Ok(to)
}

/// Deletes `binned` for good.
pub fn delete_for_good(binned: &Binned) -> io::Result<()> {
    let path = binned.path();
    let gone = match fs::symlink_metadata(&path) {
        Ok(meta) if meta.is_dir() => fs::remove_dir_all(&path),
        Ok(_) => fs::remove_file(&path),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    };
    gone?;
    let _ = fs::remove_file(binned.info());
    Ok(())
}

/// What is in the bins at `bins`, newest first.
pub fn list_in(bins: &[PathBuf]) -> Vec<Binned> {
    let mut all = Vec::new();
    for bin in bins {
        let Ok(infos) = fs::read_dir(bin.join("info")) else {
            continue;
        };
        for info in infos.flatten() {
            let file_name = info.file_name().to_string_lossy().into_owned();
            let Some(name) = file_name.strip_suffix(".trashinfo") else {
                continue;
            };
            let Ok(text) = fs::read_to_string(info.path()) else {
                continue;
            };
            let field = |key: &str| {
                text.lines()
                    .find_map(|line| line.strip_prefix(key)?.strip_prefix('='))
            };
            let Some(original) = field("Path").map(decode) else {
                continue;
            };
            let original = if original.is_absolute() {
                original
            } else {
                // A disk's bin says where from the disk's top.
                bin.parent().unwrap_or(bin).join(original)
            };
            let deleted = field("DeletionDate")
                .and_then(parse_date)
                .unwrap_or(UNIX_EPOCH);
            let path = bin.join("files").join(name);
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            all.push(Binned {
                bin: bin.clone(),
                name: name.to_string(),
                original,
                deleted,
                folder: meta.is_dir(),
            });
        }
    }
    all.sort_by_key(|b| std::cmp::Reverse(b.deleted));
    all
}

/// The bins there are: the home's, and those of the disks at `tops`.
pub fn bins(tops: &[PathBuf]) -> Vec<PathBuf> {
    let mut found = vec![home_bin()];
    for top in tops {
        let bin = top.join(format!(".Trash-{}", uid()));
        if bin.is_dir() && !found.contains(&bin) {
            found.push(bin);
        }
    }
    found
}

/// Deletes for good what has been in the bins longer than `kept`, as of
/// `now`. Returns how many went.
pub fn expire(bins: &[PathBuf], kept: Duration, now: SystemTime) -> usize {
    list_in(bins)
        .iter()
        .filter(|b| now.duration_since(b.deleted).is_ok_and(|age| age > kept))
        .filter(|b| delete_for_good(b).is_ok())
        .count()
}

/// `path` as a trashinfo line has it: bytes outside a safe few as %XX.
fn encode(path: &Path) -> String {
    let mut out = String::new();
    for &byte in path.as_os_str().as_encoded_bytes() {
        if byte.is_ascii_alphanumeric() || b"/-_.~".contains(&byte) {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn decode(text: &str) -> PathBuf {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && let Some(byte) = text
                .get(i + 1..i + 3)
                .and_then(|hex| u8::from_str_radix(hex, 16).ok())
        {
            out.push(byte);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    use std::os::unix::ffi::OsStringExt;
    PathBuf::from(std::ffi::OsString::from_vec(out))
}

/// Days since 1970 as a year, month and day (Howard Hinnant's algorithm).
fn civil(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + i64::from(month <= 2), month, day)
}

fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let year = year - i64::from(month <= 2);
    let era = year.div_euclid(400);
    let yoe = year.rem_euclid(400);
    let mp = i64::from((month + 9) % 12);
    let doy = (153 * mp + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// `at` as a trashinfo date: 2026-12-08T10:15:00. The clock is UTC.
fn date_text(at: SystemTime) -> String {
    let seconds = at.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs()) as i64;
    let (year, month, day) = civil(seconds.div_euclid(86_400));
    let time = seconds.rem_euclid(86_400);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}",
        time / 3600,
        time / 60 % 60,
        time % 60
    )
}

fn parse_date(text: &str) -> Option<SystemTime> {
    let (date, time) = text.split_once('T')?;
    let mut date = date.split('-').map(|p| p.parse::<i64>().ok());
    let (year, month, day) = (date.next()??, date.next()??, date.next()??);
    let mut time = time.split(':').map(|p| p.parse::<i64>().ok());
    let (hour, minute, second) = (time.next()??, time.next()??, time.next()??);
    let days = days_from_civil(year, month as u32, day as u32);
    let seconds = days * 86_400 + hour * 3600 + minute * 60 + second;
    Some(UNIX_EPOCH + Duration::from_secs(u64::try_from(seconds).ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_go_both_ways() {
        let at = UNIX_EPOCH + Duration::from_secs(1_796_724_927);
        assert_eq!(date_text(at), "2026-12-08T10:15:27");
        assert_eq!(parse_date("2026-12-08T10:15:27"), Some(at));
        assert_eq!(
            parse_date("2000-02-29T00:00:00"),
            Some(UNIX_EPOCH + Duration::from_secs(951_782_400))
        );
    }

    #[test]
    fn names_are_encoded_and_numbered() {
        let path = Path::new("/home/a b/ä%.txt");
        assert_eq!(decode(&encode(path)), path);
        assert_eq!(numbered("report.txt", 2), "report (2).txt");
        assert_eq!(numbered(".profile", 3), ".profile (3)");
        assert_eq!(numbered("notes", 2), "notes (2)");
    }

    #[test]
    fn into_the_bin_back_and_away() {
        let root = std::env::temp_dir().join(format!("wastebin-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let home = root.join("home");
        fs::create_dir_all(home.join("docs")).unwrap();
        // SAFETY: this test alone reads the variable.
        unsafe { std::env::set_var("XDG_DATA_HOME", home.join(".local/share")) };
        let bins = vec![home_bin()];
        let file = home.join("docs/plan.txt");
        fs::write(&file, b"plan").unwrap();

        let binned = move_to_bin(&file).unwrap();
        assert!(!file.exists());
        assert_eq!(binned.original, file);
        assert_eq!(list_in(&bins), vec![binned.clone()]);

        // Something new took its place: it comes back beside it.
        fs::write(&file, b"new").unwrap();
        let back = put_back(&binned).unwrap();
        assert_eq!(back, home.join("docs/plan (2).txt"));
        assert_eq!(fs::read(&back).unwrap(), b"plan");
        assert!(list_in(&bins).is_empty());

        // The same name twice: both kept; old ones go after 30 days.
        let first =
            move_to_bin_at(&file, SystemTime::now() - Duration::from_secs(40 * 86_400)).unwrap();
        fs::write(&file, b"again").unwrap();
        let second = move_to_bin(&file).unwrap();
        assert_ne!(first.name, second.name);
        assert_eq!(list_in(&bins).len(), 2);
        assert_eq!(expire(&bins, KEPT_FOR, SystemTime::now()), 1);
        assert_eq!(list_in(&bins), vec![second.clone()]);
        delete_for_good(&second).unwrap();
        assert!(list_in(&bins).is_empty());
        fs::remove_dir_all(&root).unwrap();
    }
}

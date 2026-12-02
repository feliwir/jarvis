//! File trees: copying, hashing, walking.

use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use sha2::{Digest, Sha256};

/// Every file and link under `dir`, relative to it, sorted.
pub fn walk(dir: &Path) -> Result<Vec<PathBuf>, String> {
    let mut out = Vec::new();
    let mut stack = vec![PathBuf::new()];
    while let Some(relative) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(dir.join(&relative)) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = relative.join(entry.file_name());
            let kind = entry.file_type().map_err(|e| e.to_string())?;
            if kind.is_dir() {
                stack.push(path.clone());
            }
            out.push(path);
        }
    }
    out.sort();
    Ok(out)
}

/// The regular files under `dir` (absolute paths).
pub fn regular_files(dir: &Path) -> Result<Vec<PathBuf>, String> {
    Ok(walk(dir)?
        .into_iter()
        .map(|p| dir.join(p))
        .filter(|p| p.symlink_metadata().is_ok_and(|m| m.is_file()))
        .collect())
}

pub fn is_elf(path: &Path) -> bool {
    let mut magic = [0u8; 4];
    std::fs::File::open(path)
        .and_then(|mut f| std::io::Read::read_exact(&mut f, &mut magic))
        .is_ok()
        && &magic == b"\x7fELF"
}

/// Copies the tree `from` into `to` (merging), hard-linking files where
/// it can; symbolic links stay links.
pub fn copy_tree(from: &Path, to: &Path) -> Result<(), String> {
    copy_some(from, to, |_| true)
}

/// Copies the parts of the tree `from` that `keep` (given the relative
/// path) wants into `to`.
pub fn copy_some(from: &Path, to: &Path, keep: impl Fn(&Path) -> bool) -> Result<(), String> {
    for relative in walk(from)? {
        let source = from.join(&relative);
        let target = to.join(&relative);
        let meta = source.symlink_metadata().map_err(|e| e.to_string())?;
        if meta.is_dir() || !keep(&relative) {
            continue;
        }
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let _ = std::fs::remove_file(&target);
        if meta.file_type().is_symlink() {
            let points = std::fs::read_link(&source).map_err(|e| e.to_string())?;
            std::os::unix::fs::symlink(points, &target).map_err(|e| e.to_string())?;
        } else if std::fs::hard_link(&source, &target).is_err() {
            std::fs::copy(&source, &target).map_err(|e| format!("{}: {e}", source.display()))?;
        }
    }
    Ok(())
}

/// A hash of the tree: names, kinds, whether executable, contents.
pub fn hash_tree(dir: &Path) -> Result<String, String> {
    let mut hasher = Sha256::new();
    for relative in walk(dir)? {
        let path = dir.join(&relative);
        let meta = path.symlink_metadata().map_err(|e| e.to_string())?;
        hasher.update(relative.to_string_lossy().as_bytes());
        if meta.file_type().is_symlink() {
            hasher.update(b" -> ");
            hasher.update(
                std::fs::read_link(&path)
                    .map_err(|e| e.to_string())?
                    .to_string_lossy()
                    .as_bytes(),
            );
        } else if meta.is_file() {
            hasher.update(if meta.permissions().mode() & 0o111 != 0 {
                b" x "
            } else {
                b" - "
            });
            hash_file_into(&path, &mut hasher)?;
        } else {
            hasher.update(b" /");
        }
        hasher.update(b"\n");
    }
    Ok(hex::encode(hasher.finalize()))
}

/// Feeds a file's contents to `hasher`, a chunk at a time.
pub fn hash_file_into(path: &Path, hasher: &mut Sha256) -> Result<(), String> {
    use std::io::Read;
    let mut file = std::fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut chunk = vec![0u8; 1 << 16];
    loop {
        let n = file
            .read(&mut chunk)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        if n == 0 {
            return Ok(());
        }
        hasher.update(&chunk[..n]);
    }
}

/// Runs `command`; its output goes to `log` if given (else to cook's own
/// error output). Fails unless it exits with success.
pub fn run(command: &mut Command, log: Option<&Path>) -> Result<(), String> {
    if let Some(log) = log {
        let file = append(log)?;
        command
            .stdout(file.try_clone().map_err(|e| e.to_string())?)
            .stderr(file);
    }
    let status = command
        .status()
        .map_err(|e| format!("{:?}: {e}", command.get_program()))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("{} failed ({status})", describe(command)))
    }
}

/// Runs `command`, returning what it wrote to its standard output; its
/// errors go to `log`.
pub fn output_of(command: &mut Command, log: &Path) -> Result<String, String> {
    command.stdout(Stdio::piped()).stderr(append(log)?);
    let output = command
        .output()
        .map_err(|e| format!("{:?}: {e}", command.get_program()))?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    } else {
        Err(format!("{} failed ({})", describe(command), output.status))
    }
}

fn append(log: &Path) -> Result<std::fs::File, String> {
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(log)
        .map_err(|e| format!("{}: {e}", log.display()))?;
    let _ = writeln!(file, "\n### {}", chrono_free_now());
    Ok(file)
}

/// Seconds since the epoch, for log markers (no date library needed).
fn chrono_free_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn describe(command: &Command) -> String {
    let mut text = command.get_program().to_string_lossy().into_owned();
    for arg in command.get_args().take(3) {
        text.push(' ');
        text.push_str(&arg.to_string_lossy());
    }
    text
}

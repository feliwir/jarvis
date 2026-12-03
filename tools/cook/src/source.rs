//! Getting a recipe's source: downloads checked against their SHA-256,
//! git checkouts at a fixed commit, or a directory of this repository.

use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::recipe::Found;
use crate::{Cook, run};

/// The SHA-256 of a file, in hex.
pub fn sha256_file(path: &Path) -> Result<String, String> {
    let mut hasher = Sha256::new();
    crate::files::hash_file_into(path, &mut hasher)?;
    Ok(hex::encode(hasher.finalize()))
}

/// What identifies the source, for the recipe's cache key; `None` for a
/// directory of this repository (its build tool decides what changed).
pub fn identity(found: &Found) -> Option<String> {
    let source = found.recipe.source.as_ref()?;
    if source.path.is_some() {
        return None;
    }
    Some(format!(
        "{:?} {:?} {:?} {:?} {:?}",
        source.tar, source.file, source.sha256, source.git, source.rev
    ))
}

/// Where the source is for building: a fresh copy in `into` for
/// downloads and git, or the directory itself for `path` sources and
/// recipes without a `[source]`.
pub fn prepare(cook: &Cook, found: &Found, into: &Path) -> Result<PathBuf, String> {
    let Some(source) = &found.recipe.source else {
        return Ok(found.dir.clone());
    };
    if let Some(path) = &source.path {
        if !source.patches.is_empty() {
            return Err(
                "patches are for downloaded sources, not directories of this repository".into(),
            );
        }
        return Ok(cook.root.join(path));
    }
    let _ = std::fs::remove_dir_all(into);
    std::fs::create_dir_all(into).map_err(|e| e.to_string())?;
    if let Some(url) = &source.tar {
        let archive = download(cook, url, source.sha256.as_deref().unwrap_or_default())?;
        run(
            std::process::Command::new("tar")
                .arg("-xf")
                .arg(&archive)
                .arg("-C")
                .arg(into)
                .arg("--strip-components=1"),
            None,
        )?;
    } else if let Some(url) = &source.file {
        let file = download(cook, url, source.sha256.as_deref().unwrap_or_default())?;
        let name = file.file_name().ok_or("a file source needs a file name")?;
        std::fs::copy(&file, into.join(name)).map_err(|e| e.to_string())?;
    } else if let (Some(url), Some(rev)) = (&source.git, &source.rev) {
        checkout(cook, &found.name, url, rev, into)?;
    }
    for patch in &source.patches {
        let file =
            std::fs::File::open(found.dir.join(patch)).map_err(|e| format!("{patch}: {e}"))?;
        run(
            std::process::Command::new("patch")
                .args(["-p1", "--quiet", "-d"])
                .arg(into)
                .stdin(file),
            None,
        )
        .map_err(|e| format!("{patch} does not apply: {e}"))?;
    }
    Ok(into.to_path_buf())
}

/// Downloads `url` into the cache, unless there, and checks it.
fn download(cook: &Cook, url: &str, sha256: &str) -> Result<PathBuf, String> {
    let name = url
        .rsplit('/')
        .next()
        .filter(|n| !n.is_empty())
        .ok_or("a URL without a file name")?;
    // By checksum: archives of different projects share names (GitHub's
    // v1.2.3.tar.gz).
    if sha256.len() != 64 || !sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!("{url}: the recipe's sha256 is not a SHA-256"));
    }
    let dir = cook.work.join("downloads").join(sha256);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let file = dir.join(name);
    if !file.exists() {
        eprintln!("cook: downloading {url}");
        let part = dir.join(format!("{name}.part"));
        run(
            std::process::Command::new("curl")
                .args(["-sSfL", "--retry", "3", "-o"])
                .arg(&part)
                .arg(url),
            None,
        )?;
        std::fs::rename(&part, &file).map_err(|e| e.to_string())?;
    }
    let actual = sha256_file(&file)?;
    if actual != sha256 {
        let _ = std::fs::remove_file(&file);
        return Err(format!(
            "{url}: SHA-256 is {actual}, the recipe says {sha256}"
        ));
    }
    Ok(file)
}

/// `rev` of the repository at `url`, its files written into `into`. The
/// clone is cached and fetched again only when it lacks `rev`.
fn checkout(cook: &Cook, name: &str, url: &str, rev: &str, into: &Path) -> Result<(), String> {
    let cache = cook.work.join("downloads/git").join(name);
    if !cache.join("HEAD").exists() {
        eprintln!("cook: cloning {url}");
        let _ = std::fs::remove_dir_all(&cache);
        run(
            std::process::Command::new("git")
                .args(["clone", "--quiet", "--bare", url])
                .arg(&cache),
            None,
        )?;
    }
    let has = |rev: &str| {
        std::process::Command::new("git")
            .arg("-C")
            .arg(&cache)
            .args(["cat-file", "-e", &format!("{rev}^{{commit}}")])
            .status()
            .is_ok_and(|s| s.success())
    };
    if !has(rev) {
        run(
            std::process::Command::new("git")
                .arg("-C")
                .arg(&cache)
                .args(["fetch", "--quiet", "origin", rev]),
            None,
        )?;
    }
    if !has(rev) {
        return Err(format!("{url} has no commit {rev}"));
    }
    // git archive | tar -x
    let archive = std::process::Command::new("git")
        .arg("-C")
        .arg(&cache)
        .args(["archive", "--format=tar", rev])
        .stdout(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| e.to_string())?;
    let stdout = archive.stdout.ok_or("git archive gave no output")?;
    run(
        std::process::Command::new("tar")
            .arg("-x")
            .arg("-C")
            .arg(into)
            .stdin(stdout),
        None,
    )
}

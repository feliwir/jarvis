//! Images: what Jarvis boots with. An image file names packages; their
//! runtime dependencies come along. The result is a directory holding
//! the boot modules (`boot/`, servers and drivers the kernel loads with
//! itself) and `root.tar`, every other file at its place, which init
//! unpacks into the root file system.

use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::build::Dirs;
use crate::{Cook, build, files, graph, package};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Image {
    #[serde(default)]
    pub description: String,
    pub packages: Vec<String>,
}

/// Builds what `image` needs and writes it into `out`.
pub fn assemble(cook: &Cook, image: &Path, out: &Path) -> Result<(), String> {
    let text = std::fs::read_to_string(image).map_err(|e| format!("{}: {e}", image.display()))?;
    let image: Image = toml::from_str(&text).map_err(|e| format!("{}: {e}", image.display()))?;
    for name in graph::build_order(&cook.recipes, &image.packages)? {
        build::build(cook, &name)?;
    }
    let packages = graph::runtime_closure(&cook.recipes, &image.packages)?;

    let _ = std::fs::remove_dir_all(out);
    std::fs::create_dir_all(out.join("boot")).map_err(|e| e.to_string())?;
    // Path in the image -> (package, file on disk); links resolved after.
    let mut placed: BTreeMap<PathBuf, (String, PathBuf)> = BTreeMap::new();
    let mut links: Vec<(PathBuf, PathBuf, String)> = Vec::new();
    let mut modules = Vec::new();
    for name in &packages {
        let stage = Dirs::of(cook, name).stage;
        for relative in files::walk(&stage)? {
            let path = stage.join(&relative);
            let meta = path.symlink_metadata().map_err(|e| e.to_string())?;
            if meta.is_dir() || package::is_dev(&stage, &relative) {
                continue;
            }
            if let Ok(module) = relative.strip_prefix("boot") {
                let module_name = module.to_string_lossy().into_owned();
                std::fs::copy(&path, out.join("boot").join(&module_name))
                    .map_err(|e| e.to_string())?;
                modules.push(module_name);
                continue;
            }
            if let Some((other, _)) = placed.get(&relative) {
                return Err(format!(
                    "{} is in two packages: {other} and {name}",
                    relative.display()
                ));
            }
            if meta.file_type().is_symlink() {
                let points = std::fs::read_link(&path).map_err(|e| e.to_string())?;
                let target = relative.parent().unwrap_or(Path::new("")).join(points);
                links.push((relative.clone(), normalize(&target), name.clone()));
                placed.insert(relative, (name.clone(), PathBuf::new()));
            } else {
                placed.insert(relative, (name.clone(), path));
            }
        }
    }

    // Jarvis's file systems have hard links, not symbolic ones: a link to
    // a file in the image becomes a hard link to it.
    let file = std::fs::File::create(out.join("root.tar")).map_err(|e| e.to_string())?;
    let mut tar = tar::Builder::new(std::io::BufWriter::new(file));
    let mut directories = std::collections::BTreeSet::new();
    let mut add_directories = |tar: &mut tar::Builder<_>, path: &Path| -> Result<(), String> {
        let mut parents: Vec<&Path> = path
            .ancestors()
            .skip(1)
            .filter(|p| !p.as_os_str().is_empty())
            .collect();
        parents.reverse();
        for parent in parents {
            if directories.insert(parent.to_path_buf()) {
                let mut header = header(tar::EntryType::Directory, 0o755, 0);
                tar.append_data(&mut header, parent, std::io::empty())
                    .map_err(|e| e.to_string())?;
            }
        }
        Ok(())
    };
    // A file staged under several names (hard links, as mandoc installs
    // man and apropos) is stored once, the other names as links to it.
    let mut first_of: BTreeMap<(u64, u64), PathBuf> = BTreeMap::new();
    for (relative, (_, source)) in &placed {
        if source.as_os_str().is_empty() {
            continue; // a link, below
        }
        add_directories(&mut tar, relative)?;
        let meta = source.metadata().map_err(|e| e.to_string())?;
        let inode = (
            std::os::unix::fs::MetadataExt::dev(&meta),
            std::os::unix::fs::MetadataExt::ino(&meta),
        );
        if let Some(first) = first_of.get(&inode) {
            let mut header = header(tar::EntryType::Link, 0o755, 0);
            tar.append_link(&mut header, relative, first)
                .map_err(|e| e.to_string())?;
            continue;
        }
        first_of.insert(inode, relative.clone());
        let mode = if meta.permissions().mode() & 0o111 != 0 {
            0o755
        } else {
            0o644
        };
        let mut header = header(tar::EntryType::Regular, mode, meta.len());
        let data = std::fs::File::open(source).map_err(|e| e.to_string())?;
        tar.append_data(&mut header, relative, data)
            .map_err(|e| e.to_string())?;
    }
    for (link, target, package) in &links {
        let real = placed
            .get(target)
            .filter(|(_, source)| !source.as_os_str().is_empty());
        if real.is_none() {
            return Err(format!(
                "{} (in {package}) links to {}, which is no file in the image",
                link.display(),
                target.display()
            ));
        }
        add_directories(&mut tar, link)?;
        let mut header = header(tar::EntryType::Link, 0o755, 0);
        tar.append_link(&mut header, link, target)
            .map_err(|e| e.to_string())?;
    }
    tar.into_inner()
        .and_then(|w| w.into_inner().map_err(|e| e.into_error()))
        .map_err(|e| e.to_string())?;

    modules.sort();
    std::fs::write(out.join("modules.txt"), modules.join("\n") + "\n")
        .map_err(|e| e.to_string())?;
    let list: Vec<String> = packages
        .iter()
        .map(|name| format!("{name} {}", cook.recipes[name].recipe.package.version))
        .collect();
    std::fs::write(out.join("packages.txt"), list.join("\n") + "\n").map_err(|e| e.to_string())?;
    eprintln!(
        "cook: image {}with {} packages: {} boot modules, {} files and {} links in root.tar",
        if image.description.is_empty() {
            String::new()
        } else {
            format!("({}) ", image.description)
        },
        packages.len(),
        modules.len(),
        placed.len() - links.len(),
        links.len()
    );
    Ok(())
}

fn header(kind: tar::EntryType, mode: u32, size: u64) -> tar::Header {
    let mut header = tar::Header::new_ustar();
    header.set_entry_type(kind);
    header.set_mode(mode);
    header.set_size(size);
    header.set_uid(0);
    header.set_gid(0);
    header.set_mtime(0);
    header
}

/// `a/./b/../c` -> `a/c`.
fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            std::path::Component::ParentDir => {
                out.pop();
            }
            std::path::Component::CurDir => {}
            other => out.push(other),
        }
    }
    out
}

//! Packages: a recipe's staged files, split into what goes onto a system
//! and what only builds need (the dev part), as pkgar archives in
//! `target/packages`, signed with the build machine's key.

use std::path::{Path, PathBuf};

use crate::recipe::Found;
use crate::{Cook, files};

/// Whether a staged file (relative path) is for builds only: headers,
/// static libraries, pkg-config and libtool files, `*-config` scripts,
/// library manuals (section 3; the others go onto the system), other
/// documentation, autoconf macros, and the `lib*.so` link a linker looks
/// for (a `.so` that is a file of its own is a library or plugin some
/// program loads by that name). `stage` is where the file lies.
pub fn is_dev(stage: &Path, relative: &Path) -> bool {
    let link = stage
        .join(relative)
        .symlink_metadata()
        .is_ok_and(|meta| meta.file_type().is_symlink());
    is_dev_named(relative, link)
}

fn is_dev_named(relative: &Path, link: bool) -> bool {
    let text = relative.to_string_lossy();
    let name = relative
        .file_name()
        .map(|n| n.to_string_lossy())
        .unwrap_or_default();
    text.starts_with("include/")
        || text.starts_with("lib/pkgconfig/")
        || text.starts_with("share/pkgconfig/")
        || text.starts_with("share/man/man3")
        || text.starts_with("share/doc/")
        || text.starts_with("share/aclocal/")
        || text.starts_with("lib/cmake/")
        // Wayland protocols as XML, and the scanner for the build machine:
        // what generates protocol code.
        || text.starts_with("share/wayland/")
        || text.starts_with("share/wayland-protocols/")
        || (text.starts_with("lib/") && (name.ends_with(".a") || name.ends_with(".la")))
        // The unversioned link a linker looks for; the versioned library
        // (lib*.so.N) is what programs load.
        || (text.starts_with("lib/") && name.ends_with(".so") && link)
        || (text.starts_with("bin/") && name.ends_with("-config"))
}

fn archive(cook: &Cook, found: &Found, part: &str) -> PathBuf {
    cook.root.join("target/packages").join(format!(
        "{}{part}-{}.pkgar",
        found.name, found.recipe.package.version
    ))
}

pub fn exists(cook: &Cook, found: &Found) -> bool {
    archive(cook, found, "").exists()
}

/// Writes the package (and its dev part, if it has one).
pub fn write(cook: &Cook, found: &Found, stage: &Path) -> Result<(), String> {
    let (secret, _) = keys(cook)?;
    let dir = cook.root.join("target/packages");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let scratch = cook.work.join("recipes").join(&found.name).join("parts");
    for (part, dev) in [("", false), ("-dev", true)] {
        let tree = scratch.join(if dev { "dev" } else { "runtime" });
        let _ = std::fs::remove_dir_all(&tree);
        std::fs::create_dir_all(&tree).map_err(|e| e.to_string())?;
        files::copy_some(stage, &tree, |relative| is_dev(stage, relative) == dev)?;
        let target = archive(cook, found, part);
        let _ = std::fs::remove_file(&target);
        if dev && files::walk(&tree)?.is_empty() {
            continue;
        }
        pkgar::create(&secret, &target, &tree)
            .map_err(|e| format!("packaging {}: {e}", found.name))?;
    }
    let _ = std::fs::remove_dir_all(&scratch);
    Ok(())
}

/// The key packages are signed with: made on first use, in
/// `target/cook/keys`. A repository will have its own.
pub fn keys(cook: &Cook) -> Result<(PathBuf, PathBuf), String> {
    let dir = cook.work.join("keys");
    let secret = dir.join("secret.toml");
    let public = dir.join("public.toml");
    if !secret.exists() || !public.exists() {
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let (public_file, secret_file) = pkgar_keys::SecretKeyFile::new();
        secret_file.save(&secret).map_err(|e| e.to_string())?;
        public_file.save(&public).map_err(|e| e.to_string())?;
    }
    Ok((secret, public))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_only_files_go_to_the_dev_part() {
        for dev in [
            "include/openssl/ssl.h",
            "lib/libssl.a",
            "lib/pkgconfig/libcurl.pc",
            "bin/curl-config",
            "share/man/man3/zlib.3",
            "share/wayland-protocols/stable/xdg-shell/xdg-shell.xml",
        ] {
            assert!(is_dev_named(Path::new(dev), false), "{dev}");
        }
        assert!(is_dev_named(Path::new("lib/libz.so"), true));
        assert!(!is_dev_named(Path::new("lib/libvulkan_virtio.so"), false));
        assert!(!is_dev_named(Path::new("lib/libz.so.1"), true));
        for runtime in [
            "bin/curl",
            "lib/libz.so.1.3",
            "share/ssl/cert.pem",
            "share/apps/assistant.toml",
            "share/man/man1/curl.1",
            "boot/jarvis-fs",
        ] {
            assert!(!is_dev_named(Path::new(runtime), false), "{runtime}");
        }
    }
}

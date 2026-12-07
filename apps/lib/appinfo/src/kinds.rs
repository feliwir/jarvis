//! What kind of file a file is: its MIME type, from its name and its
//! first bytes.
//!
//! As freedesktop's shared-mime-info has it, in small: each kind has the
//! endings its names have and the *magic* its contents start with (bytes
//! at an offset; RIFF and ISO media files name their kind by a FourCC
//! after a header, so those are matched there). A file is
//!
//! - the kind its content says, when that disagrees with its name (a PNG
//!   called `photo.dat`) or it has no ending, unless the name's kind is a
//!   kind of the content's (a `.docx` is a zip, more precisely);
//! - else the kind its name says, if that kind has no magic or its
//!   content has the magic (a text called `notes.png` is not a PNG);
//! - else text, if its first bytes read as UTF-8 text, or data.
//!
//! Kinds can be kinds of others (`parent`): a `.tar.gz` is gzip, JSON is
//! text. A program opens a kind it names, the kinds of it, a whole family
//! (`image/*`, where any ancestor counts: `text/*` takes JSON), or `*`.
//! Only the first [`SNIFF`] bytes are read.

use std::io::Read;
use std::path::Path;

/// How much of a file is read to tell its kind.
pub const SNIFF: usize = 4096;

/// Bytes at an offset.
type Magic = &'static [(usize, &'static [u8])];

/// A kind of file.
#[derive(Debug, PartialEq, Eq)]
pub struct Kind {
    /// Its MIME type.
    pub mime: &'static str,
    /// For people: "JPEG picture".
    pub name: &'static str,
    /// What it is a kind of, if anything.
    pub parent: Option<&'static str>,
    /// The endings of its names, lower case, without the first dot.
    pub endings: &'static [&'static str],
    /// The bytes it starts with: any one of these, each all of its
    /// (offset, bytes).
    pub magic: &'static [Magic],
}

macro_rules! kind {
    ($mime:literal, $name:literal, $parent:expr, [$($ending:literal),*], [$($magic:expr),*]) => {
        Kind {
            mime: $mime,
            name: $name,
            parent: $parent,
            endings: &[$($ending),*],
            magic: &[$($magic),*],
        }
    };
}

/// Text that is no kind in particular.
pub const TEXT: &Kind = &KINDS[0];
/// Bytes that are no kind in particular.
pub const DATA: &Kind = &KINDS[1];

/// The kinds known.
pub static KINDS: &[Kind] = &[
    kind!(
        "text/plain",
        "Text",
        None,
        ["txt", "text", "log", "conf", "cfg", "ini"],
        []
    ),
    kind!("application/octet-stream", "Data", None, ["bin"], []),
    // Pictures.
    kind!(
        "image/jpeg",
        "JPEG picture",
        None,
        ["jpg", "jpeg", "jpe", "jfif"],
        [&[(0, b"\xff\xd8\xff")]]
    ),
    kind!(
        "image/png",
        "PNG picture",
        None,
        ["png"],
        [&[(0, b"\x89PNG\r\n\x1a\n")]]
    ),
    kind!(
        "image/apng",
        "Animated PNG",
        Some("image/png"),
        ["apng"],
        []
    ),
    kind!(
        "image/gif",
        "GIF picture",
        None,
        ["gif"],
        [&[(0, b"GIF87a")], &[(0, b"GIF89a")]]
    ),
    kind!(
        "image/webp",
        "WebP picture",
        None,
        ["webp"],
        [&[(0, b"RIFF"), (8, b"WEBP")]]
    ),
    kind!(
        "image/bmp",
        "BMP picture",
        None,
        ["bmp", "dib"],
        [&[(0, b"BM")]]
    ),
    kind!(
        "image/vnd.microsoft.icon",
        "Icon",
        None,
        ["ico"],
        [&[(0, b"\0\0\x01\0")]]
    ),
    kind!(
        "image/tiff",
        "TIFF picture",
        None,
        ["tif", "tiff"],
        [&[(0, b"II*\0")], &[(0, b"MM\0*")]]
    ),
    kind!("image/x-tga", "TGA picture", None, ["tga"], []),
    kind!(
        "image/x-portable-anymap",
        "PNM picture",
        None,
        ["pnm", "pbm", "pgm", "ppm", "pam"],
        [
            &[(0, b"P1")],
            &[(0, b"P2")],
            &[(0, b"P3")],
            &[(0, b"P4")],
            &[(0, b"P5")],
            &[(0, b"P6")],
            &[(0, b"P7\n")]
        ]
    ),
    kind!("image/qoi", "QOI picture", None, ["qoi"], [&[(0, b"qoif")]]),
    kind!(
        "image/vnd.radiance",
        "Radiance HDR picture",
        None,
        ["hdr"],
        [&[(0, b"#?RADIANCE")], &[(0, b"#?RGBE")]]
    ),
    kind!(
        "image/x-exr",
        "OpenEXR picture",
        None,
        ["exr"],
        [&[(0, b"\x76\x2f\x31\x01")]]
    ),
    kind!(
        "image/vnd.ms-dds",
        "DDS texture",
        None,
        ["dds"],
        [&[(0, b"DDS ")]]
    ),
    kind!(
        "image/x-farbfeld",
        "Farbfeld picture",
        None,
        ["ff"],
        [&[(0, b"farbfeld")]]
    ),
    kind!(
        "image/avif",
        "AVIF picture",
        None,
        ["avif"],
        [&[(4, b"ftypavif")], &[(4, b"ftypavis")]]
    ),
    kind!(
        "image/heif",
        "HEIF picture",
        None,
        ["heic", "heif"],
        [
            &[(4, b"ftypheic")],
            &[(4, b"ftypheix")],
            &[(4, b"ftypheim")],
            &[(4, b"ftypmif1")]
        ]
    ),
    kind!(
        "image/svg+xml",
        "SVG drawing",
        Some("application/xml"),
        ["svg"],
        []
    ),
    // Archives and compressed files.
    kind!(
        "application/zip",
        "Zip archive",
        None,
        ["zip"],
        [&[(0, b"PK\x03\x04")], &[(0, b"PK\x05\x06")]]
    ),
    kind!(
        "application/java-archive",
        "Java archive",
        Some("application/zip"),
        ["jar"],
        []
    ),
    kind!(
        "application/x-7z-compressed",
        "7z archive",
        None,
        ["7z"],
        [&[(0, b"7z\xbc\xaf\x27\x1c")]]
    ),
    kind!(
        "application/vnd.rar",
        "RAR archive",
        None,
        ["rar"],
        [&[(0, b"Rar!\x1a\x07")]]
    ),
    kind!(
        "application/x-tar",
        "Tar archive",
        None,
        ["tar"],
        [&[(257, b"ustar")]]
    ),
    kind!(
        "application/gzip",
        "Gzip file",
        None,
        ["gz"],
        [&[(0, b"\x1f\x8b")]]
    ),
    kind!(
        "application/x-bzip2",
        "Bzip2 file",
        None,
        ["bz2"],
        [&[(0, b"BZh")]]
    ),
    kind!(
        "application/x-xz",
        "XZ file",
        None,
        ["xz"],
        [&[(0, b"\xfd7zXZ\0")]]
    ),
    kind!(
        "application/zstd",
        "Zstandard file",
        None,
        ["zst"],
        [&[(0, b"\x28\xb5\x2f\xfd")]]
    ),
    kind!(
        "application/x-compressed-tar",
        "Tar archive (gzip)",
        Some("application/gzip"),
        ["tar.gz", "tgz"],
        []
    ),
    kind!(
        "application/x-bzip2-compressed-tar",
        "Tar archive (bzip2)",
        Some("application/x-bzip2"),
        ["tar.bz2", "tbz2", "tbz"],
        []
    ),
    kind!(
        "application/x-xz-compressed-tar",
        "Tar archive (xz)",
        Some("application/x-xz"),
        ["tar.xz", "txz"],
        []
    ),
    kind!(
        "application/x-zstd-compressed-tar",
        "Tar archive (zstd)",
        Some("application/zstd"),
        ["tar.zst", "tzst"],
        []
    ),
    kind!(
        "application/vnd.debian.binary-package",
        "Debian package",
        None,
        ["deb"],
        [&[(0, b"!<arch>\ndebian")]]
    ),
    kind!(
        "application/x-iso9660-image",
        "Disk image",
        None,
        ["iso"],
        []
    ),
    // Documents.
    kind!(
        "application/pdf",
        "PDF document",
        None,
        ["pdf"],
        [&[(0, b"%PDF-")]]
    ),
    kind!(
        "application/postscript",
        "PostScript document",
        None,
        ["ps", "eps"],
        [&[(0, b"%!PS")]]
    ),
    kind!(
        "application/rtf",
        "RTF document",
        Some("text/plain"),
        ["rtf"],
        [&[(0, b"{\\rtf")]]
    ),
    kind!(
        "application/epub+zip",
        "EPUB book",
        Some("application/zip"),
        ["epub"],
        []
    ),
    kind!(
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "Word document",
        Some("application/zip"),
        ["docx"],
        []
    ),
    kind!(
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "Excel spreadsheet",
        Some("application/zip"),
        ["xlsx"],
        []
    ),
    kind!(
        "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        "PowerPoint presentation",
        Some("application/zip"),
        ["pptx"],
        []
    ),
    kind!(
        "application/vnd.oasis.opendocument.text",
        "OpenDocument text",
        Some("application/zip"),
        ["odt"],
        []
    ),
    kind!(
        "application/vnd.oasis.opendocument.spreadsheet",
        "OpenDocument spreadsheet",
        Some("application/zip"),
        ["ods"],
        []
    ),
    kind!(
        "application/vnd.sqlite3",
        "SQLite database",
        None,
        ["sqlite", "sqlite3", "db"],
        [&[(0, b"SQLite format 3\0")]]
    ),
    // Sound.
    kind!("audio/mpeg", "MP3 sound", None, ["mp3"], [&[(0, b"ID3")]]),
    kind!(
        "audio/flac",
        "FLAC sound",
        None,
        ["flac"],
        [&[(0, b"fLaC")]]
    ),
    kind!(
        "audio/ogg",
        "Ogg sound",
        None,
        ["ogg", "oga", "opus"],
        [&[(0, b"OggS")]]
    ),
    kind!(
        "audio/wav",
        "WAV sound",
        None,
        ["wav"],
        [&[(0, b"RIFF"), (8, b"WAVE")]]
    ),
    kind!(
        "audio/aiff",
        "AIFF sound",
        None,
        ["aif", "aiff"],
        [&[(0, b"FORM"), (8, b"AIFF")]]
    ),
    kind!(
        "audio/mp4",
        "MPEG-4 sound",
        None,
        ["m4a"],
        [&[(4, b"ftypM4A ")]]
    ),
    kind!(
        "audio/midi",
        "MIDI music",
        None,
        ["mid", "midi"],
        [&[(0, b"MThd")]]
    ),
    // Video.
    kind!(
        "video/mp4",
        "MPEG-4 video",
        None,
        ["mp4", "m4v"],
        [
            &[(4, b"ftypisom")],
            &[(4, b"ftypiso2")],
            &[(4, b"ftypmp41")],
            &[(4, b"ftypmp42")],
            &[(4, b"ftypavc1")],
            &[(4, b"ftypdash")],
            &[(4, b"ftypM4V ")]
        ]
    ),
    kind!(
        "video/quicktime",
        "QuickTime video",
        None,
        ["mov"],
        [&[(4, b"ftypqt  ")]]
    ),
    kind!(
        "video/x-matroska",
        "Matroska video",
        None,
        ["mkv"],
        [&[(0, b"\x1a\x45\xdf\xa3")]]
    ),
    kind!(
        "video/webm",
        "WebM video",
        Some("video/x-matroska"),
        ["webm"],
        []
    ),
    kind!(
        "video/x-msvideo",
        "AVI video",
        None,
        ["avi"],
        [&[(0, b"RIFF"), (8, b"AVI ")]]
    ),
    // Fonts.
    kind!(
        "font/ttf",
        "TrueType font",
        None,
        ["ttf"],
        [&[(0, b"\0\x01\0\0")], &[(0, b"true")]]
    ),
    kind!(
        "font/otf",
        "OpenType font",
        None,
        ["otf"],
        [&[(0, b"OTTO")]]
    ),
    kind!("font/woff", "WOFF font", None, ["woff"], [&[(0, b"wOFF")]]),
    kind!(
        "font/woff2",
        "WOFF2 font",
        None,
        ["woff2"],
        [&[(0, b"wOF2")]]
    ),
    // Programs.
    kind!(
        "application/x-executable",
        "Program",
        None,
        ["elf"],
        [&[(0, b"\x7fELF")]]
    ),
    kind!(
        "application/wasm",
        "WebAssembly module",
        None,
        ["wasm"],
        [&[(0, b"\0asm")]]
    ),
    kind!(
        "application/x-shellscript",
        "Shell script",
        Some("text/plain"),
        ["sh", "bash"],
        [
            &[(0, b"#!/bin/sh")],
            &[(0, b"#!/bin/bash")],
            &[(0, b"#!/usr/bin/env sh")],
            &[(0, b"#!/usr/bin/env bash")]
        ]
    ),
    // Texts with a form.
    kind!(
        "text/markdown",
        "Markdown text",
        Some("text/plain"),
        ["md", "markdown"],
        []
    ),
    kind!("text/csv", "CSV table", Some("text/plain"), ["csv"], []),
    kind!(
        "text/html",
        "Web page",
        Some("text/plain"),
        ["html", "htm"],
        []
    ),
    kind!("text/css", "Style sheet", Some("text/plain"), ["css"], []),
    kind!("application/json", "JSON", Some("text/plain"), ["json"], []),
    kind!(
        "application/xml",
        "XML",
        Some("text/plain"),
        ["xml"],
        [&[(0, b"<?xml ")]]
    ),
    kind!("application/toml", "TOML", Some("text/plain"), ["toml"], []),
    kind!(
        "application/yaml",
        "YAML",
        Some("text/plain"),
        ["yaml", "yml"],
        []
    ),
    kind!("text/rust", "Rust source", Some("text/plain"), ["rs"], []),
    kind!("text/x-c", "C source", Some("text/plain"), ["c", "h"], []),
    kind!(
        "text/x-c++",
        "C++ source",
        Some("text/plain"),
        ["cc", "cpp", "cxx", "hpp", "hh"],
        []
    ),
    kind!(
        "text/x-python",
        "Python script",
        Some("text/plain"),
        ["py"],
        []
    ),
    kind!(
        "text/javascript",
        "JavaScript",
        Some("text/plain"),
        ["js", "mjs"],
        []
    ),
];

/// The kind of MIME type `mime`, if known.
pub fn by_mime(mime: &str) -> Option<&'static Kind> {
    KINDS.iter().find(|kind| kind.mime == mime)
}

/// The kind a file named `name` is by its name: the one with its longest
/// ending.
pub fn by_name(name: &str) -> Option<&'static Kind> {
    let name = name.to_lowercase();
    KINDS
        .iter()
        .flat_map(|kind| kind.endings.iter().map(move |ending| (kind, *ending)))
        .filter(|(_, ending)| {
            name.len() > ending.len() + 1
                && name.ends_with(ending)
                && name.as_bytes()[name.len() - ending.len() - 1] == b'.'
        })
        .max_by_key(|(_, ending)| ending.len())
        .map(|(kind, _)| kind)
}

/// Whether `bytes` start with `kind`'s magic.
fn has_magic(kind: &Kind, bytes: &[u8]) -> bool {
    kind.magic.iter().any(|all| {
        all.iter()
            .all(|(offset, magic)| bytes.get(*offset..offset + magic.len()) == Some(magic))
    })
}

/// The kind `bytes` (a file's start) say, by their magic.
pub fn by_content(bytes: &[u8]) -> Option<&'static Kind> {
    // The most specific: the one with the longest magic.
    KINDS
        .iter()
        .filter(|kind| has_magic(kind, bytes))
        .max_by_key(|kind| {
            kind.magic
                .iter()
                .map(|all| all.iter().map(|(_, m)| m.len()).sum::<usize>())
                .max()
                .unwrap_or(0)
        })
}

/// Whether `bytes` read as text: UTF-8 (cut off at the end allowed),
/// without NUL bytes or other controls than whitespace.
pub fn looks_text(bytes: &[u8]) -> bool {
    let text = match std::str::from_utf8(bytes) {
        Ok(text) => text,
        Err(error) if error.error_len().is_none() => {
            std::str::from_utf8(&bytes[..error.valid_up_to()]).unwrap_or("")
        }
        Err(_) => return false,
    };
    !text
        .chars()
        .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t' | '\x0c' | '\x1b'))
}

/// The kinds `kind` is a kind of, nearest first, itself first.
pub fn ancestors(kind: &'static Kind) -> Vec<&'static Kind> {
    let mut out = vec![kind];
    let mut at = kind;
    while let Some(parent) = at.parent.and_then(by_mime) {
        if out.contains(&parent) {
            break;
        }
        out.push(parent);
        at = parent;
    }
    out
}

/// Whether `kind` is `other` or a kind of it.
pub fn is_a(kind: &'static Kind, other: &'static Kind) -> bool {
    ancestors(kind).contains(&other)
}

/// The kind of a file named `name` that starts with `bytes` (its first
/// [`SNIFF`] bytes, or all of it if shorter).
pub fn detect(name: &str, bytes: &[u8]) -> &'static Kind {
    let named = by_name(name);
    if bytes.is_empty() {
        return named.unwrap_or(TEXT);
    }
    if let Some(content) = by_content(bytes) {
        return match named {
            // The name is more precise: a .docx is a zip.
            Some(named) if is_a(named, content) => named,
            _ => content,
        };
    }
    match named {
        // A kind that has magic, without it: the name is wrong.
        Some(named) if named.magic.is_empty() => {
            // Texts with a form are text, else not that form.
            if is_a(named, TEXT) && !looks_text(bytes) {
                DATA
            } else {
                named
            }
        }
        _ if looks_text(bytes) => TEXT,
        _ => DATA,
    }
}

/// The kind of the file at `path`, from its name and first bytes. A file
/// that cannot be read is its name's kind.
pub fn of(path: &Path) -> &'static Kind {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut bytes = Vec::with_capacity(SNIFF);
    match std::fs::File::open(path) {
        Ok(file) => {
            if file.take(SNIFF as u64).read_to_end(&mut bytes).is_err() {
                return by_name(&name).unwrap_or(DATA);
            }
            detect(&name, &bytes)
        }
        Err(_) => by_name(&name).unwrap_or(DATA),
    }
}

/// Whether `pattern` may name kinds: `*`, `family/*`, or a MIME type.
pub fn is_pattern(pattern: &str) -> bool {
    if pattern == "*" {
        return true;
    }
    let Some((family, kind)) = pattern.split_once('/') else {
        return false;
    };
    let fine = |part: &str| {
        !part.is_empty()
            && part
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || "+-._".contains(c))
    };
    fine(family) && (kind == "*" || fine(kind))
}

/// How well `pattern` takes `kind`, if it does: its very type best, a
/// kind it is a kind of next (the nearer the better), its family after,
/// anything last.
pub fn fits(pattern: &str, kind: &'static Kind) -> Option<u32> {
    if pattern == "*" {
        return Some(0);
    }
    let ancestors = ancestors(kind);
    if let Some(family) = pattern.strip_suffix("/*") {
        return ancestors
            .iter()
            .any(|k| k.mime.split('/').next() == Some(family))
            .then_some(100);
    }
    ancestors
        .iter()
        .position(|k| k.mime == pattern)
        .map(|depth| 300 - depth as u32 * 10)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_table_is_sound() {
        for kind in KINDS {
            assert!(is_pattern(kind.mime), "{}", kind.mime);
            if let Some(parent) = kind.parent {
                assert!(
                    by_mime(parent).is_some(),
                    "{} has no parent {parent}",
                    kind.mime
                );
            }
            assert_eq!(
                KINDS.iter().filter(|k| k.mime == kind.mime).count(),
                1,
                "{}",
                kind.mime
            );
        }
        assert_eq!(TEXT.mime, "text/plain");
        assert_eq!(DATA.mime, "application/octet-stream");
    }

    #[test]
    fn content_wins_over_a_wrong_name() {
        let png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR";
        assert_eq!(detect("photo.dat", png).mime, "image/png");
        assert_eq!(detect("photo", png).mime, "image/png");
        assert_eq!(detect("photo.jpg", png).mime, "image/png");
        // A text called a PNG is text.
        assert_eq!(detect("notes.png", b"shopping list\n").mime, "text/plain");
        assert_eq!(
            detect("blob.png", b"\0\x01\x02\x03").mime,
            "application/octet-stream"
        );
    }

    #[test]
    fn names_refine_what_content_says() {
        let zip = b"PK\x03\x04\x14\0\0\0";
        assert_eq!(
            detect("letter.docx", zip).mime,
            "application/vnd.openxmlformats-officedocument.wordprocessingml.document"
        );
        assert_eq!(detect("app.jar", zip).mime, "application/java-archive");
        assert_eq!(detect("photos.zip", zip).mime, "application/zip");
        assert_eq!(detect("unnamed", zip).mime, "application/zip");
        assert_eq!(
            detect("backup.tar.gz", b"\x1f\x8b\x08\0").mime,
            "application/x-compressed-tar"
        );
        assert_eq!(detect("data.json", b"{\"a\": 1}").mime, "application/json");
        assert_eq!(
            detect("data.json", b"\0\0\0\0").mime,
            "application/octet-stream"
        );
        assert_eq!(detect("README", b"# Jarvis\n").mime, "text/plain");
        assert_eq!(detect("empty.md", b"").mime, "text/markdown");
    }

    #[test]
    fn fourccs_after_headers_are_read() {
        let riff = |fourcc: &[u8]| {
            let mut bytes = b"RIFF\x10\0\0\0".to_vec();
            bytes.extend_from_slice(fourcc);
            bytes
        };
        assert_eq!(detect("x", &riff(b"WEBP")).mime, "image/webp");
        assert_eq!(detect("x", &riff(b"WAVE")).mime, "audio/wav");
        assert_eq!(detect("x", &riff(b"AVI ")).mime, "video/x-msvideo");
        let ftyp = |brand: &[u8]| {
            let mut bytes = b"\0\0\0\x18ftyp".to_vec();
            bytes.extend_from_slice(brand);
            bytes
        };
        assert_eq!(detect("x", &ftyp(b"heic")).mime, "image/heif");
        assert_eq!(detect("x", &ftyp(b"avif")).mime, "image/avif");
        assert_eq!(detect("x", &ftyp(b"isom")).mime, "video/mp4");
        let mut tar = vec![0; 512];
        tar[257..262].copy_from_slice(b"ustar");
        assert_eq!(detect("backup", &tar).mime, "application/x-tar");
    }

    #[test]
    fn patterns_fit_kinds_best_first() {
        let png = by_mime("image/png").unwrap();
        let apng = by_mime("image/apng").unwrap();
        let json = by_mime("application/json").unwrap();
        assert_eq!(fits("image/png", png), Some(300));
        assert_eq!(fits("image/png", apng), Some(290));
        assert_eq!(fits("image/*", png), Some(100));
        assert_eq!(fits("text/*", json), Some(100));
        assert_eq!(fits("*", png), Some(0));
        assert_eq!(fits("text/*", png), None);
        assert_eq!(fits("image/jpeg", png), None);
        for good in ["*", "image/*", "image/svg+xml", "application/vnd.rar"] {
            assert!(is_pattern(good), "{good}");
        }
        for bad in ["", "image", "Image/png", "image/", "*/png", "a b/c"] {
            assert!(!is_pattern(bad), "{bad}");
        }
    }
}

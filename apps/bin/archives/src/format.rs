//! What kind of archive a file is, and reading through its compression.
//!
//! The first bytes decide (zip, 7z, and the compressions' own magic
//! numbers); a compressed stream is a tar archive if what it starts with
//! is a tar header, else one compressed file. The name decides only when
//! the bytes do not: a tar archive from before POSIX, say.

use std::fs::File;
use std::io::{self, BufReader, Read};
use std::path::Path;

/// How a stream is compressed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Compression {
    None,
    Gzip,
    Bzip2,
    Xz,
    Zstd,
}

impl Compression {
    pub fn name(self) -> &'static str {
        match self {
            Compression::None => "",
            Compression::Gzip => "gzip",
            Compression::Bzip2 => "bzip2",
            Compression::Xz => "xz",
            Compression::Zstd => "zstd",
        }
    }

    /// The file name's ending for one file compressed so.
    pub fn extension(self) -> &'static str {
        match self {
            Compression::None => "",
            Compression::Gzip => ".gz",
            Compression::Bzip2 => ".bz2",
            Compression::Xz => ".xz",
            Compression::Zstd => ".zst",
        }
    }

    fn from_magic(start: &[u8]) -> Option<Self> {
        if start.starts_with(&[0x1f, 0x8b]) {
            Some(Compression::Gzip)
        } else if start.starts_with(b"BZh") {
            Some(Compression::Bzip2)
        } else if start.starts_with(&[0xfd, b'7', b'z', b'X', b'Z', 0]) {
            Some(Compression::Xz)
        } else if start.starts_with(&[0x28, 0xb5, 0x2f, 0xfd]) {
            Some(Compression::Zstd)
        } else {
            None
        }
    }
}

/// A kind of archive.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Zip,
    SevenZip,
    Tar(Compression),
    /// One file, compressed.
    Single(Compression),
}

impl Format {
    /// As people call it: "tar.xz", "zip".
    pub fn name(self) -> String {
        match self {
            Format::Zip => "zip".into(),
            Format::SevenZip => "7z".into(),
            Format::Tar(Compression::None) => "tar".into(),
            Format::Tar(compression) => format!("tar{}", compression.extension()),
            Format::Single(compression) => format!("{} (one file)", compression.name()),
        }
    }

    /// The formats a new archive can have, by the ending of its name.
    pub fn for_new(name: &str) -> Option<Self> {
        let name = name.to_lowercase();
        WRITABLE
            .iter()
            .find(|(endings, _)| endings.iter().any(|ending| name.ends_with(ending)))
            .map(|&(_, format)| format)
    }
}

/// The formats new archives can be made in, with their names' endings
/// (the first is the usual one).
pub const WRITABLE: [(&[&str], Format); 7] = [
    (&[".zip"], Format::Zip),
    (&[".7z"], Format::SevenZip),
    (&[".tar.gz", ".tgz"], Format::Tar(Compression::Gzip)),
    (&[".tar.xz", ".txz"], Format::Tar(Compression::Xz)),
    (&[".tar.zst", ".tzst"], Format::Tar(Compression::Zstd)),
    (
        &[".tar.bz2", ".tbz2", ".tbz"],
        Format::Tar(Compression::Bzip2),
    ),
    (&[".tar"], Format::Tar(Compression::None)),
];

/// Every ending an archive's name may have, longest first, for the
/// name without it.
const ENDINGS: [&str; 18] = [
    ".tar.bz2", ".tar.zst", ".tar.gz", ".tar.xz", ".tbz2", ".tzst", ".tbz", ".tgz", ".txz", ".tar",
    ".zip", ".zst", ".bz2", ".7z", ".gz", ".xz", ".jar", ".tz",
];

/// `photos` for `photos.tar.gz`; the whole name if it has no archive's
/// ending.
pub fn stem(name: &str) -> &str {
    let lower = name.to_lowercase();
    for ending in ENDINGS {
        if lower.len() > ending.len() && lower.ends_with(ending) {
            return &name[..name.len() - ending.len()];
        }
    }
    name
}

/// What kind of archive the file at `path` is.
pub fn detect(path: &Path) -> Result<Format, String> {
    let mut file = File::open(path).map_err(|e| e.to_string())?;
    let mut start = Vec::new();
    (&mut file)
        .take(512)
        .read_to_end(&mut start)
        .map_err(|e| e.to_string())?;
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    if start.starts_with(b"PK\x03\x04") || start.starts_with(b"PK\x05\x06") {
        return Ok(Format::Zip);
    }
    if start.starts_with(&[b'7', b'z', 0xbc, 0xaf, 0x27, 0x1c]) {
        return Ok(Format::SevenZip);
    }
    if let Some(compression) = Compression::from_magic(&start) {
        // A tar archive inside, or one file?
        let mut stream = decompress(
            BufReader::new(File::open(path).map_err(|e| e.to_string())?),
            compression,
        )
        .map_err(|e| format!("this {} stream is damaged: {e}", compression.name()))?;
        let mut inner = Vec::new();
        (&mut stream)
            .take(512)
            .read_to_end(&mut inner)
            .map_err(|e| {
                damaged(format!(
                    "this {} stream is damaged: {e}",
                    compression.name()
                ))
            })?;
        return Ok(if is_tar_header(&inner) {
            Format::Tar(compression)
        } else {
            Format::Single(compression)
        });
    }
    if is_tar_header(&start) {
        return Ok(Format::Tar(Compression::None));
    }
    // A zip with something in front (a self-extracting program), or an
    // empty tar archive: the name says.
    if name.ends_with(".zip") || name.ends_with(".jar") {
        return Ok(Format::Zip);
    }
    if name.ends_with(".tar") && start.iter().all(|&b| b == 0) {
        return Ok(Format::Tar(Compression::None));
    }
    Err("this is not an archive this program knows (zip, 7z, tar, gzip, bzip2, xz or zstd)".into())
}

/// An error reading an archive, said plainly where it is one people
/// meet: an archive cut short.
pub fn damaged(error: String) -> String {
    if error.contains("unexpected end of file") || error.contains("failed to fill whole buffer") {
        "the archive ends too early: it is damaged or was not completely copied".into()
    } else {
        error
    }
}

/// Whether `block` is a tar header: "ustar" where POSIX puts it, or a
/// right checksum (archives from before POSIX).
fn is_tar_header(block: &[u8]) -> bool {
    if block.len() < 512 {
        return false;
    }
    if &block[257..262] == b"ustar" {
        return true;
    }
    let stored = std::str::from_utf8(&block[148..156])
        .ok()
        .map(|s| s.trim_matches(|c: char| c == '\0' || c == ' '))
        .and_then(|s| u32::from_str_radix(s, 8).ok());
    let Some(stored) = stored else {
        return false;
    };
    let sum: u32 = block
        .iter()
        .enumerate()
        .map(|(i, &b)| {
            if (148..156).contains(&i) {
                b' ' as u32
            } else {
                b as u32
            }
        })
        .sum();
    sum == stored && block[0] != 0
}

/// Reads `source` through `compression`.
pub fn decompress<'a, R: Read + Send + 'a>(
    source: R,
    compression: Compression,
) -> io::Result<Box<dyn Read + Send + 'a>> {
    Ok(match compression {
        Compression::None => Box::new(source),
        Compression::Gzip => Box::new(flate2::read::MultiGzDecoder::new(source)),
        Compression::Bzip2 => Box::new(bzip2::read::MultiBzDecoder::new(source)),
        Compression::Xz => Box::new(lzma_rust2::XzReader::new(source, true)),
        Compression::Zstd => Box::new(
            ruzstd::decoding::StreamingDecoder::new(source)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?,
        ),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_without_their_endings() {
        assert_eq!(stem("photos.tar.gz"), "photos");
        assert_eq!(stem("Photos.ZIP"), "Photos");
        assert_eq!(stem("notes.txt.xz"), "notes.txt");
        assert_eq!(stem("plain"), "plain");
        assert_eq!(stem(".zip"), ".zip");
    }

    #[test]
    fn new_archives_by_name() {
        assert_eq!(Format::for_new("a.ZIP"), Some(Format::Zip));
        assert_eq!(
            Format::for_new("a.tgz"),
            Some(Format::Tar(Compression::Gzip))
        );
        assert_eq!(
            Format::for_new("a.tar.zst"),
            Some(Format::Tar(Compression::Zstd))
        );
        assert_eq!(
            Format::for_new("a.tar"),
            Some(Format::Tar(Compression::None))
        );
        assert_eq!(Format::for_new("a.txt"), None);
        assert_eq!(Format::Tar(Compression::Xz).name(), "tar.xz");
    }
}

//! Packing files and folders into a new archive.
//!
//! The new archive's name says its kind. Each file or folder packed is
//! named in it from its own name down (packing `/home/a/photos` gives
//! `photos/...`). It is written beside its place under a `.part` name and
//! renamed once complete, so a stopped or failed packing leaves nothing
//! half-made, and an existing file is never replaced.

use std::fs::File;
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

use crate::format::{Compression, Format, WRITABLE};
use crate::job::{Counted, Progress};
use crate::listing::to_zip_time;

/// What packing did.
#[derive(Clone, Debug, Default)]
pub struct Report {
    pub archive: PathBuf,
    pub files: usize,
    pub folders: usize,
    /// Left out, with why.
    pub skipped: Vec<(String, String)>,
}

/// Something to pack.
struct Item {
    source: PathBuf,
    /// Its name in the archive.
    name: String,
    kind: ItemKind,
    size: u64,
}

enum ItemKind {
    File,
    Folder,
    Link(PathBuf),
}

/// The endings new archives' names may have, for messages.
pub fn endings() -> String {
    WRITABLE
        .iter()
        .map(|(endings, _)| endings[0])
        .collect::<Vec<_>>()
        .join(", ")
}

/// Packs `sources` into the new archive `archive`.
pub fn pack(sources: &[PathBuf], archive: &Path, progress: &Progress) -> Result<Report, String> {
    let name = archive
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let format = Format::for_new(&name)
        .ok_or_else(|| format!("the archive's name must end in {}", endings()))?;
    if std::fs::symlink_metadata(archive).is_ok() {
        return Err(format!("{} already exists", archive.display()));
    }
    if sources.is_empty() {
        return Err("nothing to pack".into());
    }
    let part = archive.with_file_name(format!("{name}.part"));
    let mut report = Report {
        archive: archive.to_path_buf(),
        ..Report::default()
    };
    let mut items = Vec::new();
    for source in sources {
        let metadata = std::fs::symlink_metadata(source)
            .map_err(|e| format!("cannot read {}: {e}", source.display()))?;
        let name = source
            .canonicalize()
            .ok()
            .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
            .ok_or_else(|| format!("{} has no name to pack it under", source.display()))?;
        gather(
            source,
            name,
            &metadata,
            archive,
            &part,
            &mut items,
            &mut report,
        );
    }
    let total: u64 = items.iter().map(|i| i.size).sum();
    let twice = format == Format::Tar(Compression::Zstd);
    progress.total.store(
        if twice { total * 2 } else { total }.max(1),
        Ordering::Relaxed,
    );
    let written = write(format, &items, &part, progress, &mut report);
    match written {
        Ok(()) => {
            std::fs::rename(&part, archive).map_err(|e| {
                let _ = std::fs::remove_file(&part);
                format!("cannot name it {}: {e}", archive.display())
            })?;
            Ok(report)
        }
        Err(why) => {
            let _ = std::fs::remove_file(&part);
            let _ = std::fs::remove_file(part.with_extension("part.tar"));
            Err(if progress.cancelled() {
                crate::job::CANCELLED.into()
            } else {
                why
            })
        }
    }
}

/// `source` and, for a folder, all below it, in order of their names.
fn gather(
    source: &Path,
    name: String,
    metadata: &std::fs::Metadata,
    archive: &Path,
    part: &Path,
    items: &mut Vec<Item>,
    report: &mut Report,
) {
    // Not the archive into itself.
    if same_file(source, archive) || same_file(source, part) {
        return;
    }
    let kind = if metadata.file_type().is_symlink() {
        match std::fs::read_link(source) {
            Ok(target) => ItemKind::Link(target),
            Err(error) => {
                report.skipped.push((name, error.to_string()));
                return;
            }
        }
    } else if metadata.is_dir() {
        ItemKind::Folder
    } else if metadata.is_file() {
        ItemKind::File
    } else {
        report
            .skipped
            .push((name, "devices and pipes are not packed".into()));
        return;
    };
    let folder = matches!(kind, ItemKind::Folder);
    items.push(Item {
        source: source.to_path_buf(),
        name: name.clone(),
        kind,
        size: if folder { 0 } else { metadata.len() },
    });
    if !folder {
        return;
    }
    let mut children: Vec<_> = match std::fs::read_dir(source) {
        Ok(entries) => entries.flatten().map(|e| e.path()).collect(),
        Err(error) => {
            report.skipped.push((name, error.to_string()));
            return;
        }
    };
    children.sort();
    for child in children {
        let Some(child_name) = child.file_name().map(|n| n.to_string_lossy().into_owned()) else {
            continue;
        };
        match std::fs::symlink_metadata(&child) {
            Ok(m) => gather(
                &child,
                format!("{name}/{child_name}"),
                &m,
                archive,
                part,
                items,
                report,
            ),
            Err(error) => report
                .skipped
                .push((format!("{name}/{child_name}"), error.to_string())),
        }
    }
}

fn same_file(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

fn mode(metadata: &std::fs::Metadata) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    metadata.permissions().mode() & 0o7777
}

fn write(
    format: Format,
    items: &[Item],
    part: &Path,
    progress: &Progress,
    report: &mut Report,
) -> Result<(), String> {
    let file = File::create(part).map_err(|e| format!("cannot write {}: {e}", part.display()))?;
    match format {
        Format::Zip => write_zip(BufWriter::new(file), items, progress, report),
        Format::SevenZip => write_7z(file, items, progress, report),
        Format::Tar(Compression::Zstd) => {
            // ruzstd compresses from a reader: the tar archive first,
            // beside, then compressed.
            drop(file);
            let tar_path = part.with_extension("part.tar");
            let tar_file = File::create(&tar_path).map_err(|e| e.to_string())?;
            let result = write_tar(BufWriter::new(tar_file), items, progress, report)
                .and_then(|writer| writer.into_inner().map_err(|e| e.to_string()).map(drop))
                .and_then(|()| compress_zstd(&tar_path, part, progress));
            let _ = std::fs::remove_file(&tar_path);
            result
        }
        Format::Tar(compression) => {
            let out = BufWriter::new(file);
            let finish = |e: io::Error| e.to_string();
            match compression {
                Compression::None => {
                    let out = write_tar(out, items, progress, report)?;
                    out.into_inner()
                        .map_err(|e| e.to_string())?
                        .sync_all()
                        .map_err(finish)
                }
                Compression::Gzip => {
                    let encoder =
                        flate2::write::GzEncoder::new(out, flate2::Compression::default());
                    let encoder = write_tar(encoder, items, progress, report)?;
                    let out = encoder.finish().map_err(finish)?;
                    out.into_inner()
                        .map_err(|e| e.to_string())?
                        .sync_all()
                        .map_err(finish)
                }
                Compression::Bzip2 => {
                    let encoder = bzip2::write::BzEncoder::new(out, bzip2::Compression::default());
                    let encoder = write_tar(encoder, items, progress, report)?;
                    let out = encoder.finish().map_err(finish)?;
                    out.into_inner()
                        .map_err(|e| e.to_string())?
                        .sync_all()
                        .map_err(finish)
                }
                Compression::Xz => {
                    let encoder =
                        lzma_rust2::XzWriter::new(out, lzma_rust2::XzOptions::with_preset(6))
                            .map_err(finish)?;
                    let encoder = write_tar(encoder, items, progress, report)?;
                    let out = encoder.finish().map_err(finish)?;
                    out.into_inner()
                        .map_err(|e| e.to_string())?
                        .sync_all()
                        .map_err(finish)
                }
                Compression::Zstd => unreachable!("handled above"),
            }
        }
        Format::Single(_) => Err("one compressed file is not made here: pack into tar".into()),
    }
}

fn write_tar<W: Write>(
    out: W,
    items: &[Item],
    progress: &Progress,
    report: &mut Report,
) -> Result<W, String> {
    let mut builder = tar::Builder::new(out);
    builder.follow_symlinks(false);
    let error = |name: &str, e: io::Error| format!("cannot pack {name}: {e}");
    for item in items {
        progress.check()?;
        progress.working_on(&item.name);
        match &item.kind {
            ItemKind::File => {
                let file = match File::open(&item.source) {
                    Ok(file) => file,
                    Err(e) => {
                        report.skipped.push((item.name.clone(), e.to_string()));
                        continue;
                    }
                };
                let metadata = file.metadata().map_err(|e| error(&item.name, e))?;
                let mut header = tar::Header::new_gnu();
                header.set_metadata(&metadata);
                header.set_size(metadata.len());
                // What is read is what the header says, even if the file
                // grows meanwhile.
                let data = Counted {
                    inner: BufReader::new(file).take(metadata.len()),
                    progress,
                };
                builder
                    .append_data(&mut header, &item.name, data)
                    .map_err(|e| error(&item.name, e))?;
                report.files += 1;
            }
            ItemKind::Folder | ItemKind::Link(_) => {
                builder
                    .append_path_with_name(&item.source, &item.name)
                    .map_err(|e| error(&item.name, e))?;
                if matches!(item.kind, ItemKind::Folder) {
                    report.folders += 1;
                } else {
                    report.files += 1;
                }
            }
        }
    }
    builder.into_inner().map_err(|e| e.to_string())
}

fn write_zip(
    out: BufWriter<File>,
    items: &[Item],
    progress: &Progress,
    report: &mut Report,
) -> Result<(), String> {
    use zip::write::SimpleFileOptions;
    let mut zip = zip::ZipWriter::new(out);
    let failed = |name: &str, e: &dyn std::fmt::Display| format!("cannot pack {name}: {e}");
    for item in items {
        progress.check()?;
        progress.working_on(&item.name);
        let metadata = match std::fs::symlink_metadata(&item.source) {
            Ok(m) => m,
            Err(e) => {
                report.skipped.push((item.name.clone(), e.to_string()));
                continue;
            }
        };
        let mut options = SimpleFileOptions::default()
            .unix_permissions(mode(&metadata))
            .large_file(item.size >= u32::MAX as u64);
        if let Ok(time) = metadata.modified() {
            options = options.last_modified_time(to_zip_time(time));
        }
        match &item.kind {
            ItemKind::Folder => {
                zip.add_directory(format!("{}/", item.name), options)
                    .map_err(|e| failed(&item.name, &e))?;
                report.folders += 1;
            }
            ItemKind::Link(target) => {
                zip.add_symlink(&item.name, target.to_string_lossy(), options)
                    .map_err(|e| failed(&item.name, &e))?;
                report.files += 1;
            }
            ItemKind::File => {
                let file = match File::open(&item.source) {
                    Ok(file) => file,
                    Err(e) => {
                        report.skipped.push((item.name.clone(), e.to_string()));
                        continue;
                    }
                };
                zip.start_file(
                    &item.name,
                    options.compression_method(zip::CompressionMethod::Deflated),
                )
                .map_err(|e| failed(&item.name, &e))?;
                io::copy(
                    &mut Counted {
                        inner: BufReader::new(file),
                        progress,
                    },
                    &mut zip,
                )
                .map_err(|e| failed(&item.name, &e))?;
                report.files += 1;
            }
        }
    }
    let out = zip.finish().map_err(|e| e.to_string())?;
    let file = out.into_inner().map_err(|e| e.to_string())?;
    file.sync_all().map_err(|e| e.to_string())
}

fn write_7z(
    out: File,
    items: &[Item],
    progress: &Progress,
    report: &mut Report,
) -> Result<(), String> {
    use sevenz_rust2::{ArchiveEntry, ArchiveWriter};
    let mut writer = ArchiveWriter::new(out).map_err(crate::listing::sevenz_error)?;
    for item in items {
        progress.check()?;
        progress.working_on(&item.name);
        match &item.kind {
            ItemKind::Folder => {
                writer
                    .push_archive_entry::<File>(
                        ArchiveEntry::from_path(&item.source, item.name.clone()),
                        None,
                    )
                    .map_err(crate::listing::sevenz_error)?;
                report.folders += 1;
            }
            ItemKind::Link(_) => report
                .skipped
                .push((item.name.clone(), "7z archives here keep no links".into())),
            ItemKind::File => {
                let file = match File::open(&item.source) {
                    Ok(file) => file,
                    Err(e) => {
                        report.skipped.push((item.name.clone(), e.to_string()));
                        continue;
                    }
                };
                writer
                    .push_archive_entry(
                        ArchiveEntry::from_path(&item.source, item.name.clone()),
                        Some(Counted {
                            inner: BufReader::new(file),
                            progress,
                        }),
                    )
                    .map_err(|e| {
                        if progress.cancelled() {
                            crate::job::CANCELLED.into()
                        } else {
                            crate::listing::sevenz_error(e)
                        }
                    })?;
                report.files += 1;
            }
        }
    }
    let out = writer.finish().map_err(|e| e.to_string())?;
    out.sync_all().map_err(|e| e.to_string())
}

/// ruzstd's compressor stops the program on a read or write error, so
/// it gets a reader and a writer that cannot fail: they remember the
/// first error (or being stopped), and end the data there.
fn compress_zstd(from: &Path, to: &Path, progress: &Progress) -> Result<(), String> {
    struct Source<'a, R> {
        inner: Counted<'a, R>,
        error: Option<io::Error>,
    }
    impl<R: Read> Read for Source<'_, R> {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            if self.error.is_some() {
                return Ok(0);
            }
            match self.inner.read(buffer) {
                Ok(n) => Ok(n),
                Err(e) => {
                    self.error = Some(e);
                    Ok(0)
                }
            }
        }
    }
    struct Drain<W> {
        inner: W,
        error: Option<io::Error>,
    }
    impl<W: Write> Write for Drain<W> {
        fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
            if self.error.is_none()
                && let Err(e) = self.inner.write_all(buffer)
            {
                self.error = Some(e);
            }
            Ok(buffer.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let mut source = Source {
        inner: Counted {
            inner: BufReader::new(File::open(from).map_err(|e| e.to_string())?),
            progress,
        },
        error: None,
    };
    let mut drain = Drain {
        inner: BufWriter::new(File::create(to).map_err(|e| e.to_string())?),
        error: None,
    };
    progress.working_on("compressing");
    ruzstd::encoding::compress(
        &mut source,
        &mut drain,
        ruzstd::encoding::CompressionLevel::Fastest,
    );
    if let Some(error) = source.error.or(drain.error) {
        return Err(error.to_string());
    }
    let file = drain.inner.into_inner().map_err(|e| e.to_string())?;
    file.sync_all().map_err(|e| e.to_string())
}

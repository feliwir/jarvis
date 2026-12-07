//! Packing, reading and extracting every format, extracting safely, and
//! the window drawn.

use super::*;
use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;

/// A folder of its own for a test, empty.
fn scratch(name: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!("archives-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&path);
    fs::create_dir_all(&path).unwrap();
    path
}

/// A small tree: text, bytes that compress badly, a program, an empty
/// folder and a link.
fn make_tree(root: &Path) -> PathBuf {
    let project = root.join("project");
    fs::create_dir_all(project.join("src/deep")).unwrap();
    fs::create_dir_all(project.join("empty")).unwrap();
    fs::write(
        project.join("README.md"),
        "# Project\n\nNotes.\n".repeat(50),
    )
    .unwrap();
    let mut noise = Vec::new();
    let mut x: u32 = 12345;
    for _ in 0..40_000 {
        x = x.wrapping_mul(1_103_515_245).wrapping_add(12345);
        noise.push((x >> 16) as u8);
    }
    fs::write(project.join("src/deep/noise.bin"), &noise).unwrap();
    fs::write(project.join("src/run.sh"), "#!/bin/sh\necho hi\n").unwrap();
    fs::set_permissions(
        project.join("src/run.sh"),
        fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    std::os::unix::fs::symlink("../README.md", project.join("src/readme")).unwrap();
    project
}

fn idle() -> job::Progress {
    job::Progress::default()
}

/// Every file under `root`, with its contents (a link: where it points).
fn contents(root: &Path) -> Vec<(String, Vec<u8>)> {
    let mut found = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(folder) = stack.pop() {
        for entry in fs::read_dir(&folder).unwrap().flatten() {
            let path = entry.path();
            let name = path.strip_prefix(root).unwrap().display().to_string();
            let meta = fs::symlink_metadata(&path).unwrap();
            if meta.file_type().is_symlink() {
                let target = fs::read_link(&path).unwrap();
                found.push((name, format!("-> {}", target.display()).into_bytes()));
            } else if meta.is_dir() {
                found.push((format!("{name}/"), Vec::new()));
                stack.push(path);
            } else {
                found.push((name, fs::read(&path).unwrap()));
            }
        }
    }
    found.sort();
    found
}

#[test]
fn every_format_packs_lists_and_extracts_back() {
    let root = scratch("round");
    let project = make_tree(&root);
    let want = contents(&project);
    for (endings, format) in WRITABLE {
        let archive = root.join(format!("project{}", endings[0]));
        let report = pack::pack(std::slice::from_ref(&project), &archive, &idle())
            .unwrap_or_else(|e| panic!("packing {}: {e}", endings[0]));
        assert!(!root.join(format!("project{}.part", endings[0])).exists());
        assert_eq!(format::detect(&archive).unwrap(), format, "{}", endings[0]);
        let listing = listing::read(&archive, format, &idle()).unwrap();
        let names: BTreeSet<&str> = listing.entries.iter().map(|e| e.path.as_str()).collect();
        assert!(names.contains("project/src/deep/noise.bin"), "{names:?}");
        assert!(names.contains("project/empty"), "{}: {names:?}", endings[0]);
        let noise = listing
            .entries
            .iter()
            .find(|e| e.path.ends_with("noise.bin"))
            .unwrap();
        assert_eq!(noise.size, 40_000);
        // Its one top folder becomes the folder beside it.
        let plan = extract::default_plan(&archive, &listing);
        assert_eq!(plan.strip.as_deref(), Some("project"));
        let out = root.join(format!("out{}", endings[0]));
        let plan = Plan {
            target: out.clone(),
            ..plan
        };
        let report2 = extract::extract(&archive, &listing, &|_| true, &plan, &idle()).unwrap();
        assert!(report2.skipped.is_empty(), "{:?}", report2.skipped);
        let mut got = contents(&out);
        let mut expected = want.clone();
        if format == Format::SevenZip {
            // 7z archives get no links here, and say so.
            assert_eq!(report.skipped.len(), 1);
            expected.retain(|(name, _)| name != "src/readme");
        } else {
            assert!(report.skipped.is_empty(), "{:?}", report.skipped);
        }
        got.retain(|(name, _)| !name.is_empty());
        assert_eq!(got, expected, "{}", endings[0]);
        let mode = fs::metadata(out.join("src/run.sh"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(
            mode & 0o111,
            0o111,
            "{} keeps the program runnable",
            endings[0]
        );
        let time = |p: &Path| fs::metadata(p).unwrap().modified().unwrap();
        let drift = time(&project.join("README.md"))
            .duration_since(time(&out.join("README.md")))
            .unwrap_or_else(|e| e.duration());
        assert!(drift.as_secs() <= 2, "{} keeps times", endings[0]);
    }
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn single_compressed_files_are_read() {
    let root = scratch("single");
    let text = b"one compressed file\n".repeat(200);
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    gz.write_all(&text).unwrap();
    let mut bz = bzip2::write::BzEncoder::new(Vec::new(), bzip2::Compression::default());
    bz.write_all(&text).unwrap();
    let mut xz =
        lzma_rust2::XzWriter::new(Vec::new(), lzma_rust2::XzOptions::with_preset(1)).unwrap();
    xz.write_all(&text).unwrap();
    let zst =
        ruzstd::encoding::compress_to_vec(&text[..], ruzstd::encoding::CompressionLevel::Fastest);
    for (ending, bytes) in [
        (".gz", gz.finish().unwrap()),
        (".bz2", bz.finish().unwrap()),
        (".xz", xz.finish().unwrap()),
        (".zst", zst),
    ] {
        let archive = root.join(format!("notes.txt{ending}"));
        fs::write(&archive, bytes).unwrap();
        let format = format::detect(&archive).unwrap();
        assert!(matches!(format, Format::Single(_)), "{ending}: {format:?}");
        let listing = listing::read(&archive, format, &idle()).unwrap();
        assert_eq!(listing.entries.len(), 1);
        assert_eq!(listing.entries[0].path, "notes.txt");
        assert_eq!(listing.entries[0].size, text.len() as u64);
        let plan = extract::default_plan(&archive, &listing);
        let report = extract::extract(&archive, &listing, &|_| true, &plan, &idle()).unwrap();
        assert_eq!(report.files, 1);
    }
    // The first beside it, then the others, not replacing it.
    assert_eq!(fs::read(root.join("notes.txt")).unwrap(), text);
    assert_eq!(fs::read(root.join("notes (2).txt")).unwrap(), text);
    assert_eq!(fs::read(root.join("notes (4).txt")).unwrap(), text);
    fs::remove_dir_all(&root).unwrap();
}

/// A tar header for `path`, written as is: the tar crate refuses paths
/// that climb out, and an attacker's archive would not.
fn raw_tar_entry(out: &mut Vec<u8>, path: &str, kind: tar::EntryType, link: &str, data: &[u8]) {
    let mut header = tar::Header::new_ustar();
    header.as_old_mut().name[..path.len()].copy_from_slice(path.as_bytes());
    header.as_old_mut().linkname[..link.len()].copy_from_slice(link.as_bytes());
    header.set_entry_type(kind);
    header.set_size(data.len() as u64);
    header.set_mode(0o644);
    header.set_cksum();
    out.extend_from_slice(header.as_bytes());
    out.extend_from_slice(data);
    out.resize(out.len().div_ceil(512) * 512, 0);
}

#[test]
fn nothing_is_extracted_outside_the_folder() {
    let root = scratch("escape");
    let mut tar = Vec::new();
    raw_tar_entry(&mut tar, "ok.txt", tar::EntryType::Regular, "", b"fine");
    raw_tar_entry(&mut tar, "../evil.txt", tar::EntryType::Regular, "", b"bad");
    raw_tar_entry(
        &mut tar,
        "a/../../evil2.txt",
        tar::EntryType::Regular,
        "",
        b"bad",
    );
    raw_tar_entry(
        &mut tar,
        "/tmp/evil3.txt",
        tar::EntryType::Regular,
        "",
        b"bad",
    );
    raw_tar_entry(&mut tar, "up", tar::EntryType::Symlink, "..", b"");
    raw_tar_entry(
        &mut tar,
        "up/evil4.txt",
        tar::EntryType::Regular,
        "",
        b"bad",
    );
    raw_tar_entry(&mut tar, "inside", tar::EntryType::Symlink, "ok.txt", b"");
    // A link to a folder inside is made, but nothing is written through it.
    raw_tar_entry(&mut tar, "real", tar::EntryType::Directory, "", b"");
    raw_tar_entry(&mut tar, "alias", tar::EntryType::Symlink, "real", b"");
    raw_tar_entry(
        &mut tar,
        "alias/through.txt",
        tar::EntryType::Regular,
        "",
        b"bad",
    );
    raw_tar_entry(&mut tar, "null", tar::EntryType::Char, "", b"");
    tar.extend_from_slice(&[0; 1024]);
    let archive = root.join("evil.tar");
    fs::write(&archive, &tar).unwrap();
    let format = format::detect(&archive).unwrap();
    let listing = listing::read(&archive, format, &idle()).unwrap();
    let target = root.join("in/side");
    let plan = Plan {
        target: target.clone(),
        strip: None,
        rename: None,
    };
    let report = extract::extract(&archive, &listing, &|_| true, &plan, &idle()).unwrap();
    let skipped: Vec<&str> = report.skipped.iter().map(|(p, _)| p.as_str()).collect();
    assert_eq!(
        skipped,
        [
            "../evil.txt",
            "a/../../evil2.txt",
            "/tmp/evil3.txt",
            "up",
            "alias/through.txt",
            "null"
        ]
    );
    // With the link refused, its folder is an ordinary one inside.
    assert_eq!(fs::read(target.join("up/evil4.txt")).unwrap(), b"bad");
    assert!(fs::read_dir(target.join("real")).unwrap().next().is_none());
    assert_eq!(fs::read(target.join("ok.txt")).unwrap(), b"fine");
    assert_eq!(
        fs::read_link(target.join("inside")).unwrap(),
        Path::new("ok.txt")
    );
    for evil in [
        "in/evil.txt",
        "evil.txt",
        "evil2.txt",
        "in/evil4.txt",
        "evil4.txt",
    ] {
        assert!(!root.join(evil).exists(), "{evil}");
    }

    // A zip's the same: its name climbs out; a link to outside.
    let archive = root.join("evil.zip");
    let mut zip = zip::ZipWriter::new(fs::File::create(&archive).unwrap());
    let options = zip::write::SimpleFileOptions::default();
    zip.start_file("../zip-evil.txt", options).unwrap();
    zip.write_all(b"bad").unwrap();
    zip.add_symlink("link", "/etc/passwd", options).unwrap();
    zip.start_file("good.txt", options).unwrap();
    zip.write_all(b"good").unwrap();
    zip.finish().unwrap();
    let listing = listing::read(&archive, Format::Zip, &idle()).unwrap();
    let report = extract::extract(&archive, &listing, &|_| true, &plan, &idle()).unwrap();
    assert_eq!(report.skipped.len(), 2, "{:?}", report.skipped);
    assert!(!root.join("in/zip-evil.txt").exists());
    assert!(fs::symlink_metadata(target.join("link")).is_err());
    assert_eq!(fs::read(target.join("good.txt")).unwrap(), b"good");
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn a_second_extraction_goes_beside_the_first() {
    let root = scratch("twice");
    fs::create_dir_all(root.join("loose")).unwrap();
    fs::write(root.join("loose/a.txt"), "a").unwrap();
    fs::write(root.join("loose/b.txt"), "b").unwrap();
    let archive = root.join("loose.zip");
    // Two files at the top: a folder named after the archive.
    pack::pack(
        &[root.join("loose/a.txt"), root.join("loose/b.txt")],
        &archive,
        &idle(),
    )
    .unwrap();
    let listing = listing::read(&archive, Format::Zip, &idle()).unwrap();
    for folder in ["loose (2)", "loose (3)"] {
        let plan = extract::default_plan(&archive, &listing);
        assert_eq!(plan.target, root.join(folder));
        assert_eq!(plan.strip, None);
        extract::extract(&archive, &listing, &|_| true, &plan, &idle()).unwrap();
        assert_eq!(fs::read(root.join(folder).join("b.txt")).unwrap(), b"b");
    }
    // Packing never replaces.
    assert!(pack::pack(&[root.join("loose")], &archive, &idle()).is_err());
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn not_an_archive_says_so() {
    let root = scratch("not");
    fs::write(root.join("text.txt"), "just some words, nothing packed").unwrap();
    let error = format::detect(&root.join("text.txt")).unwrap_err();
    assert!(error.contains("not an archive"), "{error}");
    // Cut short: damaged.
    let project = make_tree(&root);
    let archive = root.join("cut.tar.xz");
    pack::pack(&[project], &archive, &idle()).unwrap();
    let bytes = fs::read(&archive).unwrap();
    fs::write(&archive, &bytes[..bytes.len() / 2]).unwrap();
    // Found out when detecting it, or when reading it through.
    let error = format::detect(&archive)
        .and_then(|format| listing::read(&archive, format, &idle()).map(drop))
        .unwrap_err();
    assert!(error.contains("damaged"), "{error}");
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn stopping_ends_the_work_and_leaves_nothing() {
    let root = scratch("stop");
    let project = make_tree(&root);
    let archive = root.join("stopped.zip");
    let progress = idle();
    progress.cancel.store(true, Ordering::Relaxed);
    assert_eq!(
        pack::pack(&[project], &archive, &progress).unwrap_err(),
        job::CANCELLED
    );
    assert!(!archive.exists());
    assert!(!root.join("stopped.zip.part").exists());
    fs::remove_dir_all(&root).unwrap();
}

/// Drawing reads settings of the whole process (whether the view is
/// embedded, the window's size), which a test drawing at the same time
/// would change under it: one test draws at a time.
static DRAWING: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn draw(app: &Archives, name: &str) -> Vec<u8> {
    let _drawing = DRAWING.lock().unwrap_or_else(|e| e.into_inner());
    let (width, height) = app.size();
    let mut fonts = Fonts::new();
    let mut state = State::default();
    let pixels = render(
        app,
        Size::new(width as f64, height as f64),
        &mut fonts,
        &mut state,
    );
    if let Ok(folder) = std::env::var("UI_PNG") {
        let file = fs::File::create(Path::new(&folder).join(format!("{name}.png"))).unwrap();
        let mut encoder = png::Encoder::new(file, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder
            .write_header()
            .unwrap()
            .write_image_data(&pixels)
            .unwrap();
    }
    pixels
}

fn count(pixels: &[u8], color: [u8; 3]) -> usize {
    pixels.chunks(4).filter(|p| p[..3] == color).count()
}

#[test]
fn the_window_is_drawn() {
    let root = scratch("window");
    let project = make_tree(&root);
    let archive = root.join("project.tar.gz");
    pack::pack(&[project], &archive, &idle()).unwrap();

    let mut app = Archives::new();
    let start = draw(&app, "start");
    // The archive drawn in violet.
    assert!(count(&start, [0x8b, 0x5c, 0xf6]) > 500);

    app.open(&archive);
    while app.busy() {
        app.tick();
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(app.notice.is_none());
    assert_eq!(app.shown.len(), 1);
    app.update(Message::Enter("project/src".into()));
    let names: Vec<_> = app.shown.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, ["deep", "readme", "run.sh"]);
    app.update(Message::Toggle("project/src/run.sh".into()));
    let open = draw(&app, "open");
    // Folders are amber, the marked file's box blue.
    assert!(count(&open, [0xfb, 0xbf, 0x24]) > 20);

    // Extracting the marked file: on its own, in the folder typed.
    let target = root.join("picked");
    app.update(Message::EditTarget(target.display().to_string()));
    app.update(Message::Extract);
    while app.busy() {
        app.tick();
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let notice = app.notice.as_ref().unwrap();
    assert!(!notice.error, "{}", notice.text);
    assert!(target.join("run.sh").is_file(), "{}", notice.text);
    assert_eq!(fs::read_dir(&target).unwrap().count(), 1);
    draw(&app, "extracted");

    // Work under way.
    app.notice = None;
    app.work = Some(Work::Extracting(Job::start(|progress| {
        progress.total.store(100, Ordering::Relaxed);
        progress.done.store(42, Ordering::Relaxed);
        progress.working_on("project/src/deep/noise.bin");
        while !progress.cancelled() {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        Err(job::CANCELLED.to_string())
    })));
    let working = draw(&app, "progress");
    assert!(
        count(&working, [0x3b, 0x82, 0xf6]) > 100,
        "the bar is drawn"
    );
    app.update(Message::Stop);
    while app.busy() {
        app.tick();
    }

    app.update(Message::NewArchive);
    app.update(Message::Choose(3));
    assert!(app.pack.as_ref().unwrap().into.ends_with(".tar.xz"));
    draw(&app, "new");
    fs::remove_dir_all(&root).unwrap();
}

/// Small, as the assistant's chat shows it: while reading, then the
/// archive.
#[test]
fn the_compact_view_is_drawn() {
    let root = scratch("compact");
    let project = make_tree(&root);
    for i in 0..12 {
        fs::write(project.join(format!("photo-{i:02}.jpg")), vec![7; 1000 * i]).unwrap();
    }
    let archive = root.join("project.zip");
    pack::pack(&[project], &archive, &idle()).unwrap();

    let draw_small = |app: &Archives, name: &str| {
        let _drawing = DRAWING.lock().unwrap_or_else(|e| e.into_inner());
        ui::set_embedded(true);
        let (width, height) = app.embedded_size();
        let pixels = render(
            app,
            Size::new(width as f64, height as f64),
            &mut Fonts::new(),
            &mut State::default(),
        );
        ui::set_embedded(false);
        if let Ok(dir) = std::env::var("UI_PNG_DIR") {
            let file = fs::File::create(format!("{dir}/archives-{name}.png")).unwrap();
            let mut encoder = png::Encoder::new(file, width, height);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            encoder
                .write_header()
                .unwrap()
                .write_image_data(&pixels)
                .unwrap();
        }
        pixels
    };

    let mut app = Archives::new();
    app.open(&archive);
    draw_small(&app, "compact-reading");
    while app.busy() {
        app.tick();
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(app.listing.is_some());
    let pixels = draw_small(&app, "compact");
    // The archive's icon in violet, and folders in amber.
    assert!(count(&pixels, [0x8b, 0x5c, 0xf6]) > 100);
    assert!(count(&pixels, [0xfb, 0xbf, 0x24]) > 20);
    fs::remove_dir_all(&root).unwrap();
}

//! Tests against images made by `mke2fs`, checked by `e2fsck` after
//! writes. Skipped when the e2fsprogs tools are not installed.

extern crate std;

use std::format;
use std::path::PathBuf;
use std::process::Command;
use std::string::{String, ToString};
use std::vec::Vec;

use super::*;

fn tool(name: &str) -> Option<PathBuf> {
    ["/usr/sbin", "/sbin", "/usr/bin", "/bin"]
        .iter()
        .map(|dir| PathBuf::from(dir).join(name))
        .find(|path| path.exists())
}

/// A fresh image, filled from a directory built by `fill`.
fn image(block_size: u32, fill: impl FnOnce(&std::path::Path)) -> Option<Vec<u8>> {
    let mke2fs = tool("mke2fs")?;
    let dir = std::env::temp_dir().join(format!(
        "jarvis-ext2-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let content = dir.join("content");
    std::fs::create_dir_all(&content).unwrap();
    fill(&content);
    let file = dir.join("disk.img");
    let status = Command::new(mke2fs)
        .args([
            "-q",
            "-F",
            "-t",
            "ext2",
            "-O",
            "^dir_index,^resize_inode",
            "-b",
        ])
        .arg(block_size.to_string())
        .arg("-d")
        .arg(&content)
        .arg(&file)
        .arg("8M")
        .env("E2FSPROGS_FAKE_TIME", "1700000000")
        .status()
        .unwrap();
    assert!(status.success());
    let bytes = std::fs::read(&file).unwrap();
    std::fs::remove_dir_all(&dir).ok();
    Some(bytes)
}

/// Runs `e2fsck` over the image; returns its complaints, if any.
fn fsck(bytes: &[u8]) -> Option<String> {
    let e2fsck = tool("e2fsck")?;
    // Unique per call: tests run in parallel.
    static CALLS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let call = CALLS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let file =
        std::env::temp_dir().join(format!("jarvis-ext2-check-{}-{call}", std::process::id()));
    std::fs::write(&file, bytes).unwrap();
    let output = Command::new(e2fsck)
        .args(["-f", "-n"])
        .arg(&file)
        .output()
        .unwrap();
    std::fs::remove_file(&file).ok();
    (!output.status.success()).then(|| {
        String::from_utf8_lossy(&output.stdout).into_owned()
            + &String::from_utf8_lossy(&output.stderr)
    })
}

fn path(fs: &mut Ext2<Vec<u8>>, path: &str) -> Inode {
    path.split('/')
        .filter(|p| !p.is_empty())
        .fold(ROOT, |dir, name| fs.lookup(dir, name.as_bytes()).unwrap())
}

fn read_all(fs: &mut Ext2<Vec<u8>>, inode: Inode) -> Vec<u8> {
    let size = fs.stat(inode).unwrap().size as usize;
    let mut buffer = std::vec![0u8; size];
    assert_eq!(fs.read(inode, 0, &mut buffer).unwrap(), size);
    buffer
}

fn pattern(len: usize) -> Vec<u8> {
    (0..len).map(|i| (i * 7 % 251) as u8).collect()
}

#[test]
fn reads_what_mke2fs_wrote() {
    for block_size in [1024, 4096] {
        let Some(bytes) = image(block_size, |dir| {
            std::fs::write(dir.join("hello.txt"), "hello, ext2\n").unwrap();
            std::fs::create_dir(dir.join("models")).unwrap();
            // Large enough for double indirect blocks at 1 KiB blocks.
            std::fs::write(dir.join("models/big.bin"), pattern(1_500_000)).unwrap();
        }) else {
            return;
        };
        let mut fs = Ext2::open(bytes).unwrap();
        let hello = path(&mut fs, "/hello.txt");
        assert_eq!(read_all(&mut fs, hello), b"hello, ext2\n");
        let big = path(&mut fs, "/models/big.bin");
        assert_eq!(read_all(&mut fs, big), pattern(1_500_000));
        let stat = fs.stat(big).unwrap();
        assert_eq!((stat.kind, stat.links), (Kind::File, 1));
        // Reading from the middle.
        let mut part = [0u8; 10];
        fs.read(big, 1_000_000, &mut part).unwrap();
        assert_eq!(part[..], pattern(1_000_010)[1_000_000..]);
        let mut names = Vec::new();
        let mut index = 0;
        while let Some((name, _, kind)) = fs.read_dir(ROOT, index).unwrap() {
            names.push((String::from_utf8(name).unwrap(), kind));
            index += 1;
        }
        assert!(names.contains(&("hello.txt".into(), Kind::File)));
        assert!(names.contains(&("models".into(), Kind::Directory)));
        assert_eq!(fs.lookup(ROOT, b"missing"), Err(Error::NotFound));
    }
}

#[test]
fn writes_that_e2fsck_accepts() {
    for block_size in [1024, 4096] {
        let Some(bytes) = image(block_size, |dir| {
            std::fs::write(dir.join("old.txt"), "old").unwrap();
        }) else {
            return;
        };
        let mut fs = Ext2::open(bytes).unwrap();
        fs.now = 1_700_000_100;
        let (free_blocks, free_inodes) = fs.free();

        let docs = fs.mkdir(ROOT, b"docs", 0o755).unwrap();
        let note = fs.create(docs, b"note", 0o644).unwrap();
        fs.write(note, 0, b"first line\n").unwrap();
        fs.write(note, 11, b"second line\n").unwrap();
        assert_eq!(read_all(&mut fs, note), b"first line\nsecond line\n");

        // A file needing indirect blocks, then cut back.
        let big = fs.create(ROOT, b"big", 0o600).unwrap();
        fs.write(big, 0, &pattern(300_000)).unwrap();
        assert_eq!(read_all(&mut fs, big), pattern(300_000));
        fs.truncate(big, 5000).unwrap();
        assert_eq!(read_all(&mut fs, big), pattern(5000));
        // Growing again shows zeros, not old data.
        fs.write(big, 6000, b"x").unwrap();
        let back = read_all(&mut fs, big);
        assert!(back[5000..6000].iter().all(|&b| b == 0));

        // Many entries spill into more directory blocks.
        for i in 0..200 {
            let name = std::format!("file-with-a-long-name-{i:03}");
            fs.create(docs, name.as_bytes(), 0o644).unwrap();
        }
        assert_eq!(fs.create(docs, b"note", 0o644), Err(Error::Exists));
        fs.link(ROOT, b"note-link", note).unwrap();
        assert_eq!(fs.stat(note).unwrap().links, 2);
        let orphan = fs.rename(docs, b"note", ROOT, b"old.txt").unwrap();
        let old = orphan.expect("old.txt lost its only name");
        fs.release(old).unwrap();
        let renamed = path(&mut fs, "/old.txt");
        assert_eq!(read_all(&mut fs, renamed), b"first line\nsecond line\n");

        let sub = fs.mkdir(docs, b"sub", 0o700).unwrap();
        fs.rename(docs, b"sub", ROOT, b"moved").unwrap();
        assert_eq!(fs.lookup(sub, b"..").unwrap(), ROOT);
        assert_eq!(fs.unlink(ROOT, b"docs", true), Err(Error::NotEmpty));
        assert_eq!(fs.unlink(ROOT, b"moved", false), Err(Error::IsDirectory));

        if let Some(complaints) = fsck(fs.device()) {
            panic!("e2fsck at block size {block_size}:\n{complaints}");
        }

        // Remove everything new: the counts come back.
        for i in 0..200 {
            let name = std::format!("file-with-a-long-name-{i:03}");
            let (inode, unused) = fs.unlink(docs, name.as_bytes(), false).unwrap();
            assert!(unused);
            fs.release(inode).unwrap();
        }
        let (inode, _) = fs.unlink(ROOT, b"moved", true).unwrap();
        fs.release(inode).unwrap();
        let (inode, _) = fs.unlink(ROOT, b"docs", true).unwrap();
        fs.release(inode).unwrap();
        for name in [&b"big"[..], b"note-link", b"old.txt"] {
            let (inode, unused) = fs.unlink(ROOT, name, false).unwrap();
            if unused {
                fs.release(inode).unwrap();
            }
        }
        if let Some(complaints) = fsck(fs.device()) {
            panic!("e2fsck after removal at block size {block_size}:\n{complaints}");
        }
        // The original file is gone too; everything else is back.
        let (blocks, inodes) = fs.free();
        assert_eq!(inodes, free_inodes + 1);
        assert!(blocks >= free_blocks);
    }
}

#[test]
fn owners_are_where_linux_keeps_them() {
    let Some(bytes) = image(1024, |dir| {
        std::fs::write(dir.join("owned"), "x").unwrap();
    }) else {
        return;
    };
    let mut fs = Ext2::open(bytes).unwrap();
    let file = path(&mut fs, "/owned");
    // Above 65535, so the high halves count too.
    fs.set_owner(file, Some(70_001), Some(100)).unwrap();
    let stat = fs.stat(file).unwrap();
    assert_eq!((stat.uid, stat.gid), (70_001, 100));
    fs.set_owner(file, None, Some(200)).unwrap();
    assert_eq!(fs.stat(file).unwrap().uid, 70_001);
    if let Some(complaints) = fsck(fs.device()) {
        panic!("e2fsck:\n{complaints}");
    }
    // Linux's own tools read the same owner.
    let Some(debugfs) = tool("debugfs") else {
        return;
    };
    let image = std::env::temp_dir().join(format!("jarvis-ext2-owners-{}", std::process::id()));
    std::fs::write(&image, fs.device()).unwrap();
    let output = Command::new(debugfs)
        .args(["-R", "stat /owned"])
        .arg(&image)
        .output()
        .unwrap();
    let _ = std::fs::remove_file(&image);
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(text.contains("User: 70001"), "{text}");
    assert!(text.contains("Group:   200"), "{text}");
}

#[test]
fn refuses_bad_names_and_other_file_systems() {
    let Some(bytes) = image(1024, |_| {}) else {
        return;
    };
    let mut fs = Ext2::open(bytes).unwrap();
    for name in [&b""[..], b".", b"..", b"a/b", &[b'x'; 256]] {
        assert_eq!(fs.create(ROOT, name, 0o644), Err(Error::InvalidName));
    }
    assert!(matches!(
        Ext2::open(std::vec![0u8; 8192]),
        Err(Error::Unsupported)
    ));
}

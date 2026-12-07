use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use ui::{App as _, Fonts, Key, Size, State, render};

use super::*;
use crate::document::Document;
use crate::layout::{BACK, row_start, rows};

/// A folder of its own for a test.
fn folder(name: &str) -> PathBuf {
    let folder = std::env::temp_dir().join(format!("editor-test-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&folder);
    fs::create_dir_all(&folder).unwrap();
    folder
}

/// A small, repeatable source of numbers.
struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: u64) -> u64 {
        if n == 0 { 0 } else { self.next() % n }
    }
}

fn whole(document: &Document) -> Vec<u8> {
    document.bytes(0, document.len() as usize)
}

/// Waits for the editor's threads (counting, finding, saving).
fn settle(editor: &mut Editor) {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        editor.tick();
        let busy = editor.save.is_some()
            || editor.search.is_some()
            || editor.index.version != editor.document.version
            || !editor.index.done();
        if !busy {
            break;
        }
        assert!(Instant::now() < deadline, "the editor's work did not end");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn edits_and_their_undoing_match_a_plain_copy() {
    let folder = folder("pieces");
    let path = folder.join("file");
    let original: Vec<u8> = (0..200_000u32).map(|i| (i % 251) as u8).collect();
    fs::write(&path, &original).unwrap();
    let mut document = Document::open(&path).unwrap();
    let mut model = original.clone();
    // The texts after each step, to check undo and redo against.
    let hash = |bytes: &[u8]| {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        bytes.hash(&mut hasher);
        hasher.finish()
    };
    let mut history = vec![hash(&model)];
    let mut random = Random(0x9e3779b97f4a7c15);
    for step in 0..900 {
        let len = model.len() as u64;
        match random.below(10) {
            0..=3 => {
                let at = random.below(len + 1);
                let text: Vec<u8> = (0..random.below(20) + 1)
                    .map(|_| random.next() as u8)
                    .collect();
                document.replace(at, 0, &text, random.below(2) == 0, at);
                model.splice(at as usize..at as usize, text);
            }
            4..=6 => {
                let at = random.below(len + 1);
                let n = random.below(500).min(len - at);
                document.replace(at, n, b"", false, at);
                model.drain(at as usize..(at + n) as usize);
            }
            7 => {
                // Copied pieces put back elsewhere.
                let at = random.below(len + 1);
                let n = random.below(5000).min(len - at);
                let pieces = document.pieces_of(at, n);
                let copied = model[at as usize..(at + n) as usize].to_vec();
                let to = random.below(len + 1);
                document.replace_with_pieces(to, 0, &pieces, to);
                model.splice(to as usize..to as usize, copied);
            }
            8 => {
                if document.undo().is_some() {
                    // A step may hold several edits (typing on): find
                    // which text it went back to.
                    let now = whole(&document);
                    assert!(
                        history.contains(&hash(&now)),
                        "step {step}: undo gave a text never seen"
                    );
                    model = now;
                }
                continue;
            }
            _ => {
                if document.redo().is_some() {
                    let now = whole(&document);
                    assert!(
                        history.contains(&hash(&now)),
                        "step {step}: redo gave a text never seen"
                    );
                    model = now;
                }
                continue;
            }
        }
        assert_eq!(document.len(), model.len() as u64, "step {step}");
        history.push(hash(&model));
        if step % 50 == 0 {
            assert_eq!(whole(&document), model, "step {step}");
            // Reads that start and end anywhere.
            for _ in 0..20 {
                let at = random.below(model.len() as u64 + 1);
                let n = random.below(3000) as usize;
                let end = (at as usize + n).min(model.len());
                assert_eq!(
                    document.bytes(at, n),
                    model[at as usize..end],
                    "step {step}"
                );
            }
        }
    }
    assert_eq!(whole(&document), model);
    // Everything undone is the file again.
    while document.undo().is_some() {}
    assert_eq!(whole(&document), original);
    assert!(!document.modified());
    fs::remove_dir_all(&folder).unwrap();
}

#[test]
fn typing_keeps_the_pieces_few() {
    let mut document = Document::empty();
    for (i, c) in b"hello, world".iter().enumerate() {
        document.replace(i as u64, 0, &[*c], true, i as u64);
    }
    assert_eq!(whole(&document), b"hello, world");
    assert_eq!(document.content().piece_count(), 1);
    // One undo step for the typing.
    document.undo();
    assert_eq!(document.len(), 0);
    document.redo();
    assert_eq!(whole(&document), b"hello, world");
}

fn document_of(bytes: &[u8]) -> Document {
    let mut document = Document::empty();
    document.replace(0, 0, bytes, false, 0);
    document
}

#[test]
fn rows_wrap_and_show_what_is_not_text() {
    let document = document_of(b"ab\tc\r\nxyz\x01\xff\xe2\x82\xacend");
    let shown = rows(&document, 0, 80, 10);
    assert_eq!(shown.len(), 2);
    let first = &shown[0];
    assert_eq!(first.line_break, Some(4));
    assert_eq!(first.end, 6);
    let text: String = first.cells.iter().map(|c| c.character).collect();
    assert_eq!(text, "ab c");
    // The tab reaches column 4.
    assert_eq!(first.cells[2].width, 2);
    assert_eq!(first.cells[3].column, 4);
    let second: String = shown[1].cells.iter().map(|c| c.character).collect();
    assert_eq!(second, "xyz·�€end");
    // Wrapped at 4 columns.
    let narrow = rows(&document_of(b"abcdefghij\n"), 0, 4, 10);
    let starts: Vec<u64> = narrow.iter().map(|r| r.start).collect();
    // ...and an empty row after the last line break, for the cursor.
    assert_eq!(starts, [0, 4, 8, 11]);
    assert_eq!(narrow[3].cells.len(), 0);
}

#[test]
fn rows_found_going_back_are_those_going_forward() {
    let mut random = Random(42);
    let mut text = Vec::new();
    for _ in 0..3000 {
        match random.below(12) {
            0 => text.push(b'\n'),
            1 => text.extend_from_slice(b"\r\n"),
            2 => text.push(b'\t'),
            3 => text.extend_from_slice("ü".as_bytes()),
            4 => text.push(0xff),
            _ => text.push(b'a' + random.below(26) as u8),
        }
    }
    let document = document_of(&text);
    let columns = 13;
    let all = rows(&document, 0, columns, usize::MAX / 64);
    for row in &all {
        for offset in row.start..row.end {
            assert_eq!(
                row_start(&document, offset, columns),
                row.start,
                "at {offset}"
            );
        }
    }
    // The rows follow each other with nothing between.
    for pair in all.windows(2) {
        assert_eq!(pair[0].end, pair[1].start);
    }
}

/// A file of `len` bytes from `fill`, written in large steps.
fn big_file(path: &Path, len: u64, fill: impl Fn(u64, &mut [u8])) {
    let mut file = fs::File::create(path).unwrap();
    let mut buffer = vec![0; 1 << 20];
    let mut at = 0;
    while at < len {
        let n = ((len - at) as usize).min(buffer.len());
        fill(at, &mut buffer[..n]);
        file.write_all(&buffer[..n]).unwrap();
        at += n as u64;
    }
}

#[test]
fn a_line_of_many_megabytes_is_no_trouble() {
    let folder = folder("long-line");
    let path = folder.join("one-line.txt");
    let len = 48 << 20;
    big_file(&path, len, |at, buffer| {
        for (i, byte) in buffer.iter_mut().enumerate() {
            *byte = b'a' + ((at + i as u64) % 26) as u8;
        }
    });
    let mut editor = Editor::open(&path).unwrap();
    assert_eq!(editor.mode, Mode::Text);
    editor.set_view(100, 30, 16);
    // Its middle: rows there, cut as if from a multiple of their width.
    editor.scroll_to(0.5);
    assert_eq!(editor.top % 100, 0);
    let shown = editor.visible_rows();
    assert_eq!(shown.len(), 30);
    assert!(shown.iter().all(|r| r.end - r.start == 100));
    // Up and down, Home and End, keep to bounded reads.
    editor.move_to(editor.top + 250, false);
    editor.key(Key::Up);
    assert_eq!(editor.cursor, editor.top + 150);
    editor.key(Key::PageDown);
    // No line break near: End and Home go to the row's ends.
    editor.key(Key::End);
    assert_eq!(editor.cursor % 100, 99);
    editor.key(Key::Home);
    assert_eq!(editor.cursor % 100, 0);
    editor.modifiers.control = true;
    editor.key(Key::End);
    assert_eq!(editor.cursor, len);
    editor.key(Key::Home);
    editor.modifiers.control = false;
    assert_eq!(editor.cursor, 0);
    // Typing in the middle.
    editor.move_to(len / 2, false);
    editor.type_text("XYZ");
    let before = b'a' + ((len / 2 - 1) % 26) as u8;
    let after = b'a' + (len / 2 % 26) as u8;
    assert_eq!(
        editor.document.bytes(len / 2 - 1, 5),
        [before, b'X', b'Y', b'Z', after]
    );
    assert_eq!(&editor.document.bytes(len / 2, 3), b"XYZ");
    settle(&mut editor);
    assert_eq!(editor.index.lines(), 1);
    assert_eq!(editor.position().0, Some(1));
    fs::remove_dir_all(&folder).unwrap();
}

#[test]
fn many_lines_are_counted_and_found() {
    let folder = folder("lines");
    let path = folder.join("log.txt");
    let mut text = Vec::new();
    let lines = 600_000u64;
    for line in 0..lines {
        writeln!(text, "line {line} of the log, with some words after it").unwrap();
    }
    fs::write(&path, &text).unwrap();
    assert!(text.len() as u64 > index::AT_ONCE, "counted on a thread");
    let mut editor = Editor::open(&path).unwrap();
    editor.set_view(80, 20, 16);
    editor.go_to("543210");
    settle(&mut editor);
    assert_eq!(editor.index.lines(), lines + 1);
    let expect = format!("line {} of", 543_209);
    assert_eq!(
        editor.document.bytes(editor.cursor, expect.len()),
        expect.as_bytes()
    );
    assert_eq!(editor.position(), (Some(543_210), Some(1)));
    assert_eq!(editor.top, editor.cursor);
    // Past the end.
    editor.go_to("999999999");
    settle(&mut editor);
    assert_eq!(
        editor.notice.as_deref(),
        Some("There are only 600001 lines.")
    );
    // Finding, from the cursor and round past the end.
    editor.move_to(0, false);
    editor.find("line 599999 of", false);
    settle(&mut editor);
    let (start, end) = editor.selection().unwrap();
    assert_eq!(
        editor.document.bytes(start, (end - start) as usize),
        b"line 599999 of"
    );
    editor.find("line 3 of", true);
    settle(&mut editor);
    assert_eq!(editor.position().0, Some(4));
    editor.find("not in the file", true);
    settle(&mut editor);
    assert_eq!(editor.notice.as_deref(), Some("Not found."));
    fs::remove_dir_all(&folder).unwrap();
}

#[test]
fn binary_files_open_as_hex_and_are_edited_by_digits() {
    let folder = folder("binary");
    let path = folder.join("data.bin");
    let bytes: Vec<u8> = (0..=255u8).cycle().take(1000).collect();
    fs::write(&path, &bytes).unwrap();
    let mut editor = Editor::open(&path).unwrap();
    assert_eq!(editor.mode, Mode::Hex);
    editor.set_view(80, 10, 16);
    editor.move_to(16, false);
    // Typing over: two digits a byte.
    editor.type_text("abcd");
    assert_eq!(editor.document.bytes(16, 3), [0xab, 0xcd, 18]);
    assert_eq!(editor.cursor, 18);
    // Inserting.
    editor.key(Key::Insert);
    editor.type_text("7");
    assert_eq!(editor.document.bytes(18, 2), [0x70, 18]);
    editor.type_text("f");
    assert_eq!(editor.document.bytes(18, 2), [0x7f, 18]);
    editor.key(Key::Backspace);
    editor.undo();
    editor.undo();
    assert_eq!(editor.document.bytes(16, 3), [16, 17, 18]);
    // Finding bytes by hex.
    editor.move_to(0, false);
    editor.find("fe ff 00", false);
    settle(&mut editor);
    assert_eq!(editor.selection(), Some((254, 257)));
    editor.go_to("3e8");
    assert_eq!(editor.cursor, 1000);
    // Scrolling stops at the last row.
    editor.scroll(1000);
    assert_eq!(editor.top, 992);
    fs::remove_dir_all(&folder).unwrap();
}

#[test]
fn a_huge_sparse_file_opens_at_once() {
    let folder = folder("sparse");
    let path = folder.join("disk.img");
    let file = fs::File::create(&path).unwrap();
    let len: u64 = 8 << 30;
    file.set_len(len).unwrap();
    drop(file);
    let started = Instant::now();
    let mut editor = Editor::open(&path).unwrap();
    editor.set_view(80, 30, 16);
    assert_eq!(editor.mode, Mode::Hex);
    editor.modifiers.control = true;
    editor.key(Key::End);
    editor.modifiers.control = false;
    assert_eq!(editor.cursor, len);
    editor.type_text("41");
    assert_eq!(editor.len(), len + 1);
    editor.scroll_to(0.3);
    editor.toggle_mode();
    assert_eq!(editor.visible_rows().len(), 30);
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "took {:?}",
        started.elapsed()
    );
    // Copying it all copies nothing.
    editor.select_all();
    editor.copy();
    editor.paste();
    assert_eq!(editor.len(), len + 1);
    assert!(editor.clipboard.len() <= 2);
    fs::remove_dir_all(&folder).unwrap();
}

#[test]
fn saving_writes_the_edits_and_keeps_the_file_safe() {
    let folder = folder("save");
    let path = folder.join("notes.txt");
    fs::write(&path, "first line\r\nsecond line\r\n").unwrap();
    let mut editor = Editor::open(&path).unwrap();
    assert!(editor.crlf);
    editor.set_view(80, 20, 16);
    editor.modifiers.control = true;
    editor.key(Key::End);
    editor.modifiers.control = false;
    editor.type_text("third");
    editor.key(Key::Enter);
    editor.move_to(0, false);
    editor.modifiers.shift = true;
    editor.key(Key::End);
    editor.modifiers.shift = false;
    editor.copy();
    assert!(editor.document.modified());
    editor.save_to(path.clone());
    settle(&mut editor);
    assert_eq!(editor.notice.as_deref(), Some("Saved."));
    assert!(!editor.document.modified());
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        "first line\r\nsecond line\r\nthird\r\n"
    );
    // What was copied is still there to paste.
    editor.modifiers.control = true;
    editor.key(Key::End);
    editor.modifiers.control = false;
    editor.paste();
    assert_eq!(
        String::from_utf8(whole(&editor.document)).unwrap(),
        "first line\r\nsecond line\r\nthird\r\nfirst line"
    );
    // No file left behind.
    assert_eq!(fs::read_dir(&folder).unwrap().count(), 1);
    // Saving into a folder that is not there fails, and says so.
    editor.save_to(folder.join("missing").join("x.txt"));
    settle(&mut editor);
    assert!(editor.notice.as_deref().unwrap().starts_with("Cannot save"));
    assert!(editor.document.modified());
    fs::remove_dir_all(&folder).unwrap();
}

#[test]
fn a_file_that_shrinks_on_disk_is_told_not_fatal() {
    let folder = folder("shrink");
    let path = folder.join("log.txt");
    fs::write(&path, vec![b'x'; 300_000]).unwrap();
    let mut editor = Editor::open(&path).unwrap();
    editor.set_view(80, 20, 16);
    fs::OpenOptions::new()
        .write(true)
        .open(&path)
        .unwrap()
        .set_len(10)
        .unwrap();
    editor.scroll_to(0.9);
    let shown = editor.visible_rows();
    assert!(!shown.is_empty());
    editor.tick();
    assert!(
        editor
            .notice
            .as_deref()
            .unwrap()
            .contains("changed on disk")
    );
    fs::remove_dir_all(&folder).unwrap();
}

#[test]
fn looking_back_is_bounded() {
    // A line longer than BACK: going back stays near where it is.
    let mut text = vec![b'x'; (BACK * 3) as usize];
    text.push(b'\n');
    let document = document_of(&text);
    let start = row_start(&document, BACK * 2 + 5, 50);
    assert_eq!(start, (BACK * 2 + 5) / 50 * 50);
}

fn draw(app: &App, name: &str) -> Vec<u8> {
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

#[test]
fn the_window_is_drawn() {
    let folder = folder("draw");
    let path = folder.join("main.rs");
    fs::write(&path, include_str!("main.rs")).unwrap();
    let mut editor = Editor::open(&path).unwrap();
    editor.set_view(100, 30, 16);
    editor.move_to(40, false);
    editor.modifiers.shift = true;
    editor.key(Key::Down);
    editor.modifiers.shift = false;
    settle(&mut editor);
    let mut app = App::new(editor);
    let text = draw(&app, "editor-text");
    assert!(text.chunks(4).any(|p| p[3] == 255));
    app.update(Message::ToggleMode);
    app.update(Message::ShowBar(Bar::Find));
    draw(&app, "editor-hex");
    let binary = folder.join("data.bin");
    fs::write(&binary, (0..=255u8).collect::<Vec<u8>>()).unwrap();
    app.path = binary.display().to_string();
    app.update(Message::Open);
    assert_eq!(app.editor.borrow().mode, Mode::Hex);
    draw(&app, "editor-binary");
    fs::remove_dir_all(&folder).unwrap();
}

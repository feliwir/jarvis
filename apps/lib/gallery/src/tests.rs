use std::path::PathBuf;
use std::time::Duration;

use gfx::{Fonts, Size};
use image::{Rgb, RgbImage};
use ui::{App, Element, State, column, render};

use crate::thumbs::{make, square_for_tests};
use crate::*;

/// A folder of its own for test `name`.
fn folder(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("gallery-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A picture 300 by 200: red, a white square at (200, 50) 60 wide.
fn picture(dir: &std::path::Path) -> PathBuf {
    let mut rgb = RgbImage::from_pixel(300, 200, Rgb([200, 0, 0]));
    for y in 50..110 {
        for x in 200..260 {
            rgb.put_pixel(x, y, Rgb([255, 255, 255]));
        }
    }
    let path = dir.join("red.png");
    rgb.save(&path).unwrap();
    path
}

#[test]
fn squares_stay_inside_the_picture() {
    // The middle of the whole.
    assert_eq!(square_for_tests([0, 0, 300, 200], 300, 200), (50, 0, 200));
    // A face near the edge: moved in.
    assert_eq!(
        square_for_tests([250, 150, 100, 100], 300, 200),
        (200, 100, 100)
    );
    // Larger than the picture: as large as it can be, around the same
    // middle as far as the picture goes.
    assert_eq!(square_for_tests([0, 0, 500, 500], 300, 200), (100, 0, 200));
}

#[test]
fn faces_are_cut_round_and_pictures_rounded() {
    let dir = folder("cut");
    let path = picture(&dir);
    // The white square, as a face: white in the middle, nothing in the
    // corners.
    let face = Key::face(&path, [200.0, 50.0, 60.0, 60.0], 20.0);
    assert_eq!(face.shape, Shape::Circle);
    let made = make(&face, &[]).unwrap();
    assert_eq!((made.width(), made.height()), (40, 40));
    assert_eq!(made.get_pixel(20, 20).0, [255, 255, 255, 255]);
    assert_eq!(made.get_pixel(0, 0).0[3], 0);
    // The whole picture: its middle (red), the corners rounded off.
    let whole = make(&Key::picture(&path, 50.0), &[]).unwrap();
    assert_eq!((whole.width(), whole.height()), (100, 100));
    assert_eq!(whole.get_pixel(10, 50).0, [200, 0, 0, 255]);
    assert!(whole.get_pixel(0, 0).0[3] < 255);
    assert!(make(&Key::picture(dir.join("none.png"), 50.0), &[]).is_err());
}

#[test]
fn thumbnails_are_made_kept_and_kept_on_disk() {
    let dir = folder("kept");
    let path = picture(&dir);
    let cache = dir.join("cache");
    let thumbs = Thumbnails::with_cache(Some(cache.clone()));
    let key = Key::picture(&path, 40.0);
    let gone = Key::picture(dir.join("gone.jpg"), 40.0);
    assert!(matches!(thumbs.get(&key), Thumb::Loading));
    assert!(matches!(thumbs.get(&gone), Thumb::Loading));
    thumbs.settle(Duration::from_secs(10));
    assert!(matches!(thumbs.get(&key), Thumb::Ready(_)));
    assert!(matches!(thumbs.get(&gone), Thumb::Failed));
    assert_eq!(std::fs::read_dir(&cache).unwrap().count(), 1);
    // Another program: read from disk.
    let again = Thumbnails::with_cache(Some(cache));
    let _ = again.get(&key);
    again.settle(Duration::from_secs(10));
    assert!(matches!(again.get(&key), Thumb::Ready(_)));
}

struct Shown {
    thumbs: Thumbnails,
    keys: Vec<Key>,
}

impl App for Shown {
    type Message = usize;
    fn title(&self) -> String {
        "gallery".into()
    }
    fn update(&mut self, _: usize) {}
    fn view(&self) -> Element<usize> {
        column(
            0.0,
            vec![
                gallery(&self.thumbs, self.keys.clone(), 64.0)
                    .on_press(|n| n)
                    .selected(Some(1))
                    .el(),
            ],
        )
        .el()
    }
}

#[test]
fn a_gallery_lays_its_tiles_out_in_rows() {
    let dir = folder("grid");
    let path = picture(&dir);
    let inner = Gallery::<usize>::inner(64.0);
    let mut keys: Vec<Key> = (0..5).map(|_| Key::picture(&path, inner)).collect();
    keys.push(Key::face(&path, [200.0, 50.0, 60.0, 60.0], inner));
    let app = Shown {
        thumbs: Thumbnails::with_cache(None),
        keys,
    };
    let size = Size::new(200.0, 160.0);
    let mut fonts = Fonts::new();
    let mut state = State::default();
    let _ = render(&app, size, &mut fonts, &mut state);
    app.thumbs.settle(Duration::from_secs(10));
    let pixels = render(&app, size, &mut fonts, &mut state);
    // Three to a row (64 + 4 + 64 + 4 + 64 = 200), two rows: the first
    // tile's middle red, the sixth's (a face) white.
    let at = |x: usize, y: usize| {
        let i = (y * 200 + x) * 4;
        [pixels[i], pixels[i + 1], pixels[i + 2]]
    };
    assert_eq!(at(32, 32), [200, 0, 0]);
    assert_eq!(at(136 + 32, 68 + 32), [255, 255, 255]);
    // Below the second row: nothing.
    assert_ne!(at(32, 150), [200, 0, 0]);
}

#[test]
fn other_files_are_made_by_the_programs_that_say_they_make_them() {
    use std::os::unix::fs::PermissionsExt;
    let dir = folder("programs");
    let red = picture(&dir);
    // A program that "makes" any .xyz file's thumbnail: the red picture.
    let program = dir.join("xyz-thumbnailer");
    std::fs::write(
        &program,
        format!(
            "#!/bin/sh\n[ \"$1\" = 64 ] || exit 1\ncp '{}' \"$3\"\n",
            red.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    let description = format!(
        "name = \"XYZ\"\nexec = \"{}\"\n[thumbnailer]\nfiles = [\"xyz\"]\nargs = [\"{{size}}\", \"{{file}}\", \"{{out}}\"]\n",
        program.display()
    );
    let apps = vec![appinfo::App::parse("xyz", &description).unwrap()];
    let file = dir.join("drawing.xyz");
    std::fs::write(&file, "not a picture").unwrap();
    let thumbs = Thumbnails::with_cache(None).with_programs(apps.clone());
    assert!(thumbs.may_show(&file));
    assert!(thumbs.may_show(&red));
    assert!(!thumbs.may_show(&dir.join("notes.txt")));
    // Its shape kept: 300 by 200 made at most 64 wide.
    let made = make(&Key::whole(&file, 32.0), &apps).unwrap();
    assert_eq!((made.width(), made.height()), (64, 43));
    assert_eq!(made.get_pixel(5, 5).0, [200, 0, 0, 255]);
    // No faces in what a program made; nothing for what none makes.
    assert!(make(&Key::face(&file, [1.0, 1.0, 5.0, 5.0], 32.0), &apps).is_err());
    assert!(make(&Key::whole(dir.join("notes.txt"), 32.0), &apps).is_err());
    let key = Key::whole(&file, 32.0);
    let _ = thumbs.get(&key);
    thumbs.settle(Duration::from_secs(10));
    assert!(matches!(thumbs.get(&key), Thumb::Ready(_)));
}

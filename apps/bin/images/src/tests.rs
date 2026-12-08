use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use image::codecs::jpeg::JpegEncoder;
use image::metadata::Orientation;
use image::{
    DynamicImage, GenericImageView, ImageDecoder, ImageEncoder, ImageReader, Rgba, RgbaImage,
};
use ui::{App as _, Fonts, Size, State, render};

use super::*;
use crate::edit::Edit;
use crate::orient::{Area, Turn};

fn folder(name: &str) -> PathBuf {
    let folder = std::env::temp_dir().join(format!("images-test-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&folder);
    fs::create_dir_all(&folder).unwrap();
    folder
}

const ALL: [Turn; 8] = [
    Turn {
        flip: false,
        quarters: 0,
    },
    Turn {
        flip: false,
        quarters: 1,
    },
    Turn {
        flip: false,
        quarters: 2,
    },
    Turn {
        flip: false,
        quarters: 3,
    },
    Turn {
        flip: true,
        quarters: 0,
    },
    Turn {
        flip: true,
        quarters: 1,
    },
    Turn {
        flip: true,
        quarters: 2,
    },
    Turn {
        flip: true,
        quarters: 3,
    },
];

/// A picture whose every pixel is different.
fn numbered(width: u32, height: u32) -> DynamicImage {
    DynamicImage::ImageRgba8(RgbaImage::from_fn(width, height, |x, y| {
        Rgba([x as u8, y as u8, (x * 7 + y * 13) as u8, 255])
    }))
}

#[test]
fn turns_compose_and_undo_as_the_pixels_do() {
    let picture = numbered(5, 3);
    for a in ALL {
        assert_eq!(a.then(a.inverse()), Turn::NONE, "{a:?}");
        assert_eq!(a.inverse().apply(&a.apply(&picture)), picture, "{a:?}");
        for b in ALL {
            assert_eq!(
                a.then(b).apply(&picture),
                b.apply(&a.apply(&picture)),
                "{a:?} then {b:?}"
            );
        }
    }
}

#[test]
fn areas_go_where_their_pixels_go() {
    let (width, height) = (7, 4);
    let area = Area {
        x: 1,
        y: 2,
        width: 3,
        height: 1,
    };
    // Marked pixels inside the area only.
    let mut marked = RgbaImage::new(width, height);
    for y in area.y..area.y + area.height {
        for x in area.x..area.x + area.width {
            marked.put_pixel(x, y, Rgba([255, 255, 255, 255]));
        }
    }
    let marked = DynamicImage::ImageRgba8(marked);
    for turn in ALL {
        let turned = turn.apply(&marked).into_rgba8();
        let mapped = turn.area(area, width, height);
        assert_eq!(turn.size(width, height), turned.dimensions());
        for (x, y, pixel) in turned.enumerate_pixels() {
            let inside = x >= mapped.x
                && x < mapped.x + mapped.width
                && y >= mapped.y
                && y < mapped.y + mapped.height;
            assert_eq!(pixel[0] == 255, inside, "{turn:?} at {x},{y}");
        }
    }
}

#[test]
fn exif_orientations_mean_what_image_rs_does() {
    let picture = numbered(5, 3);
    for n in 1..=8 {
        let orientation = Orientation::from_exif(n).unwrap();
        let mut expected = picture.clone();
        expected.apply_orientation(orientation);
        let turn = Turn::from_orientation(orientation);
        assert_eq!(turn.apply(&picture), expected, "orientation {n}");
        assert_eq!(turn.to_orientation(), orientation);
    }
}

#[test]
fn crops_turn_with_the_picture() {
    let picture = numbered(9, 6);
    let edit = Edit::default().cropped(
        Area {
            x: 2,
            y: 1,
            width: 4,
            height: 3,
        },
        9,
        6,
    );
    for turn in ALL {
        let turned = edit.turned(turn, 9, 6);
        assert_eq!(
            turned.apply(&picture),
            turn.apply(&edit.apply(&picture)),
            "{turn:?}"
        );
        // And a crop of the turned one.
        let again = turned.cropped(
            Area {
                x: 1,
                y: 1,
                width: 2,
                height: 1,
            },
            9,
            6,
        );
        let shown = turned.apply(&picture);
        assert_eq!(
            again.apply(&picture),
            shown.crop_imm(1, 1, 2, 1),
            "{turn:?}"
        );
    }
    // Cropping to the whole is no crop.
    assert!(Edit::default().cropped(Area::whole(9, 6), 9, 6).is_none());
}

#[test]
fn parts_drawn_sharp_are_the_parts_of_the_edited_picture() {
    let source = std::sync::Arc::new(numbered(300, 200));
    let preview = std::sync::Arc::new(DynamicImage::ImageRgba8(image::imageops::resize(
        &*source,
        150,
        100,
        image::imageops::FilterType::Triangle,
    )));
    let edit = Edit::default()
        .cropped(
            Area {
                x: 20,
                y: 10,
                width: 200,
                height: 150,
            },
            300,
            200,
        )
        .turned(Turn::RIGHT, 300, 200);
    let shown = edit.apply(&source);
    let area = Area {
        x: 30,
        y: 40,
        width: 50,
        height: 60,
    };
    // Pixel for pixel: from the source itself, exactly.
    let job = render::Job {
        source: source.clone(),
        preview,
        edit,
        area,
        width: 50,
        height: 60,
        key: 7,
    };
    let detail = render::draw(&job).unwrap();
    assert_eq!(detail.key, 7);
    assert_eq!(
        DynamicImage::ImageRgba8(detail.pixels),
        DynamicImage::ImageRgba8(shown.crop_imm(30, 40, 50, 60).into_rgba8())
    );
    // Smaller: from the preview, at the size asked.
    let small = render::draw(&render::Job {
        width: 25,
        height: 30,
        ..job
    })
    .unwrap();
    assert_eq!(small.pixels.dimensions(), (25, 30));
}

/// A little-endian EXIF block with an orientation and the software that
/// made it.
fn exif_block(orientation: u16) -> Vec<u8> {
    let mut tiff = vec![b'I', b'I', 42, 0, 8, 0, 0, 0];
    tiff.extend_from_slice(&2u16.to_le_bytes());
    // Orientation.
    tiff.extend_from_slice(&0x0112u16.to_le_bytes());
    tiff.extend_from_slice(&3u16.to_le_bytes());
    tiff.extend_from_slice(&1u32.to_le_bytes());
    tiff.extend_from_slice(&orientation.to_le_bytes());
    tiff.extend_from_slice(&[0, 0]);
    // Software: ASCII, 4 bytes, in the entry.
    tiff.extend_from_slice(&0x0131u16.to_le_bytes());
    tiff.extend_from_slice(&2u16.to_le_bytes());
    tiff.extend_from_slice(&4u32.to_le_bytes());
    tiff.extend_from_slice(b"abc\0");
    tiff.extend_from_slice(&0u32.to_le_bytes());
    tiff
}

/// Left half red, right half blue, 40 × 20, stored with `exif`.
fn two_halves_jpeg(path: &Path, exif: Option<Vec<u8>>) {
    let picture = image::RgbImage::from_fn(40, 20, |x, _| {
        if x < 20 {
            image::Rgb([255, 0, 0])
        } else {
            image::Rgb([0, 0, 255])
        }
    });
    let mut bytes = Vec::new();
    let mut encoder = JpegEncoder::new_with_quality(&mut bytes, 95);
    if let Some(exif) = exif {
        encoder.set_exif_metadata(exif).unwrap();
    }
    encoder
        .write_image(picture.as_raw(), 40, 20, image::ExtendedColorType::Rgb8)
        .unwrap();
    fs::write(path, bytes).unwrap();
}

fn is_red(pixel: &Rgba<u8>) -> bool {
    pixel[0] > 200 && pixel[2] < 60
}

fn stored_orientation(path: &Path) -> Orientation {
    let mut decoder = ImageReader::open(path)
        .unwrap()
        .with_guessed_format()
        .unwrap()
        .into_decoder()
        .unwrap();
    decoder.orientation().unwrap()
}

fn wait(viewer: &mut Viewer) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while viewer.loading.is_some() || viewer.saving.is_some() {
        viewer.tick();
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn pictures_show_the_way_their_exif_says() {
    let folder = folder("exif");
    let path = folder.join("turned.jpg");
    // Orientation 6: stored on its side, shown turned right.
    two_halves_jpeg(&path, Some(exif_block(6)));
    let picture = load::load(&path).unwrap();
    assert_eq!((picture.width(), picture.height()), (20, 40));
    let pixels = picture.source.to_rgba8();
    assert!(
        is_red(pixels.get_pixel(10, 5)),
        "the left half goes to the top"
    );
    assert!(!is_red(pixels.get_pixel(10, 35)));
    assert_eq!(picture.stored, Turn::RIGHT);
    assert!(
        picture
            .details
            .iter()
            .any(|(k, v)| k == "Software" && v == "abc")
    );
    fs::remove_dir_all(&folder).unwrap();
}

#[test]
fn turning_a_jpeg_changes_its_tag_and_no_pixel() {
    let folder = folder("lossless");
    let path = folder.join("photo.jpg");
    two_halves_jpeg(&path, Some(exif_block(6)));
    let before = fs::read(&path).unwrap();
    let mut viewer = Viewer::new();
    viewer.open(&path);
    wait(&mut viewer);
    viewer.turn(Turn::RIGHT);
    assert_eq!(viewer.size(), (40, 20));
    viewer.save(false);
    wait(&mut viewer);
    assert!(
        viewer
            .notice
            .as_deref()
            .unwrap()
            .contains("no pixel changed"),
        "{:?}",
        viewer.notice
    );
    let after = fs::read(&path).unwrap();
    // The same bytes but the tag's.
    assert_eq!(before.len(), after.len());
    assert_eq!(before.iter().zip(&after).filter(|(a, b)| a != b).count(), 1);
    assert_eq!(stored_orientation(&path), Orientation::Rotate180);
    // Read again, it shows turned: the left half at the right.
    let pixels = viewer.picture.as_ref().unwrap().source.to_rgba8();
    assert!(is_red(pixels.get_pixel(35, 10)));
    assert!(viewer.history.now().is_none());
    // A JPEG without EXIF gets a block holding only the tag.
    let plain = folder.join("plain.jpg");
    two_halves_jpeg(&plain, None);
    viewer.open(&plain);
    wait(&mut viewer);
    viewer.turn(Turn::LEFT);
    viewer.save(false);
    wait(&mut viewer);
    assert_eq!(stored_orientation(&plain), Orientation::Rotate270);
    let picture = load::load(&plain).unwrap();
    assert_eq!((picture.width(), picture.height()), (20, 40));
    assert!(
        is_red(picture.source.to_rgba8().get_pixel(10, 35)),
        "the left half goes to the bottom"
    );
    fs::remove_dir_all(&folder).unwrap();
}

#[test]
fn cropping_encodes_anew_keeping_the_exif_but_its_orientation() {
    let folder = folder("crop");
    let path = folder.join("photo.jpg");
    two_halves_jpeg(&path, Some(exif_block(6)));
    let mut viewer = Viewer::new();
    viewer.set_area(gfx::Rect::new(0.0, 0.0, 400.0, 400.0));
    viewer.open(&path);
    wait(&mut viewer);
    // Shown 20 × 40: keep its top half, the red one.
    viewer.start_crop();
    viewer.crop.as_mut().unwrap().y1 = 20.0;
    viewer.apply_crop();
    assert_eq!(viewer.size(), (20, 20));
    viewer.save(true);
    wait(&mut viewer);
    let copy = folder.join("photo (edited).jpg");
    assert!(copy.exists(), "{:?}", viewer.notice);
    // The original is as it was; the copy upright, as shown.
    assert_eq!(stored_orientation(&path), Orientation::Rotate90);
    assert_eq!(stored_orientation(&copy), Orientation::NoTransforms);
    let picture = load::load(&copy).unwrap();
    assert_eq!((picture.width(), picture.height()), (20, 20));
    assert!(is_red(picture.source.to_rgba8().get_pixel(10, 10)));
    assert!(
        picture
            .details
            .iter()
            .any(|(k, v)| k == "Software" && v == "abc")
    );
    // A PNG copy, by its name.
    let png = folder.join("photo.png");
    let job = save::Job {
        from: path.clone(),
        to: png.clone(),
        format: image::ImageFormat::Jpeg,
        source: viewer.picture.as_ref().unwrap().source.clone(),
        stored: Turn::RIGHT,
        edit: Edit::default().turned(Turn::RIGHT, 20, 40),
        exif: Some(exif_block(6)),
        icc: None,
    };
    assert_eq!(save::save(&job), Ok(save::Saved::Encoded));
    assert_eq!(stored_orientation(&png), Orientation::NoTransforms);
    assert_eq!(load::load(&png).unwrap().source.dimensions(), (40, 20));
    // A name that says no kind of picture.
    let job = save::Job {
        to: folder.join("photo.what"),
        ..job
    };
    assert!(save::save(&job).is_err());
    fs::remove_dir_all(&folder).unwrap();
}

#[test]
fn bad_and_huge_files_are_refused_not_fatal() {
    let folder = folder("bad");
    let huge = folder.join("huge.pgm");
    fs::write(&huge, b"P5\n60000 60000\n255\n\0\0\0\0").unwrap();
    let error = load::load(&huge).err().unwrap();
    assert!(error.contains("too large"), "{error}");
    let damaged = folder.join("damaged.jpg");
    let mut bytes = Vec::new();
    JpegEncoder::new(&mut bytes)
        .write_image(&[0; 300], 10, 10, image::ExtendedColorType::Rgb8)
        .unwrap();
    bytes.truncate(bytes.len() / 2);
    bytes.extend((0..500u32).map(|i| (i * 31 % 251) as u8));
    fs::write(&damaged, &bytes).unwrap();
    // Either it is read as far as it goes or refused: no crash.
    let _ = load::load(&damaged);
    let noise = folder.join("noise.png");
    fs::write(
        &noise,
        (0..5000u32)
            .map(|i| (i * 7919 % 256) as u8)
            .collect::<Vec<u8>>(),
    )
    .unwrap();
    assert!(load::load(&noise).is_err());
    let mut viewer = Viewer::new();
    viewer.open(&noise);
    wait(&mut viewer);
    assert!(viewer.error.is_some() && viewer.picture.is_none());
    fs::remove_dir_all(&folder).unwrap();
}

#[test]
fn animations_play_and_are_not_edited() {
    let folder = folder("gif");
    let path = folder.join("blink.gif");
    {
        let file = fs::File::create(&path).unwrap();
        let mut encoder = image::codecs::gif::GifEncoder::new(file);
        for shade in [0u8, 128, 255] {
            let frame = image::Frame::from_parts(
                RgbaImage::from_pixel(8, 8, Rgba([shade, shade, shade, 255])),
                0,
                0,
                image::Delay::from_numer_denom_ms(50, 1),
            );
            encoder.encode_frame(frame).unwrap();
        }
    }
    let mut viewer = Viewer::new();
    viewer.open(&path);
    wait(&mut viewer);
    assert_eq!(viewer.frames.len(), 3);
    viewer.turn(Turn::RIGHT);
    assert!(viewer.history.now().is_none());
    assert_eq!(
        viewer.notice.as_deref(),
        Some("Animations are shown, not edited.")
    );
    let start = viewer.frame;
    std::thread::sleep(Duration::from_millis(60));
    viewer.tick();
    assert_ne!(viewer.frame, start);
    fs::remove_dir_all(&folder).unwrap();
}

#[test]
fn zooming_keeps_the_pixel_under_the_pointer() {
    let folder = folder("zoom");
    let path = folder.join("big.png");
    numbered(2000, 1000).save(&path).unwrap();
    let mut viewer = Viewer::new();
    viewer.set_area(gfx::Rect::new(0.0, 0.0, 1000.0, 800.0));
    viewer.open(&path);
    wait(&mut viewer);
    assert_eq!(viewer.scale(), 0.5);
    let pointer = gfx::Point::new(700.0, 420.0);
    let under = viewer.to_picture(pointer);
    viewer.zoom_by(3.0, Some(pointer));
    let now = viewer.to_picture(pointer);
    assert!((under.0 - now.0).abs() < 1e-6 && (under.1 - now.1).abs() < 1e-6);
    // Zooming out past the fit stops at it.
    viewer.zoom_by(-20.0, Some(pointer));
    assert_eq!(viewer.scale(), 0.5);
    assert_eq!(viewer.center, (1000.0, 500.0));
    // Smaller than the window: shown at its size, not blown up.
    let small = folder.join("small.png");
    numbered(100, 50).save(&small).unwrap();
    viewer.open(&small);
    wait(&mut viewer);
    assert_eq!(viewer.scale(), 1.0);
    // The pictures in the folder, by name.
    assert_eq!(viewer.position(), Some((2, 2)));
    viewer.step(true);
    wait(&mut viewer);
    assert_eq!(viewer.path.as_deref(), Some(path.as_path()));
    fs::remove_dir_all(&folder).unwrap();
}

#[test]
fn crops_hold_their_shape_and_stay_inside() {
    let folder = folder("handles");
    let path = folder.join("wide.png");
    numbered(400, 200).save(&path).unwrap();
    let mut viewer = Viewer::new();
    viewer.set_area(gfx::Rect::new(0.0, 0.0, 400.0, 200.0));
    viewer.open(&path);
    wait(&mut viewer);
    viewer.start_crop();
    viewer.set_aspect(viewer::Aspect::Ratio(1.0), false);
    let crop = viewer.crop.unwrap();
    assert_eq!(
        (crop.x0, crop.x1, crop.y0, crop.y1),
        (100.0, 300.0, 0.0, 200.0)
    );
    // Dragged far out: as large as fits, still square.
    let corner = viewer.to_window(crop.x1, crop.y1);
    assert_eq!(
        viewer.handle_at(corner, 10.0),
        Some(viewer::Handle::BottomRight)
    );
    viewer.drag_crop(
        viewer::Handle::BottomRight,
        corner,
        gfx::Point::new(corner.x + 500.0, corner.y + 50.0),
        crop,
    );
    let grown = viewer.crop.unwrap();
    assert!((grown.x1 - grown.x0 - (grown.y1 - grown.y0)).abs() < 1e-9);
    assert!(grown.x1 <= 400.0 && grown.y1 <= 200.0 && grown.x0 >= 0.0 && grown.y0 >= 0.0);
    // Moved: it keeps its size, inside the picture.
    viewer.drag_crop(
        viewer::Handle::Inside,
        corner,
        gfx::Point::new(-999.0, -999.0),
        grown,
    );
    let moved = viewer.crop.unwrap();
    assert_eq!((moved.x0, moved.y0), (0.0, 0.0));
    // Turned while cropping: the crop turns along.
    viewer.turn(Turn::RIGHT);
    assert_eq!(viewer.size(), (200, 400));
    let turned = viewer.crop.unwrap();
    assert!(turned.upright);
    assert!(turned.x1 <= 200.0 && turned.y1 <= 400.0);
    viewer.apply_crop();
    assert_eq!(viewer.size(), (200, 200));
    viewer.undo();
    assert_eq!(viewer.size(), (200, 400));
    viewer.undo();
    assert_eq!(viewer.size(), (400, 200));
    fs::remove_dir_all(&folder).unwrap();
}

/// People from a library of the test's own, which indexes nothing by
/// itself.
fn no_people() -> people::People {
    people::People::with(library::Library::in_memory().map_err(|e| e.to_string()))
}

fn draw(app: &App, name: &str) {
    let (width, height) = app.size();
    let mut fonts = Fonts::new();
    let mut state = State::default();
    // Twice: the first lays the picture out where it goes.
    render(
        app,
        Size::new(width as f64, height as f64),
        &mut fonts,
        &mut state,
    );
    app.viewer.borrow_mut().clamp();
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
}

#[test]
fn the_window_is_drawn() {
    let folder = folder("draw");
    let path = folder.join("photo.jpg");
    // A gradient, with transparency elsewhere.
    let picture = image::RgbImage::from_fn(1600, 1000, |x, y| {
        image::Rgb([(x / 7) as u8, (y / 4) as u8, ((x + y) / 11) as u8])
    });
    let mut bytes = Vec::new();
    let mut encoder = JpegEncoder::new_with_quality(&mut bytes, 90);
    encoder.set_exif_metadata(exif_block(1)).unwrap();
    encoder
        .write_image(picture.as_raw(), 1600, 1000, image::ExtendedColorType::Rgb8)
        .unwrap();
    fs::write(&path, bytes).unwrap();
    RgbaImage::from_fn(300, 200, |x, y| Rgba([200, 80, 40, ((x + y) % 256) as u8]))
        .save(folder.join("see-through.png"))
        .unwrap();
    let mut viewer = Viewer::new();
    viewer.open(&path);
    wait(&mut viewer);
    let app = App::new(viewer, no_people());
    draw(&app, "images-photo");
    {
        let mut viewer = app.viewer.borrow_mut();
        viewer.show_info = true;
        viewer.start_crop();
        viewer.set_aspect(viewer::Aspect::Ratio(1.5), false);
    }
    draw(&app, "images-crop");
    {
        let mut viewer = app.viewer.borrow_mut();
        viewer.cancel_crop();
        viewer.show_info = false;
        viewer.step(true);
        wait(&mut viewer);
    }
    draw(&app, "images-transparent");
    let empty = App::new(Viewer::new(), no_people());
    draw(&empty, "images-empty");
    fs::remove_dir_all(&folder).unwrap();
}

#[test]
fn the_assistant_reads_details_and_gets_edited_copies() {
    let folder = folder("headless");
    let path = folder.join("photo.jpg");
    two_halves_jpeg(&path, Some(exif_block(6)));
    let before = fs::read(&path).unwrap();
    // What it is, shown the right way up.
    let said = headless::details(&path).unwrap();
    assert!(said.contains("Size: 20 × 40 pixels"), "{said}");
    assert!(said.contains("Software: abc"), "{said}");
    // Turned right: a copy, by its tag; the photo as it was.
    let change = headless::Change {
        turn: Some(headless::turn("right").unwrap()),
        ..Default::default()
    };
    let (copy, said) = headless::change(&path, &change).unwrap();
    assert_eq!(copy, folder.join("photo (edited).jpg"));
    assert!(said.contains("40 × 20 pixels"), "{said}");
    assert!(said.contains("no pixel changed"), "{said}");
    assert_eq!(fs::read(&path).unwrap(), before);
    assert_eq!(stored_orientation(&copy), Orientation::Rotate180);
    // Mirrored and cropped square: encoded anew, the next copy's name.
    let change = headless::Change {
        mirror: Some(headless::mirror("upside-down").unwrap()),
        crop: Some(headless::ratio("square").unwrap()),
        ..Default::default()
    };
    let (copy, said) = headless::change(&path, &change).unwrap();
    assert_eq!(copy, folder.join("photo (edited 2).jpg"));
    assert!(said.contains("20 × 20 pixels"), "{said}");
    let picture = load::load(&copy).unwrap();
    assert_eq!((picture.width(), picture.height()), (20, 20));
    // Shown, the red half is on top; upside down, it is at the bottom,
    // and the square is the middle.
    let pixels = picture.source.to_rgba8();
    assert!(
        is_red(pixels.get_pixel(10, 17)),
        "{:?}",
        pixels.get_pixel(10, 17)
    );
    assert!(!is_red(pixels.get_pixel(10, 2)));
    // Nothing to do, and words not understood, are said so.
    assert!(headless::change(&path, &headless::Change::default()).is_err());
    assert!(headless::turn("sideways").is_err());
    assert!(headless::ratio("0:3").is_err());
    assert_eq!(headless::ratio("16:9").unwrap(), 16.0 / 9.0);
    assert_eq!(
        headless::centred(40, 20, 1.0),
        Area {
            x: 10,
            y: 0,
            width: 20,
            height: 20
        }
    );
    fs::remove_dir_all(&folder).unwrap();
}

/// An EXIF block saying the picture is stored turned (orientation 6) and
/// was taken on 5 June 2021.
fn exif_taken() -> Vec<u8> {
    let mut tiff = vec![b'I', b'I', 42, 0, 8, 0, 0, 0];
    tiff.extend_from_slice(&2u16.to_le_bytes());
    tiff.extend_from_slice(&0x0112u16.to_le_bytes());
    tiff.extend_from_slice(&3u16.to_le_bytes());
    tiff.extend_from_slice(&1u32.to_le_bytes());
    tiff.extend_from_slice(&6u16.to_le_bytes());
    tiff.extend_from_slice(&[0, 0]);
    // DateTime: ASCII, 20 bytes, after the directory.
    tiff.extend_from_slice(&0x0132u16.to_le_bytes());
    tiff.extend_from_slice(&2u16.to_le_bytes());
    tiff.extend_from_slice(&20u32.to_le_bytes());
    tiff.extend_from_slice(&38u32.to_le_bytes());
    tiff.extend_from_slice(&0u32.to_le_bytes());
    tiff.extend_from_slice(b"2021:06:05 14:30:00\0");
    tiff
}

#[test]
fn the_index_follows_the_folder() {
    use library::Library;
    use library::photos::Query;

    let pictures = folder("index");
    fs::create_dir_all(pictures.join("trip")).unwrap();
    fs::create_dir_all(pictures.join(".thumbnails")).unwrap();
    two_halves_jpeg(&pictures.join("trip/beach.jpg"), Some(exif_taken()));
    two_halves_jpeg(&pictures.join("plain.jpg"), None);
    two_halves_jpeg(&pictures.join(".thumbnails/small.jpg"), None);
    fs::write(pictures.join("notes.txt"), "not a picture").unwrap();
    let mut library = Library::in_memory().unwrap();
    let folders = vec![pictures.clone()];
    let mut no_networks = || None;

    let done = index::pass(&mut library, &folders, &mut no_networks).unwrap();
    assert_eq!((done.seen, done.new), (2, 2), "{done:?}");
    let beach = library
        .photo_by_path(&pictures.join("trip/beach.jpg"))
        .unwrap()
        .unwrap();
    assert_eq!(beach.taken.as_deref(), Some("2021-06-05 14:30:00"));
    assert_eq!(
        (beach.width, beach.height),
        (Some(20), Some(40)),
        "shown turned"
    );
    let in_june = library
        .find_photos(&Query {
            from: Some("2021-06".into()),
            to: Some("2021-06".into()),
            ..Query::default()
        })
        .unwrap();
    assert_eq!(in_june.total, 1);

    let again = index::pass(&mut library, &folders, &mut no_networks).unwrap();
    assert_eq!((again.seen, again.new, again.changed), (2, 0, 0));

    fs::rename(pictures.join("trip/beach.jpg"), pictures.join("beach.jpg")).unwrap();
    fs::remove_file(pictures.join("plain.jpg")).unwrap();
    let moved = index::pass(&mut library, &folders, &mut no_networks).unwrap();
    assert_eq!((moved.moved, moved.gone, moved.new), (1, 1, 0), "{moved:?}");
    let beach_now = library
        .photo_by_path(&pictures.join("beach.jpg"))
        .unwrap()
        .unwrap();
    assert_eq!(
        beach_now.id, beach.id,
        "a moved photo keeps what is known of it"
    );

    // Face recognition is off until switched on: no faces looked for.
    assert_eq!(moved.looked, 0);
    let models = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../disk/models");
    let portrait = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../disk/pictures/portraits/obama-family-2011.jpg");
    if models.join(index::DETECTOR).exists() && portrait.exists() {
        fs::copy(&portrait, pictures.join("family.jpg")).unwrap();
        library.set_faces_enabled(true).unwrap();
        let networks: &'static index::Faces =
            Box::leak(Box::new(index::Faces::open(&models).unwrap()));
        let mut faces = || Some(networks);
        let looked = index::pass(&mut library, &folders, &mut faces).unwrap();
        assert_eq!(looked.looked, 2, "{looked:?}");
        assert_eq!(looked.faces, 4, "the family photo's four faces");
        let family = library
            .photo_by_path(&pictures.join("family.jpg"))
            .unwrap()
            .unwrap();
        assert_eq!(family.faces_by.as_deref(), Some(index::FACES_MODEL));
        let found = library.faces_in(family.id).unwrap();
        let (width, height) = (family.width.unwrap() as f32, family.height.unwrap() as f32);
        assert!(found.iter().all(|f| f.x >= -1.0
            && f.y >= -1.0
            && f.x + f.width <= width + 1.0
            && f.y + f.height <= height + 1.0
            && f.embedding.len() == 128));
        let quiet = index::pass(&mut library, &folders, &mut faces).unwrap();
        assert_eq!(quiet.looked, 0, "looked for once");
    } else {
        eprintln!("the face networks or portraits are not in disk: faces skipped");
    }
    fs::remove_dir_all(&pictures).unwrap();
}

#[test]
fn faces_are_named_and_suggested_in_the_viewer() {
    let disk = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../disk");
    let models = disk.join("models");
    let portraits = disk.join("pictures/portraits");
    if !models.join(index::DETECTOR).exists() || !portraits.join("obama-2012.jpg").exists() {
        eprintln!("the face networks or portraits are not in disk: skipped");
        return;
    }
    let pictures = folder("people");
    for name in ["obama-family-2011.jpg", "obama-2012.jpg", "biden-2021.jpg"] {
        fs::copy(portraits.join(name), pictures.join(name)).unwrap();
    }
    let family = pictures.join("obama-family-2011.jpg");
    let mut viewer = Viewer::new();
    viewer.open(&family);
    wait(&mut viewer);
    let mut app = App::new(viewer, no_people());
    app.tick();
    // Off until switched on: nothing looked for, a word on what it does.
    assert!(!app.people.enabled);
    assert_eq!(app.people.path.as_deref(), Some(family.as_path()));
    app.viewer.borrow_mut().show_info = true;
    draw(&app, "images-people-off");
    app.update(Message::FacesOn(true));
    assert!(app.people.enabled);
    // What the indexing thread does, done here.
    let mut networks = None;
    for name in ["obama-family-2011.jpg", "obama-2012.jpg", "biden-2021.jpg"] {
        let library = app.people.library.as_mut().unwrap();
        people::analyse(library, &pictures.join(name), &mut networks, &models).unwrap();
    }
    app.people.reload();
    assert_eq!(app.people.faces.len(), 4);
    assert!(
        app.people
            .faces
            .windows(2)
            .all(|pair| pair[0].x <= pair[1].x),
        "left to right"
    );
    // The father is the face most like the portrait of 2012.
    let barack = {
        let library = app.people.library.as_ref().unwrap();
        let portrait = library
            .photo_by_path(&pictures.join("obama-2012.jpg"))
            .unwrap()
            .unwrap();
        let alone = library.faces_in(portrait.id).unwrap();
        assert_eq!(alone.len(), 1);
        app.people
            .faces
            .iter()
            .max_by(|a, b| {
                library::faces::similarity(&a.embedding, &alone[0].embedding).total_cmp(
                    &library::faces::similarity(&b.embedding, &alone[0].embedding),
                )
            })
            .unwrap()
            .id
    };
    app.update(Message::StartNaming(barack));
    assert!(app.viewer.borrow().typing, "the keys go to the name");
    app.update(Message::Naming("Barack Obama".into()));
    draw(&app, "images-people-naming");
    app.update(Message::NameNew(barack));
    assert!(app.people.naming.is_none());
    let named = app.people.faces.iter().find(|f| f.id == barack).unwrap();
    assert_eq!(named.state, library::faces::State::Confirmed);
    assert_eq!(app.people.label(named).as_deref(), Some("Barack Obama"));
    assert!(
        app.viewer
            .borrow()
            .face_boxes
            .iter()
            .any(|b| b.label.as_deref() == Some("Barack Obama"))
    );
    draw(&app, "images-people-named");

    // The portrait of 2012 is his, like the face named: named with it.
    assert!(
        app.people
            .notice
            .as_deref()
            .is_some_and(|n| n.contains("1 other photos")),
        "{:?}",
        app.people.notice
    );
    let portrait = pictures.join("obama-2012.jpg");
    app.viewer.borrow_mut().open(&portrait);
    wait(&mut app.viewer.borrow_mut());
    app.tick();
    assert_eq!(app.people.faces.len(), 1);
    let face = app.people.faces[0].clone();
    assert_eq!(face.state, library::faces::State::Confirmed);
    // Taken back, it is only suggested, like his face; rejected, no
    // more; named again from the contacts.
    app.update(Message::NotThem(face.id));
    let face = app.people.faces[0].clone();
    assert_eq!(face.state, library::faces::State::Suggested);
    assert_eq!(app.people.label(&face).as_deref(), Some("Barack Obama?"));
    draw(&app, "images-people-suggested");
    app.update(Message::Reject(face.id));
    assert_eq!(app.people.faces[0].state, library::faces::State::Unknown);
    app.update(Message::StartNaming(face.id));
    app.update(Message::Naming("bar".into()));
    let completions = app.people.completions();
    assert_eq!(completions.len(), 1);
    app.update(Message::NameAs(face.id, completions[0].id));
    assert_eq!(app.people.faces[0].state, library::faces::State::Confirmed);
    app.viewer
        .borrow_mut()
        .open(&pictures.join("biden-2021.jpg"));
    wait(&mut app.viewer.borrow_mut());
    app.tick();
    assert_eq!(app.people.faces.len(), 1);
    assert_eq!(app.people.faces[0].state, library::faces::State::Unknown);
    // Found by his name, newest first; and shown, one after the other.
    {
        let library = app.people.library.as_ref().unwrap();
        let asked = search::Search {
            person: Some("barack".into()),
            ..Default::default()
        };
        let said = search::find(library, &asked).unwrap();
        assert!(
            said.starts_with("Photos of Barack Obama: 2 found"),
            "{said}"
        );
        let lines: Vec<&str> = said.lines().collect();
        assert!(
            lines[1].starts_with("2012-12-06") && lines[1].ends_with("obama-2012.jpg"),
            "{said}"
        );
        assert!(lines[2].ends_with("obama-family-2011.jpg"), "{said}");
        let in_2011 = search::Search {
            to: Some("2011".into()),
            ..asked.clone()
        };
        assert!(
            search::find(library, &in_2011)
                .unwrap()
                .contains(": 1 found")
        );
        let nobody = search::Search {
            person: Some("zed".into()),
            ..Default::default()
        };
        assert!(search::find(library, &nobody).is_err());
        let (found, _) = search::photos(library, &asked, 0).unwrap();
        let photos: Vec<PathBuf> = found.photos.into_iter().map(|p| p.path).collect();
        let mut album = Viewer::new();
        album.album = Some(("Barack Obama".into(), photos));
        album.open(&pictures.join("obama-2012.jpg"));
        wait(&mut album);
        assert_eq!(
            album.position(),
            Some((1, 2)),
            "his photos, not the folder's three"
        );
        album.step(true);
        wait(&mut album);
        assert_eq!(album.path.as_deref(), Some(family.as_path()));
        assert!(album.album.is_some());
        // As tiles (as the assistant shows them), the second chosen.
        let mut shown = App::new(album, no_people());
        shown.thumbs = gallery::Thumbnails::with_cache(None);
        shown.update(Message::Overview);
        assert!(shown.overview);
        draw(&shown, "images-overview");
        shown.thumbs.settle(std::time::Duration::from_secs(20));
        draw(&shown, "images-overview");
        shown.update(Message::Pick(0));
        assert!(!shown.overview);
        wait(&mut shown.viewer.borrow_mut());
        assert_eq!(
            shown.viewer.borrow().path.as_deref(),
            Some(pictures.join("obama-2012.jpg").as_path())
        );
        shown.update(Message::Overview);
        assert!(shown.overview);
    }
    // Contacts finds him in two photos.
    {
        let library = app.people.library.as_ref().unwrap();
        let found = library.find_contacts("barack").unwrap();
        assert_eq!(library.face_counts(found[0].id).unwrap(), (2, 0));
    }
    // Forgotten, on the second asking.
    app.update(Message::ForgetFaces);
    assert!(app.people.enabled);
    app.update(Message::ForgetFaces);
    assert!(!app.people.enabled);
    assert!(app.people.faces.is_empty());
    fs::remove_dir_all(&pictures).unwrap();
}

#[test]
fn thumbnails_are_written_for_file_browsers() {
    let folder = folder("thumbnail");
    // A TGA, which the gallery library leaves to this program.
    let tga = folder.join("wide.tga");
    numbered(300, 100).save(&tga).unwrap();
    let out = folder.join("thumb.png");
    headless::thumbnail(&tga, &out, 60).unwrap();
    let made = image::open(&out).unwrap();
    assert_eq!(made.dimensions(), (60, 20));
    // Smaller already: as it is.
    headless::thumbnail(&tga, &out, 1000).unwrap();
    assert_eq!(image::open(&out).unwrap().dimensions(), (300, 100));
    assert!(headless::thumbnail(&folder.join("none.tga"), &out, 60).is_err());
    fs::remove_dir_all(&folder).unwrap();
}

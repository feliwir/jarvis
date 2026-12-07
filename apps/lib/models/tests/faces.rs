//! Finding and telling apart faces on the public-domain portraits in
//! `disk/pictures/portraits`, with the networks in `disk/models` (see
//! `tools/fetch-model.sh`); skipped where those are not there.

use std::path::PathBuf;

use models::faces::{Detector, Face, Recognizer, Rgb, SAME_PERSON, similarity};
use tensor::cpu::Cpu;

fn disk(path: &str) -> Option<PathBuf> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../../disk")
        .join(path);
    path.exists().then_some(path)
}

struct Picture {
    width: usize,
    height: usize,
    pixels: Vec<u8>,
}

impl Picture {
    fn rgb(&self) -> Rgb<'_> {
        Rgb {
            width: self.width,
            height: self.height,
            pixels: &self.pixels,
        }
    }
}

fn read(name: &str) -> Option<Picture> {
    let path = disk(&format!("pictures/portraits/{name}"))?;
    let picture = image::open(path).unwrap().into_rgb8();
    Some(Picture {
        width: picture.width() as usize,
        height: picture.height() as usize,
        pixels: picture.into_raw(),
    })
}

#[test]
fn faces_are_found_and_told_apart() {
    let (Some(yunet), Some(sface)) = (
        disk("models/face_detection_yunet_2023mar.onnx"),
        disk("models/face_recognition_sface_2021dec.onnx"),
    ) else {
        eprintln!("the face networks are not in disk/models: skipped");
        return;
    };
    let (Some(obama), Some(family), Some(biden)) = (
        read("obama-2012.jpg"),
        read("obama-family-2011.jpg"),
        read("biden-2021.jpg"),
    ) else {
        eprintln!("the portraits are not in disk/pictures/portraits: skipped");
        return;
    };
    let cpu = Cpu::new();
    let detector = Detector::open(&cpu, yunet).unwrap();
    let recognizer = Recognizer::open(&cpu, sface).unwrap();
    let started = std::time::Instant::now();
    let found = |picture: &Picture| detector.detect(&cpu, picture.rgb());
    let (alone, four, other) = (found(&obama), found(&family), found(&biden));
    eprintln!("found faces in {:?}", started.elapsed());
    for (name, faces) in [("obama", &alone), ("family", &four), ("biden", &other)] {
        for face in faces {
            eprintln!("{name}: {face:?}");
        }
    }
    assert_eq!(alone.len(), 1, "one face in a portrait");
    assert_eq!(other.len(), 1, "one face in a portrait");
    assert_eq!(four.len(), 4, "a family of four");
    let inside = |face: &Face| {
        face.landmarks.iter().all(|&(x, y)| {
            x >= face.x && x <= face.x + face.width && y >= face.y && y <= face.y + face.height
        }) && face.landmarks[0].0 < face.landmarks[1].0
    };
    assert!(alone.iter().chain(&four).chain(&other).all(inside));
    let started = std::time::Instant::now();
    let him = recognizer.embed(&cpu, obama.rgb(), &alone[0]);
    eprintln!("described a face in {:?}", started.elapsed());
    let them: Vec<f32> = four
        .iter()
        .map(|face| similarity(&him, &recognizer.embed(&cpu, family.rgb(), face)))
        .collect();
    let stranger = similarity(&him, &recognizer.embed(&cpu, biden.rgb(), &other[0]));
    eprintln!("the family against the portrait: {them:?}; another man: {stranger}");
    // He is in the family portrait, once; the others are not him.
    let same: Vec<_> = them.iter().filter(|&&s| s >= SAME_PERSON).collect();
    assert_eq!(same.len(), 1, "{them:?}");
    assert!(stranger < SAME_PERSON, "{stranger}");
}

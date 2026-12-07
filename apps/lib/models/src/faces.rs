//! Finding faces in pictures and telling them apart.
//!
//! - [`Detector`]: OpenCV's YuNet (`face_detection_yunet_2023mar.onnx`)
//!   finds faces: a box, five landmarks (eyes, nose, corners of the
//!   mouth) and how sure it is.
//! - [`Recognizer`]: OpenCV's SFace (`face_recognition_sface_2021dec.onnx`)
//!   describes a face as 128 numbers, after turning and scaling it so its
//!   eyes, nose and mouth lie where the network expects them. Faces of
//!   one person have similar descriptions: [`similarity`] above
//!   [`SAME_PERSON`] means probably the same person.
//!
//! Pictures are given as RGB, eight bits a channel, row after row
//! ([`Rgb`]); reading files is the caller's business.

use std::io;
use std::path::Path;

use tensor::{Backend, CacheInfo, WeightInfo};

use crate::onnx::Network;

/// SFace's cosine similarity from which two faces are taken to be one
/// person's (OpenCV's value).
pub const SAME_PERSON: f32 = 0.363;

/// A picture: `width` × `height` pixels of red, green and blue.
#[derive(Clone, Copy)]
pub struct Rgb<'a> {
    pub width: usize,
    pub height: usize,
    pub pixels: &'a [u8],
}

impl Rgb<'_> {
    fn at(&self, x: usize, y: usize, c: usize) -> f32 {
        self.pixels[(y * self.width + x) * 3 + c] as f32
    }

    /// Channel `c` at (`x`, `y`), between pixels by their weights; 0
    /// outside.
    fn bilinear(&self, x: f32, y: f32, c: usize) -> f32 {
        if x < -1.0 || y < -1.0 || x > self.width as f32 || y > self.height as f32 {
            return 0.0;
        }
        let (x0, y0) = (x.floor(), y.floor());
        let (fx, fy) = (x - x0, y - y0);
        let get = |xi: f32, yi: f32| {
            if xi < 0.0 || yi < 0.0 || xi >= self.width as f32 || yi >= self.height as f32 {
                0.0
            } else {
                self.at(xi as usize, yi as usize, c)
            }
        };
        let top = get(x0, y0) * (1.0 - fx) + get(x0 + 1.0, y0) * fx;
        let bottom = get(x0, y0 + 1.0) * (1.0 - fx) + get(x0 + 1.0, y0 + 1.0) * fx;
        top * (1.0 - fy) + bottom * fy
    }
}

/// A face found.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Face {
    /// The box, in pixels of the picture.
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    /// As the picture shows them: the eye on the left, the eye on the
    /// right, the nose, the left and the right corner of the mouth.
    pub landmarks: [(f32, f32); 5],
    /// How sure the detector is, 0 to 1.
    pub score: f32,
}

impl Face {
    fn overlap(&self, other: &Face) -> f32 {
        let x0 = self.x.max(other.x);
        let y0 = self.y.max(other.y);
        let x1 = (self.x + self.width).min(other.x + other.width);
        let y1 = (self.y + self.height).min(other.y + other.height);
        let common = (x1 - x0).max(0.0) * (y1 - y0).max(0.0);
        let union = self.width * self.height + other.width * other.height - common;
        if union > 0.0 { common / union } else { 0.0 }
    }
}

/// Finds faces (YuNet).
pub struct Detector<B: Backend> {
    network: Network<B>,
    /// The longer side pictures are scaled to before looking: larger finds
    /// smaller faces, slower.
    pub size: usize,
    /// The least score of a face kept.
    pub threshold: f32,
}

/// The strides YuNet looks at, its outputs' order.
const STRIDES: [usize; 3] = [8, 16, 32];

impl<B: Backend> Detector<B>
where
    B::Weight: WeightInfo,
    B::Cache: CacheInfo,
{
    pub fn open(backend: &B, path: impl AsRef<Path>) -> io::Result<Self> {
        let network = Network::open(backend, path)?;
        let names: Vec<String> = ["cls", "obj", "bbox", "kps"]
            .iter()
            .flat_map(|what| STRIDES.map(|s| format!("{what}_{s}")))
            .collect();
        if network.outputs() != names {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("not YuNet: its outputs are {:?}", network.outputs()),
            ));
        }
        Ok(Self {
            network,
            size: 640,
            threshold: 0.8,
        })
    }

    /// The faces in `picture`, the surest first.
    pub fn detect(&self, backend: &B, picture: Rgb<'_>) -> Vec<Face> {
        if picture.width == 0 || picture.height == 0 {
            return Vec::new();
        }
        // Scaled so the longer side is `size` at most, then padded to
        // multiples of 32 below and to the right.
        let scale = (self.size as f32 / picture.width.max(picture.height) as f32).min(1.0);
        let w = ((picture.width as f32 * scale).round() as usize).max(1);
        let h = ((picture.height as f32 * scale).round() as usize).max(1);
        let (pw, ph) = (w.next_multiple_of(32), h.next_multiple_of(32));
        let scaled = shrink(picture, w, h);
        // Blue, green, red planes, 0 to 255, as OpenCV gives it.
        let mut input = vec![0f32; 3 * ph * pw];
        for y in 0..h {
            for x in 0..w {
                for c in 0..3 {
                    input[((2 - c) * ph + y) * pw + x] = scaled[(y * w + x) * 3 + c];
                }
            }
        }
        let outputs = self.network.run(backend, &input, &[1, 3, ph, pw]);
        let mut faces = Vec::new();
        for (level, stride) in STRIDES.into_iter().enumerate() {
            let (cls, obj) = (&outputs[level].values, &outputs[3 + level].values);
            let (bbox, kps) = (&outputs[6 + level].values, &outputs[9 + level].values);
            let columns = pw / stride;
            for (i, (&c, &o)) in cls.iter().zip(obj).enumerate() {
                let score = (c.clamp(0.0, 1.0) * o.clamp(0.0, 1.0)).sqrt();
                if score < self.threshold {
                    continue;
                }
                let (col, row) = ((i % columns) as f32, (i / columns) as f32);
                let s = stride as f32;
                let b = &bbox[i * 4..i * 4 + 4];
                let (cx, cy) = ((col + b[0]) * s, (row + b[1]) * s);
                let (bw, bh) = (b[2].exp() * s, b[3].exp() * s);
                let k = &kps[i * 10..i * 10 + 10];
                let landmarks = std::array::from_fn(|n| {
                    (
                        (k[2 * n] + col) * s / scale,
                        (k[2 * n + 1] + row) * s / scale,
                    )
                });
                faces.push(Face {
                    x: (cx - bw / 2.0) / scale,
                    y: (cy - bh / 2.0) / scale,
                    width: bw / scale,
                    height: bh / scale,
                    landmarks,
                    score,
                });
            }
        }
        // The surest of each group of boxes that overlap much.
        faces.sort_by(|a, b| b.score.total_cmp(&a.score));
        let mut kept: Vec<Face> = Vec::new();
        for face in faces {
            if kept.iter().all(|k| k.overlap(&face) < 0.3) {
                kept.push(face);
            }
        }
        kept
    }
}

/// `picture` made `w` × `h`, each pixel the mean of those it covers (or,
/// made larger, between its neighbours): RGB as f32.
fn shrink(picture: Rgb<'_>, w: usize, h: usize) -> Vec<f32> {
    let (sx, sy) = (
        picture.width as f32 / w as f32,
        picture.height as f32 / h as f32,
    );
    let mut out = vec![0f32; w * h * 3];
    for y in 0..h {
        let (y0, y1) = (y as f32 * sy, (y + 1) as f32 * sy);
        for x in 0..w {
            let (x0, x1) = (x as f32 * sx, (x + 1) as f32 * sx);
            let pixel = &mut out[(y * w + x) * 3..][..3];
            if sx <= 1.0 && sy <= 1.0 {
                for (c, p) in pixel.iter_mut().enumerate() {
                    *p = picture.bilinear((x0 + x1) / 2.0 - 0.5, (y0 + y1) / 2.0 - 0.5, c);
                }
                continue;
            }
            let mut weight = 0.0;
            let mut sum = [0f32; 3];
            for yy in y0 as usize..(y1.ceil() as usize).min(picture.height) {
                let wy = (y1.min(yy as f32 + 1.0) - y0.max(yy as f32)).max(0.0);
                for xx in x0 as usize..(x1.ceil() as usize).min(picture.width) {
                    let wx = (x1.min(xx as f32 + 1.0) - x0.max(xx as f32)).max(0.0);
                    for (c, s) in sum.iter_mut().enumerate() {
                        *s += picture.at(xx, yy, c) * wx * wy;
                    }
                    weight += wx * wy;
                }
            }
            for (p, s) in pixel.iter_mut().zip(sum) {
                *p = s / weight.max(f32::MIN_POSITIVE);
            }
        }
    }
    out
}

/// Where SFace expects the landmarks in its 112 × 112 picture (ArcFace's
/// template), in [`Face::landmarks`]' order.
const TEMPLATE: [(f32, f32); 5] = [
    (38.2946, 51.6963),
    (73.5318, 51.5014),
    (56.0252, 71.7366),
    (41.5493, 92.3655),
    (70.7299, 92.2041),
];

/// SFace's picture's side.
const SIDE: usize = 112;

/// The turn, scale and shift taking `from` nearest to `to` (least
/// squares): as complex numbers, `z × p + t`.
fn similarity_transform(from: &[(f32, f32); 5], to: &[(f32, f32); 5]) -> ((f32, f32), (f32, f32)) {
    let mean = |points: &[(f32, f32); 5]| {
        let (x, y) = points
            .iter()
            .fold((0.0, 0.0), |(x, y), p| (x + p.0, y + p.1));
        (x / 5.0, y / 5.0)
    };
    let (pm, qm) = (mean(from), mean(to));
    // z = Σ conj(p) q / Σ |p|², the points less their means.
    let (mut re, mut im, mut norm) = (0.0, 0.0, 0.0);
    for (p, q) in from.iter().zip(to) {
        let (px, py) = (p.0 - pm.0, p.1 - pm.1);
        let (qx, qy) = (q.0 - qm.0, q.1 - qm.1);
        re += px * qx + py * qy;
        im += px * qy - py * qx;
        norm += px * px + py * py;
    }
    let z = (
        re / norm.max(f32::MIN_POSITIVE),
        im / norm.max(f32::MIN_POSITIVE),
    );
    let t = (
        qm.0 - (z.0 * pm.0 - z.1 * pm.1),
        qm.1 - (z.0 * pm.1 + z.1 * pm.0),
    );
    (z, t)
}

/// `face` of `picture`, turned and scaled to SFace's template: 112 × 112
/// RGB as f32.
pub fn align(picture: Rgb<'_>, face: &Face) -> Vec<f32> {
    let (z, t) = similarity_transform(&face.landmarks, &TEMPLATE);
    // Each pixel of the result from where it comes: p = (q − t) / z.
    let norm = z.0 * z.0 + z.1 * z.1;
    let inverse = (z.0 / norm, -z.1 / norm);
    let mut out = vec![0f32; SIDE * SIDE * 3];
    for v in 0..SIDE {
        for u in 0..SIDE {
            let (qx, qy) = (u as f32 - t.0, v as f32 - t.1);
            let x = inverse.0 * qx - inverse.1 * qy;
            let y = inverse.0 * qy + inverse.1 * qx;
            for c in 0..3 {
                out[(v * SIDE + u) * 3 + c] = picture.bilinear(x, y, c);
            }
        }
    }
    out
}

/// Describes faces (SFace).
pub struct Recognizer<B: Backend> {
    network: Network<B>,
}

/// How many numbers describe a face.
pub const EMBEDDING: usize = 128;

impl<B: Backend> Recognizer<B>
where
    B::Weight: WeightInfo,
    B::Cache: CacheInfo,
{
    pub fn open(backend: &B, path: impl AsRef<Path>) -> io::Result<Self> {
        let network = Network::open(backend, path)?;
        if network.outputs().len() != 1 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("not SFace: its outputs are {:?}", network.outputs()),
            ));
        }
        Ok(Self { network })
    }

    /// `face`'s description: [`EMBEDDING`] numbers, of length 1.
    pub fn embed(&self, backend: &B, picture: Rgb<'_>, face: &Face) -> Vec<f32> {
        let aligned = align(picture, face);
        // Red, green, blue planes, 0 to 255 (the network scales them).
        let mut input = vec![0f32; 3 * SIDE * SIDE];
        for (i, pixel) in aligned.as_chunks::<3>().0.iter().enumerate() {
            for (c, &value) in pixel.iter().enumerate() {
                input[c * SIDE * SIDE + i] = value;
            }
        }
        let mut out = self
            .network
            .run(backend, &input, &[1, 3, SIDE, SIDE])
            .remove(0)
            .values;
        assert_eq!(out.len(), EMBEDDING, "SFace's output");
        let length = out.iter().map(|v| v * v).sum::<f32>().sqrt();
        out.iter_mut()
            .for_each(|v| *v /= length.max(f32::MIN_POSITIVE));
        out
    }
}

/// How alike two descriptions are: their cosine, 1 for the same.
pub fn similarity(a: &[f32], b: &[f32]) -> f32 {
    let dot: f32 = a.iter().zip(b).map(|(x, y)| x * y).sum();
    let norms =
        a.iter().map(|v| v * v).sum::<f32>().sqrt() * b.iter().map(|v| v * v).sum::<f32>().sqrt();
    if norms > 0.0 { dot / norms } else { 0.0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_template_maps_onto_itself_and_turns_follow() {
        let (z, t) = similarity_transform(&TEMPLATE, &TEMPLATE);
        assert!((z.0 - 1.0).abs() < 1e-5 && z.1.abs() < 1e-5, "{z:?}");
        assert!(t.0.abs() < 1e-3 && t.1.abs() < 1e-3, "{t:?}");
        // The template twice as large, turned a quarter, moved.
        let moved = TEMPLATE.map(|(x, y)| (100.0 - 2.0 * y, 50.0 + 2.0 * x));
        let (z, _) = similarity_transform(&moved, &TEMPLATE);
        // Back: half the size, a quarter the other way.
        assert!(z.0.abs() < 1e-4 && (z.1 + 0.5).abs() < 1e-4, "{z:?}");
    }

    #[test]
    fn overlapping_boxes_and_similarities() {
        let face = |x: f32| Face {
            x,
            y: 0.0,
            width: 10.0,
            height: 10.0,
            landmarks: [(0.0, 0.0); 5],
            score: 1.0,
        };
        assert!((face(0.0).overlap(&face(0.0)) - 1.0).abs() < 1e-6);
        assert!((face(0.0).overlap(&face(5.0)) - 50.0 / 150.0).abs() < 1e-6);
        assert_eq!(face(0.0).overlap(&face(20.0)), 0.0);
        assert!((similarity(&[1.0, 0.0], &[2.0, 0.0]) - 1.0).abs() < 1e-6);
        assert!(similarity(&[1.0, 0.0], &[0.0, 1.0]).abs() < 1e-6);
    }

    #[test]
    fn shrinking_averages_and_keeps_colours() {
        let pixels: Vec<u8> = (0..4 * 2).flat_map(|i| [i as u8 * 10, 100, 200]).collect();
        let picture = Rgb {
            width: 4,
            height: 2,
            pixels: &pixels,
        };
        let small = shrink(picture, 2, 1);
        // The first output pixel covers pixels 0, 1, 4 and 5.
        assert!(
            (small[0] - (0.0 + 10.0 + 40.0 + 50.0) / 4.0).abs() < 1e-4,
            "{small:?}"
        );
        assert!((small[1] - 100.0).abs() < 1e-4 && (small[2] - 200.0).abs() < 1e-4);
    }
}

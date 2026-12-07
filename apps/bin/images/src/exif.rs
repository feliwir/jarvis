//! EXIF: what the picture says about itself (for the information pane),
//! and turning a JPEG without decoding it, by its orientation tag alone.
//!
//! JPEG loses a little each time it is encoded, so a JPEG that is only
//! turned or mirrored keeps its pixels as they are and has its tag say
//! the new way up instead, as GNOME's Loupe and digiKam do. (Writing the
//! tag *and* turning the pixels is how other viewers have turned pictures
//! twice: one or the other.)

use std::io::{BufRead, Seek};

/// Where an EXIF block (a TIFF structure) keeps its orientation: the
/// offset of the tag's value in the block, and whether the block is big
/// endian.
fn orientation_at(tiff: &[u8]) -> Option<(usize, bool)> {
    let big = match tiff.get(..4)? {
        [b'I', b'I', 42, 0] => false,
        [b'M', b'M', 0, 42] => true,
        _ => return None,
    };
    let u16_at = |at: usize| -> Option<u16> {
        let bytes: [u8; 2] = tiff.get(at..at + 2)?.try_into().ok()?;
        Some(if big {
            u16::from_be_bytes(bytes)
        } else {
            u16::from_le_bytes(bytes)
        })
    };
    let u32_at = |at: usize| -> Option<u32> {
        let bytes: [u8; 4] = tiff.get(at..at + 4)?.try_into().ok()?;
        Some(if big {
            u32::from_be_bytes(bytes)
        } else {
            u32::from_le_bytes(bytes)
        })
    };
    let ifd = u32_at(4)? as usize;
    let count = u16_at(ifd)? as usize;
    for entry in 0..count {
        let at = ifd + 2 + entry * 12;
        // Orientation: a SHORT, one of it, in the entry itself.
        if u16_at(at)? == 0x0112 && u16_at(at + 2)? == 3 && u32_at(at + 4)? == 1 {
            u16_at(at + 8)?;
            return Some((at + 8, big));
        }
    }
    None
}

/// Where a JPEG's EXIF block starts, and how long it is.
fn jpeg_exif(jpeg: &[u8]) -> Option<(usize, usize)> {
    if jpeg.get(..2)? != [0xff, 0xd8] {
        return None;
    }
    let mut at = 2;
    loop {
        let marker = jpeg.get(at..at + 2)?;
        if marker[0] != 0xff {
            return None;
        }
        // Start of scan: the headers are over.
        if marker[1] == 0xda || marker[1] == 0xd9 {
            return None;
        }
        let len = u16::from_be_bytes(jpeg.get(at + 2..at + 4)?.try_into().ok()?) as usize;
        if len < 2 {
            return None;
        }
        let body = jpeg.get(at + 4..at + 2 + len)?;
        if marker[1] == 0xe1 && body.starts_with(b"Exif\0\0") {
            return Some((at + 4 + 6, len - 2 - 6));
        }
        at += 2 + len;
    }
}

/// A JPEG's bytes with its orientation tag saying `orientation` (EXIF's
/// number, 1 to 8): the tag rewritten, or an EXIF block holding only it
/// added if there is none. `None` if it has EXIF without the tag, which
/// would have to be rebuilt.
pub fn reorient_jpeg(jpeg: &[u8], orientation: u8) -> Option<Vec<u8>> {
    let mut out = jpeg.to_vec();
    match jpeg_exif(jpeg) {
        Some((start, len)) => {
            let (at, big) = orientation_at(&jpeg[start..start + len])?;
            let value = orientation as u16;
            let bytes = if big {
                value.to_be_bytes()
            } else {
                value.to_le_bytes()
            };
            out[start + at..start + at + 2].copy_from_slice(&bytes);
            Some(out)
        }
        None => {
            if jpeg.get(..2)? != [0xff, 0xd8] {
                return None;
            }
            // Little-endian TIFF: its header, one directory of one entry,
            // and no next directory.
            let mut segment = vec![0xff, 0xe1, 0, 0];
            segment.extend_from_slice(b"Exif\0\0");
            segment.extend_from_slice(&[b'I', b'I', 42, 0, 8, 0, 0, 0]);
            segment.extend_from_slice(&1u16.to_le_bytes());
            segment.extend_from_slice(&0x0112u16.to_le_bytes());
            segment.extend_from_slice(&3u16.to_le_bytes());
            segment.extend_from_slice(&1u32.to_le_bytes());
            segment.extend_from_slice(&(orientation as u16).to_le_bytes());
            segment.extend_from_slice(&[0, 0]);
            segment.extend_from_slice(&0u32.to_le_bytes());
            let len = (segment.len() - 2) as u16;
            segment[2..4].copy_from_slice(&len.to_be_bytes());
            // After the JFIF header, if there is one, as JPEG files have
            // them.
            let mut at = 2;
            if jpeg.get(2..4) == Some(&[0xff, 0xe0]) {
                let len = u16::from_be_bytes(jpeg.get(4..6)?.try_into().ok()?) as usize;
                at = 4 + len;
            }
            out.splice(at..at, segment);
            Some(out)
        }
    }
}

/// What the information pane shows of a picture's EXIF: names and
/// values, in the order they are shown.
pub fn details(file: &mut (impl BufRead + Seek)) -> Vec<(String, String)> {
    let Ok(exif) = exif::Reader::new().read_from_container(file) else {
        return Vec::new();
    };
    let field = |tag: exif::Tag| -> Option<String> {
        let field = exif.get_field(tag, exif::In::PRIMARY)?;
        let text = field.display_value().with_unit(&exif).to_string();
        let text = text.trim().trim_matches('"').trim().to_string();
        (!text.is_empty()).then_some(text)
    };
    let mut out = Vec::new();
    let mut push = |name: &str, value: Option<String>| {
        if let Some(value) = value {
            out.push((name.to_string(), value));
        }
    };
    push(
        "Taken",
        field(exif::Tag::DateTimeOriginal).or_else(|| field(exif::Tag::DateTime)),
    );
    let camera = match (field(exif::Tag::Make), field(exif::Tag::Model)) {
        (Some(make), Some(model)) if model.starts_with(&make) => Some(model),
        (Some(make), Some(model)) => Some(format!("{make} {model}")),
        (make, model) => make.or(model),
    };
    push("Camera", camera);
    push("Lens", field(exif::Tag::LensModel));
    push("Aperture", field(exif::Tag::FNumber));
    push("Exposure", field(exif::Tag::ExposureTime));
    push("ISO", field(exif::Tag::PhotographicSensitivity));
    push("Focal length", field(exif::Tag::FocalLength));
    push("Flash", field(exif::Tag::Flash));
    if let Some((latitude, longitude)) = gps(&exif) {
        push("Place", Some(format!("{latitude:.5}, {longitude:.5}")));
    }
    push("Software", field(exif::Tag::Software));
    push("Orientation", field(exif::Tag::Orientation));
    out
}

/// Where it was taken: latitude and longitude in degrees, north and
/// east positive.
fn gps(exif: &exif::Exif) -> Option<(f64, f64)> {
    let place = |value: exif::Tag, reference: exif::Tag| -> Option<f64> {
        let field = exif.get_field(value, exif::In::PRIMARY)?;
        let exif::Value::Rational(parts) = &field.value else {
            return None;
        };
        let degrees = parts.first()?.to_f64()
            + parts.get(1).map_or(0.0, |r| r.to_f64()) / 60.0
            + parts.get(2).map_or(0.0, |r| r.to_f64()) / 3600.0;
        let side = field_text(exif, reference).unwrap_or_default();
        Some(if side.starts_with('S') || side.starts_with('W') {
            -degrees
        } else {
            degrees
        })
    };
    let latitude = place(exif::Tag::GPSLatitude, exif::Tag::GPSLatitudeRef)?;
    let longitude = place(exif::Tag::GPSLongitude, exif::Tag::GPSLongitudeRef)?;
    (latitude.is_finite()
        && longitude.is_finite()
        && latitude.abs() <= 90.0
        && longitude.abs() <= 180.0)
        .then_some((latitude, longitude))
}

/// For the photo library: when the picture was taken
/// (`YYYY-MM-DD HH:MM:SS`, as the camera's clock said) and where.
pub fn taken_and_place(file: &mut (impl BufRead + Seek)) -> (Option<String>, Option<(f64, f64)>) {
    let Ok(exif) = exif::Reader::new().read_from_container(file) else {
        return (None, None);
    };
    let taken = [exif::Tag::DateTimeOriginal, exif::Tag::DateTime]
        .into_iter()
        .find_map(|tag| {
            let field = exif.get_field(tag, exif::In::PRIMARY)?;
            let exif::Value::Ascii(parts) = &field.value else {
                return None;
            };
            let date = exif::DateTime::from_ascii(parts.first()?).ok()?;
            (date.year > 0 && (1..=12).contains(&date.month) && (1..=31).contains(&date.day)).then(
                || {
                    format!(
                        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
                        date.year, date.month, date.day, date.hour, date.minute, date.second
                    )
                },
            )
        });
    (taken, gps(&exif))
}

fn field_text(exif: &exif::Exif, tag: exif::Tag) -> Option<String> {
    let field = exif.get_field(tag, exif::In::PRIMARY)?;
    Some(field.display_value().to_string())
}

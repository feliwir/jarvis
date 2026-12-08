//! Without a window, for the assistant: what a picture is, and edits
//! saved as a copy beside it (the picture itself is left as it is).

use std::path::{Path, PathBuf};

use crate::edit::Edit;
use crate::load;
use crate::orient::{Area, Turn};
use crate::save::{self, Saved};

/// What the picture at `path` is: its size, kind, and what its EXIF
/// says (taken when, with what, where), a line each.
pub fn details(path: &Path) -> Result<String, String> {
    let picture = load::load(path)?;
    let mut out = format!("{}\n", path.display());
    for (name, value) in &picture.details {
        out.push_str(&format!("{name}: {value}\n"));
    }
    Ok(out)
}

/// What the picture at `path` shows, the right way up, in a few
/// sentences by the vision model in `models`.
pub fn describe(path: &Path, models: &Path) -> Result<String, String> {
    let picture = load::load(path)?;
    let vision = llm::Vision::load(&models.to_string_lossy())?;
    let rgb = picture.preview.to_rgb8();
    let text = vision.describe(rgb.as_raw(), rgb.width() as usize, rgb.height() as usize)?;
    Ok(format!(
        "{}
{text}
",
        path.display()
    ))
}

/// A turn by its name: right (clockwise), left, or around.
pub fn turn(name: &str) -> Result<Turn, String> {
    match name.trim().to_lowercase().as_str() {
        "right" | "clockwise" | "cw" | "90" => Ok(Turn::RIGHT),
        "left" | "counterclockwise" | "anticlockwise" | "ccw" | "-90" | "270" => Ok(Turn::LEFT),
        "around" | "180" | "upside-down" => Ok(Turn {
            flip: false,
            quarters: 2,
        }),
        other => Err(format!("{other:?} is no turn: say right, left or around.")),
    }
}

/// A mirroring by its name: sideways (left and right swapped) or
/// upside-down (top and bottom).
pub fn mirror(name: &str) -> Result<Turn, String> {
    match name.trim().to_lowercase().as_str() {
        "sideways" | "horizontal" | "horizontally" | "left-right" => Ok(Turn::MIRROR),
        "upside-down" | "vertical" | "vertically" | "top-bottom" => Ok(Turn::UPSIDE_DOWN),
        other => Err(format!(
            "{other:?} is no mirroring: say sideways or upside-down."
        )),
    }
}

/// A width-to-height ratio: `square`, or `4:3`, `16:9`, `3:4`.
pub fn ratio(name: &str) -> Result<f64, String> {
    let name = name.trim().to_lowercase();
    if name == "square" {
        return Ok(1.0);
    }
    let bad = || format!("{name:?} is no ratio: say square, or width:height like 4:3 or 9:16.");
    let (w, h) = name.split_once([':', 'x', '/']).ok_or_else(bad)?;
    let (w, h): (f64, f64) = (
        w.trim().parse().map_err(|_| bad())?,
        h.trim().parse().map_err(|_| bad())?,
    );
    if !(w > 0.0 && h > 0.0 && (w / h).is_finite()) {
        return Err(bad());
    }
    Ok(w / h)
}

/// The largest part of a `width` × `height` picture in the middle with
/// `ratio`.
pub fn centred(width: u32, height: u32, ratio: f64) -> Area {
    let (w, h) = if width as f64 / height as f64 > ratio {
        (
            ((height as f64 * ratio).round() as u32).clamp(1, width),
            height,
        )
    } else {
        (
            width,
            ((width as f64 / ratio).round() as u32).clamp(1, height),
        )
    };
    Area {
        x: (width - w) / 2,
        y: (height - h) / 2,
        width: w,
        height: h,
    }
}

/// What to do to a picture, in this order.
#[derive(Default)]
pub struct Change {
    pub mirror: Option<Turn>,
    pub turn: Option<Turn>,
    /// Cropped to the middle with this width-to-height ratio.
    pub crop: Option<f64>,
}

/// The picture at `path`, changed by `change`, saved as a copy beside it;
/// what was done, for people.
pub fn change(path: &Path, change: &Change) -> Result<(PathBuf, String), String> {
    let picture = load::load(path)?;
    if !picture.frames.is_empty() {
        return Err("It is an animation: those are shown, not edited.".into());
    }
    let (width, height) = (picture.width(), picture.height());
    let mut edit = Edit::default();
    for turn in [change.mirror, change.turn].into_iter().flatten() {
        edit = edit.turned(turn, width, height);
    }
    if let Some(ratio) = change.crop {
        let (shown_width, shown_height) = edit.size(width, height);
        edit = edit.cropped(centred(shown_width, shown_height, ratio), width, height);
    }
    if edit.is_none() {
        return Err("Nothing to change: give --turn, --mirror or --crop.".into());
    }
    let to = save::copy_name(&picture.path);
    let saved = save::save(&save::Job {
        from: picture.path.clone(),
        to: to.clone(),
        format: picture.format,
        source: picture.source.clone(),
        stored: picture.stored,
        edit,
        exif: picture.exif.clone(),
        icc: picture.icc.clone(),
    })?;
    let (new_width, new_height) = edit.size(width, height);
    let how = match saved {
        Saved::Losslessly => ", turned by its orientation tag: no pixel changed",
        Saved::Encoded => "",
    };
    Ok((
        to.clone(),
        format!(
            "Saved a copy as {} ({new_width} × {new_height} pixels{how}). {} is as it was.\n",
            to.display(),
            path.file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
        ),
    ))
}

/// Writes a thumbnail of the picture at `path`, the right way up and at
/// most `size` pixels on its longer side, as the PNG picture `out`.
pub fn thumbnail(path: &Path, out: &Path, size: u32) -> Result<(), String> {
    let picture = crate::load::load(path)?;
    let size = size.clamp(1, 4096);
    let shown = &picture.preview;
    let small = if shown.width().max(shown.height()) > size {
        shown.resize(size, size, image::imageops::FilterType::Triangle)
    } else {
        (**shown).clone()
    };
    small
        .into_rgba8()
        .save_with_format(out, image::ImageFormat::Png)
        .map_err(|e| format!("{}: {e}", out.display()))
}

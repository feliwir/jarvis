use clap::Parser;

/// Shows pictures, and turns, mirrors and crops them.
///
/// Shows the picture FILE the right way up, as its EXIF orientation
/// says, fitted to the window; the others in its folder are a key away.
/// Reads JPEG, PNG, GIF and APNG (animations play), WebP, BMP, ICO, TIFF,
/// TGA, PNM, QOI, Radiance HDR, OpenEXR, DDS and farbfeld.
///
/// Edits are kept apart until saved: as a copy beside the picture
/// (Ctrl+S), or over it. A JPEG that is only turned or mirrored is saved
/// by its orientation tag, losing nothing; anything else is encoded anew,
/// keeping its EXIF and colour profile.
///
/// Keys: Left and Right (or Page Up and Page Down) go to the picture
/// before and after; + and - zoom, 0 fits, 1 shows a pixel as a pixel;
/// the wheel zooms where the pointer is, dragging moves, a double click
/// switches between fitting and a pixel a pixel. Ctrl+R turns right,
/// Ctrl+Shift+R left; C crops (Enter applies, Escape cancels); I shows
/// the details; Ctrl+Z and Ctrl+Y undo and redo.
#[derive(Parser, Debug)]
#[command(name = "images", version)]
pub struct Cli {
    /// The picture to show.
    #[arg(value_name = "FILE")]
    pub file: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arguments() {
        let cli = Cli::parse_from(["images", "--", "/a b.jpg"]);
        assert_eq!(cli.file.as_deref(), Some("/a b.jpg"));
    }
}

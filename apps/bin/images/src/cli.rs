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
/// the details, and who is in the picture; F the faces found (once face
/// recognition is switched on there); Ctrl+Z and Ctrl+Y undo and redo.
///
/// Without a window: --details prints what FILE is (its size, kind, and
/// when, with what and where it was taken). --turn, --mirror and --crop
/// save the picture changed as a copy beside it, "photo (edited).jpg",
/// leaving FILE as it is; the mirroring is done first, then the turn,
/// then the crop. A JPEG only turned or mirrored loses nothing.
///
/// --index adds the pictures in the FOLDERs (by default ~/Pictures) to
/// the photo library, with when and where they were taken and, once face
/// recognition is switched on in the viewer, the faces in them; with
/// --watch it looks again every five minutes.
///
/// --thumbnail SIZE writes a thumbnail of FILE, the right way up and at
/// most SIZE pixels on its longer side, as the PNG picture OUT (for file
/// browsers: see the recipe's thumbnailer).
///
/// --person NAME shows the photos a contact is in, newest first (Left
/// and Right go through them). --find lists the photos in the library
/// that match --person, --words (in their descriptions), --folder, and a
/// period (--from, --to: 2025, 2025-06 or 2025-06-14), without a window.
#[derive(Parser, Debug)]
#[command(name = "images", version)]
pub struct Cli {
    /// Print what FILE is, without a window.
    #[arg(long, conflicts_with_all = ["turn", "mirror", "crop"], requires = "file")]
    pub details: bool,
    /// Print what FILE shows, in a few sentences said by the vision model
    /// (SmolVLM2), without a window.
    #[arg(long, conflicts_with_all = ["details", "turn", "mirror", "crop", "index", "find", "thumbnail"], requires = "file")]
    pub describe: bool,
    /// Turn FILE right (clockwise), left or around, saving a copy.
    #[arg(long, value_name = "WAY", requires = "file")]
    pub turn: Option<String>,
    /// Mirror FILE sideways or upside-down, saving a copy.
    #[arg(long, value_name = "HOW", requires = "file")]
    pub mirror: Option<String>,
    /// Crop FILE to its middle with a ratio (square, 4:3, 16:9, 9:16),
    /// saving a copy.
    #[arg(long, value_name = "RATIO", requires = "file")]
    pub crop: Option<String>,
    /// Index the pictures in these folders (by default ~/Pictures) for
    /// the photo library.
    #[arg(long, value_name = "FOLDER", num_args = 0.., conflicts_with_all = ["details", "turn", "mirror", "crop", "file"])]
    pub index: Option<Vec<String>>,
    /// With --index: index again every five minutes, for good.
    #[arg(long, requires = "index")]
    pub watch: bool,
    /// Where the face networks and the vision model are.
    #[arg(
        long,
        value_name = "FOLDER",
        default_value = "/mnt/data/models",
        hide = true
    )]
    pub models: String,
    /// List the photos found in the library, without a window.
    #[arg(long, conflicts_with_all = ["details", "turn", "mirror", "crop", "index", "file"])]
    pub find: bool,
    /// The photos this person (a contact's name) is in.
    #[arg(long, value_name = "NAME", conflicts_with_all = ["details", "turn", "mirror", "crop", "index"])]
    pub person: Option<String>,
    /// The photos this contact (by its number) is in.
    #[arg(long, value_name = "ID", hide = true, conflicts_with_all = ["person", "details", "turn", "mirror", "crop", "index"])]
    pub contact: Option<i64>,
    /// Also the photos the person is only suggested in, not confirmed.
    #[arg(long)]
    pub maybe: bool,
    /// With --find: words the photos' descriptions hold.
    #[arg(long, value_name = "WORDS", requires = "find")]
    pub words: Option<String>,
    /// With --find: photos in this folder or below.
    #[arg(long, value_name = "FOLDER", requires = "find")]
    pub folder: Option<String>,
    /// With --find: taken in this period or later (2025, 2025-06, 2025-06-14).
    #[arg(long, value_name = "DATE", requires = "find")]
    pub from: Option<String>,
    /// With --find: taken in this period or before.
    #[arg(long, value_name = "DATE", requires = "find")]
    pub to: Option<String>,
    /// Write a thumbnail of FILE at most SIZE pixels wide and high to OUT.
    #[arg(long, value_name = "SIZE", requires_all = ["file", "out"], conflicts_with_all = ["details", "turn", "mirror", "crop", "index", "find", "person", "contact"])]
    pub thumbnail: Option<u32>,
    /// The picture to show.
    #[arg(value_name = "FILE")]
    pub file: Option<String>,
    /// With --thumbnail: the PNG picture to write.
    #[arg(value_name = "OUT", requires = "thumbnail")]
    pub out: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arguments() {
        let cli = Cli::parse_from(["images", "--", "/a b.jpg"]);
        assert_eq!(cli.file.as_deref(), Some("/a b.jpg"));
        let cli = Cli::parse_from(["images", "--details", "--", "/a.jpg"]);
        assert!(cli.details);
        let cli = Cli::parse_from(["images", "--turn=right", "--crop=square", "--", "/a.jpg"]);
        assert_eq!(cli.turn.as_deref(), Some("right"));
        assert_eq!(cli.crop.as_deref(), Some("square"));
        assert!(Cli::try_parse_from(["images", "--details"]).is_err());
        let cli = Cli::parse_from(["images", "--index", "--watch"]);
        assert_eq!(cli.index, Some(Vec::new()));
        assert!(cli.watch);
        let cli = Cli::parse_from(["images", "--index", "/a", "/b"]);
        assert_eq!(cli.index, Some(vec!["/a".to_string(), "/b".to_string()]));
        assert!(Cli::try_parse_from(["images", "--watch"]).is_err());
        let cli = Cli::parse_from(["images", "--find", "--person=Noemi", "--from=2026"]);
        assert!(cli.find);
        assert_eq!(cli.person.as_deref(), Some("Noemi"));
        assert!(Cli::try_parse_from(["images", "--words=beach"]).is_err());
        assert!(Cli::try_parse_from(["images", "--find", "/a.jpg"]).is_err());
        let cli = Cli::parse_from(["images", "--person", "Noemi"]);
        assert!(!cli.find);
        assert!(Cli::try_parse_from(["images", "--details", "--turn=left", "/a.jpg"]).is_err());
        let cli = Cli::parse_from(["images", "--thumbnail=256", "--", "/a.exr", "/t.png"]);
        assert_eq!(cli.thumbnail, Some(256));
        assert_eq!(cli.out.as_deref(), Some("/t.png"));
        assert!(Cli::try_parse_from(["images", "--thumbnail=256", "--", "/a.exr"]).is_err());
        assert!(Cli::try_parse_from(["images", "--", "/a.exr", "/t.png"]).is_err());
    }
}

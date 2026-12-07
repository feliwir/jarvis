use clap::Parser;

/// A text and hex editor for files of any size.
///
/// Opens FILE, or a new file at FILE if there is none (empty, until it is
/// saved). The file is never read whole: what is shown is read as it is
/// shown, edits are kept apart until saved, and lines are counted in the
/// background, so files of many gigabytes, files without line breaks and
/// binary files open at once. Binary files open as hex.
///
/// Keys: Ctrl+S saves, Ctrl+Z undoes, Ctrl+Y (or Ctrl+Shift+Z) redoes,
/// Ctrl+F finds (F3 the next), Ctrl+G goes to a line (or, as hex, to an
/// offset), Ctrl+A selects everything, Ctrl+C, Ctrl+X and Ctrl+V copy,
/// cut and paste within the editor, Ctrl+H switches between text and
/// hex. Insert switches hex between typing over and inserting.
#[derive(Parser, Debug)]
#[command(name = "editor", version)]
pub struct Cli {
    /// The file to open.
    #[arg(value_name = "FILE")]
    pub file: Option<String>,
    /// Show it as hex, whatever it holds.
    #[arg(long)]
    pub hex: bool,
    /// Go to line LINE (counting from 1) once lines are counted that far.
    #[arg(long, value_name = "LINE")]
    pub line: Option<u64>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arguments() {
        let cli = Cli::parse_from(["editor", "--hex", "--line=12", "--", "/a b"]);
        assert!(cli.hex);
        assert_eq!(cli.line, Some(12));
        assert_eq!(cli.file.as_deref(), Some("/a b"));
        assert!(Cli::parse_from(["editor"]).file.is_none());
    }
}

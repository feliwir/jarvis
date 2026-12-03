use clap::Parser;

/// A file explorer in a window.
///
/// Shows the folder PATH (your home folder without one); if PATH is a
/// file, its folder, with the file selected and previewed. With
/// --search, the files and folders under PATH whose names contain TEXT.
///
/// In the window: a click opens a folder or selects a file; the arrow
/// keys move the selection, Enter opens, Backspace goes up a folder.
#[derive(Parser, Debug)]
#[command(name = "files", version)]
pub struct Cli {
    /// The folder or file to show.
    #[arg(value_name = "PATH")]
    pub path: Option<String>,
    /// Look for names containing TEXT under PATH.
    #[arg(long, value_name = "TEXT")]
    pub search: Option<String>,
}

use clap::Parser;

/// A file explorer in a window, or as text.
///
/// Shows the folder PATH (your home folder without one); if PATH is a
/// file, its folder, with the file selected and previewed. With
/// --search, the files and folders under PATH whose names contain TEXT.
/// With --list, prints them instead of opening a window.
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
    /// Print what is in the folder PATH, or what --search finds under
    /// it, as text instead of opening a window.
    #[arg(long)]
    pub list: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The arguments the recipe's actions make.
    #[test]
    fn the_actions_arguments_are_read() {
        let cli = Cli::try_parse_from(["files", "--search=-x y", "--"]).unwrap();
        assert_eq!(cli.search.as_deref(), Some("-x y"));
        assert_eq!(cli.path, None);
        let cli = Cli::try_parse_from(["files", "--", "-odd name"]).unwrap();
        assert_eq!(cli.path.as_deref(), Some("-odd name"));
        // The tool's.
        let cli =
            Cli::try_parse_from(["files", "--list", "--search=report", "--", "/home"]).unwrap();
        assert!(cli.list);
        assert_eq!(cli.search.as_deref(), Some("report"));
        assert_eq!(cli.path.as_deref(), Some("/home"));
    }
}

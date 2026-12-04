use clap::Parser;

/// An archive manager in a window.
///
/// Shows what the archive ARCHIVE holds: zip, 7z, tar, and tar or a
/// single file compressed with gzip, bzip2, xz or zstd. With --extract,
/// extracts it next to itself (into FOLDER with --extract-to); with
/// --pack, packs the files
/// and folders PATH into the new archive ARCHIVE, whose name says its
/// kind (.zip, .7z, .tar, .tar.gz, .tar.bz2, .tar.xz or .tar.zst). The
/// window shows the work and then the archive. With --list, prints
/// what ARCHIVE holds instead, without a window.
///
/// In the window: a click opens a folder or marks a file, Backspace goes
/// up a folder, Escape stops the work under way.
#[derive(Parser, Debug)]
#[command(name = "archives", version)]
pub struct Cli {
    /// The archive to show or extract; with --pack, what to pack.
    #[arg(value_name = "PATH")]
    pub paths: Vec<String>,
    /// Extract the archive, next to it unless --extract-to says where.
    #[arg(long)]
    pub extract: bool,
    /// Extract the archive into FOLDER.
    #[arg(long, value_name = "FOLDER")]
    pub extract_to: Option<String>,
    /// Pack PATH into the new archive ARCHIVE.
    #[arg(long, value_name = "ARCHIVE")]
    pub pack: Option<String>,
    /// Print what the archive holds as text instead of opening a window:
    /// a summary, then its entries with their sizes. Nothing is written.
    #[arg(long, conflicts_with_all = ["extract", "extract_to", "pack"])]
    pub list: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The arguments the recipe's actions make.
    #[test]
    fn the_actions_arguments_are_read() {
        let cli = Cli::try_parse_from(["archives", "--", "/home/a.zip"]).unwrap();
        assert_eq!(cli.paths, ["/home/a.zip"]);
        assert_eq!(cli.extract_to, None);
        let cli = Cli::try_parse_from(["archives", "--extract-to=/tmp/x", "--", "-a.zip"]).unwrap();
        assert_eq!(cli.extract_to.as_deref(), Some("/tmp/x"));
        assert_eq!(cli.paths, ["-a.zip"]);
        // The optional folder left out.
        let cli = Cli::try_parse_from(["archives", "--extract", "--", "a.zip"]).unwrap();
        assert!(cli.extract);
        assert_eq!(cli.extract_to, None);
        let cli = Cli::try_parse_from(["archives", "--pack=/b.tar.xz", "--", "/b"]).unwrap();
        assert_eq!(cli.pack.as_deref(), Some("/b.tar.xz"));
        assert_eq!(cli.paths, ["/b"]);
        // The tool's.
        let cli = Cli::try_parse_from(["archives", "--list", "--", "/a.7z"]).unwrap();
        assert!(cli.list);
        assert_eq!(cli.paths, ["/a.7z"]);
    }
}

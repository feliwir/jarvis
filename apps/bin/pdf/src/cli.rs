use clap::Parser;

/// Shows PDF documents, and reads their text and pictures.
///
/// Shows the document FILE a page at a time, fitted to the window's
/// width. Keys: Left and Right (or Page Up and Page Down) go to the page
/// before and after, Home and End to the first and last; Up and Down
/// and the wheel scroll, going on to the next page at the end; + and -
/// zoom, 0 fits the width, 9 the whole page.
///
/// Without a window: --details prints what FILE is (its title, author,
/// pages and their size, whether it holds text and how many pictures).
/// --text prints its text, page by page, in reading order (--pages
/// picks some: 3, 2-5, 4-). --images lists the pictures in it, where
/// they are and how large; with --describe, what each shows, said by
/// the vision model. --save-images writes them into a folder as PNG.
/// --thumbnail SIZE writes its first page, at most SIZE pixels wide and
/// high, as the PNG picture OUT (for file browsers).
#[derive(Parser, Debug)]
#[command(name = "pdf", version)]
pub struct Cli {
    /// Print what FILE is, without a window.
    #[arg(long, requires = "file", conflicts_with_all = ["text", "images", "thumbnail"])]
    pub details: bool,
    /// Print FILE's text, without a window.
    #[arg(long, requires = "file", conflicts_with_all = ["images", "thumbnail"])]
    pub text: bool,
    /// List the pictures in FILE, without a window.
    #[arg(long, requires = "file", conflicts_with = "thumbnail")]
    pub images: bool,
    /// With --images: say what each picture shows.
    #[arg(long, requires = "images")]
    pub describe: bool,
    /// With --images: write the pictures as PNG into FOLDER.
    #[arg(long, value_name = "FOLDER", requires = "images")]
    pub save_images: Option<String>,
    /// The pages, from 1: 3, 2-5, 4- or -2 (with --text and --images); the
    /// page to show first (a number).
    #[arg(long, value_name = "PAGES")]
    pub pages: Option<String>,
    /// Where the vision model is (for --describe).
    #[arg(
        long,
        value_name = "FOLDER",
        default_value = "/mnt/data/models",
        hide = true
    )]
    pub models: String,
    /// Write FILE's first page at most SIZE pixels wide and high to OUT.
    #[arg(long, value_name = "SIZE", requires_all = ["file", "out"])]
    pub thumbnail: Option<u32>,
    /// The document to show.
    #[arg(value_name = "FILE")]
    pub file: Option<String>,
    /// With --thumbnail: the PNG picture to write.
    #[arg(value_name = "OUT", requires = "thumbnail")]
    pub out: Option<String>,
}

/// Pages from 1 to `count` that `pages` says ("3", "2-5", "4-", "-2"),
/// as indices from 0; all of them if `pages` is None.
pub fn page_range(pages: Option<&str>, count: usize) -> Result<std::ops::Range<usize>, String> {
    let Some(pages) = pages.map(str::trim).filter(|p| !p.is_empty()) else {
        return Ok(0..count);
    };
    let number = |text: &str, otherwise: usize| -> Result<usize, String> {
        let text = text.trim();
        if text.is_empty() {
            return Ok(otherwise);
        }
        text.parse::<usize>()
            .map_err(|_| format!("{pages:?} is not pages like 3, 2-5 or 4-"))
    };
    let (first, last) = match pages.split_once('-') {
        Some((a, b)) => (number(a, 1)?, number(b, count)?),
        None => {
            let n = number(pages, 1)?;
            (n, n)
        }
    };
    if first == 0 || first > last || first > count {
        return Err(format!(
            "it has {count} page{}; {pages} are not among them",
            if count == 1 { "" } else { "s" }
        ));
    }
    Ok(first - 1..last.min(count))
}

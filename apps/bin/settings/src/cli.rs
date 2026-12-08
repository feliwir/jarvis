use clap::Parser;

/// The system's settings in one place, or changed from the command line.
///
/// The scale, how large everything on the screen is (text, windows,
/// pictures): the desktop's, changed at once and remembered. The size of
/// thumbnails in lists, as in Files, which the scale makes larger too.
/// The keyboard's layout, for every program at once.
#[derive(Parser, Debug)]
#[command(name = "settings", version)]
pub struct Cli {
    /// Change the scale: a number (1.5), a percentage (150%), larger,
    /// smaller or default. The screen takes the nearest it can.
    #[arg(long, value_name = "SCALE")]
    pub scale: Option<String>,
    /// Change the size of thumbnails: smallest, small, medium, large,
    /// larger, largest, or larger, smaller or default.
    #[arg(long, value_name = "SIZE")]
    pub thumbnails: Option<String>,
    /// Change the keyboard layout: us, de or gb (or its name, German).
    #[arg(long, value_name = "LAYOUT")]
    pub keyboard: Option<String>,
    /// Print the settings instead of opening a window (after changing
    /// any asked for).
    #[arg(long)]
    pub print: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_tools_arguments_are_read() {
        let cli = Cli::try_parse_from(["settings", "--print", "--scale=150%"]).unwrap();
        assert!(cli.print);
        assert_eq!(cli.scale.as_deref(), Some("150%"));
    }
}

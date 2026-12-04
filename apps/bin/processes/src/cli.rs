use clap::Parser;

/// A process manager in a window, or a list as text.
///
/// The programs that run, with their process ids, users and the
/// programs that started them, and how long the machine has been up and
/// how much memory is free. Click a column's heading to sort by it; type
/// in the filter to narrow the list. Select a program and press End
/// process (or Delete), then confirm, to end it. Init cannot be ended.
#[derive(Parser, Debug)]
#[command(name = "processes", version)]
pub struct Cli {
    /// Show only the programs whose names (or process ids) contain TEXT.
    #[arg(long, value_name = "TEXT", allow_hyphen_values = true)]
    pub filter: Option<String>,

    /// Print the programs that run as text instead of opening a window:
    /// the machine's uptime and free memory, then the programs (those
    /// --filter keeps), by name. Nothing is ended.
    #[arg(long)]
    pub list: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The arguments the recipe's actions make.
    #[test]
    fn the_actions_arguments_are_read() {
        let cli = Cli::try_parse_from(["processes", "--filter=vkcube"]).unwrap();
        assert_eq!(cli.filter.as_deref(), Some("vkcube"));
        assert!(Cli::try_parse_from(["processes"]).unwrap().filter.is_none());
        // The tool's.
        let cli = Cli::try_parse_from(["processes", "--list", "--filter=term"]).unwrap();
        assert!(cli.list);
        assert_eq!(cli.filter.as_deref(), Some("term"));
        assert!(!Cli::try_parse_from(["processes"]).unwrap().list);
    }
}

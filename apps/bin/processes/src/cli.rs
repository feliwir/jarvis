use clap::Parser;

/// A process manager in a window.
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
    }
}

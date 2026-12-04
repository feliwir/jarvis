use clap::Parser;

/// A clock in a window, or the time as text.
///
/// The time on a dial and in digits, the date and the time zone (from
/// TZ; UTC without it), a timer, and a stopwatch with laps. Space starts
/// and stops the timer or the stopwatch, R resets it, L takes a lap.
#[derive(Parser, Debug)]
#[command(name = "clock", version)]
pub struct Cli {
    /// Open the stopwatch, already running.
    #[arg(long)]
    pub stopwatch: bool,
    /// Start a timer for LENGTH, like 30m, 1h30m, 90s, 1:30 or 25 (minutes).
    #[arg(long, value_name = "LENGTH", allow_hyphen_values = true)]
    pub timer: Option<String>,
    /// Print the date and time now instead of opening a window; with
    /// --timer, say when a timer of that length would end.
    #[arg(long)]
    pub print: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The arguments the recipe's actions make.
    #[test]
    fn the_actions_arguments_are_read() {
        let cli = Cli::try_parse_from(["clock", "--timer=1h 30m"]).unwrap();
        assert_eq!(cli.timer.as_deref(), Some("1h 30m"));
        assert!(
            Cli::try_parse_from(["clock", "--stopwatch"])
                .unwrap()
                .stopwatch
        );
        // The tools'.
        let cli = Cli::try_parse_from(["clock", "--print", "--timer=5m"]).unwrap();
        assert!(cli.print);
        assert_eq!(cli.timer.as_deref(), Some("5m"));
        assert!(
            Cli::try_parse_from(["clock", "--print"])
                .unwrap()
                .timer
                .is_none()
        );
    }
}

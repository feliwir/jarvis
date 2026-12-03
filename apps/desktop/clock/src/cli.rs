use clap::Parser;

/// A clock in a window.
///
/// The time on a dial and in digits, the date and the time zone (from
/// TZ; UTC without it), and a stopwatch with laps: Space starts and
/// stops it, L takes a lap, R resets it.
#[derive(Parser, Debug)]
#[command(name = "clock", version)]
pub struct Cli {
    /// Open the stopwatch, already running.
    #[arg(long)]
    pub stopwatch: bool,
}

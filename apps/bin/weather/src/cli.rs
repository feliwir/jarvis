use clap::Parser;

/// The weather in a window, or as text.
///
/// The weather now, the next 24 hours and the coming week for a place you
/// choose, from Open-Meteo (open-meteo.com) over the network; no account
/// or key is needed. The place and the unit chosen are remembered in
/// ~/.config/weather/settings.json.
#[derive(Parser, Debug)]
#[command(name = "weather", version)]
pub struct Cli {
    /// Show the weather for PLACE, a town or city like Berlin or
    /// "Paris, Texas": the best match is chosen and remembered.
    #[arg(long, value_name = "PLACE", allow_hyphen_values = true)]
    pub place: Option<String>,

    /// Print the weather as text instead of opening a window: now, the
    /// next hours and the coming days, for PLACE or the remembered place.
    #[arg(long)]
    pub report: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The arguments the recipe's action makes.
    #[test]
    fn the_actions_arguments_are_read() {
        let cli = Cli::try_parse_from(["weather", "--place=Paris, Texas"]).unwrap();
        assert_eq!(cli.place.as_deref(), Some("Paris, Texas"));
        assert!(Cli::try_parse_from(["weather"]).unwrap().place.is_none());
        // The tool's.
        let cli = Cli::try_parse_from(["weather", "--report", "--place=Wiesloch"]).unwrap();
        assert!(cli.report);
        assert_eq!(cli.place.as_deref(), Some("Wiesloch"));
    }
}

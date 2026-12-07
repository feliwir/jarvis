use clap::Parser;

/// The people you know, in a window or as text.
///
/// Names, nicknames, birthdays, e-mail addresses, phone numbers,
/// addresses and notes, kept in the library database
/// (~/.local/share/library/library.sqlite) with the faces of the people
/// in your photos. Nothing leaves the machine.
///
/// Without a window: --find prints what is known of the people a name
/// may mean, and how many photos they are in; --list prints everyone;
/// --import reads vCard files (.vcf, from phones and other programs) and
/// --export writes everyone to one.
#[derive(Parser, Debug)]
#[command(name = "contacts", version)]
pub struct Cli {
    /// Print the people NAME may mean (a name, nickname, part of one, an
    /// e-mail address or phone number), without a window.
    #[arg(long, value_name = "NAME", conflicts_with_all = ["list", "import", "export"])]
    pub find: Option<String>,
    /// Print everyone, without a window.
    #[arg(long, conflicts_with_all = ["import", "export"])]
    pub list: bool,
    /// Add the people in vCard file FILE (or update them, by their UID).
    #[arg(long, value_name = "FILE", conflicts_with = "export")]
    pub import: Option<String>,
    /// Write everyone to vCard file FILE.
    #[arg(long, value_name = "FILE")]
    pub export: Option<String>,
    /// Show the person NAME may mean.
    #[arg(value_name = "NAME")]
    pub name: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arguments() {
        let cli = Cli::try_parse_from(["contacts", "--find=Anna"]).unwrap();
        assert_eq!(cli.find.as_deref(), Some("Anna"));
        let cli = Cli::try_parse_from(["contacts", "--", "Anna Berg"]).unwrap();
        assert_eq!(cli.name.as_deref(), Some("Anna Berg"));
        assert!(Cli::try_parse_from(["contacts", "--list", "--find=x"]).is_err());
        assert!(
            Cli::try_parse_from(["contacts", "--import=a.vcf"])
                .unwrap()
                .import
                .is_some()
        );
    }
}

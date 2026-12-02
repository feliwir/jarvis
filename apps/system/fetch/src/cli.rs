// The command line of `fetch`. Only clap here: build.rs includes this
// file to write the manual page.

use clap::Parser;

/// Fetch a URL over HTTP or HTTPS and print what the server sends.
///
/// Gets URL and writes the body to standard output (or to FILE with -o).
/// HTTPS is checked against the system's certificate authorities (rustls
/// with webpki's list), or the ones in --ca. Redirections are followed, up
/// to a few. Exits with 1 if the server answers with anything other than
/// success, or the request fails.
#[derive(Parser, Debug)]
#[command(name = "fetch", version)]
pub struct Cli {
    /// Show the request and the response's headers on standard error.
    #[arg(short = 'v')]
    pub verbose: bool,
    /// Write the body to FILE instead of standard output.
    #[arg(short = 'o', value_name = "FILE")]
    pub output: Option<String>,
    /// Trust the certificate authorities in FILE (PEM) as well.
    #[arg(long, value_name = "FILE")]
    pub ca: Option<String>,
    /// What to fetch: http://... or https://...
    pub url: String,
}

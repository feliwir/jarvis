// The command line of `jarvis`. Only clap here: build.rs includes this
// file to write the manual page.

use clap::Parser;

/// Ask Jarvis, the assistant built into the system.
///
/// Sends a question to the AI daemon (jarvisd) and prints the answer as
/// it is written. Above it, dimmed, each tool the assistant called to look
/// at the system: its files, its programs, the kernel's audit log.
/// Questions asked from the same shell continue one conversation.
///
/// Without a question, it reads questions line by line from standard
/// input (with a `jarvis>` prompt on a terminal) until the end of input.
#[derive(Parser, Debug)]
#[command(name = "jarvis", version)]
pub struct Cli {
    /// Show the model, the conversations it remembers, what the kernel
    /// recorded since it started, and its tools.
    #[arg(long, conflicts_with_all = ["new", "question"])]
    pub status: bool,

    /// Forget this shell's conversation and start a new one.
    #[arg(long, conflicts_with = "question")]
    pub new: bool,

    /// The question; all remaining words, so it needs no quotes.
    #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
    pub question: Vec<String>,
}

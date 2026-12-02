// The command line of `jsh`. Only clap here: build.rs includes this file
// to write the manual page.

use clap::Parser;

/// The Jarvis shell: a small POSIX-flavoured command language.
///
/// Runs commands and arguments with 'single' and "double" quotes and \
/// escapes; $NAME, ${NAME} and $? expand outside single quotes. Pipelines
/// (a | b), lists (a; b, a && b, a || b) and comments. Redirections: <
/// file, > file, >> file, 2> file, 2>&1. NAME=value before a command sets
/// it for that command; alone, for the shell. Built-ins: cd, pwd, exit,
/// export, unset, echo, help.
///
/// Without arguments it is interactive on a terminal (the prompt ends in
/// # for root, $ for everyone else) and otherwise reads commands from
/// standard input. With a script, it runs the script's lines; the script's
/// name is $0 and the arguments after it $1, $2 and so on.
///
/// Exits with the status of the last command; 127 if the script cannot
/// be read.
#[derive(Parser, Debug)]
#[command(name = "jsh", version)]
pub struct Cli {
    /// Run COMMANDS (one per line) instead of a script; the arguments
    /// after them become $1, $2 and so on.
    #[arg(short = 'c', value_name = "COMMANDS", allow_hyphen_values = true)]
    pub commands: Option<String>,

    /// The script to run and its arguments, or with -c only arguments.
    #[arg(
        value_name = "SCRIPT [ARGUMENT]...",
        trailing_var_arg = true,
        allow_hyphen_values = true
    )]
    pub args: Vec<String>,
}

use clap::Parser;

/// A terminal in a window.
///
/// Runs PROGRAM on a pseudo-terminal and shows what it writes, with
/// colours, the cursor and scrollback, as xterm-compatible terminals do;
/// what is typed in the window goes to it. Without PROGRAM it runs the
/// shell: $SHELL, else /bin/jsh. The window closes when the program ends.
///
/// Ctrl-C interrupts the program running in the foreground (the shell
/// itself stays). The mouse wheel scrolls back through what went by.
#[derive(Parser, Debug)]
#[command(name = "terminal", version)]
pub struct Cli {
    /// The program to run, and its arguments (after `--` if they start
    /// with a dash).
    #[arg(value_name = "PROGRAM", trailing_var_arg = true)]
    pub command: Vec<String>,
}

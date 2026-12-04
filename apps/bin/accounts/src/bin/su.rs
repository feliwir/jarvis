//! `su [-] [user] [-c command]`: runs a shell (or a command) as another
//! user, root by default. `-` (or `-l`) starts in that user's home, as a
//! login does.
//!
//! Only root can use it: becoming someone else from an ordinary account
//! needs a set-user-id program, which Jarvis does not have yet.

use accounts::{become_user, effective_uid, exec_shell, user_named};

fn fail(message: &str) -> ! {
    eprintln!("su: {message}");
    std::process::exit(1);
}

fn main() {
    // `-` alone means --login, which clap cannot name a flag.
    let args = std::env::args().map(|arg| if arg == "-" { "--login".into() } else { arg });
    let cli = <accounts::cli::Su as clap::Parser>::parse_from(args);
    let (login, command, name) = (cli.login, cli.command, cli.user);
    if effective_uid() != 0 {
        fail("only root can use su (Jarvis has no set-user-id programs yet)");
    }
    let name = name.unwrap_or_else(|| "root".into());
    let mut user =
        user_named(&name).unwrap_or_else(|| fail(&format!("user '{name}' does not exist")));
    if let Err(error) = become_user(&user) {
        fail(&format!("cannot become {name}: {error}"));
    }
    // Without `-`, the shell starts where su was run.
    if !login && let Ok(here) = std::env::current_dir() {
        user.home = here.to_string_lossy().into_owned();
    }
    let error = exec_shell(&user, command.as_deref());
    fail(&format!("cannot start {}: {error}", user.shell));
}

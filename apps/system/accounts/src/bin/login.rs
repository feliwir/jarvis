//! `login`: asks for a user name and password and starts that user's
//! shell as that user. Started as root by init on the terminal, again
//! each time the shell ends.
//!
//! Exits with 1 after three failed attempts, and with 2 at the end of the
//! input (Ctrl-D at the prompt), which init takes as the wish to power
//! off.

use std::io::Write;
use std::time::Duration;

use accounts::{
    User, become_user, exec_shell, hash_of, read_line, read_secret, user_named, verify,
};

const ATTEMPTS: usize = 3;
const END_OF_INPUT: i32 = 2;

fn main() {
    // No arguments; --help and --version.
    let _ = <accounts::cli::Login as clap::Parser>::parse();
    if accounts::effective_uid() != 0 {
        eprintln!("login: must be started as root");
        std::process::exit(1);
    }
    let mut failures = 0;
    while failures < ATTEMPTS {
        print!("jarvis login: ");
        let _ = std::io::stdout().flush();
        let Some(name) = read_line() else {
            println!();
            std::process::exit(END_OF_INPUT);
        };
        let name = name.trim();
        if name.is_empty() {
            continue;
        }
        let user = user_named(name);
        let hash = user.as_ref().and_then(hash_of);
        // An account without a password logs in at once, as on Unix.
        // Unknown names are asked for a password all the same, so the
        // prompt does not tell which names exist.
        let accepted = match (&user, hash.as_deref()) {
            (Some(_), Some("")) => true,
            _ => {
                let Some(password) = read_secret("Password: ") else {
                    std::process::exit(END_OF_INPUT);
                };
                hash.as_deref().is_some_and(|hash| verify(&password, hash))
            }
        };
        match user {
            Some(user) if accepted => start_session(&user, hash.as_deref() == Some("")),
            _ => {
                std::thread::sleep(Duration::from_secs(1));
                println!("Login incorrect\n");
                failures += 1;
            }
        }
    }
    std::process::exit(1);
}

fn start_session(user: &User, no_password: bool) -> ! {
    if let Err(error) = become_user(user) {
        eprintln!("login: cannot become {}: {error}", user.name);
        std::process::exit(1);
    }
    if no_password {
        println!("{} has no password; set one with passwd.", user.name);
    }
    let error = exec_shell(user, None);
    eprintln!("login: cannot start {}: {error}", user.shell);
    std::process::exit(1);
}

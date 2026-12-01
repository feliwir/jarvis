//! `passwd [-d|-l|-u] [user]`: sets a user's password (yours without a
//! name). `-d` removes it, `-l` locks the account, `-u` unlocks it.
//!
//! The new password is asked twice; from a terminal without echo,
//! otherwise as two lines of standard input.
//!
//! Only root can change passwords: `/etc/shadow` is root's, and Jarvis
//! has no set-user-id programs through which a user could reach it.

use accounts::{Shadow, effective_uid, hash, read_secret, shadows, user_named, user_with_id};

fn fail(message: &str) -> ! {
    eprintln!("passwd: {message}");
    std::process::exit(1);
}

fn main() {
    let mut action = None;
    let mut name = None;
    for arg in std::env::args().skip(1) {
        match arg.as_str() {
            "-d" | "-l" | "-u" => action = Some(arg),
            _ if arg.starts_with('-') => fail("usage: passwd [-d|-l|-u] [user]"),
            _ => name = Some(arg),
        }
    }
    let user = match &name {
        Some(name) => {
            user_named(name).unwrap_or_else(|| fail(&format!("user '{name}' does not exist")))
        }
        // SAFETY: no arguments.
        None => user_with_id(unsafe { libc::getuid() } as u32)
            .unwrap_or_else(|| fail("you have no account")),
    };
    if effective_uid() != 0 {
        fail("only root can change passwords (Jarvis has no set-user-id programs yet)");
    }
    let mut all = shadows().unwrap_or_default();
    let index = match all.iter().position(|s| s.name == user.name) {
        Some(index) => index,
        None => {
            all.push(Shadow::locked(&user.name));
            all.len() - 1
        }
    };
    let entry = &mut all[index];
    match action.as_deref() {
        Some("-d") => entry.hash.clear(),
        Some("-l") if !entry.hash.starts_with('!') => entry.hash.insert(0, '!'),
        Some("-u") => {
            let unlocked = entry.hash.trim_start_matches('!');
            if unlocked.is_empty() {
                fail("unlocking would leave the account without a password; use -d for that");
            }
            entry.hash = unlocked.to_owned();
        }
        Some(_) => {}
        None => {
            println!("Changing the password of {}.", user.name);
            let first = read_secret("New password: ").unwrap_or_else(|| fail("no password given"));
            let second =
                read_secret("Retype new password: ").unwrap_or_else(|| fail("no password given"));
            if first != second {
                fail("the passwords do not match; the password is unchanged");
            }
            if first.is_empty() {
                fail("an empty password is refused; use -d to remove the password");
            }
            entry.hash = hash(&first).unwrap_or_else(|| fail("cannot hash the password"));
        }
    }
    if let Err(error) = accounts::write_shadows(&all) {
        fail(&format!("cannot write {}: {error}", accounts::SHADOW));
    }
    println!("passwd: password updated for {}", user.name);
}

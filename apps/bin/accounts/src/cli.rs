// The command lines of the account programs. Only clap here: build.rs
// includes this file to write their manual pages.

use clap::{ArgGroup, Parser};

/// Log in: ask for a user name and password and start that user's shell.
///
/// Started as root by init on the terminal, again each time the shell
/// ends. The password is read without echo. After three failed attempts
/// it exits with 1; at the end of input (Ctrl-D at the prompt) with 2,
/// which init takes as the wish to power off.
#[derive(Parser, Debug)]
#[command(name = "login", version)]
pub struct Login {}

/// Set, remove or lock a user's password.
///
/// Changes the password of USER, or your own without a name. The new
/// password is asked twice: from a terminal without echo, otherwise as two
/// lines of standard input. Passwords are kept, hashed, in /etc/shadow.
///
/// Only root can change passwords: /etc/shadow is root's, and Jarvis has
/// no set-user-id programs through which a user could reach it.
#[derive(Parser, Debug)]
#[command(name = "passwd", version)]
#[command(group(ArgGroup::new("action").args(["delete", "lock", "unlock"])))]
pub struct Passwd {
    /// Remove the password: logging in then needs none.
    #[arg(short = 'd')]
    pub delete: bool,
    /// Lock the account: no password works until it is unlocked.
    #[arg(short = 'l')]
    pub lock: bool,
    /// Unlock the account, with the password it had.
    #[arg(short = 'u')]
    pub unlock: bool,
    /// The user (default: you).
    pub user: Option<String>,
}

/// Run a shell or a command as another user.
///
/// Starts USER's shell (root's by default) as that user, or runs COMMAND
/// with it. With - (or -l, --login) it starts in that user's home, as a
/// login does.
///
/// Only root can use it: becoming someone else from an ordinary account
/// needs a set-user-id program, which Jarvis does not have yet.
#[derive(Parser, Debug)]
#[command(name = "su", version)]
pub struct Su {
    /// Start in the user's home, as a login does (also written -).
    #[arg(short = 'l', long)]
    pub login: bool,
    /// Run COMMAND with the user's shell instead of starting it.
    #[arg(short = 'c', value_name = "COMMAND", allow_hyphen_values = true)]
    pub command: Option<String>,
    /// The user (default: root).
    pub user: Option<String>,
}

/// Add a user.
///
/// Adds USER to /etc/passwd, /etc/shadow and /etc/group. Without -g the
/// user gets a group of its own name; without -M a home directory,
/// /home/USER, that only it can use. The account is locked until passwd
/// sets a password. Only root can add users.
///
/// Exit codes as on Linux: 2 for bad usage, 3 for a bad argument, 4 for a
/// user id in use, 6 for a missing group, 9 for a name in use, 10 for
/// failing to write the files, 12 for failing to make the home.
#[derive(Parser, Debug)]
#[command(name = "useradd", version)]
pub struct Useradd {
    /// The user id (default: the first free one from 1000).
    #[arg(short = 'u', value_name = "UID")]
    pub uid: Option<String>,
    /// The primary group, by name or id (default: a new group of the
    /// user's name).
    #[arg(short = 'g', value_name = "GROUP")]
    pub group: Option<String>,
    /// More groups the user is in, separated by commas.
    #[arg(short = 'G', value_name = "GROUP,...")]
    pub groups: Option<String>,
    /// The home directory (default: /home/USER).
    #[arg(short = 'd', value_name = "HOME")]
    pub home: Option<String>,
    /// The login shell (default: /bin/jsh).
    #[arg(short = 's', value_name = "SHELL")]
    pub shell: Option<String>,
    /// A comment: usually the user's full name.
    #[arg(short = 'c', value_name = "COMMENT", allow_hyphen_values = true)]
    pub comment: Option<String>,
    /// Make no home directory.
    #[arg(short = 'M')]
    pub no_home: bool,
    /// The new user's name.
    pub user: String,
}

/// Remove a user.
///
/// Removes USER from /etc/passwd and /etc/shadow, from the groups it is
/// in, and its own group if nobody else is in it. Root cannot be removed.
/// Only root can remove users.
///
/// Exit codes as on Linux: 2 for bad usage, 6 for a user that does not
/// exist, 8 for root, 10 for failing to write the files, 12 for failing
/// to remove the home.
#[derive(Parser, Debug)]
#[command(name = "userdel", version)]
pub struct Userdel {
    /// Also remove the user's home directory.
    #[arg(short = 'r')]
    pub remove_home: bool,
    /// The user to remove.
    pub user: String,
}

/// Print user and group ids.
///
/// Prints the ids of USER, or your own, as GNU id does: uid=1000(name)
/// gid=1000(name) groups=1000(name),... Flags may come together, as in
/// -un.
#[derive(Parser, Debug)]
#[command(name = "id", version)]
#[command(group(ArgGroup::new("only").args(["user_id", "group_id", "groups"])))]
pub struct Id {
    /// Print only the user id.
    #[arg(short = 'u')]
    pub user_id: bool,
    /// Print only the group id.
    #[arg(short = 'g')]
    pub group_id: bool,
    /// Print only the ids of all groups.
    #[arg(short = 'G')]
    pub groups: bool,
    /// With -u, -g or -G: names instead of numbers.
    #[arg(short = 'n')]
    pub name: bool,
    /// With -u or -g: the real id instead of the effective one.
    #[arg(short = 'r')]
    pub real: bool,
    /// The user (default: you).
    pub user: Option<String>,
}

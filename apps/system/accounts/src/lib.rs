//! User accounts as Unix keeps them: `/etc/passwd` (who exists),
//! `/etc/group` (groups and their members) and `/etc/shadow` (password
//! hashes, readable only by root), one record per line, fields separated
//! by `:`.
//!
//! Passwords are hashed with SHA-512 crypt (`$6$`), by the C library's
//! `crypt_r`. An empty hash means no password; one starting with `!` or
//! `*` means the account is locked.

#[cfg(target_os = "redox")]
/// The programs' command lines (clap), also for their manual pages.
pub mod cli;

use std::ffi::{CStr, CString};
use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

pub const PASSWD: &str = "/etc/passwd";
pub const GROUP: &str = "/etc/group";
pub const SHADOW: &str = "/etc/shadow";

/// Ids from here on are people's; below are the system's.
pub const FIRST_USER_ID: u32 = 1000;
pub const DEFAULT_SHELL: &str = "/bin/jsh";

/// A line of `/etc/passwd`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct User {
    pub name: String,
    /// `x`: the hash is in `/etc/shadow`.
    pub password: String,
    pub uid: u32,
    pub gid: u32,
    pub gecos: String,
    pub home: String,
    pub shell: String,
}

impl User {
    pub fn parse(line: &str) -> Option<Self> {
        let fields: Vec<&str> = line.split(':').collect();
        let [name, password, uid, gid, gecos, home, shell] = fields[..] else {
            return None;
        };
        Some(Self {
            name: name.into(),
            password: password.into(),
            uid: uid.parse().ok()?,
            gid: gid.parse().ok()?,
            gecos: gecos.into(),
            home: home.into(),
            shell: shell.into(),
        })
    }

    pub fn line(&self) -> String {
        format!(
            "{}:{}:{}:{}:{}:{}:{}",
            self.name, self.password, self.uid, self.gid, self.gecos, self.home, self.shell
        )
    }
}

/// A line of `/etc/group`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Group {
    pub name: String,
    pub password: String,
    pub gid: u32,
    pub members: Vec<String>,
}

impl Group {
    pub fn parse(line: &str) -> Option<Self> {
        let fields: Vec<&str> = line.split(':').collect();
        let [name, password, gid, members] = fields[..] else {
            return None;
        };
        Some(Self {
            name: name.into(),
            password: password.into(),
            gid: gid.parse().ok()?,
            members: members
                .split(',')
                .filter(|m| !m.is_empty())
                .map(String::from)
                .collect(),
        })
    }

    pub fn line(&self) -> String {
        format!(
            "{}:{}:{}:{}",
            self.name,
            self.password,
            self.gid,
            self.members.join(",")
        )
    }
}

/// A line of `/etc/shadow`: the name, the hash, and the ageing fields,
/// kept as they are.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shadow {
    pub name: String,
    pub hash: String,
    pub rest: String,
}

impl Shadow {
    pub fn parse(line: &str) -> Option<Self> {
        let mut fields = line.splitn(3, ':');
        Some(Self {
            name: fields.next()?.into(),
            hash: fields.next()?.into(),
            rest: fields.next().unwrap_or("").into(),
        })
    }

    pub fn line(&self) -> String {
        format!("{}:{}:{}", self.name, self.hash, self.rest)
    }

    /// A new account's entry: locked until a password is set.
    pub fn locked(name: &str) -> Self {
        Self {
            name: name.into(),
            hash: "!".into(),
            rest: format!("{}:0:99999:7:::", days_since_epoch()),
        }
    }
}

fn days_since_epoch() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() / 86_400)
}

fn records<T>(path: &str, parse: fn(&str) -> Option<T>) -> io::Result<Vec<T>> {
    Ok(fs::read_to_string(path)?
        .lines()
        .filter(|line| !line.trim().is_empty() && !line.starts_with('#'))
        .filter_map(parse)
        .collect())
}

pub fn users() -> io::Result<Vec<User>> {
    records(PASSWD, User::parse)
}

pub fn groups() -> io::Result<Vec<Group>> {
    records(GROUP, Group::parse)
}

pub fn shadows() -> io::Result<Vec<Shadow>> {
    records(SHADOW, Shadow::parse)
}

pub fn user_named(name: &str) -> Option<User> {
    users().ok()?.into_iter().find(|u| u.name == name)
}

pub fn user_with_id(uid: u32) -> Option<User> {
    users().ok()?.into_iter().find(|u| u.uid == uid)
}

pub fn group_name(gid: u32) -> Option<String> {
    groups()
        .ok()?
        .into_iter()
        .find(|g| g.gid == gid)
        .map(|g| g.name)
}

/// The groups `user` is in: its own first, then those listing it.
pub fn groups_of(user: &User) -> Vec<u32> {
    let mut ids = vec![user.gid];
    for group in groups().unwrap_or_default() {
        if group.members.contains(&user.name) && !ids.contains(&group.gid) {
            ids.push(group.gid);
        }
    }
    ids
}

/// The password hash of `user`: from `/etc/shadow` when its passwd entry
/// says `x`; `None` if there is none to be found.
pub fn hash_of(user: &User) -> Option<String> {
    if user.password != "x" {
        return Some(user.password.clone());
    }
    shadows()
        .ok()?
        .into_iter()
        .find(|s| s.name == user.name)
        .map(|s| s.hash)
}

/// Replaces `path` with `lines` in one step: written beside it, then
/// renamed over it, so a reader sees the old file or the new one.
pub fn write_records(path: &str, lines: &[String], mode: u32) -> io::Result<()> {
    let new = format!("{path}+");
    let mut text = lines.join("\n");
    text.push('\n');
    {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(mode)
            .open(&new)?;
        file.write_all(text.as_bytes())?;
    }
    fs::set_permissions(&new, fs::Permissions::from_mode(mode))?;
    fs::rename(&new, path)
}

pub fn write_users(users: &[User]) -> io::Result<()> {
    write_records(
        PASSWD,
        &users.iter().map(User::line).collect::<Vec<_>>(),
        0o644,
    )
}

pub fn write_groups(groups: &[Group]) -> io::Result<()> {
    write_records(
        GROUP,
        &groups.iter().map(Group::line).collect::<Vec<_>>(),
        0o644,
    )
}

pub fn write_shadows(shadows: &[Shadow]) -> io::Result<()> {
    write_records(
        SHADOW,
        &shadows.iter().map(Shadow::line).collect::<Vec<_>>(),
        0o600,
    )
}

#[cfg(target_os = "redox")]
#[repr(C)]
struct CryptData {
    initialized: libc::c_int,
    buffer: [libc::c_char; 256],
}

unsafe extern "C" {
    // relibc's; other C libraries lay out `crypt_data` differently.
    #[cfg(target_os = "redox")]
    fn crypt_r(
        key: *const libc::c_char,
        setting: *const libc::c_char,
        data: *mut CryptData,
    ) -> *mut libc::c_char;
    fn setgroups(size: libc::size_t, list: *const libc::gid_t) -> libc::c_int;
}

/// `password` hashed with the salt and method of `setting` (a hash, or
/// `$6$salt$`).
#[cfg(target_os = "redox")]
fn crypt(password: &str, setting: &str) -> Option<String> {
    let key = CString::new(password).ok()?;
    let setting = CString::new(setting).ok()?;
    let mut data = CryptData {
        initialized: 0,
        buffer: [0; 256],
    };
    // SAFETY: both strings end in NUL; the result points into `data`.
    let result = unsafe { crypt_r(key.as_ptr(), setting.as_ptr(), &mut data) };
    if result.is_null() {
        return None;
    }
    // SAFETY: crypt_r returns a NUL-terminated string.
    Some(unsafe { CStr::from_ptr(result) }.to_str().ok()?.to_owned())
}

/// Elsewhere (the host, for tests) nothing hashes.
#[cfg(not(target_os = "redox"))]
fn crypt(_password: &str, _setting: &str) -> Option<String> {
    None
}

/// A SHA-512 crypt hash of `password` with a fresh random salt.
pub fn hash(password: &str) -> Option<String> {
    const ALPHABET: &[u8] = b"./0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
    let mut random = [0u8; 16];
    // SAFETY: fills the buffer.
    let n = unsafe { libc::getrandom(random.as_mut_ptr().cast(), random.len(), 0) };
    if n != random.len() as isize {
        return None;
    }
    let salt: String = random
        .iter()
        .map(|b| ALPHABET[(*b as usize) % ALPHABET.len()] as char)
        .collect();
    crypt(password, &format!("$6${salt}$"))
}

/// Whether `password` matches `hash`. A locked account (`!` or `*`)
/// matches nothing; an empty hash only the empty password.
pub fn verify(password: &str, hash: &str) -> bool {
    if hash.is_empty() {
        return password.is_empty();
    }
    if hash.starts_with('!') || hash.starts_with('*') {
        return false;
    }
    crypt(password, hash).is_some_and(|computed| computed == hash)
}

/// Reads a line from standard input a byte at a time, with no buffer in
/// between, so nothing after it is taken from a program that inherits the
/// input. `None` at the end.
pub fn read_line() -> Option<String> {
    let mut line = Vec::new();
    let mut byte = 0u8;
    loop {
        // SAFETY: reads one byte into `byte`.
        let n = unsafe { libc::read(0, (&raw mut byte).cast(), 1) };
        match n {
            1 if byte == b'\n' => break,
            1 => line.push(byte),
            _ if line.is_empty() => return None,
            _ => break,
        }
    }
    if line.last() == Some(&b'\r') {
        line.pop();
    }
    Some(String::from_utf8_lossy(&line).into_owned())
}

/// Asks for a secret: on a terminal with a prompt and echo off; otherwise
/// it is just the next line.
pub fn read_secret(prompt: &str) -> Option<String> {
    // SAFETY: plain calls on standard input with a local termios.
    let saved = unsafe {
        let mut termios: libc::termios = std::mem::zeroed();
        (libc::isatty(0) == 1 && libc::tcgetattr(0, &mut termios) == 0).then(|| {
            print!("{prompt}");
            let _ = io::stdout().flush();
            let mut quiet = termios;
            quiet.c_lflag &= !libc::ECHO;
            libc::tcsetattr(0, libc::TCSANOW, &quiet);
            termios
        })
    };
    let secret = read_line();
    if let Some(termios) = saved {
        // SAFETY: as above.
        unsafe { libc::tcsetattr(0, libc::TCSANOW, &termios) };
        println!();
    }
    secret
}

pub fn effective_uid() -> u32 {
    // SAFETY: no arguments.
    unsafe { libc::geteuid() as u32 }
}

/// Becomes `user`: its groups, then its group, then its user id, after
/// which there is no way back.
pub fn become_user(user: &User) -> io::Result<()> {
    let groups: Vec<libc::gid_t> = groups_of(user).iter().map(|&g| g as libc::gid_t).collect();
    // SAFETY: plain calls; `groups` holds `len` ids.
    unsafe {
        if setgroups(groups.len(), groups.as_ptr()) != 0
            || libc::setgid(user.gid as libc::gid_t) != 0
            || libc::setuid(user.uid as libc::uid_t) != 0
        {
            return Err(io::Error::last_os_error());
        }
        if libc::getuid() as u32 != user.uid || libc::geteuid() as u32 != user.uid {
            return Err(io::Error::other("the user id did not change"));
        }
    }
    Ok(())
}

/// Runs `user`'s shell in place of this program, with the environment of
/// a new session, in its home directory. `command` runs instead of an
/// interactive shell.
pub fn exec_shell(user: &User, command: Option<&str>) -> io::Error {
    use std::os::unix::process::CommandExt;
    let shell = if user.shell.is_empty() {
        DEFAULT_SHELL
    } else {
        &user.shell
    };
    let home = if std::env::set_current_dir(&user.home).is_ok() {
        user.home.as_str()
    } else {
        eprintln!("No home directory {}; starting in /", user.home);
        let _ = std::env::set_current_dir("/");
        "/"
    };
    let mut process = std::process::Command::new(shell);
    process
        .env_clear()
        .env("HOME", home)
        .env("USER", &user.name)
        .env("LOGNAME", &user.name)
        .env("SHELL", shell)
        .env("PATH", "/bin");
    if let Ok(term) = std::env::var("TERM") {
        process.env("TERM", term);
    }
    if let Some(command) = command {
        process.arg("-c").arg(command);
    }
    process.exec()
}

/// Whether `name` is a good name for a user or group: lower-case letters,
/// digits, `_` and `-`, not starting with a digit or `-`, at most 32.
pub fn valid_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 32
        && (bytes[0].is_ascii_lowercase() || bytes[0] == b'_')
        && bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'_' || *b == b'-')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_round_trip() {
        let line = "alice:x:1000:1000:Alice:/home/alice:/bin/jsh";
        assert_eq!(User::parse(line).unwrap().line(), line);
        let line = "wheel:x:10:alice,bob";
        let group = Group::parse(line).unwrap();
        assert_eq!(group.members, ["alice", "bob"]);
        assert_eq!(group.line(), line);
        assert_eq!(Group::parse("users:x:100:").unwrap().members.len(), 0);
        let line = "alice:$6$salt$hash:19000:0:99999:7:::";
        assert_eq!(Shadow::parse(line).unwrap().line(), line);
        assert!(User::parse("broken:x:1000").is_none());
    }

    #[test]
    fn names() {
        assert!(valid_name("alice"));
        assert!(valid_name("_daemon-1"));
        assert!(!valid_name("Alice"));
        assert!(!valid_name("1st"));
        assert!(!valid_name("a:b"));
        assert!(!valid_name(""));
    }

    #[test]
    fn locked_and_empty() {
        assert!(verify("", ""));
        assert!(!verify("x", ""));
        assert!(!verify("", "!"));
        assert!(!verify("anything", "*"));
    }
}

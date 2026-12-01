//! `userdel [-r] name`: removes a user, from the groups it is in and with
//! its own group if nobody else is in it. `-r` also removes its home
//! directory. Root cannot be removed.

use accounts::{effective_uid, groups, shadows, users, write_groups, write_shadows, write_users};

fn fail(code: i32, message: &str) -> ! {
    eprintln!("userdel: {message}");
    std::process::exit(code);
}

fn main() {
    let mut remove_home = false;
    let mut name = None;
    for arg in std::env::args().skip(1) {
        match arg.as_str() {
            "-r" => remove_home = true,
            _ if arg.starts_with('-') => fail(2, "usage: userdel [-r] name"),
            _ => name = Some(arg),
        }
    }
    let name = name.unwrap_or_else(|| fail(2, "usage: userdel [-r] name"));
    if effective_uid() != 0 {
        fail(1, "only root can remove users");
    }
    let mut all_users = users().unwrap_or_default();
    let Some(index) = all_users.iter().position(|u| u.name == name) else {
        fail(6, &format!("user '{name}' does not exist"));
    };
    let user = all_users.remove(index);
    if user.uid == 0 {
        fail(8, "root cannot be removed");
    }
    let mut all_groups = groups().unwrap_or_default();
    for group in &mut all_groups {
        group.members.retain(|m| m != &name);
    }
    // Its own group goes with it, unless someone else has it as theirs.
    all_groups.retain(|g| {
        !(g.name == name && g.gid == user.gid && !all_users.iter().any(|u| u.gid == g.gid))
    });
    let mut all_shadows = shadows().unwrap_or_default();
    all_shadows.retain(|s| s.name != name);
    let written = write_users(&all_users)
        .and_then(|()| write_shadows(&all_shadows))
        .and_then(|()| write_groups(&all_groups));
    if let Err(error) = written {
        fail(10, &format!("cannot write the account files: {error}"));
    }
    if remove_home && let Err(error) = std::fs::remove_dir_all(&user.home) {
        fail(12, &format!("cannot remove {}: {error}", user.home));
    }
}

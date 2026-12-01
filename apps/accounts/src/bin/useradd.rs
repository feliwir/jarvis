//! `useradd [-u uid] [-g group] [-G group,...] [-d home] [-s shell]
//! [-c comment] [-M] name`: adds a user. Without `-g` it gets a group of
//! its own name; without `-M` a home directory (`/home/name`, only its
//! own). The account is locked until `passwd` sets a password.
//!
//! Exit codes as on Linux: 2 for bad usage, 3 for a bad argument, 4 for a
//! user id in use, 6 for a missing group, 9 for a name in use, 10 for
//! failing to write the files, 12 for failing to make the home.

use accounts::{
    FIRST_USER_ID, Group, Shadow, User, effective_uid, groups, shadows, users, valid_name,
    write_groups, write_shadows, write_users,
};

fn fail(code: i32, message: &str) -> ! {
    eprintln!("useradd: {message}");
    std::process::exit(code);
}

fn main() {
    let mut args = std::env::args().skip(1);
    let (mut uid, mut group, mut extra, mut home, mut shell, mut comment) =
        (None, None, Vec::new(), None, None, String::new());
    let mut make_home = true;
    let mut name = None;
    while let Some(arg) = args.next() {
        let mut value = || {
            args.next()
                .unwrap_or_else(|| fail(2, &format!("{arg} needs a value")))
        };
        match arg.as_str() {
            "-u" => {
                uid = Some(
                    value()
                        .parse::<u32>()
                        .unwrap_or_else(|_| fail(3, "bad user id")),
                )
            }
            "-g" => group = Some(value()),
            "-G" => extra = value().split(',').map(String::from).collect(),
            "-d" => home = Some(value()),
            "-s" => shell = Some(value()),
            "-c" => comment = value(),
            "-M" => make_home = false,
            _ if arg.starts_with('-') => fail(2, &format!("unknown option {arg}")),
            _ if name.is_none() => name = Some(arg),
            _ => fail(2, "only one name"),
        }
    }
    let name = name.unwrap_or_else(|| fail(2, "usage: useradd [options] name"));
    if effective_uid() != 0 {
        fail(1, "only root can add users");
    }
    if !valid_name(&name) {
        fail(3, &format!("'{name}' is not a valid user name"));
    }
    if comment.contains(':') {
        fail(3, "the comment may not contain ':'");
    }
    let mut all_users = users().unwrap_or_default();
    let mut all_groups = groups().unwrap_or_default();
    if all_users.iter().any(|u| u.name == name) {
        fail(9, &format!("user '{name}' already exists"));
    }
    let uid = match uid {
        Some(uid) if all_users.iter().any(|u| u.uid == uid) => {
            fail(4, &format!("user id {uid} is in use"))
        }
        Some(uid) => uid,
        None => next_free(all_users.iter().map(|u| u.uid)),
    };
    let find = |groups: &[Group], wanted: &str| {
        groups
            .iter()
            .find(|g| g.name == wanted || g.gid.to_string() == wanted)
            .map(|g| g.gid)
    };
    let gid = match &group {
        Some(wanted) => find(&all_groups, wanted)
            .unwrap_or_else(|| fail(6, &format!("group '{wanted}' does not exist"))),
        None => {
            if all_groups.iter().any(|g| g.name == name) {
                fail(9, &format!("a group named '{name}' exists; use -g"));
            }
            let gid = if all_groups.iter().any(|g| g.gid == uid) {
                next_free(all_groups.iter().map(|g| g.gid))
            } else {
                uid
            };
            all_groups.push(Group {
                name: name.clone(),
                password: "x".into(),
                gid,
                members: Vec::new(),
            });
            gid
        }
    };
    for wanted in &extra {
        let group = all_groups
            .iter_mut()
            .find(|g| &g.name == wanted || &g.gid.to_string() == wanted)
            .unwrap_or_else(|| fail(6, &format!("group '{wanted}' does not exist")));
        if !group.members.contains(&name) {
            group.members.push(name.clone());
        }
    }
    let user = User {
        name: name.clone(),
        password: "x".into(),
        uid,
        gid,
        gecos: comment,
        home: home.unwrap_or_else(|| format!("/home/{name}")),
        shell: shell.unwrap_or_else(|| accounts::DEFAULT_SHELL.into()),
    };
    all_users.push(user.clone());
    let mut all_shadows = shadows().unwrap_or_default();
    all_shadows.retain(|s| s.name != name);
    all_shadows.push(Shadow::locked(&name));
    // Groups first: a user whose group is missing would be worse than a
    // group nobody is in.
    let written = write_groups(&all_groups)
        .and_then(|()| write_shadows(&all_shadows))
        .and_then(|()| write_users(&all_users));
    if let Err(error) = written {
        fail(10, &format!("cannot write the account files: {error}"));
    }
    if make_home {
        let made = std::fs::create_dir_all(&user.home)
            .and_then(|()| std::os::unix::fs::chown(&user.home, Some(uid), Some(gid)))
            .and_then(|()| {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&user.home, std::fs::Permissions::from_mode(0o700))
            });
        if let Err(error) = made {
            fail(
                12,
                &format!("cannot make the home directory {}: {error}", user.home),
            );
        }
    }
}

/// The lowest id from [`FIRST_USER_ID`] on that is not in `used`.
fn next_free(used: impl Iterator<Item = u32>) -> u32 {
    let used: Vec<u32> = used.collect();
    (FIRST_USER_ID..)
        .find(|id| !used.contains(id))
        .expect("ids to spare")
}

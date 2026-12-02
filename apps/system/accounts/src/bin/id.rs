//! `id [-u|-g|-G] [-n] [-r] [user]`: user and group ids, as GNU `id`
//! prints them.

use accounts::{group_name, groups_of, user_named, user_with_id};

fn fail(message: &str) -> ! {
    eprintln!("id: {message}");
    std::process::exit(1);
}

fn main() {
    let cli = <accounts::cli::Id as clap::Parser>::parse();
    let only = [(cli.user_id, 'u'), (cli.group_id, 'g'), (cli.groups, 'G')]
        .into_iter()
        .find_map(|(set, flag)| set.then_some(flag));
    let (names, real, who) = (cli.name, cli.real, cli.user);
    // (real, effective) user and group ids, and all groups.
    let (uid, euid, gid, egid, groups) = match &who {
        Some(name) => {
            let user = user_named(name).unwrap_or_else(|| fail(&format!("'{name}': no such user")));
            let groups = groups_of(&user);
            (user.uid, user.uid, user.gid, user.gid, groups)
        }
        None => {
            // SAFETY: plain calls; the list holds `count` ids.
            unsafe {
                let mut list = [0 as libc::gid_t; 64];
                let count = libc::getgroups(list.len() as i32, list.as_mut_ptr()).max(0) as usize;
                let gid = libc::getgid() as u32;
                let egid = libc::getegid() as u32;
                let mut groups = vec![egid];
                groups.extend(list[..count].iter().copied().filter(|&g| g != egid));
                (
                    libc::getuid() as u32,
                    libc::geteuid() as u32,
                    gid,
                    egid,
                    groups,
                )
            }
        }
    };
    let user_name = |id: u32| user_with_id(id).map(|u| u.name);
    let show = |id: u32, name: Option<String>| match name {
        Some(name) if names => name,
        _ => id.to_string(),
    };
    match only {
        Some('u') => println!(
            "{}",
            show(
                if real { uid } else { euid },
                user_name(if real { uid } else { euid })
            )
        ),
        Some('g') => println!(
            "{}",
            show(
                if real { gid } else { egid },
                group_name(if real { gid } else { egid })
            )
        ),
        Some(_) => {
            let list: Vec<String> = groups.iter().map(|&g| show(g, group_name(g))).collect();
            println!("{}", list.join(" "));
        }
        None => {
            let named = |id: u32, name: Option<String>| match name {
                Some(name) => format!("{id}({name})"),
                None => id.to_string(),
            };
            let mut line = format!(
                "uid={} gid={}",
                named(uid, user_name(uid)),
                named(gid, group_name(gid))
            );
            if euid != uid {
                line += &format!(" euid={}", named(euid, user_name(euid)));
            }
            if egid != gid {
                line += &format!(" egid={}", named(egid, group_name(egid)));
            }
            let list: Vec<String> = groups.iter().map(|&g| named(g, group_name(g))).collect();
            line += &format!(" groups={}", list.join(","));
            println!("{line}");
        }
    }
}

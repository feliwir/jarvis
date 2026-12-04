//! Where the list comes from: on Jarvis the process manager's list and
//! the information page; elsewhere (the host, for trying the program
//! out) Linux's /proc. Ending a program is `kill`, which Jarvis's process
//! manager answers for any signal but 0 by ending the target.

use std::collections::HashMap;
use std::time::Duration;

/// A program that runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Process {
    pub pid: u64,
    pub parent: u64,
    pub name: String,
    pub uid: u32,
}

/// The machine at one moment.
#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    /// Those still running (ended ones that were not waited for are left
    /// out).
    pub processes: Vec<Process>,
    pub uptime: Option<Duration>,
    /// Memory not in use, in bytes.
    pub free_memory: Option<u64>,
    pub cpus: Option<u64>,
}

/// Reads the machine as it is now.
pub type Reader = fn() -> Result<Snapshot, String>;

/// The process id init has; it cannot be ended.
pub const INIT: u64 = 1;

#[cfg(target_os = "redox")]
pub fn read() -> Result<Snapshot, String> {
    let processes = jarvis_native::processes()
        .map_err(|e| format!("the process manager did not answer ({e:?})"))?
        .into_iter()
        .filter(|p| !p.ended)
        .map(|p| Process {
            pid: p.pid,
            parent: p.parent,
            name: p.name,
            uid: p.uid,
        })
        .collect();
    let info = jarvis_native::system_info();
    Ok(Snapshot {
        processes,
        uptime: (info.tick_hz > 0)
            .then(|| Duration::from_millis(info.ticks * 1000 / info.tick_hz as u64)),
        free_memory: Some(info.free_frames * 4096),
        cpus: (info.layout >= 3 && info.cpus > 0).then_some(info.cpus),
    })
}

#[cfg(not(target_os = "redox"))]
pub fn read() -> Result<Snapshot, String> {
    let mut processes = Vec::new();
    let entries = std::fs::read_dir("/proc").map_err(|e| format!("cannot read /proc: {e}"))?;
    for entry in entries.flatten() {
        let Some(pid) = entry.file_name().to_str().and_then(|n| n.parse().ok()) else {
            continue;
        };
        // "pid (name) state parent ...": the name may hold spaces and
        // parentheses, so it ends at the last ')'.
        let Ok(stat) = std::fs::read_to_string(entry.path().join("stat")) else {
            continue;
        };
        let (Some(open), Some(close)) = (stat.find('('), stat.rfind(')')) else {
            continue;
        };
        let mut rest = stat[close + 1..].split_whitespace();
        if rest.next() == Some("Z") {
            continue;
        }
        let parent = rest.next().and_then(|p| p.parse().ok()).unwrap_or(0);
        let uid = std::fs::read_to_string(entry.path().join("status"))
            .ok()
            .and_then(|status| {
                status
                    .lines()
                    .find_map(|line| line.strip_prefix("Uid:"))
                    .and_then(|ids| ids.split_whitespace().nth(1)?.parse().ok())
            })
            .unwrap_or(0);
        processes.push(Process {
            pid,
            parent,
            name: stat[open + 1..close].to_string(),
            uid,
        });
    }
    let uptime = std::fs::read_to_string("/proc/uptime")
        .ok()
        .and_then(|text| text.split_whitespace().next()?.parse::<f64>().ok())
        .map(Duration::from_secs_f64);
    let free_memory = std::fs::read_to_string("/proc/meminfo")
        .ok()
        .and_then(|text| {
            text.lines()
                .find_map(|line| line.strip_prefix("MemAvailable:"))
                .and_then(|kib| kib.split_whitespace().next()?.parse::<u64>().ok())
                .map(|kib| kib * 1024)
        });
    Ok(Snapshot {
        processes,
        uptime,
        free_memory,
        cpus: std::thread::available_parallelism()
            .ok()
            .map(|n| n.get() as u64),
    })
}

/// Ends the program `pid`.
pub fn end(pid: u64) -> Result<(), String> {
    let pid = libc::pid_t::try_from(pid).map_err(|_| format!("{pid} is not a process id"))?;
    // SAFETY: kill takes plain numbers.
    if unsafe { libc::kill(pid, libc::SIGTERM) } == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error().to_string())
    }
}

/// User names by id, from /etc/passwd (none if it cannot be read).
pub fn users() -> HashMap<u32, String> {
    std::fs::read_to_string("/etc/passwd")
        .map(|text| parse_passwd(&text))
        .unwrap_or_default()
}

fn parse_passwd(text: &str) -> HashMap<u32, String> {
    text.lines()
        .filter_map(|line| {
            let mut fields = line.split(':');
            let name = fields.next()?;
            let uid = fields.nth(1)?.parse().ok()?;
            (!name.is_empty()).then(|| (uid, name.to_string()))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn users_are_read_from_passwd() {
        let users =
            parse_passwd("root:x:0:0:root:/root:/bin/jsh\nbroken\nuser:x:1000:1000::/home/user:\n");
        assert_eq!(users.get(&0).map(String::as_str), Some("root"));
        assert_eq!(users.get(&1000).map(String::as_str), Some("user"));
        assert_eq!(users.len(), 2);
    }

    #[test]
    fn this_machine_can_be_read() {
        let snapshot = read().unwrap();
        let me = std::process::id() as u64;
        assert!(snapshot.processes.iter().any(|p| p.pid == me));
    }
}

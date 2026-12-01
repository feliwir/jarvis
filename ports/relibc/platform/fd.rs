//! File descriptors: a table from numbers to file capabilities, plus the
//! working directory and the root every path is resolved from.

use alloc::{string::String, vec::Vec};

use jarvis_abi::CapId;
use jarvis_proto::file as proto;

use super::{ipc, kernel, share};
use crate::{
    error::{Errno, Result},
    header::errno::*,
    platform::types::c_int,
};

/// Most file descriptors a process may have open.
pub const MAX: usize = 1024;

#[derive(Clone)]
pub struct Fd {
    pub cap: CapId,
    pub cloexec: bool,
    /// Absolute path, if the file was opened by one: lets `..` and
    /// relative paths work from directories opened this way.
    pub path: Option<String>,
}

pub struct State {
    pub table: Vec<Option<Fd>>,
    pub root: Option<CapId>,
    pub pipes: Option<CapId>,
    /// Other capabilities the process started with, by slot.
    pub slots: Vec<(u64, CapId)>,
    pub cwd: String,
    pub umask: u32,
}

pub static STATE: spin::Mutex<State> = spin::Mutex::new(State {
    table: Vec::new(),
    root: None,
    pipes: None,
    slots: Vec::new(),
    cwd: String::new(),
    umask: 0o022,
});

/// The capability behind `fd`.
pub fn cap(fd: c_int) -> Result<CapId> {
    entry(fd).map(|fd| fd.cap)
}

pub fn entry(fd: c_int) -> Result<Fd> {
    let state = STATE.lock();
    usize::try_from(fd)
        .ok()
        .and_then(|i| state.table.get(i))
        .and_then(|slot| slot.clone())
        .ok_or(Errno(EBADF))
}

/// Puts `fd` in the lowest free slot at or above `min`.
pub fn insert(fd: Fd, min: usize) -> Result<c_int> {
    let mut state = STATE.lock();
    let free = (min..MAX).find(|&i| state.table.get(i).is_none_or(Option::is_none));
    let Some(slot) = free else {
        drop(state);
        kernel::cap_delete(fd.cap);
        return Err(Errno(EMFILE));
    };
    if state.table.len() <= slot {
        state.table.resize(slot + 1, None);
    }
    state.table[slot] = Some(fd);
    Ok(slot as c_int)
}

/// Puts `fd` at number `number`, closing what was there.
pub fn place(fd: Fd, number: c_int) -> Result<()> {
    let slot = usize::try_from(number)
        .ok()
        .filter(|&n| n < MAX)
        .ok_or(Errno(EBADF))?;
    let mut state = STATE.lock();
    if state.table.len() <= slot {
        state.table.resize(slot + 1, None);
    }
    let old = state.table[slot].replace(fd);
    drop(state);
    if let Some(old) = old {
        share::forget(old.cap);
        kernel::cap_delete(old.cap);
    }
    Ok(())
}

pub fn close(fd: c_int) -> Result<()> {
    let old = {
        let mut state = STATE.lock();
        usize::try_from(fd)
            .ok()
            .and_then(|i| state.table.get_mut(i))
            .and_then(Option::take)
    };
    match old {
        Some(old) => {
            share::forget(old.cap);
            kernel::cap_delete(old.cap);
            Ok(())
        }
        None => Err(Errno(EBADF)),
    }
}

/// A second entry for the same open file.
pub fn duplicate(fd: &Fd) -> Result<Fd> {
    Ok(Fd {
        cap: kernel::cap_copy(fd.cap)?,
        cloexec: false,
        path: fd.path.clone(),
    })
}

/// A copy of an entry, close-on-exec flag included.
pub fn duplicate_keeping(fd: &Fd) -> Result<Fd> {
    Ok(Fd {
        cloexec: fd.cloexec,
        ..duplicate(fd)?
    })
}

/// `path` without `.`, `..` and repeated slashes, as a path below the
/// root (no leading slash; empty for the root itself). `..` stops at the
/// root.
pub fn normalize(path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            name => parts.push(name),
        }
    }
    parts.join("/")
}

/// Where a path leads: the directory capability to ask and the path
/// relative to it, and the absolute path when known.
pub struct Resolved {
    pub dir: CapId,
    pub relative: String,
    pub absolute: Option<String>,
}

/// Resolves `path` relative to `dirfd` (or the working directory).
pub fn resolve(dirfd: c_int, path: &[u8]) -> Result<Resolved> {
    let path = core::str::from_utf8(path).map_err(|_| Errno(EINVAL))?;
    if path.is_empty() {
        return Err(Errno(ENOENT));
    }
    let state = STATE.lock();
    let root = state.root.ok_or(Errno(ENOENT))?;
    let base = if path.starts_with('/') {
        String::new()
    } else if dirfd == crate::header::fcntl::AT_FDCWD {
        state.cwd.clone()
    } else {
        let fd = usize::try_from(dirfd)
            .ok()
            .and_then(|i| state.table.get(i))
            .and_then(|slot| slot.clone())
            .ok_or(Errno(EBADF))?;
        match fd.path {
            Some(base) => base,
            // A directory known only by its capability: names below it
            // only.
            None => {
                if path.split('/').any(|part| part == "..") {
                    return Err(Errno(EACCES));
                }
                return Ok(Resolved {
                    dir: fd.cap,
                    relative: String::from(path),
                    absolute: None,
                });
            }
        }
    };
    let mut joined = base;
    joined.push('/');
    joined.push_str(path);
    let relative = normalize(&joined);
    let mut absolute = String::from("/");
    absolute.push_str(&relative);
    Ok(Resolved {
        dir: root,
        relative,
        absolute: Some(absolute),
    })
}

/// Opens `path` with file protocol flags.
pub fn open_path(dirfd: c_int, path: &[u8], flags: u64, mode: u32) -> Result<(CapId, Option<String>)> {
    let resolved = resolve(dirfd, path)?;
    // Devices are not files in the tree; the pipe server provides them.
    if let Some(op) = resolved.absolute.as_deref().and_then(device) {
        let pipes = STATE.lock().pipes.ok_or(Errno(ENOENT))?;
        let reply = ipc::file_call(pipes, op, [0; 3], &[])?;
        return Ok((reply.cap.ok_or(Errno(ENOMEM))?, resolved.absolute));
    }
    let reply = ipc::path_call(
        resolved.dir,
        proto::OPEN,
        [flags, mode as u64, 0],
        resolved.relative.as_bytes(),
    )?;
    Ok((reply.cap.ok_or(Errno(ENOMEM))?, resolved.absolute))
}

/// The status of an open file.
pub fn stat(cap: CapId) -> Result<proto::Stat> {
    let reply = ipc::file_call(cap, proto::STAT, [0; 3], &[])?;
    proto::Stat::from_bytes(reply.data()).ok_or(Errno(EIO))
}

/// The pipe server operation that opens the device at `path`, if it is
/// one. `/scheme/rand` is where Rust's std for Redox looks for randomness.
fn device(path: &str) -> Option<u64> {
    match path {
        "/dev/null" => Some(proto::NULL_OPEN),
        "/dev/random" | "/dev/urandom" | "/scheme/rand" => Some(proto::RANDOM_OPEN),
        _ => None,
    }
}

pub fn stat_path(dirfd: c_int, path: &[u8]) -> Result<proto::Stat> {
    let resolved = resolve(dirfd, path)?;
    if resolved.absolute.as_deref().and_then(device).is_some() {
        return Ok(proto::Stat {
            kind: proto::Kind::Terminal as u32,
            mode: 0o666,
            inode: 1,
            links: 1,
            ..proto::Stat::default()
        });
    }
    let reply = ipc::path_call(resolved.dir, proto::STAT_PATH, [0; 3], resolved.relative.as_bytes())?;
    proto::Stat::from_bytes(reply.data()).ok_or(Errno(EIO))
}

pub fn read(cap: CapId, out: &mut [u8]) -> Result<usize> {
    if out.len() >= share::THRESHOLD
        && let Some(result) = share::read(cap, out)
    {
        return result;
    }
    let want = out.len().min(proto::IO_MAX);
    let reply = ipc::file_call(cap, proto::READ, [want as u64, 0, 0], &[])?;
    let data = reply.data();
    let n = data.len().min(want);
    out[..n].copy_from_slice(&data[..n]);
    Ok(n)
}

pub fn write(cap: CapId, bytes: &[u8]) -> Result<usize> {
    if bytes.len() >= share::THRESHOLD
        && let Some(result) = share::write(cap, bytes)
    {
        return result;
    }
    let mut done = 0;
    for chunk in bytes.chunks(proto::IO_MAX) {
        match ipc::file_call(cap, proto::WRITE, [0; 3], chunk) {
            Ok(reply) => {
                // A non-blocking socket may take less.
                let n = (reply.words[1] as usize).min(chunk.len());
                done += n;
                if n < chunk.len() {
                    break;
                }
            }
            Err(error) if done == 0 => return Err(error),
            Err(_) => break,
        }
    }
    Ok(done)
}

pub fn seek(cap: CapId, offset: i64, whence: u64) -> Result<u64> {
    Ok(ipc::file_call(cap, proto::SEEK, [offset as u64, whence, 0], &[])?.words[1])
}

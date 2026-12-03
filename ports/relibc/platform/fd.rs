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
    /// Set for a memory file (`memfd_create`): `cap` is then a memory
    /// object, not a server's file.
    pub memory: Option<alloc::sync::Arc<MemoryFile>>,
}

/// A memory file's size and position, shared by its duplicates in this
/// process, and how large its memory object is. Another process given the
/// file starts from the size it was given with it.
///
/// The kernel charges a memory object's whole size when it is made, so a
/// memory file starts small and is replaced by a larger object when it
/// grows (see `memfd`), as long as it has not been shared: mapped, or
/// sent to another process. After that it cannot grow.
pub struct MemoryFile {
    pub size: core::sync::atomic::AtomicU64,
    pub position: core::sync::atomic::AtomicU64,
    /// Bytes in the memory object.
    pub capacity: core::sync::atomic::AtomicU64,
    /// Mapped by `mmap` or sent away: its object stays as it is.
    pub shared: core::sync::atomic::AtomicBool,
    /// Where this process has the object mapped for `read` and `write`; 0
    /// until first needed.
    pub address: core::sync::atomic::AtomicU64,
    /// Seals (`F_SEAL_*`) this process has put on it: they bind only this
    /// process's descriptors, not the copies others received.
    pub seals: core::sync::atomic::AtomicI32,
}

impl MemoryFile {
    pub fn new(size: u64, capacity: u64, shared: bool) -> Self {
        Self {
            size: core::sync::atomic::AtomicU64::new(size),
            position: core::sync::atomic::AtomicU64::new(0),
            capacity: core::sync::atomic::AtomicU64::new(capacity),
            shared: core::sync::atomic::AtomicBool::new(shared),
            address: core::sync::atomic::AtomicU64::new(0),
            seals: core::sync::atomic::AtomicI32::new(0),
        }
    }

    /// The object's bytes, mapped (once) in this process.
    pub fn bytes(&self, memory: CapId) -> Result<&'static mut [u8]> {
        use core::sync::atomic::Ordering;
        let capacity = self.capacity.load(Ordering::Acquire) as usize;
        let mut address = self.address.load(Ordering::Acquire);
        if address == 0 {
            let copy = kernel::cap_derive(memory, memory_rights(), 0)?;
            let mapped = match super::vm::map_memory(copy, capacity) {
                Ok(mapped) => mapped,
                Err(error) => {
                    kernel::cap_delete(copy);
                    return Err(error);
                }
            };
            address = match self.address.compare_exchange(0, mapped, Ordering::AcqRel, Ordering::Acquire) {
                Ok(_) => mapped,
                Err(other) => {
                    let _ = super::vm::unmap(mapped, capacity);
                    other
                }
            };
        }
        // SAFETY: mapped for as long as this object is the file's, writable,
        // this large.
        Ok(unsafe { core::slice::from_raw_parts_mut(address as *mut u8, capacity) })
    }
}

/// Rights a memory file's capability is copied with.
pub fn memory_rights() -> jarvis_abi::Rights {
    jarvis_abi::Rights::READ | jarvis_abi::Rights::WRITE | jarvis_abi::Rights::GRANT
}

/// The memory file behind `fd`, if it is one.
pub fn memory(fd: c_int) -> Option<(CapId, alloc::sync::Arc<MemoryFile>)> {
    let entry = entry(fd).ok()?;
    Some((entry.cap, entry.memory?))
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
    let cap = match fd.memory {
        Some(_) => kernel::cap_derive(fd.cap, memory_rights(), 0)?,
        None => kernel::cap_copy(fd.cap)?,
    };
    Ok(Fd {
        cap,
        cloexec: false,
        path: fd.path.clone(),
        memory: fd.memory.clone(),
    })
}

/// The root the dynamic linker finds the program and its libraries
/// below until the program fetches its own (see `ld_so::start`).
pub fn set_linker_root(root: u64) {
    if let Some(cap) = CapId::from_raw(root) {
        STATE.lock().root.get_or_insert(cap);
    }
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

//! Processes, through the process manager: start-up, spawn, exec, wait.

use alloc::{boxed::Box, string::String, vec::Vec};
use core::sync::atomic::{AtomicU64, Ordering};

use jarvis_abi::{CapId, syscall::MESSAGE_DATA_MAX};
use jarvis_proto::{file as file_proto, process as proto};

use super::{
    fd::{self, Fd, STATE},
    ipc, kernel,
};
use crate::{
    c_str::CStr,
    error::{Errno, Result},
    header::{errno::*, fcntl::AT_FDCWD, spawn::Action},
    platform::types::{c_char, c_int, pid_t},
};

/// What the entry point received: process id and the manager capability.
static PID: AtomicU64 = AtomicU64::new(0);
static MANAGER: AtomicU64 = AtomicU64::new(u64::MAX);

/// Size of the main thread's stack. The kernel's own is small; Unix
/// programs expect more.
const MAIN_STACK: usize = 1024 * 1024;

/// Called by `crt0` with the entry point's arguments, before anything
/// else. Returns the top of a larger stack for the main thread, or 0 to
/// stay on the kernel's.
#[unsafe(no_mangle)]
pub extern "C" fn relibc_jarvis_set_start(arg: u64, manager: u64) -> usize {
    if arg & proto::STARTED != 0 {
        PID.store(arg & !proto::STARTED, Ordering::Relaxed);
        MANAGER.store(manager, Ordering::Relaxed);
    }
    match super::vm::map_anonymous(MAIN_STACK, None) {
        Ok(base) => {
            let top = base as usize + MAIN_STACK;
            super::fork::set_main_stack_top(top);
            top
        }
        Err(_) => 0,
    }
}

/// The process's capability to the process manager, as a raw handle.
pub fn manager_handle() -> u64 {
    MANAGER.load(Ordering::Relaxed)
}

pub fn pid() -> pid_t {
    PID.load(Ordering::Relaxed) as pid_t
}

fn manager() -> Result<CapId> {
    CapId::from_raw(MANAGER.load(Ordering::Relaxed)).ok_or(Errno(ENOSYS))
}

pub fn process_errno(error: proto::Error) -> Errno {
    Errno(match error {
        proto::Error::BadRequest => EINVAL,
        proto::Error::NotFound => ESRCH,
        proto::Error::NoSpace => ENOMEM,
        proto::Error::BadProgram => ENOEXEC,
        proto::Error::NoChildren => ECHILD,
        proto::Error::NotPermitted => EPERM,
    })
}

/// A call to the process manager.
pub fn call(op: u64, args: [u64; 3], data: &[u8], pass: Option<CapId>) -> Result<ipc::Reply> {
    let reply = ipc::call_raw(manager()?, op, args, data, pass)?;
    proto::Error::check(reply.words[0]).map_err(process_errno)?;
    Ok(reply)
}

fn leak_c_string(bytes: &[u8]) -> *mut c_char {
    let mut owned = Vec::with_capacity(bytes.len() + 1);
    owned.extend_from_slice(bytes);
    owned.push(0);
    Box::leak(owned.into_boxed_slice()).as_mut_ptr().cast()
}

/// Fetches what the parent prepared: arguments, environment, working
/// directory and files. Returns argv and envp, each ending in null.
pub fn startup() -> (Vec<*mut c_char>, Vec<*mut c_char>) {
    let mut argv = Vec::new();
    let mut envp = Vec::new();
    STATE.lock().cwd = String::new();
    if manager().is_err() {
        argv.push(core::ptr::null_mut());
        envp.push(core::ptr::null_mut());
        return (argv, envp);
    }
    let mut block = Vec::new();
    loop {
        let Ok(reply) = call(proto::STARTUP_BLOCK, [block.len() as u64, 0, 0], &[], None) else {
            break;
        };
        let total = reply.words[1] as usize;
        block.extend_from_slice(reply.data());
        if block.len() >= total || reply.length == 0 {
            break;
        }
    }
    if let Some(parsed) = proto::Block::parse(&block) {
        if let Some(program) = parsed.arguments().next() {
            kernel::set_name(program);
        }
        argv.extend(parsed.arguments().map(leak_c_string));
        envp.extend(parsed.environment().map(leak_c_string));
        let directory = core::str::from_utf8(parsed.directory()).unwrap_or("/");
        STATE.lock().cwd = fd::normalize(directory);
    }
    argv.push(core::ptr::null_mut());
    envp.push(core::ptr::null_mut());

    for index in 0.. {
        let Ok(reply) = call(proto::STARTUP_FILE, [index, 0, 0], &[], None) else {
            break;
        };
        let Some(cap) = reply.cap else { continue };
        let slot = reply.words[1];
        match slot {
            proto::SLOT_ROOT => {
                // The dynamic linker's copy is no longer needed.
                if let Some(old) = STATE.lock().root.replace(cap) {
                    kernel::cap_delete(old);
                }
            }
            proto::SLOT_PIPES => STATE.lock().pipes = Some(cap),
            slot if slot < proto::SLOT_SPECIAL => {
                let entry = Fd {
                    cap,
                    cloexec: false,
                    path: None,
                    memory: None,
                };
                let _ = fd::place(entry, slot as c_int);
            }
            slot => STATE.lock().slots.push((slot, cap)),
        }
    }
    let _ = call(proto::STARTUP_DONE, [0; 3], &[], None);
    STARTED_UP.store(true, Ordering::Relaxed);
    (argv, envp)
}

pub fn c_strings(list: *const *mut c_char) -> Vec<&'static [u8]> {
    let mut strings = Vec::new();
    if list.is_null() {
        return strings;
    }
    let mut cursor = list;
    // SAFETY: the caller passes a null-terminated array of C strings.
    unsafe {
        while !(*cursor).is_null() {
            strings.push(CStr::from_ptr(*cursor).to_bytes());
            cursor = cursor.add(1);
        }
    }
    strings
}

/// A file the child gets: its slot, and whether the capability is ours to
/// delete afterwards.
struct ChildFile {
    slot: u64,
    cap: CapId,
    owned: bool,
}

/// Prepares a start in the manager and starts `program` (or replaces the
/// caller with it). `path` is the program's absolute path if known: the
/// dynamic linker reads a dynamically linked program from there.
fn start(
    program: CapId,
    path: Option<&str>,
    args: &[&[u8]],
    env: &[&[u8]],
    cwd: &str,
    files: &[ChildFile],
    replace: bool,
) -> Result<pid_t> {
    call(proto::SPAWN_BEGIN, [0; 3], &[], None)?;
    if super::fork::in_child()
        && let Some(ids) = super::ids::for_child()
    {
        let mut record = [0u8; proto::Ids::SIZE];
        let length = ids.write(&mut record);
        call(proto::SPAWN_IDS, [0; 3], &record[..length], None)?;
    }
    let mut block = Vec::new();
    block.extend_from_slice(&proto::Block::header(args.len() as u32, env.len() as u32));
    for string in args.iter().chain(env) {
        block.extend_from_slice(string);
        block.push(0);
    }
    block.push(b'/');
    block.extend_from_slice(cwd.as_bytes());
    block.push(0);
    if block.len() > proto::BLOCK_MAX {
        return Err(Errno(E2BIG));
    }
    for piece in block.chunks(MESSAGE_DATA_MAX) {
        call(proto::SPAWN_BLOCK, [0; 3], piece, None)?;
    }
    for file in files {
        call(proto::SPAWN_FILE, [file.slot, 0, 0], &[], Some(file.cap))?;
    }
    let flags = if replace { proto::REPLACE } else { 0 };
    let path = path.map_or(&[][..], str::as_bytes);
    let reply = call(proto::SPAWN_START, [flags, memory_pages(env), 0], path, Some(program))?;
    Ok(reply.words[1] as pid_t)
}

/// The memory the child asks for: `JARVIS_MEMORY_MB` in its environment,
/// in pages; 0 for the process manager's default.
fn memory_pages(env: &[&[u8]]) -> u64 {
    env.iter()
        .find_map(|entry| entry.strip_prefix(b"JARVIS_MEMORY_MB="))
        .and_then(|value| core::str::from_utf8(value).ok()?.parse::<u64>().ok())
        .map_or(0, |megabytes| megabytes.saturating_mul(256))
}

/// The files a child inherits: every descriptor not marked close-on-exec,
/// the root and the pipe factory.
fn inherited() -> (Vec<ChildFile>, String) {
    let state = STATE.lock();
    let mut files: Vec<ChildFile> = state
        .table
        .iter()
        .enumerate()
        .filter_map(|(number, slot)| {
            let fd = slot.as_ref()?;
            // Memory files do not go to children yet: they would need their
            // kind and rights passed along, which starting a process does
            // not carry.
            (!fd.cloexec && fd.memory.is_none()).then_some(ChildFile {
                slot: number as u64,
                cap: fd.cap,
                owned: false,
            })
        })
        .collect();
    for (slot, cap) in [(proto::SLOT_ROOT, state.root), (proto::SLOT_PIPES, state.pipes)] {
        if let Some(cap) = cap {
            files.push(ChildFile {
                slot,
                cap,
                owned: false,
            });
        }
    }
    for &(slot, cap) in state.slots.iter().filter(|(slot, _)| proto::inherited(*slot)) {
        files.push(ChildFile {
            slot,
            cap,
            owned: false,
        });
    }
    (files, state.cwd.clone())
}

fn release(files: Vec<ChildFile>) {
    for file in files.into_iter().filter(|file| file.owned) {
        kernel::cap_delete(file.cap);
    }
}

fn open_program(path: &[u8]) -> Result<CapId> {
    let stat = fd::stat_path(AT_FDCWD, path)?;
    if stat.kind == file_proto::Kind::Directory as u32 {
        return Err(Errno(EACCES));
    }
    Ok(fd::open_path(AT_FDCWD, path, file_proto::READ_ACCESS, 0)?.0)
}

pub fn spawn(
    program: &[u8],
    actions: Option<&crate::header::spawn::posix_spawn_file_actions_t>,
    args: &[&[u8]],
    env: &[&[u8]],
) -> Result<pid_t> {
    let program_cap = open_program(program)?;
    let path = absolute(program);
    let (mut files, mut cwd) = inherited();
    let result = (|| {
        if let Some(actions) = actions {
            for action in actions {
                apply(&mut files, &mut cwd, action)?;
            }
        }
        start(program_cap, path.as_deref(), args, env, &cwd, &files, false)
    })();
    kernel::cap_delete(program_cap);
    release(files);
    result
}

fn apply(files: &mut Vec<ChildFile>, cwd: &mut String, action: Action) -> Result<()> {
    let remove = |files: &mut Vec<ChildFile>, slot: u64| {
        if let Some(index) = files.iter().position(|file| file.slot == slot) {
            let old = files.remove(index);
            if old.owned {
                kernel::cap_delete(old.cap);
            }
        }
    };
    match action {
        Action::Open {
            fd: number,
            path,
            flag,
            mode,
        } => {
            let flags = super::open_flags(flag);
            let base = fd::normalize(cwd);
            let mut absolute = String::from("/");
            absolute.push_str(&base);
            absolute.push('/');
            let requested = path.to_bytes();
            let full: Vec<u8> = if requested.starts_with(b"/") {
                requested.to_vec()
            } else {
                let mut full = absolute.into_bytes();
                full.extend_from_slice(requested);
                full
            };
            let (cap, _) = fd::open_path(AT_FDCWD, &full, flags, mode as u32)?;
            remove(files, number as u64);
            files.push(ChildFile {
                slot: number as u64,
                cap,
                owned: true,
            });
        }
        Action::Close(number) => remove(files, number as u64),
        Action::Dup2(old, new) => {
            let source = files
                .iter()
                .find(|file| file.slot == old as u64)
                .map(|file| file.cap)
                .ok_or(Errno(EBADF))?;
            if old != new {
                let copy = kernel::cap_copy(source)?;
                remove(files, new as u64);
                files.push(ChildFile {
                    slot: new as u64,
                    cap: copy,
                    owned: true,
                });
            }
        }
        Action::Chdir(path) => {
            let path = core::str::from_utf8(path.to_bytes()).map_err(|_| Errno(EINVAL))?;
            let mut joined = String::from(cwd.as_str());
            joined.push('/');
            if path.starts_with('/') {
                joined.clear();
            }
            joined.push_str(path);
            *cwd = fd::normalize(&joined);
        }
        Action::FChdir(number) => {
            let entry = fd::entry(number)?;
            *cwd = fd::normalize(entry.path.as_deref().ok_or(Errno(EINVAL))?);
        }
    }
    Ok(())
}

/// The absolute path `path` names, from the working directory.
pub fn absolute(path: &[u8]) -> Option<String> {
    fd::resolve(AT_FDCWD, path).ok()?.absolute
}

pub fn execve(
    program: CapId,
    path: Option<&str>,
    argv: *const *mut c_char,
    envp: *const *mut c_char,
) -> Errno {
    let (files, cwd) = inherited();
    // In a child's branch after fork, the program starts as that child.
    let child = super::fork::in_child();
    let result = start(program, path, &c_strings(argv), &c_strings(envp), &cwd, &files, !child);
    release(files);
    if child && let Ok(pid) = result {
        kernel::cap_delete(program);
        super::fork::resume(pid)
    }
    match result {
        // A successful exec does not return; if it did, the start failed.
        Ok(_) => Errno(ENOEXEC),
        Err(error) => error,
    }
}

pub fn open_executable(path: &[u8]) -> Result<CapId> {
    open_program(path)
}

/// `waitpid`: returns the child and its status in the Unix encoding.
pub fn wait(pid: pid_t, no_hang: bool) -> Result<(pid_t, c_int)> {
    let wanted = if pid > 0 { pid as i64 } else { -1 };
    let flags = if no_hang { proto::NO_HANG } else { 0 };
    let reply = call(proto::WAIT, [wanted as u64, flags, 0], &[], None)?;
    let [_, child, how, value] = reply.words;
    let status = if how == proto::SIGNALED {
        (value & 0x7f) as c_int
    } else {
        ((value & 0xff) << 8) as c_int
    };
    Ok((child as pid_t, status))
}

/// Whether the process manager can be asked for memory: only once the
/// thread can send messages, after start-up.
pub fn can_grow() -> bool {
    STARTED_UP.load(Ordering::Relaxed)
}

static STARTED_UP: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// Asks the process manager for `pages` more pages of budget.
pub fn grow(pages: u64) -> Result<()> {
    call(proto::GROW, [pages, 0, 0], &[], None).map(drop)
}

/// A child that has already exited with `status`.
pub fn exited_child(status: c_int) -> Result<pid_t> {
    Ok(call(proto::SPAWN_EXITED, [status as u64, 0, 0], &[], None)?.words[1] as pid_t)
}

pub fn kill(pid: pid_t, signal: c_int) -> Result<()> {
    call(proto::KILL, [pid as i64 as u64, signal as u64, 0], &[], None).map(drop)
}

pub fn parent() -> pid_t {
    call(proto::PARENT, [0; 3], &[], None).map_or(0, |reply| reply.words[1] as pid_t)
}

pub fn group(pid: pid_t) -> Result<pid_t> {
    Ok(call(proto::GROUP, [pid as u64, 0, 0], &[], None)?.words[1] as pid_t)
}

pub fn set_group(pid: pid_t, group: pid_t) -> Result<()> {
    call(proto::SET_GROUP, [pid as u64, group as u64, 0], &[], None).map(drop)
}

pub fn new_session() -> Result<pid_t> {
    Ok(call(proto::NEW_SESSION, [0; 3], &[], None)?.words[1] as pid_t)
}

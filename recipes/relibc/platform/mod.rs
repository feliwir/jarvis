//! The Jarvis platform: relibc's system interface on Jarvis capabilities.
//!
//! - File descriptors are file capabilities (`fd`); every server speaks
//!   the same file protocol (`jarvis_proto::file`).
//! - Paths resolve from the root directory the process was started with;
//!   `..` is resolved here, so servers never see it.
//! - Processes go through the process manager (`process`); there is no
//!   `fork`, but `posix_spawn` and `exec` work.
//! - Memory is memory objects mapped by `mmap` (`vm`).
//! - Signals are not delivered asynchronously: `kill` ends the target,
//!   and a process that raises a signal at itself runs its handler.

use alloc::string::String;
use core::{arch::global_asm, num::NonZeroU64};

use jarvis_abi::syscall as sc;
use jarvis_proto::file as proto;

use super::{Pal, types::*};
use crate::{
    c_str::CStr,
    error::{Errno, Result},
    header::{
        bits_sigset_t::sigset_t,
        dirent::dirent,
        errno::*,
        fcntl::*,
        poll::pollfd,
        signal::sigevent,
        sys_resource::{RLIM_INFINITY, rlimit, rusage},
        sys_select::timeval,
        sys_stat::{S_IFCHR, S_IFDIR, S_IFIFO, S_IFREG, S_IFSOCK, stat},
        sys_statvfs::statvfs,
        sys_time::timezone,
        sys_uio::iovec,
        sys_utsname::{UTSLENGTH, utsname},
        sys_wait::WNOHANG,
        time::{CLOCK_REALTIME, itimerspec, timespec},
        unistd::{SEEK_CUR, SEEK_END, SEEK_SET},
    },
    iter::NulTerminated,
    ld_so::tcb::OsSpecific,
    out::Out,
    pthread,
};

pub(crate) mod epoll;
mod fd;
mod fork;
mod ids;
mod memfd;
mod poll;
mod ipc;
mod kernel;
mod math;
mod native;
pub mod process;
mod ptrace;
mod share;
mod signal;
mod stacks;
pub(crate) mod socket;
mod vm;

pub use fd::set_linker_root;
pub use ipc::ThreadExtra;
pub use process::startup;

/// Whether any thread set a thread pointer: from then on, threads have
/// control blocks.
static THREAD_POINTER: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

pub fn set_thread_pointer(address: usize) {
    kernel::set_thread_pointer(address as u64);
    THREAD_POINTER.store(address != 0, core::sync::atomic::Ordering::Relaxed);
}

/// Whether a thread pointer is set: in a program linked dynamically, the
/// dynamic linker made the main thread's control block before the program
/// started.
pub fn has_thread_pointer() -> bool {
    THREAD_POINTER.load(core::sync::atomic::Ordering::Relaxed)
}

/// Translates `open` flags into file protocol flags.
pub fn open_flags(oflag: c_int) -> u64 {
    let mut flags = match oflag & O_ACCMODE {
        O_WRONLY => proto::WRITE_ACCESS,
        O_RDWR => proto::READ_ACCESS | proto::WRITE_ACCESS,
        _ => proto::READ_ACCESS,
    };
    for (bit, flag) in [
        (O_CREAT, proto::CREATE),
        (O_EXCL, proto::EXCLUSIVE),
        (O_TRUNC, proto::TRUNCATE_ON_OPEN),
        (O_DIRECTORY, proto::DIRECTORY),
        (O_APPEND, proto::APPEND),
        (O_NONBLOCK, proto::NONBLOCK),
    ] {
        if oflag & bit != 0 {
            flags |= flag;
        }
    }
    flags
}

const NANOS: u64 = 1_000_000_000;

/// Nanoseconds since boot, from the timer ticks.
fn monotonic_nanos() -> u64 {
    let info = kernel::info();
    let hz = info.tick_hz.max(1) as u64;
    info.ticks * (NANOS / hz)
}

fn to_timespec(nanos: u64) -> timespec {
    timespec {
        tv_sec: (nanos / NANOS) as time_t,
        tv_nsec: (nanos % NANOS) as c_long,
    }
}

fn nanos(time: &timespec) -> u64 {
    (time.tv_sec.max(0) as u64)
        .saturating_mul(NANOS)
        .saturating_add(time.tv_nsec.max(0) as u64)
}

/// The tick at which `nanos` after boot is reached, rounded up.
fn tick_at(nanos: u64) -> u64 {
    let hz = kernel::info().tick_hz.max(1) as u64;
    nanos.div_ceil(NANOS / hz)
}

/// relibc is done with a thread's record, which lives in its control block
/// (`dealloc_thread`): the block may go once the thread has.
pub fn release_thread(tcb: *const crate::ld_so::tcb::Tcb) {
    if let Some(tcb) = unsafe { tcb.as_ref() } {
        stacks::release(stacks::control_block(tcb).0);
    }
}

/// Processors the kernel runs threads on, for `sysconf`.
pub fn cpu_count() -> usize {
    let info = kernel::info();
    if info.layout >= 3 {
        (info.cpus as usize).max(1)
    } else {
        1
    }
}

fn realtime_seconds() -> u64 {
    kernel::info().boot_time + monotonic_nanos() / NANOS
}

fn fill_stat(mut buf: Out<stat>, status: &proto::Stat) {
    let kind = match proto::Kind::from_raw(status.kind) {
        Some(proto::Kind::Directory) => S_IFDIR,
        Some(proto::Kind::Pipe) => S_IFIFO,
        Some(proto::Kind::Terminal) => S_IFCHR,
        Some(proto::Kind::Socket) => S_IFSOCK,
        _ => S_IFREG,
    };
    let time = || timespec {
        tv_sec: status.modified as time_t,
        tv_nsec: 0,
    };
    // SAFETY: `stat` is plain data; every field is written below.
    let mut value: stat = unsafe { core::mem::zeroed() };
    value.st_dev = 1;
    value.st_ino = status.inode as ino_t;
    value.st_nlink = status.links as nlink_t;
    value.st_mode = kind | status.mode as mode_t;
    value.st_uid = status.uid as uid_t;
    value.st_gid = status.gid as gid_t;
    value.st_size = status.size as off_t;
    value.st_blksize = 4096;
    value.st_blocks = status.size.div_ceil(512) as blkcnt_t;
    value.st_atim = time();
    value.st_mtim = time();
    value.st_ctim = time();
    buf.write(value);
}

fn path_bytes(path: CStr<'_>) -> &[u8] {
    path.to_bytes()
}

fn to_string(bytes: &[u8]) -> Result<String> {
    core::str::from_utf8(bytes)
        .map(String::from)
        .map_err(|_| Errno(EINVAL))
}

// A new thread starts here with the stack `rlct_clone` prepared: the entry
// point and its six register arguments.
global_asm!(
    "
    .globl __relibc_jarvis_thread_start
    .type __relibc_jarvis_thread_start, @function
__relibc_jarvis_thread_start:
    pop rax
    pop rdi
    pop rsi
    pop rdx
    pop rcx
    pop r8
    pop r9
    call rax
    mov rax, {thread_exit}
    xor edi, edi
    syscall
    ud2
    .size __relibc_jarvis_thread_start, . - __relibc_jarvis_thread_start
    ",
    thread_exit = const sc::THREAD_EXIT,
);

unsafe extern "C" {
    fn __relibc_jarvis_thread_start();
}

/// Identifies the calling thread: the address of a thread-local.
#[thread_local]
static THREAD_MARK: u8 = 0;

pub struct Sys;

/// `fcntl`'s POSIX record locks (`F_GETLK`, `F_SETLK`, `F_SETLKW`): kept
/// by the file's server (`proto::LOCK`), for this process. A file whose
/// server keeps no locks (a pipe, a terminal, a memory file) takes any
/// lock, as before servers kept them.
fn record_lock(fildes: c_int, entry: &fd::Fd, cmd: c_int, arg: c_ulonglong) -> Result<c_int> {
    if arg == 0 {
        return Err(Errno(EFAULT));
    }
    if entry.memory.is_some() {
        return Ok(0);
    }
    // SAFETY: the caller passes a `struct flock` for these commands.
    let lock = unsafe { &mut *(arg as *mut flock) };
    let kind = match lock.l_type as c_int {
        F_RDLCK => proto::READ_LOCK,
        F_WRLCK => proto::WRITE_LOCK,
        F_UNLCK if cmd != F_GETLK => proto::UNLOCK,
        _ => return Err(Errno(EINVAL)),
    };
    // Where it starts, from the start of the file.
    let cap = fd::cap(fildes)?;
    let base = match lock.l_whence as c_int {
        SEEK_SET => 0,
        SEEK_CUR => fd::seek(cap, 0, proto::SEEK_CUR)? as i64,
        SEEK_END => {
            let here = fd::seek(cap, 0, proto::SEEK_CUR)?;
            let end = fd::seek(cap, 0, proto::SEEK_END)?;
            fd::seek(cap, here as i64, proto::SEEK_SET)?;
            end as i64
        }
        _ => return Err(Errno(EINVAL)),
    };
    let mut start = base.checked_add(lock.l_start as i64).ok_or(Errno(EOVERFLOW))?;
    let mut length = lock.l_len as i64;
    // A negative length counts back from the start.
    if length < 0 {
        start = start.checked_add(length).ok_or(Errno(EINVAL))?;
        length = -length;
    }
    if start < 0 {
        return Err(Errno(EINVAL));
    }
    let owner = process::pid() as u64;
    let args = [kind | owner << 8, start as u64, length as u64];
    let unsupported = |error: &Errno| error.0 == EINVAL || error.0 == ENOTTY;
    if cmd == F_GETLK {
        return match ipc::file_call(cap, proto::TEST_LOCK, args, &[]) {
            Ok(reply) => {
                let [_, held, start, length] = reply.words;
                if held & 0xff == proto::UNLOCK {
                    lock.l_type = F_UNLCK as _;
                } else {
                    lock.l_type = if held & 0xff == proto::WRITE_LOCK { F_WRLCK } else { F_RDLCK } as _;
                    lock.l_whence = SEEK_SET as _;
                    lock.l_start = start as _;
                    lock.l_len = length as _;
                    lock.l_pid = (held >> 8) as _;
                }
                Ok(0)
            }
            Err(error) if unsupported(&error) => {
                lock.l_type = F_UNLCK as _;
                Ok(0)
            }
            Err(error) => Err(error),
        };
    }
    loop {
        match ipc::file_call(cap, proto::LOCK, args, &[]) {
            Ok(_) => return Ok(0),
            Err(error) if unsupported(&error) => return Ok(0),
            // F_SETLKW waits: the server tells no one when a lock goes,
            // so it asks again every few milliseconds.
            Err(Errno(EAGAIN)) if cmd == F_SETLKW => {
                kernel::sleep_until(tick_at(monotonic_nanos() + 2_000_000));
            }
            Err(Errno(EAGAIN)) => return Err(Errno(EAGAIN)),
            Err(error) => return Err(error),
        }
    }
}

impl Pal for Sys {
    fn faccessat(fd: c_int, path: CStr, _amode: c_int, _flags: c_int) -> Result<()> {
        fd::stat_path(fd, path_bytes(path)).map(drop)
    }

    unsafe fn brk(_addr: *mut c_void) -> Result<*mut c_void> {
        Err(Errno(ENOMEM))
    }

    fn chdir(path: CStr) -> Result<()> {
        let resolved = fd::resolve(AT_FDCWD, path_bytes(path))?;
        let status = fd::stat_path(AT_FDCWD, path_bytes(path))?;
        if status.kind != proto::Kind::Directory as u32 {
            return Err(Errno(ENOTDIR));
        }
        fd::STATE.lock().cwd = resolved.relative;
        Ok(())
    }

    fn clock_getres(_clk_id: clockid_t, tp: Option<Out<timespec>>) -> Result<()> {
        if let Some(mut tp) = tp {
            let hz = kernel::info().tick_hz.max(1) as u64;
            tp.write(to_timespec(NANOS / hz));
        }
        Ok(())
    }

    fn clock_gettime(clk_id: clockid_t, mut tp: Out<timespec>) -> Result<()> {
        let now = monotonic_nanos();
        let value = if clk_id == CLOCK_REALTIME {
            to_timespec(kernel::info().boot_time * NANOS + now)
        } else {
            to_timespec(now)
        };
        tp.write(value);
        Ok(())
    }

    unsafe fn clock_settime(_clk_id: clockid_t, _tp: *const timespec) -> Result<()> {
        Err(Errno(EPERM))
    }

    fn close(fildes: c_int) -> Result<()> {
        fd::close(fildes)
    }

    fn dup2(fildes: c_int, fildes2: c_int) -> Result<c_int> {
        let entry = fd::entry(fildes)?;
        if fildes == fildes2 {
            return Ok(fildes2);
        }
        fd::place(fd::duplicate(&entry)?, fildes2)?;
        Ok(fildes2)
    }

    unsafe fn execve(path: CStr, argv: *const *mut c_char, envp: *const *mut c_char) -> Result<()> {
        let program = process::open_executable(path_bytes(path))?;
        let absolute = process::absolute(path_bytes(path));
        let error = process::execve(program, absolute.as_deref(), argv, envp);
        kernel::cap_delete(program);
        Err(error)
    }

    unsafe fn fexecve(fildes: c_int, argv: *const *mut c_char, envp: *const *mut c_char) -> Result<()> {
        let entry = fd::entry(fildes)?;
        Err(process::execve(entry.cap, entry.path.as_deref(), argv, envp))
    }

    fn exit(status: c_int) -> ! {
        if fork::in_child() {
            // A child's branch that gives up before exec: the parent gets
            // a child that has already exited.
            let pid = process::exited_child(status).unwrap_or(0);
            fork::resume(pid)
        }
        kernel::exit(status as u32 as u64)
    }

    unsafe fn exit_thread(stack_base: *mut (), stack_size: usize) -> ! {
        // The stack and the thread control block are in use until the very
        // end, so they are unmapped later, by another thread, once the
        // kernel says this one is gone (see `stacks`). A stack of size 0 is
        // the program's own.
        let stack = (stack_size != 0).then_some((stack_base as u64, stack_size));
        let control = unsafe { crate::ld_so::tcb::Tcb::current() }.map(|tcb| stacks::control_block(tcb));
        let gone = stacks::retire(stack, control);
        kernel::thread_exit_clearing(gone)
    }

    fn fchdir(fildes: c_int) -> Result<()> {
        let entry = fd::entry(fildes)?;
        let path = entry.path.ok_or(Errno(EACCES))?;
        fd::STATE.lock().cwd = fd::normalize(&path);
        Ok(())
    }

    fn fchmodat(dirfd: c_int, path: Option<CStr>, mode: mode_t, flags: c_int) -> Result<()> {
        let path = path.map(path_bytes).unwrap_or(b"");
        if path.is_empty() && flags & AT_EMPTY_PATH != 0 {
            ipc::file_call(fd::cap(dirfd)?, proto::CHMOD, [mode as u64, 0, 0], &[])?;
            return Ok(());
        }
        let (cap, _) = fd::open_path(dirfd, path, proto::READ_ACCESS, 0)?;
        let result = ipc::file_call(cap, proto::CHMOD, [mode as u64, 0, 0], &[]);
        kernel::cap_delete(cap);
        result.map(drop)
    }

    fn fchownat(dirfd: c_int, path: CStr, owner: uid_t, group: gid_t, flags: c_int) -> Result<()> {
        // -1 keeps an id; so does u32::MAX for the servers.
        let args = [owner as u32 as u64, group as u32 as u64, 0];
        let path = path_bytes(path);
        if path.is_empty() && flags & AT_EMPTY_PATH != 0 {
            return ipc::file_call(fd::cap(dirfd)?, proto::CHOWN, args, &[]).map(drop);
        }
        let (cap, _) = fd::open_path(dirfd, path, proto::READ_ACCESS, 0)?;
        let result = ipc::file_call(cap, proto::CHOWN, args, &[]);
        kernel::cap_delete(cap);
        result.map(drop)
    }

    fn fdatasync(_fildes: c_int) -> Result<()> {
        Ok(())
    }

    fn flock(_fd: c_int, _operation: c_int) -> Result<()> {
        Ok(())
    }

    fn fstatat(fildes: c_int, path: Option<CStr>, buf: Out<stat>, flags: c_int) -> Result<()> {
        let path = path.map(path_bytes).unwrap_or(b"");
        let status = if path.is_empty() && flags & AT_EMPTY_PATH != 0 {
            match fd::memory(fildes) {
                Some((_, file)) => memfd::stat(&file),
                None => fd::stat(fd::cap(fildes)?)?,
            }
        } else {
            fd::stat_path(fildes, path)?
        };
        fill_stat(buf, &status);
        Ok(())
    }

    fn fstatvfs(_fildes: c_int, mut buf: Out<statvfs>) -> Result<()> {
        // SAFETY: plain data.
        let mut value: statvfs = unsafe { core::mem::zeroed() };
        value.f_bsize = 4096;
        value.f_frsize = 4096;
        value.f_namemax = 255;
        buf.write(value);
        Ok(())
    }

    fn fcntl(fildes: c_int, cmd: c_int, arg: c_ulonglong) -> Result<c_int> {
        let entry = fd::entry(fildes)?;
        match cmd {
            F_DUPFD | F_DUPFD_CLOEXEC => {
                let mut copy = fd::duplicate(&entry)?;
                copy.cloexec = cmd == F_DUPFD_CLOEXEC;
                fd::insert(copy, arg as usize)
            }
            F_GETFD => Ok(if entry.cloexec { FD_CLOEXEC } else { 0 }),
            F_SETFD => {
                let mut state = fd::STATE.lock();
                if let Some(Some(slot)) = state.table.get_mut(fildes as usize) {
                    slot.cloexec = arg as c_int & FD_CLOEXEC != 0;
                }
                Ok(0)
            }
            F_GETFL => {
                let reply = ipc::file_call(entry.cap, proto::GET_FLAGS, [0; 3], &[])?;
                let flags = reply.words[1];
                let mut oflag = match flags & (proto::READ_ACCESS | proto::WRITE_ACCESS) {
                    f if f == proto::WRITE_ACCESS => O_WRONLY,
                    f if f == proto::READ_ACCESS | proto::WRITE_ACCESS => O_RDWR,
                    _ => O_RDONLY,
                };
                if flags & proto::APPEND != 0 {
                    oflag |= O_APPEND;
                }
                if flags & proto::NONBLOCK != 0 {
                    oflag |= O_NONBLOCK;
                }
                Ok(oflag)
            }
            F_SETFL => {
                let flags = open_flags(arg as c_int) & (proto::APPEND | proto::NONBLOCK);
                ipc::file_call(entry.cap, proto::SET_FLAGS, [flags, 0, 0], &[])?;
                Ok(0)
            }
            F_GETLK | F_SETLK | F_SETLKW => record_lock(fildes, &entry, cmd, arg),
            F_ADD_SEALS => {
                let file = entry.memory.as_ref().ok_or(Errno(EINVAL))?;
                memfd::add_seals(file, arg as c_int).map(|()| 0)
            }
            F_GET_SEALS => Ok(memfd::seals(entry.memory.as_ref().ok_or(Errno(EINVAL))?)),
            _ => Err(Errno(EINVAL)),
        }
    }

    unsafe fn fork() -> Result<pid_t> {
        fork::fork()
    }

    fn fpath(fildes: c_int, out: &mut [u8]) -> Result<usize> {
        let path = fd::entry(fildes)?.path.ok_or(Errno(EINVAL))?;
        let n = path.len().min(out.len());
        out[..n].copy_from_slice(&path.as_bytes()[..n]);
        Ok(n)
    }

    fn fsync(_fildes: c_int) -> Result<()> {
        Ok(())
    }

    fn ftruncate(fildes: c_int, length: off_t) -> Result<()> {
        if let Some((cap, file)) = fd::memory(fildes) {
            return memfd::truncate(cap, &file, length);
        }
        ipc::file_call(fd::cap(fildes)?, proto::TRUNCATE, [length as u64, 0, 0], &[]).map(drop)
    }

    unsafe fn futex_wait(addr: *mut u32, val: u32, deadline: Option<&timespec>) -> Result<()> {
        let deadline = deadline.map(|time| tick_at(nanos(time)).max(1));
        kernel::futex_wait(addr, val, deadline)
    }

    unsafe fn futex_wake(addr: *mut u32, num: u32) -> Result<u32> {
        kernel::futex_wake(addr, num as u64).map(|n| n as u32)
    }

    fn utimensat(dirfd: c_int, path: CStr, times: Option<&[timespec; 2]>, flag: c_int) -> Result<()> {
        let modified = match times {
            Some(times) if times[1].tv_nsec != crate::header::sys_stat::UTIME_OMIT => {
                if times[1].tv_nsec == crate::header::sys_stat::UTIME_NOW {
                    realtime_seconds()
                } else {
                    times[1].tv_sec as u64
                }
            }
            Some(_) => return Ok(()),
            None => realtime_seconds(),
        };
        let path = path_bytes(path);
        if path.is_empty() && flag & AT_EMPTY_PATH != 0 {
            return ipc::file_call(fd::cap(dirfd)?, proto::SET_TIME, [modified, 0, 0], &[]).map(drop);
        }
        let (cap, _) = fd::open_path(dirfd, path, proto::READ_ACCESS, 0)?;
        let result = ipc::file_call(cap, proto::SET_TIME, [modified, 0, 0], &[]);
        kernel::cap_delete(cap);
        result.map(drop)
    }

    fn getcwd(mut buf: Out<[u8]>) -> Result<()> {
        let cwd = fd::STATE.lock().cwd.clone();
        let mut path = String::from("/");
        path.push_str(&cwd);
        if path.len() + 1 > buf.len() {
            return Err(Errno(ERANGE));
        }
        buf.copy_common_length_from_slice(path.as_bytes());
        buf.index(path.len()).write(0);
        Ok(())
    }

    fn getdents(fildes: c_int, buf: &mut [u8], opaque_offset: u64) -> Result<usize> {
        let cap = fd::cap(fildes)?;
        let reply = ipc::file_call(cap, proto::READ_DIR, [opaque_offset, 0, 0], &[])?;
        let mut data = reply.data();
        let mut index = opaque_offset;
        let mut written = 0;
        let record = core::mem::size_of::<dirent>();
        while let Some((entry, name, rest)) = proto::DirEntry::parse(data) {
            if written + record > buf.len() {
                break;
            }
            index += 1;
            // SAFETY: plain data.
            let mut dent: dirent = unsafe { core::mem::zeroed() };
            dent.d_ino = entry.inode as ino_t;
            dent.d_off = index as off_t;
            dent.d_reclen = record as c_ushort;
            dent.d_type = match proto::Kind::from_raw(entry.kind as u32) {
                Some(proto::Kind::Directory) => crate::header::dirent::DT_DIR,
                Some(proto::Kind::Pipe) => crate::header::dirent::DT_FIFO,
                Some(proto::Kind::Terminal) => crate::header::dirent::DT_CHR,
                _ => crate::header::dirent::DT_REG,
            } as c_uchar;
            let n = name.len().min(255);
            for (slot, &byte) in dent.d_name.iter_mut().zip(&name[..n]) {
                *slot = byte as c_char;
            }
            // SAFETY: `buf` has room for a whole record at `written`.
            unsafe {
                buf.as_mut_ptr()
                    .add(written)
                    .cast::<dirent>()
                    .write_unaligned(dent)
            };
            written += record;
            data = rest;
        }
        Ok(written)
    }

    fn dir_seek(fildes: c_int, opaque_offset: u64) -> Result<()> {
        fd::seek(fd::cap(fildes)?, opaque_offset as i64, proto::SEEK_SET).map(drop)
    }

    unsafe fn dent_reclen_offset(this_dent: &[u8], _offset: usize) -> Option<(u16, u64)> {
        if this_dent.len() < core::mem::size_of::<dirent>() {
            return None;
        }
        // SAFETY: a whole record is there.
        let dent = unsafe { this_dent.as_ptr().cast::<dirent>().read_unaligned() };
        Some((dent.d_reclen, dent.d_off as u64))
    }

    fn getegid() -> gid_t {
        ids::current().gid[jarvis_proto::process::EFFECTIVE] as gid_t
    }

    fn geteuid() -> uid_t {
        ids::current().uid[jarvis_proto::process::EFFECTIVE] as uid_t
    }

    fn getgid() -> gid_t {
        ids::current().gid[jarvis_proto::process::REAL] as gid_t
    }

    fn getgroups(mut list: Out<[gid_t]>) -> Result<c_int> {
        let ids = ids::current();
        let groups = ids.groups();
        if list.is_empty() {
            return Ok(groups.len() as c_int);
        }
        if list.len() < groups.len() {
            return Err(Errno(EINVAL));
        }
        for (index, &group) in groups.iter().enumerate() {
            list.index(index).write(group as gid_t);
        }
        Ok(groups.len() as c_int)
    }

    fn getpagesize() -> usize {
        vm::PAGE
    }

    fn getpgid(pid: pid_t) -> Result<pid_t> {
        process::group(pid)
    }

    fn getpid() -> pid_t {
        process::pid()
    }

    fn getppid() -> pid_t {
        process::parent()
    }

    fn getpriority(_which: c_int, _who: id_t) -> Result<c_int> {
        Ok(0)
    }

    fn getrandom(buf: &mut [u8], _flags: c_uint) -> Result<usize> {
        for chunk in buf.chunks_mut(8) {
            let mut value: u64 = 0;
            // SAFETY: `rdrand` only writes the register; on failure the
            // time stamp counter mixed with the old value stands in.
            unsafe {
                let ok: u8;
                core::arch::asm!("rdrand {0}", "setc {1}", out(reg) value, out(reg_byte) ok);
                if ok == 0 {
                    value ^= core::arch::x86_64::_rdtsc().wrapping_mul(0x9e37_79b9_7f4a_7c15);
                }
            }
            chunk.copy_from_slice(&value.to_ne_bytes()[..chunk.len()]);
        }
        Ok(buf.len())
    }

    fn getresgid(rgid: Option<Out<gid_t>>, egid: Option<Out<gid_t>>, sgid: Option<Out<gid_t>>) -> Result<()> {
        let ids = ids::current();
        for (out, id) in [rgid, egid, sgid].into_iter().zip(ids.gid) {
            if let Some(mut out) = out {
                out.write(id as gid_t);
            }
        }
        Ok(())
    }

    fn getresuid(ruid: Option<Out<uid_t>>, euid: Option<Out<uid_t>>, suid: Option<Out<uid_t>>) -> Result<()> {
        let ids = ids::current();
        for (out, id) in [ruid, euid, suid].into_iter().zip(ids.uid) {
            if let Some(mut out) = out {
                out.write(id as uid_t);
            }
        }
        Ok(())
    }

    fn getrlimit(_resource: c_int, mut rlim: Out<rlimit>) -> Result<()> {
        rlim.write(rlimit {
            rlim_cur: RLIM_INFINITY,
            rlim_max: RLIM_INFINITY,
        });
        Ok(())
    }

    unsafe fn setrlimit(_resource: c_int, _rlim: *const rlimit) -> Result<()> {
        Ok(())
    }

    fn getrusage(_who: c_int, mut r_usage: Out<rusage>) -> Result<()> {
        // SAFETY: plain data.
        r_usage.write(unsafe { core::mem::zeroed() });
        Ok(())
    }

    fn getsid(pid: pid_t) -> Result<pid_t> {
        process::group(pid)
    }

    fn gettid() -> pid_t {
        process::pid()
    }

    fn gettimeofday(mut tp: Out<timeval>, _tzp: Option<Out<timezone>>) -> Result<()> {
        let now = kernel::info().boot_time * NANOS + monotonic_nanos();
        tp.write(timeval {
            tv_sec: (now / NANOS) as time_t,
            tv_usec: ((now % NANOS) / 1000) as suseconds_t,
        });
        Ok(())
    }

    fn getuid() -> uid_t {
        ids::current().uid[jarvis_proto::process::REAL] as uid_t
    }

    fn linkat(fd1: c_int, oldpath: CStr, fd2: c_int, newpath: CStr, _flags: c_int) -> Result<()> {
        let old = fd::resolve(fd1, path_bytes(oldpath))?;
        let new = fd::resolve(fd2, path_bytes(newpath))?;
        if old.dir != new.dir {
            return Err(Errno(EXDEV));
        }
        let mut data = old.relative.into_bytes();
        data.push(0);
        data.extend_from_slice(new.relative.as_bytes());
        ipc::path_call(old.dir, proto::LINK, [0; 3], &data).map(drop)
    }

    fn lseek(fildes: c_int, offset: off_t, whence: c_int) -> Result<off_t> {
        if let Some((_, file)) = fd::memory(fildes) {
            return memfd::seek(&file, offset, whence);
        }
        let whence = match whence {
            SEEK_SET => proto::SEEK_SET,
            SEEK_CUR => proto::SEEK_CUR,
            _ => proto::SEEK_END,
        };
        fd::seek(fd::cap(fildes)?, offset as i64, whence).map(|p| p as off_t)
    }

    fn mkdirat(fildes: c_int, path: CStr, mode: mode_t) -> Result<()> {
        let resolved = fd::resolve(fildes, path_bytes(path))?;
        let mode = mode as u32 & !fd::STATE.lock().umask;
        ipc::path_call(resolved.dir, proto::MKDIR, [mode as u64, 0, 0], resolved.relative.as_bytes())
            .map(drop)
    }

    fn mkfifoat(_dir_fd: c_int, _path: CStr, _mode: mode_t) -> Result<()> {
        Err(Errno(EPERM))
    }

    fn mknodat(_fildes: c_int, _path: CStr, _mode: mode_t, _dev: dev_t) -> Result<()> {
        Err(Errno(EPERM))
    }

    unsafe fn mlock(_addr: *const c_void, _len: usize) -> Result<()> {
        Ok(())
    }

    unsafe fn mlockall(_flags: c_int) -> Result<()> {
        Ok(())
    }

    unsafe fn mmap(
        addr: *mut c_void,
        len: usize,
        prot: c_int,
        flags: c_int,
        fildes: c_int,
        off: off_t,
    ) -> Result<*mut c_void> {
        use crate::header::sys_mman::{MAP_ANONYMOUS, MAP_FIXED, MAP_FIXED_NOREPLACE};
        if flags & MAP_ANONYMOUS == 0
            && fildes >= 0
            && let Some((cap, file)) = fd::memory(fildes)
        {
            // Shared: the memory object itself, from its start.
            return memfd::map(cap, &file, len, off).map(|address| address as *mut c_void);
        }
        let fixed = (flags & MAP_FIXED != 0).then_some(addr as u64);
        // MAP_FIXED_NOREPLACE includes MAP_FIXED's bit.
        let replace = flags & MAP_FIXED_NOREPLACE != MAP_FIXED_NOREPLACE;
        let file = flags & MAP_ANONYMOUS == 0 && fildes >= 0;
        // A file's contents are copied in first: writable until then.
        let kernel_flags = kernel::protection(prot)?;
        let start = if file {
            vm::map_anonymous_flags(len, fixed, replace, jarvis_abi::syscall::MAP_WRITE)?
        } else {
            vm::map_anonymous_flags(len, fixed, replace, kernel_flags)?
        };
        if file {
            // A file mapping is a private copy of the file's contents.
            let cap = fd::cap(fildes)?;
            let saved = fd::seek(cap, 0, proto::SEEK_CUR).ok();
            fd::seek(cap, off as i64, proto::SEEK_SET)?;
            // SAFETY: just mapped, writable, `len` bytes.
            let target = unsafe { core::slice::from_raw_parts_mut(start as *mut u8, len) };
            let mut done = 0;
            while done < len {
                match fd::read(cap, &mut target[done..]) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => done += n,
                }
            }
            if let Some(saved) = saved {
                let _ = fd::seek(cap, saved as i64, proto::SEEK_SET);
            }
            if kernel_flags != jarvis_abi::syscall::MAP_WRITE {
                vm::protect(start, len, kernel_flags)?;
            }
        }
        Ok(start as *mut c_void)
    }

    unsafe fn mremap(
        _addr: *mut c_void,
        _len: usize,
        _new_len: usize,
        _flags: c_int,
        _args: *mut c_void,
    ) -> Result<*mut c_void> {
        Err(Errno(ENOMEM))
    }

    unsafe fn mprotect(addr: *mut c_void, len: usize, prot: c_int) -> Result<()> {
        vm::protect(addr as u64, len, kernel::protection(prot)?)
    }

    unsafe fn msync(_addr: *mut c_void, _len: usize, _flags: c_int) -> Result<()> {
        Ok(())
    }

    unsafe fn munlock(_addr: *const c_void, _len: usize) -> Result<()> {
        Ok(())
    }

    unsafe fn madvise(_addr: *mut c_void, _len: usize, _flags: c_int) -> Result<()> {
        Ok(())
    }

    unsafe fn munlockall() -> Result<()> {
        Ok(())
    }

    unsafe fn munmap(addr: *mut c_void, len: usize) -> Result<()> {
        if memfd::unmap(addr as u64) {
            return Ok(());
        }
        vm::unmap(addr as u64, len)
    }

    fn nanosleep(rqtp: &timespec, rmtp: Option<Out<timespec>>) -> Result<()> {
        let deadline = tick_at(monotonic_nanos() + nanos(rqtp));
        kernel::sleep_until(deadline);
        if let Some(mut rmtp) = rmtp {
            rmtp.write(to_timespec(0));
        }
        Ok(())
    }

    fn openat(dirfd: c_int, path: CStr, oflag: c_int, mode: mode_t) -> Result<c_int> {
        let mode = mode as u32 & !fd::STATE.lock().umask;
        let (cap, path) = fd::open_path(dirfd, path_bytes(path), open_flags(oflag), mode)?;
        fd::insert(
            fd::Fd {
                cap,
                cloexec: oflag & O_CLOEXEC != 0,
                path,
                memory: None,
            },
            0,
        )
    }

    fn pipe2(mut fildes: Out<[c_int; 2]>, flags: c_int) -> Result<()> {
        let pipes = fd::STATE.lock().pipes.ok_or(Errno(ENFILE))?;
        let reader = ipc::file_call(pipes, proto::PIPE_CREATE, [0; 3], &[])?
            .cap
            .ok_or(Errno(ENFILE))?;
        let writer = match ipc::file_call(reader, proto::PIPE_WRITER, [0; 3], &[]) {
            Ok(reply) => reply.cap.ok_or(Errno(ENFILE)),
            Err(error) => Err(error),
        };
        let writer = match writer {
            Ok(writer) => writer,
            Err(error) => {
                kernel::cap_delete(reader);
                return Err(error);
            }
        };
        if flags & O_NONBLOCK != 0 {
            for cap in [reader, writer] {
                let _ = ipc::file_call(cap, proto::SET_FLAGS, [proto::NONBLOCK, 0, 0], &[]);
            }
        }
        let cloexec = flags & O_CLOEXEC != 0;
        let read_fd = fd::insert(
            fd::Fd {
                cap: reader,
                cloexec,
                path: None,
                memory: None,
            },
            0,
        )?;
        let write_fd = match fd::insert(
            fd::Fd {
                cap: writer,
                cloexec,
                path: None,
                memory: None,
            },
            0,
        ) {
            Ok(fd) => fd,
            Err(error) => {
                let _ = fd::close(read_fd);
                return Err(error);
            }
        };
        fildes.write([read_fd, write_fd]);
        Ok(())
    }

    fn poll(fds: &mut [pollfd], timeout: c_int) -> Result<c_int> {
        poll_until(fds, poll::deadline(timeout as i64))
    }

    fn ppoll(fds: &mut [pollfd], timeout: Option<&timespec>, _sigmask: Option<&sigset_t>) -> Result<c_int> {
        let deadline = match timeout {
            None => None,
            Some(t) => poll::deadline(t.tv_sec as i64 * 1000 + (t.tv_nsec as i64 + 999_999) / 1_000_000),
        };
        poll_until(fds, deadline)
    }

    fn posix_fallocate(_fd: c_int, _offset: u64, _length: NonZeroU64) -> Result<()> {
        Ok(())
    }

    fn posix_getdents(fildes: c_int, buf: &mut [u8]) -> Result<usize> {
        let current = Self::lseek(fildes, 0, SEEK_CUR)?.cast_unsigned();
        let read = Self::getdents(fildes, buf, current)?;
        if read == 0 {
            return Ok(0);
        }
        let mut processed = 0;
        let mut next = current;
        while processed < read {
            let (reclen, opaque_next) =
                unsafe { Self::dent_reclen_offset(&buf[processed..], processed) }.ok_or(Errno(EIO))?;
            if reclen == 0 {
                return Err(Errno(EIO));
            }
            processed += reclen as usize;
            next = opaque_next;
        }
        Self::lseek(fildes, next as off_t, SEEK_SET)?;
        Ok(read)
    }

    unsafe fn rlct_clone(stack: *mut usize, _os_specific: &mut OsSpecific) -> Result<pthread::OsTid> {
        // A good moment to free the stacks of threads that have ended.
        stacks::reap();
        // The kernel starts a thread 8 bytes below the stack top it is
        // given, as a function entry expects; the trampoline wants the
        // stack pointer right at the words prepared for it.
        let id = vm::with_budget(|| {
            kernel::thread_create(
                __relibc_jarvis_thread_start as *const () as u64,
                stack as u64 + 8,
                0,
            )
        })?;
        Ok(pthread::OsTid {
            thread_id: id as usize,
        })
    }

    unsafe fn rlct_kill(_os_tid: pthread::OsTid, _signal: usize) -> Result<()> {
        Err(Errno(ENOSYS))
    }

    fn current_os_tid() -> pthread::OsTid {
        pthread::OsTid {
            thread_id: core::ptr::addr_of!(THREAD_MARK) as usize,
        }
    }

    fn read(fildes: c_int, buf: &mut [u8]) -> Result<usize> {
        if let Some((cap, file)) = fd::memory(fildes) {
            return memfd::read(cap, &file, buf);
        }
        fd::read(fd::cap(fildes)?, buf)
    }

    fn pread(fildes: c_int, buf: &mut [u8], offset: off_t) -> Result<usize> {
        let cap = fd::cap(fildes)?;
        let saved = fd::seek(cap, 0, proto::SEEK_CUR)?;
        fd::seek(cap, offset as i64, proto::SEEK_SET)?;
        let result = fd::read(cap, buf);
        fd::seek(cap, saved as i64, proto::SEEK_SET)?;
        result
    }

    unsafe fn readv(fildes: c_int, iov: *const iovec, iovcnt: c_int) -> Result<usize> {
        let mut total = 0;
        for i in 0..iovcnt.max(0) as usize {
            // SAFETY: the caller passes `iovcnt` valid entries.
            let entry = unsafe { &*iov.add(i) };
            let buf = unsafe { core::slice::from_raw_parts_mut(entry.iov_base.cast::<u8>(), entry.iov_len) };
            let n = Self::read(fildes, buf)?;
            total += n;
            if n < buf.len() {
                break;
            }
        }
        Ok(total)
    }

    fn readlinkat(_dirfd: c_int, _pathname: CStr, _out: &mut [u8]) -> Result<usize> {
        Err(Errno(EINVAL))
    }

    fn renameat2(old_dir: c_int, old_path: CStr, new_dir: c_int, new_path: CStr, _flags: c_uint) -> Result<()> {
        let old = fd::resolve(old_dir, path_bytes(old_path))?;
        let new = fd::resolve(new_dir, path_bytes(new_path))?;
        if old.dir != new.dir {
            return Err(Errno(EXDEV));
        }
        let mut data = old.relative.into_bytes();
        data.push(0);
        data.extend_from_slice(new.relative.as_bytes());
        ipc::path_call(old.dir, proto::RENAME, [0; 3], &data).map(drop)
    }

    fn sched_yield() -> Result<()> {
        // With nothing to give way to, a yield is only a pause, and needs
        // no system call (see `jarvis_abi::info::YIELD_PAUSE`).
        // SAFETY: the page is mapped in every process.
        if unsafe { jarvis_abi::info::nothing_to_yield_to() } {
            // SAFETY: reading the time-stamp counter has no side effects.
            let start = unsafe { core::arch::x86_64::_rdtsc() };
            // SAFETY: as above.
            while unsafe { core::arch::x86_64::_rdtsc() } - start < jarvis_abi::info::YIELD_PAUSE {
                core::hint::spin_loop();
            }
        } else {
            kernel::yield_now();
        }
        Ok(())
    }

    unsafe fn setgroups(size: size_t, list: *const gid_t) -> Result<()> {
        if size > jarvis_proto::process::Ids::GROUPS_MAX {
            return Err(Errno(EINVAL));
        }
        let mut groups = [0u32; jarvis_proto::process::Ids::GROUPS_MAX];
        for (index, group) in groups[..size].iter_mut().enumerate() {
            // SAFETY: the caller passes `size` group ids.
            *group = unsafe { *list.add(index) } as u32;
        }
        ids::change(|ids| {
            ids.set_groups(&groups[..size]);
            Ok(())
        })
    }

    fn setpgid(pid: pid_t, pgid: pid_t) -> Result<()> {
        process::set_group(pid, pgid)
    }

    fn setpriority(_which: c_int, _who: id_t, _prio: c_int) -> Result<()> {
        Ok(())
    }

    fn setresgid(rgid: gid_t, egid: gid_t, sgid: gid_t) -> Result<()> {
        ids::change(|ids| {
            for (id, new) in ids.gid.iter_mut().zip([rgid, egid, sgid]) {
                if new != -1 {
                    *id = new as u32;
                }
            }
            Ok(())
        })
    }

    fn setresuid(ruid: uid_t, euid: uid_t, suid: uid_t) -> Result<()> {
        ids::change(|ids| {
            for (id, new) in ids.uid.iter_mut().zip([ruid, euid, suid]) {
                if new != -1 {
                    *id = new as u32;
                }
            }
            Ok(())
        })
    }

    fn setsid() -> Result<c_int> {
        process::new_session()
    }

    unsafe fn spawn(
        program: CStr,
        fac: Option<&crate::header::spawn::posix_spawn_file_actions_t>,
        _fat: Option<&crate::header::spawn::posix_spawnattr_t>,
        argv: NulTerminated<*mut c_char>,
        envp: Option<NulTerminated<*mut c_char>>,
    ) -> Result<pid_t> {
        let args: alloc::vec::Vec<&[u8]> = argv
            .map(|&arg| unsafe { CStr::from_ptr(arg) }.to_bytes())
            .collect();
        let env: alloc::vec::Vec<&[u8]> = match envp {
            Some(envp) => envp
                .map(|&entry| unsafe { CStr::from_ptr(entry) }.to_bytes())
                .collect(),
            None => process::c_strings(unsafe { crate::platform::environ }),
        };
        process::spawn(path_bytes(program), fac, &args, &env)
    }

    fn symlinkat(_path1: CStr, _fd: c_int, _path2: CStr) -> Result<()> {
        Err(Errno(EPERM))
    }

    fn sync() -> Result<()> {
        Ok(())
    }

    fn timer_create(_clock_id: clockid_t, _evp: &sigevent) -> Result<timer_t> {
        Err(Errno(ENOSYS))
    }

    fn timer_delete(_timerid: timer_t) -> Result<()> {
        Err(Errno(ENOSYS))
    }

    fn timer_gettime(_timerid: timer_t) -> Result<itimerspec> {
        Err(Errno(ENOSYS))
    }

    fn timer_settime(_timerid: timer_t, _flags: c_int, _value: &itimerspec, _ovalue: Option<Out<itimerspec>>) -> Result<()> {
        Err(Errno(ENOSYS))
    }

    fn umask(mask: mode_t) -> mode_t {
        let mut state = fd::STATE.lock();
        let old = state.umask;
        state.umask = mask as u32 & 0o777;
        old as mode_t
    }

    fn uname(mut utsname: Out<utsname>) -> Result<()> {
        fn field(text: &str) -> [c_char; UTSLENGTH] {
            let mut out = [0; UTSLENGTH];
            for (slot, &byte) in out.iter_mut().zip(text.as_bytes()) {
                *slot = byte as c_char;
            }
            out
        }
        // SAFETY: plain data.
        let mut value: utsname = unsafe { core::mem::zeroed() };
        value.sysname = field("Jarvis");
        value.nodename = field("jarvis");
        value.release = field("0.0.1");
        value.version = field("milestone 5");
        value.machine = field("x86_64");
        utsname.write(value);
        Ok(())
    }

    fn unlinkat(fd: c_int, path: CStr, flags: c_int) -> Result<()> {
        let resolved = fd::resolve(fd, path_bytes(path))?;
        let directory = (flags & AT_REMOVEDIR != 0) as u64;
        ipc::path_call(resolved.dir, proto::UNLINK, [directory, 0, 0], resolved.relative.as_bytes())
            .map(drop)
    }

    fn waitpid(pid: pid_t, stat_loc: Option<Out<c_int>>, options: c_int) -> Result<pid_t> {
        let (child, status) = process::wait(pid, options & WNOHANG != 0)?;
        if let Some(mut stat_loc) = stat_loc {
            if child != 0 {
                stat_loc.write(status);
            }
        }
        Ok(child)
    }

    fn write(fildes: c_int, buf: &[u8]) -> Result<usize> {
        if let Some((cap, file)) = fd::memory(fildes) {
            return memfd::write(cap, &file, buf);
        }
        fd::write(fd::cap(fildes)?, buf)
    }

    fn pwrite(fildes: c_int, buf: &[u8], offset: off_t) -> Result<usize> {
        let cap = fd::cap(fildes)?;
        let saved = fd::seek(cap, 0, proto::SEEK_CUR)?;
        fd::seek(cap, offset as i64, proto::SEEK_SET)?;
        let result = fd::write(cap, buf);
        fd::seek(cap, saved as i64, proto::SEEK_SET)?;
        result
    }

    unsafe fn writev(fildes: c_int, iov: *const iovec, iovcnt: c_int) -> Result<usize> {
        let mut total = 0;
        for i in 0..iovcnt.max(0) as usize {
            // SAFETY: the caller passes `iovcnt` valid entries.
            let entry = unsafe { &*iov.add(i) };
            let buf = unsafe { core::slice::from_raw_parts(entry.iov_base.cast::<u8>(), entry.iov_len) };
            total += Self::write(fildes, buf)?;
        }
        Ok(total)
    }

    fn verify() -> bool {
        true
    }
}

/// Whether `fd` is a terminal, and its mode bits if so.
pub fn terminal_mode(fildes: c_int) -> Result<u64> {
    let reply = ipc::file_call(fd::cap(fildes)?, proto::TTY_GET, [0; 3], &[])?;
    Ok(reply.words[1])
}

pub fn set_terminal_mode(fildes: c_int, mode: u64) -> Result<()> {
    ipc::file_call(fd::cap(fildes)?, proto::TTY_SET, [mode, 0, 0], &[]).map(drop)
}

/// Rows and columns of the terminal behind `fd`.
pub fn terminal_size(fildes: c_int) -> Result<(u16, u16)> {
    let reply = ipc::file_call(fd::cap(fildes)?, proto::TTY_GET, [0; 3], &[])?;
    Ok((reply.words[2] as u16, reply.words[3] as u16))
}

/// Tells the pseudo-terminal behind `fd` its new size.
pub fn set_terminal_size(fildes: c_int, rows: u16, columns: u16) -> Result<()> {
    let words = [rows as u64, columns as u64, 0];
    ipc::file_call(fd::cap(fildes)?, proto::TTY_RESIZE, words, &[]).map(drop)
}

/// The terminal's foreground process group, where the terminal keeps one
/// (pseudo-terminals); `None` where it does not (the console).
pub fn terminal_group(fildes: c_int) -> Result<Option<pid_t>> {
    match ipc::file_call(fd::cap(fildes)?, proto::TTY_GET_GROUP, [0; 3], &[]) {
        Ok(reply) => Ok(Some(reply.words[1] as pid_t)),
        // Servers answer what they do not support with NotSupported,
        // which reads as ENOTTY.
        Err(Errno(ENOTTY)) => Ok(None),
        Err(error) => Err(error),
    }
}

pub fn set_terminal_group(fildes: c_int, group: pid_t) -> Result<()> {
    let words = [group.max(0) as u64, 0, 0];
    ipc::file_call(fd::cap(fildes)?, proto::TTY_SET_GROUP, words, &[]).map(drop)
}

/// A new pseudo-terminal from the pipe server: its controlling end and
/// its terminal end, as file descriptors (see `openpty`).
pub fn open_pty() -> Result<(c_int, c_int)> {
    let pipes = fd::STATE.lock().pipes.ok_or(Errno(ENFILE))?;
    let controller = ipc::file_call(pipes, proto::PTY_CREATE, [0; 3], &[])?
        .cap
        .ok_or(Errno(ENFILE))?;
    let terminal = match ipc::file_call(controller, proto::PTY_TERMINAL, [0; 3], &[]) {
        Ok(reply) => reply.cap.ok_or(Errno(ENFILE)),
        Err(error) => Err(error),
    };
    let terminal = match terminal {
        Ok(terminal) => terminal,
        Err(error) => {
            kernel::cap_delete(controller);
            return Err(error);
        }
    };
    let entry = |cap| fd::Fd {
        cap,
        cloexec: false,
        path: None,
        memory: None,
    };
    let controller_fd = match fd::insert(entry(controller), 0) {
        Ok(fd) => fd,
        Err(error) => {
            kernel::cap_delete(controller);
            kernel::cap_delete(terminal);
            return Err(error);
        }
    };
    match fd::insert(entry(terminal), 0) {
        Ok(terminal_fd) => Ok((controller_fd, terminal_fd)),
        Err(error) => {
            let _ = fd::close(controller_fd);
            kernel::cap_delete(terminal);
            Err(error)
        }
    }
}

pub fn write_bytes(fildes: c_int, bytes: &[u8]) -> Result<usize> {
    fd::write(fd::cap(fildes)?, bytes)
}

/// `poll` until `deadline` (ticks; `None` for none): asks each file's server
/// what is ready (`poll::watch`), and sleeps until one may be.
fn poll_until(fds: &mut [pollfd], deadline: Option<u64>) -> Result<c_int> {
    use crate::header::poll::{POLLERR, POLLHUP, POLLIN, POLLNVAL, POLLOUT, POLLRDNORM, POLLWRNORM};
    loop {
        let mut ready = 0;
        for (index, entry) in fds.iter_mut().enumerate() {
            entry.revents = 0;
            if entry.fd < 0 {
                continue;
            }
            let mut events = proto::HANGUP;
            if entry.events & (POLLIN | POLLRDNORM) != 0 {
                events |= proto::READABLE;
            }
            if entry.events & (POLLOUT | POLLWRNORM) != 0 {
                events |= proto::WRITABLE;
            }
            entry.revents = match poll::watch(entry.fd, events, index as u32) {
                Ok(now) => {
                    let mut revents = 0;
                    if now & proto::READABLE != 0 {
                        revents |= entry.events & (POLLIN | POLLRDNORM);
                    }
                    if now & proto::WRITABLE != 0 {
                        revents |= entry.events & (POLLOUT | POLLWRNORM);
                    }
                    if now & proto::HANGUP != 0 {
                        revents |= POLLHUP;
                    }
                    revents
                }
                Err(Errno(EBADF)) => POLLNVAL,
                Err(_) => POLLERR,
            };
            if entry.revents != 0 {
                ready += 1;
            }
        }
        if ready > 0 || !poll::wait(deadline)? {
            return Ok(ready);
        }
    }
}

/// `abort`: the program ends as killed by `SIGABRT`, as on Unix, and the
/// kernel says so on its console with the program's name (its own
/// message, a panic's say, went to its standard error before).
pub(crate) fn abort() -> ! {
    kernel::exit_killed(crate::header::signal::SIGABRT as u64, "aborted")
}

//! System calls into the Jarvis kernel.

use core::arch::asm;

use jarvis_abi::{CapId, Rights, syscall as sc, syscall::SysError};

use crate::{
    error::{Errno, Result},
    header::errno::*,
};

pub fn raw(number: u64, args: [u64; 6]) -> (u64, [u64; 6]) {
    let status;
    let mut values = args;
    // SAFETY: the kernel only touches these registers and `rcx`/`r11`.
    unsafe {
        asm!(
            "syscall",
            inlateout("rax") number => status,
            inlateout("rdi") values[0],
            inlateout("rsi") values[1],
            inlateout("rdx") values[2],
            inlateout("r10") values[3],
            inlateout("r8") values[4],
            inlateout("r9") values[5],
            lateout("rcx") _,
            lateout("r11") _,
            options(nostack),
        );
    }
    (status, values)
}

pub fn call(number: u64, args: [u64; 6]) -> core::result::Result<[u64; 6], SysError> {
    let (status, values) = raw(number, args);
    SysError::check(status).map(|()| values)
}

/// The errno for a failed system call.
pub fn errno(error: SysError) -> Errno {
    Errno(match error {
        SysError::InvalidCap | SysError::WrongKind => EBADF,
        SysError::Denied => EACCES,
        SysError::BadAddress => EFAULT,
        SysError::OutOfMemory => ENOMEM,
        SysError::CapSpaceFull => EMFILE,
        SysError::PeerGone => EIO,
        SysError::LimitReached => EAGAIN,
        SysError::TryAgain => EAGAIN,
        SysError::TimedOut => ETIMEDOUT,
        SysError::InvalidSyscall => ENOSYS,
        SysError::InvalidArgument => EINVAL,
    })
}

pub fn check(number: u64, args: [u64; 6]) -> Result<[u64; 6]> {
    call(number, args).map_err(errno)
}

pub fn handle(raw: u64) -> CapId {
    CapId::from_raw(raw).expect("the kernel returns valid handles")
}

pub fn exit(code: u64) -> ! {
    loop {
        let _ = raw(sc::EXIT, [code, 0, 0, 0, 0, 0]);
    }
}

/// Ends the process as killed by `signal`; the kernel prints `last_word`
/// with the process's name.
pub fn exit_killed(signal: u64, last_word: &str) -> ! {
    let length = last_word.len().min(sc::DEBUG_WRITE_MAX) as u64;
    let text = last_word.as_ptr() as u64;
    loop {
        let _ = raw(sc::EXIT, [signal, text, length, sc::EXIT_KILLED, 0, 0]);
    }
}

/// Names the process in the kernel's messages: the last part of `path`,
/// cut to fit.
pub fn set_name(path: &[u8]) {
    let base = path.rsplit(|&byte| byte == b'/').next().unwrap_or(path);
    let mut name = match core::str::from_utf8(base) {
        Ok(name) => name,
        Err(error) => core::str::from_utf8(&base[..error.valid_up_to()]).unwrap_or(""),
    };
    let mut end = name.len().min(sc::NAME_MAX);
    while !name.is_char_boundary(end) {
        end -= 1;
    }
    name = &name[..end];
    if !name.is_empty() {
        let _ = raw(
            sc::SET_NAME,
            [name.as_ptr() as u64, name.len() as u64, 0, 0, 0, 0],
        );
    }
}

pub fn yield_now() {
    let _ = raw(sc::YIELD, [0; 6]);
}

pub fn cap_delete(cap: CapId) {
    let _ = raw(sc::CAP_DELETE, [cap.to_raw(), 0, 0, 0, 0, 0]);
}

/// A copy of `cap` with the same rights and badge.
pub fn cap_copy(cap: CapId) -> Result<CapId> {
    let rights = Rights::SEND | Rights::GRANT;
    check(sc::CAP_DERIVE, [cap.to_raw(), rights.bits() as u64, 0, 0, 0, 0]).map(|v| handle(v[0]))
}

/// A copy of `cap` with `rights` and `badge` (for a notification, the bits
/// a signal through the copy sets).
pub fn cap_derive(cap: CapId, rights: Rights, badge: u64) -> Result<CapId> {
    check(sc::CAP_DERIVE, [cap.to_raw(), rights.bits() as u64, badge, 0, 0, 0]).map(|v| handle(v[0]))
}

pub fn notification_create() -> Result<CapId> {
    check(sc::NOTIFICATION_CREATE, [0; 6]).map(|v| handle(v[0]))
}

/// Waits until bits are signalled and takes them; with a deadline (in
/// ticks), gives up then and returns no bits.
pub fn notification_wait(notification: CapId, deadline: Option<u64>) -> Result<u64> {
    match call(sc::NOTIFICATION_WAIT, [notification.to_raw(), deadline.unwrap_or(0), 0, 0, 0, 0]) {
        Ok(values) => Ok(values[0]),
        Err(SysError::TimedOut) => Ok(0),
        Err(error) => Err(errno(error)),
    }
}

pub fn memory_create(pages: u64) -> Result<CapId> {
    check(sc::MEMORY_CREATE, [pages, 0, 0, 0, 0, 0]).map(|v| handle(v[0]))
}

pub fn map(memory: CapId, address: u64, writable: bool, executable: bool) -> Result<()> {
    let mut flags = 0;
    if writable {
        flags |= sc::MAP_WRITE;
    }
    if executable {
        flags |= sc::MAP_EXECUTE;
    }
    check(sc::MAP, [memory.to_raw(), address, flags, 0, 0, 0]).map(drop)
}

/// [`map`] with the kernel's own flags (`MAP_WRITE`, and for device
/// memory how it is cached).
pub fn map_flags(memory: CapId, address: u64, flags: u64) -> Result<()> {
    check(sc::MAP, [memory.to_raw(), address, flags, 0, 0, 0]).map(drop)
}

/// The kernel's map flags for `mmap`'s and `mprotect`'s `prot`. Memory is
/// never writable and executable at once: asking for both fails with
/// `EACCES`. Readable is implied (there is no `PROT_NONE` mapping).
pub fn protection(prot: core::ffi::c_int) -> Result<u64> {
    use crate::header::sys_mman::{PROT_EXEC, PROT_WRITE};
    match (prot & PROT_WRITE != 0, prot & PROT_EXEC != 0) {
        (true, true) => Err(Errno(crate::header::errno::EACCES)),
        (true, false) => Ok(sc::MAP_WRITE),
        (false, true) => Ok(sc::MAP_EXECUTE),
        (false, false) => Ok(0),
    }
}

/// Changes what `pages` pages at `address`, all in one mapping, allow
/// (`PROTECT`): `MAP_WRITE`, `MAP_EXECUTE` or neither.
pub fn protect(address: u64, pages: u64, flags: u64) -> Result<()> {
    check(sc::PROTECT, [address, pages, flags, 0, 0, 0]).map(drop)
}

pub fn unmap(address: u64) {
    let _ = raw(sc::UNMAP, [address, 0, 0, 0, 0, 0]);
}

pub fn set_ipc_buffer(address: u64) -> Result<()> {
    check(sc::SET_IPC_BUFFER, [address, 0, 0, 0, 0, 0]).map(drop)
}

pub fn set_thread_pointer(address: u64) {
    let _ = raw(sc::SET_TLS, [address, 0, 0, 0, 0, 0]);
}

/// Waits while the `u32` at `address` holds `expected`, until `deadline`
/// (in ticks) if given.
pub fn futex_wait(address: *const u32, expected: u32, deadline: Option<u64>) -> Result<()> {
    check(
        sc::FUTEX_WAIT,
        [address as u64, expected as u64, deadline.unwrap_or(0), 0, 0, 0],
    )
    .map(drop)
}

pub fn futex_wake(address: *const u32, count: u64) -> Result<u64> {
    check(sc::FUTEX_WAKE, [address as u64, count, 0, 0, 0, 0]).map(|v| v[0])
}

/// Sleeps until the tick count reaches `deadline`.
pub fn sleep_until(deadline: u64) {
    let _ = raw(sc::SLEEP, [deadline, 0, 0, 0, 0, 0]);
}

pub fn thread_create(entry: u64, stack_top: u64, arg: u64) -> Result<u64> {
    check(sc::THREAD_CREATE, [entry, stack_top, arg, 0, 0, 0]).map(|v| v[0])
}

pub fn thread_exit() -> ! {
    thread_exit_clearing(core::ptr::null())
}

/// Ends the calling thread; once it is gone, the kernel sets the `u32` at
/// `word` (unless null) to 0 and wakes its futex waiters.
pub fn thread_exit_clearing(word: *const u32) -> ! {
    loop {
        let _ = raw(sc::THREAD_EXIT, [word as u64, 0, 0, 0, 0, 0]);
    }
}

/// A message on `endpoint`, with `length` bytes of the thread's message
/// buffer as data and an optional capability. Returns the reply's words,
/// received capability and data length.
pub fn call_endpoint(
    endpoint: CapId,
    words: [u64; 4],
    pass: Option<CapId>,
    length: usize,
) -> core::result::Result<([u64; 4], Option<CapId>, usize), SysError> {
    call_endpoint_passing(endpoint, words, pass.map(|cap| (cap, Rights::SEND | Rights::GRANT)), length)
}

/// [`call_endpoint`], passing a capability with the given rights (a file's
/// are send and grant; a memory object's read, write and grant).
pub fn call_endpoint_passing(
    endpoint: CapId,
    words: [u64; 4],
    transfer: Option<(CapId, Rights)>,
    length: usize,
) -> core::result::Result<([u64; 4], Option<CapId>, usize), SysError> {
    let info = sc::pack_message(transfer, length).ok_or(SysError::InvalidArgument)?;
    let [a, b, c, d] = words;
    let values = call(sc::CALL, [endpoint.to_raw(), a, b, c, d, info])?;
    let (cap, _, length) = sc::unpack_received(values[5]);
    Ok(([values[1], values[2], values[3], values[4]], cap, length))
}

pub fn info() -> jarvis_abi::info::SystemInfo {
    // SAFETY: the kernel maps the page read-only in every process.
    unsafe { (jarvis_abi::info::ADDRESS as *const jarvis_abi::info::SystemInfo).read_volatile() }
}

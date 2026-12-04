//! Calls to servers through the calling thread's message buffer.

use core::cell::Cell;
use core::sync::atomic::{AtomicU64, Ordering};

use jarvis_abi::{CapId, syscall::MESSAGE_DATA_MAX};
use jarvis_proto::file::Error as FileError;

use super::{kernel, vm};
use crate::{
    error::{Errno, Result},
    header::errno::*,
};

/// What a thread's control block holds for Jarvis: its message buffer,
/// once installed. Not in a thread-local variable: the dynamic linker
/// reads files before thread-local storage is set up, with a control
/// block of its own that has none.
#[derive(Debug, Default)]
pub struct ThreadExtra {
    pub ipc_buffer: Cell<u64>,
}

/// The first thread's message buffer while it has no control block.
static EARLY: AtomicU64 = AtomicU64::new(0);

/// The calling thread's message buffer, installed on first use.
pub fn buffer() -> Result<&'static mut [u8; MESSAGE_DATA_MAX]> {
    // SAFETY: only read once a thread pointer was set, so it names a
    // control block (a thread's first act is to set its own).
    let tcb = super::has_thread_pointer()
        .then(|| unsafe { crate::ld_so::tcb::Tcb::current() })
        .flatten();
    let slot = tcb.map(|tcb| &tcb.os_specific.ipc_buffer);
    let mut address = slot.map_or_else(|| EARLY.load(Ordering::Relaxed), Cell::get);
    if address == 0 {
        address = vm::map_anonymous(MESSAGE_DATA_MAX, None)?;
        kernel::set_ipc_buffer(address)?;
        match slot {
            Some(slot) => slot.set(address),
            None => EARLY.store(address, Ordering::Relaxed),
        }
    }
    // SAFETY: the page is mapped for the life of the thread and only this
    // thread uses it.
    Ok(unsafe { &mut *(address as *mut [u8; MESSAGE_DATA_MAX]) })
}

/// What a server answered: status and results, a capability, data length.
pub struct Reply {
    pub words: [u64; 4],
    pub cap: Option<CapId>,
    pub length: usize,
}

impl Reply {
    /// The reply's data, valid until the thread's next call.
    pub fn data(&self) -> &'static [u8] {
        match buffer() {
            Ok(buffer) => &buffer[..self.length.min(MESSAGE_DATA_MAX)],
            Err(_) => &[],
        }
    }
}

/// Calls `cap` with `data` and returns the reply, whatever its status.
pub fn call_raw(cap: CapId, op: u64, args: [u64; 3], data: &[u8], pass: Option<CapId>) -> Result<Reply> {
    let buffer = buffer()?;
    let length = data.len();
    if length > MESSAGE_DATA_MAX {
        return Err(Errno(E2BIG));
    }
    buffer[..length].copy_from_slice(data);
    let (words, cap, length) =
        kernel::call_endpoint(cap, [op, args[0], args[1], args[2]], pass, length)
            .map_err(kernel::errno)?;
    Ok(Reply { words, cap, length })
}

/// [`call_raw`], passing `pass` with exactly `rights`.
pub fn call_passing(cap: CapId, op: u64, args: [u64; 3], pass: CapId, rights: jarvis_abi::Rights) -> Result<Reply> {
    let (words, cap, length) =
        kernel::call_endpoint_passing(cap, [op, args[0], args[1], args[2]], Some((pass, rights)), 0)
            .map_err(kernel::errno)?;
    Ok(Reply { words, cap, length })
}

/// The errno for a file server's refusal.
pub fn file_errno(error: FileError) -> Errno {
    Errno(match error {
        FileError::BadRequest => EINVAL,
        FileError::NotFound => ENOENT,
        FileError::Exists => EEXIST,
        FileError::NotDirectory => ENOTDIR,
        FileError::IsDirectory => EISDIR,
        FileError::NotEmpty => ENOTEMPTY,
        FileError::InvalidPath => ENOENT,
        FileError::TooLarge => EFBIG,
        FileError::Busy => EBUSY,
        FileError::NoSpace => ENOSPC,
        FileError::NotPermitted => EBADF,
        FileError::NotSeekable => ESPIPE,
        FileError::NotSupported => ENOTTY,
        FileError::WouldBlock => EAGAIN,
        FileError::BrokenPipe => EPIPE,
        FileError::CrossDevice => EXDEV,
        FileError::Mounted => EIO,
        FileError::AccessDenied => EACCES,
        FileError::NotOwner => EPERM,
        FileError::ConnectionRefused => ECONNREFUSED,
        FileError::ConnectionReset => ECONNRESET,
        FileError::NotConnected => ENOTCONN,
        FileError::AddressInUse => EADDRINUSE,
        FileError::TimedOut => ETIMEDOUT,
        FileError::Unreachable => ENETUNREACH,
        FileError::InProgress => EINPROGRESS,
        FileError::AlreadyConnected => EISCONN,
    })
}

/// A file protocol call with a path (or two) as data, following mount
/// points: when the server says the path crosses one, the call goes again
/// to the mounted directory with the rest of the path.
pub fn path_call(cap: CapId, op: u64, args: [u64; 3], data: &[u8]) -> Result<Reply> {
    let mut target = cap;
    let mut data = alloc::vec::Vec::from(data);
    for _ in 0..8 {
        let reply = call_raw(target, op, args, &data, None);
        if target != cap {
            kernel::cap_delete(target);
        }
        let reply = reply?;
        match FileError::check(reply.words[0]) {
            Ok(()) => return Ok(reply),
            Err(FileError::Mounted) => {
                target = reply.cap.ok_or(Errno(EIO))?;
                data = reply.data().to_vec();
            }
            Err(error) => {
                if let Some(cap) = reply.cap {
                    kernel::cap_delete(cap);
                }
                return Err(file_errno(error));
            }
        }
    }
    Err(Errno(ELOOP))
}

/// A file protocol call: fails with the server's refusal as errno.
pub fn file_call(cap: CapId, op: u64, args: [u64; 3], data: &[u8]) -> Result<Reply> {
    let reply = call_raw(cap, op, args, data, None)?;
    FileError::check(reply.words[0]).map_err(file_errno)?;
    Ok(reply)
}

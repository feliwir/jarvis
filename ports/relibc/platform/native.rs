//! A small native interface for Jarvis programs that need more than
//! Unix: the capabilities they were started with, the thread's message
//! buffer, and kernel calls. Everything else in relibc keeps using these
//! through the platform layer, so a program mixing both stays consistent:
//! messages go through the same buffer the C library uses.

use jarvis_abi::syscall::NO_CAP;

use super::{fd::STATE, ipc, kernel, process};

/// The handle of the capability the process was started with in `slot`
/// (see `jarvis_proto::process`), or `u64::MAX`.
#[unsafe(no_mangle)]
pub extern "C" fn jarvis_slot(slot: u64) -> u64 {
    let state = STATE.lock();
    match slot {
        jarvis_proto::process::SLOT_ROOT => state.root.map(|cap| cap.to_raw()),
        jarvis_proto::process::SLOT_PIPES => state.pipes.map(|cap| cap.to_raw()),
        _ => state
            .slots
            .iter()
            .find(|(number, _)| *number == slot)
            .map(|(_, cap)| cap.to_raw()),
    }
    .unwrap_or(NO_CAP)
}

/// The handle of the capability behind file descriptor `fd`, or
/// `u64::MAX`. It stays the descriptor's: closing the descriptor deletes
/// it.
#[unsafe(no_mangle)]
pub extern "C" fn jarvis_fd_cap(fd: core::ffi::c_int) -> u64 {
    super::fd::cap(fd).map_or(NO_CAP, |cap| cap.to_raw())
}

/// The process's capability to the process manager, or `u64::MAX`.
#[unsafe(no_mangle)]
pub extern "C" fn jarvis_manager() -> u64 {
    process::manager_handle()
}

/// The calling thread's message buffer (one page), installed on first
/// use; null if that fails. Message data goes from and comes into it.
#[unsafe(no_mangle)]
pub extern "C" fn jarvis_message_buffer() -> *mut u8 {
    ipc::buffer().map_or(core::ptr::null_mut(), |buffer| buffer.as_mut_ptr())
}

/// Makes a kernel call: `args` points to six arguments, `values` to room
/// for six results. Returns the status (0 for success).
///
/// # Safety
/// Both pointers must be valid for six `u64`s.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn jarvis_syscall(number: u64, args: *const u64, values: *mut u64) -> u64 {
    let mut input = [0u64; 6];
    // SAFETY: forwarded to the caller.
    unsafe { core::ptr::copy_nonoverlapping(args, input.as_mut_ptr(), 6) };
    let (status, output) = kernel::raw(number, input);
    // SAFETY: as above.
    unsafe { core::ptr::copy_nonoverlapping(output.as_ptr(), values, 6) };
    status
}

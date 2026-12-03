//! A small native interface for Jarvis programs that need more than
//! Unix: the capabilities they were started with, the thread's message
//! buffer, and kernel calls. Everything else in relibc keeps using these
//! through the platform layer, so a program mixing both stays consistent:
//! messages go through the same buffer the C library uses.

use jarvis_abi::syscall::NO_CAP;

use super::{fd::STATE, ipc, kernel, process, vm};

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

/// Calls the endpoint `endpoint` and waits for the answer. `words` holds
/// the four words of the message and then those of the answer; `length`
/// bytes at `data` go along (at most a page), and up to `capacity` bytes
/// of the answer's data come back at `reply`. A capability in the answer
/// is stored in `cap` (`u64::MAX` for none), or deleted if `cap` is null.
/// Returns the length of the answer's data, or -1 if the call failed.
///
/// # Safety
/// `words` must be valid for four `u64`s, `data` for `length` bytes,
/// `reply` for `capacity` bytes, and `cap` null or valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn jarvis_call(
    endpoint: u64,
    words: *mut u64,
    data: *const u8,
    length: usize,
    reply: *mut u8,
    capacity: usize,
    cap: *mut u64,
) -> isize {
    // SAFETY: forwarded to the caller.
    let request = unsafe { core::slice::from_raw_parts(words, 4) };
    let sent: &[u8] = if length == 0 {
        &[]
    } else {
        // SAFETY: as above.
        unsafe { core::slice::from_raw_parts(data, length) }
    };
    let op = request[0];
    let args = [request[1], request[2], request[3]];
    let Ok(answer) = ipc::call_raw(kernel::handle(endpoint), op, args, sent, None) else {
        return -1;
    };
    // SAFETY: as above.
    unsafe { core::ptr::copy_nonoverlapping(answer.words.as_ptr(), words, 4) };
    let received = answer.data();
    let copied = received.len().min(capacity);
    if copied > 0 {
        // SAFETY: as above.
        unsafe { core::ptr::copy_nonoverlapping(received.as_ptr(), reply, copied) };
    }
    if cap.is_null() {
        if let Some(extra) = answer.cap {
            kernel::cap_delete(extra);
        }
    } else {
        // SAFETY: as above.
        unsafe { *cap = answer.cap.map_or(NO_CAP, |cap| cap.to_raw()) };
    }
    received.len() as isize
}

/// Maps the memory object `memory` (`length` bytes) at a free address
/// with the kernel's map `flags` (`MAP_WRITE` is 1; for device memory 4
/// is write-combining and 8 cached) and returns the address, or null.
/// The mapping owns the capability from then on: `munmap` of the whole
/// range unmaps it and deletes the capability.
#[unsafe(no_mangle)]
pub extern "C" fn jarvis_map(memory: u64, length: usize, flags: u64) -> *mut core::ffi::c_void {
    match vm::map_memory_flags(kernel::handle(memory), length, flags) {
        Ok(address) => address as *mut core::ffi::c_void,
        Err(_) => core::ptr::null_mut(),
    }
}

/// Deletes the process's capability `cap`.
#[unsafe(no_mangle)]
pub extern "C" fn jarvis_cap_delete(cap: u64) {
    kernel::cap_delete(kernel::handle(cap));
}

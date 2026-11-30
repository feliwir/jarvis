//! The system-call interface.
//!
//! A call passes its number and up to six arguments in registers and gets
//! back a status and up to six values. Which registers is up to each
//! architecture; the meaning of the numbers is defined here.
//!
//! On x86_64, the `syscall` instruction enters the kernel with the number
//! in `rax` and the arguments in `rdi`, `rsi`, `rdx`, `r10`, `r8` and `r9`.
//! The status comes back in `rax` and the values in the argument
//! registers. `rcx` and `r11` are overwritten.
//!
//! Capabilities are named by handles ([`CapId::to_raw`]), valid only in the
//! process that holds them. Where a call can pass a capability along, the
//! argument is a transfer ([`pack_transfer`]) or [`NO_CAP`].

use crate::{CapId, Rights};

// ---- console and control ----

/// Write bytes to the kernel debug console.
/// Arguments: console capability ([`Rights::WRITE`]), pointer, length.
pub const DEBUG_WRITE: u64 = 0;
/// Let another thread run.
pub const YIELD: u64 = 1;
/// End the calling process, all threads. Argument: exit code.
pub const EXIT: u64 = 2;

// ---- messages ----

/// Send a message and wait until a receiver has taken it.
/// Arguments: endpoint ([`Rights::SEND`]), four words, transfer.
pub const SEND: u64 = 3;
/// Wait for a message. Argument: endpoint ([`Rights::RECV`]).
/// Values: sender's badge, four words, received capability or [`NO_CAP`].
///
/// If the thread still owes a reply to an earlier [`CALL`], that caller is
/// released with [`SysError::PeerGone`].
pub const RECV: u64 = 4;
/// Send a message and wait for the receiver's [`REPLY`]. Arguments as for
/// [`SEND`]. Values: 0, four words, received capability or [`NO_CAP`].
pub const CALL: u64 = 5;
/// Answer the last [`CALL`] this thread received, without waiting.
/// Arguments: four words, transfer.
pub const REPLY: u64 = 6;
/// [`REPLY`], ignoring whether that succeeded, then [`RECV`].
/// Arguments: endpoint, four words, transfer. Values as for [`RECV`].
pub const REPLY_RECV: u64 = 7;

// ---- capabilities ----

/// Copy a capability within the caller's process, with equal or fewer
/// rights. Needs [`Rights::GRANT`]. Arguments: handle, rights, badge (only
/// settable on an unbadged capability). Value: new handle.
pub const CAP_DERIVE: u64 = 8;
/// Remove every capability derived from this one, in every process, and
/// the mappings made with them. Argument: handle. Value: number removed.
pub const CAP_REVOKE: u64 = 9;
/// Remove a capability from the caller's process, and any mapping made with
/// it. Copies derived from it stay. Argument: handle.
pub const CAP_DELETE: u64 = 10;

// ---- objects ----

/// Create an endpoint. Value: handle with send, receive and grant rights.
pub const ENDPOINT_CREATE: u64 = 11;
/// Create a zero-filled memory object, charged to the caller's budget.
/// Argument: size in pages. Value: handle with read, write and grant rights.
pub const MEMORY_CREATE: u64 = 12;
/// Map a whole memory object into the caller's address space. Arguments:
/// handle ([`Rights::READ`], plus [`Rights::WRITE`] for a writable mapping),
/// page-aligned address, [`MAP_WRITE`] and/or [`MAP_EXECUTE`] (not both).
pub const MAP: u64 = 13;
/// Remove the mapping that starts at this address.
pub const UNMAP: u64 = 14;

// ---- threads ----

/// Start a thread in the caller's process. Arguments: entry point, stack
/// top, argument for the entry point. Value: thread id.
pub const THREAD_CREATE: u64 = 15;
/// End the calling thread. Argument: address of a `u32` to set to 0 and
/// wake futex waiters on once the thread is gone, or 0. The last thread to
/// exit ends the process with code 0.
pub const THREAD_EXIT: u64 = 16;
/// Set the calling thread's thread pointer (on x86_64, the `fs` base).
pub const SET_TLS: u64 = 17;
/// Wait if the `u32` at the address still holds the expected value.
/// Arguments: address (4-aligned), expected value. Fails with
/// [`SysError::TryAgain`] if the value differs.
pub const FUTEX_WAIT: u64 = 18;
/// Wake threads waiting on an address. Arguments: address, how many at
/// most. Value: number woken. Shared memory works across processes.
pub const FUTEX_WAKE: u64 = 19;

// ---- processes ----

/// Start a process from an ELF image in a memory object. Arguments: image
/// ([`Rights::READ`]), image length in bytes, frame budget to hand over,
/// argument for the entry point, two transfers. The new process's entry
/// point receives the argument and the handles of the transferred
/// capabilities. Value: process handle with read and grant rights.
pub const SPAWN: u64 = 20;
/// Wait for a process to end. Argument: process ([`Rights::READ`]).
/// Values: [`EXITED`] and the exit code, or [`FAULTED`] and the fault
/// number.
pub const WAIT: u64 = 21;
/// Name the calling process in kernel messages. Arguments: pointer, length
/// (at most [`NAME_MAX`] bytes of UTF-8).
pub const SET_NAME: u64 = 22;

// ---- audit ----

/// Take the oldest unread event from the audit stream. Arguments: audit
/// stream ([`Rights::OBSERVE`]), and whether to wait for an event if there
/// is none (otherwise the call fails with [`SysError::TryAgain`]). Values:
/// sequence number, process, kind, object, detail. A gap in the sequence
/// numbers means events were overwritten before they were read. One
/// thread at a time may wait.
pub const AUDIT_READ: u64 = 26;

// ---- devices ----

/// Wait for an interrupt. Argument: interrupt ([`Rights::READ`]). The line
/// stays masked from the moment it fires until the next wait.
pub const IRQ_WAIT: u64 = 23;
/// Read an I/O port. Arguments: port range ([`Rights::READ`]), port, width
/// in bytes (1, 2 or 4). Value: what was read.
pub const PORT_IN: u64 = 24;
/// Write an I/O port. Arguments: port range ([`Rights::WRITE`]), port,
/// width, value.
pub const PORT_OUT: u64 = 25;
/// Create the interrupt capability for one line. Arguments: interrupt
/// control ([`Rights::READ`] and [`Rights::GRANT`]), line. Value: handle with read and grant
/// rights. A line has at most one interrupt object at a time; it is
/// revoked with the control capability.
pub const IRQ_CREATE: u64 = 27;
/// Create a capability for part of a port range. Arguments: port range
/// ([`Rights::GRANT`]), first port, number of ports. Value: handle with the
/// source's rights, revoked with it.
pub const PORTS_CREATE: u64 = 28;

// ---- notifications ----

/// Create a notification: a word of bits that signals set and a wait
/// collects. Value: handle with send, receive and grant rights.
pub const NOTIFICATION_CREATE: u64 = 29;
/// Set bits in a notification without waiting. Argument: notification
/// ([`Rights::SEND`]). The bits set are the capability's badge, or bit 0
/// for an unbadged one, so a waiter can tell signallers apart.
pub const SIGNAL: u64 = 30;
/// Wait until any bit in a notification is set, then take all of them.
/// Argument: notification ([`Rights::RECV`]). Value: the bits. One thread
/// at a time may wait.
pub const NOTIFICATION_WAIT: u64 = 31;

// ---- console input ----

/// Read bytes typed on the console, waiting until there is at least one.
/// Arguments: console ([`Rights::READ`]), buffer, its length. Value: number
/// of bytes read. The kernel keeps a limited backlog; bytes beyond it are
/// dropped.
pub const CONSOLE_READ: u64 = 32;

/// The size of a memory object, in pages. Argument: memory (any right).
pub const MEMORY_SIZE: u64 = 33;
/// Write raw bytes to the console, as a terminal would: no prefix, no
/// newline translation, any bytes. Arguments: console ([`Rights::WRITE`]),
/// pointer, length (at most [`DEBUG_WRITE_MAX`]).
pub const CONSOLE_WRITE: u64 = 34;

/// Longest buffer [`DEBUG_WRITE`] accepts.
pub const DEBUG_WRITE_MAX: usize = 256;
pub const NAME_MAX: usize = 16;
pub const MESSAGE_WORDS: usize = 4;
/// Register value meaning "no capability".
pub const NO_CAP: u64 = u64::MAX;
pub const MAP_WRITE: u64 = 1;
pub const MAP_EXECUTE: u64 = 2;
/// [`WAIT`] result: the process exited by itself.
pub const EXITED: u64 = 0;
/// [`WAIT`] result: the kernel stopped the process.
pub const FAULTED: u64 = 1;
/// Status of a successful call.
pub const OK: u64 = 0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u64)]
pub enum SysError {
    /// No such system call.
    InvalidSyscall = 1,
    /// The handle names no capability.
    InvalidCap = 2,
    /// The capability lacks a right the operation needs.
    Denied = 3,
    /// The capability refers to the wrong kind of object.
    WrongKind = 4,
    /// A pointer argument is not suitable memory of the caller.
    BadAddress = 5,
    InvalidArgument = 6,
    /// The process holds as many capabilities as it may.
    CapSpaceFull = 7,
    /// The budget, or physical memory, is exhausted.
    OutOfMemory = 8,
    /// The other side of the conversation is gone.
    PeerGone = 9,
    /// A per-process limit, such as the number of threads, is reached.
    LimitReached = 10,
    /// The condition the call checks no longer holds; try again.
    TryAgain = 11,
}

impl SysError {
    const ALL: [Self; 11] = [
        Self::InvalidSyscall,
        Self::InvalidCap,
        Self::Denied,
        Self::WrongKind,
        Self::BadAddress,
        Self::InvalidArgument,
        Self::CapSpaceFull,
        Self::OutOfMemory,
        Self::PeerGone,
        Self::LimitReached,
        Self::TryAgain,
    ];

    /// Interprets a status register. Unknown codes read as
    /// [`InvalidArgument`](Self::InvalidArgument).
    pub fn check(status: u64) -> Result<(), SysError> {
        if status == OK {
            return Ok(());
        }
        Err(Self::ALL
            .into_iter()
            .find(|error| *error as u64 == status)
            .unwrap_or(Self::InvalidArgument))
    }
}

/// Encodes "pass on `cap`, reduced to `rights`".
pub const fn pack_transfer(cap: CapId, rights: Rights) -> u64 {
    cap.to_raw() | (rights.bits() as u64) << 32
}

/// `None` if `raw` is [`NO_CAP`] or otherwise not a transfer.
pub const fn unpack_transfer(raw: u64) -> Option<(CapId, Rights)> {
    let rights = (raw >> 32) as u32;
    if rights & !Rights::ALL.bits() != 0 {
        return None;
    }
    match CapId::from_raw(raw & u32::MAX as u64) {
        Some(cap) => Some((cap, Rights::from_bits_truncate(rights))),
        None => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transfer_round_trips() {
        let cap = CapId {
            index: 3,
            generation: 9,
        };
        let rights = Rights::WRITE | Rights::GRANT;
        assert_eq!(
            unpack_transfer(pack_transfer(cap, rights)),
            Some((cap, rights))
        );
    }

    #[test]
    fn no_cap_is_not_a_transfer() {
        assert_eq!(unpack_transfer(NO_CAP), None);
    }

    #[test]
    fn status_codes_round_trip() {
        assert_eq!(SysError::check(OK), Ok(()));
        for error in SysError::ALL {
            assert_eq!(SysError::check(error as u64), Err(error));
        }
        assert_eq!(SysError::check(999), Err(SysError::InvalidArgument));
    }
}

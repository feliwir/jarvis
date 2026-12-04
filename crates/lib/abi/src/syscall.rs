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
//!
//! # Messages
//!
//! A message is four words, optionally a capability, and optionally up to
//! [`MESSAGE_DATA_MAX`] bytes of data. The data travels between the
//! threads' message buffers ([`SET_IPC_BUFFER`]): the kernel copies it from
//! the sender's buffer when the message is sent and into the receiver's
//! buffer when it is delivered. The last argument of a sending call is a
//! message description ([`pack_message`]): the capability to pass, if any,
//! and the length of the data. The last value of a receiving call
//! describes what arrived the same way ([`unpack_received`]).

use crate::{CapId, Rights};

// ---- console and control ----

/// Write bytes to the kernel debug console.
/// Arguments: console capability ([`Rights::WRITE`]), pointer, length.
pub const DEBUG_WRITE: u64 = 0;
/// Let another thread run.
pub const YIELD: u64 = 1;
/// End the calling process, all threads. Arguments: exit code, and the
/// process's last word: pointer and length of at most
/// [`DEBUG_WRITE_MAX`] bytes of UTF-8 that the kernel prints on its
/// debug console with the process's name (length 0: none), and flags
/// ([`EXIT_KILLED`]). The process ends even if the text cannot be read.
pub const EXIT: u64 = 2;
/// [`EXIT`] flag: the process ends as if killed ([`WAIT`] reports
/// [`KILLED`]), the code being the signal: as `abort` ends a process.
pub const EXIT_KILLED: u64 = 1;

// ---- messages ----

/// Send a message and wait until a receiver has taken it.
/// Arguments: endpoint ([`Rights::SEND`]), four words, message description.
pub const SEND: u64 = 3;
/// Wait for a message. Argument: endpoint ([`Rights::RECV`]).
/// Values: sender's badge, four words, description of what arrived.
///
/// On an endpoint created with [`WATCH_BADGES`], a receiver also learns
/// when the last capability carrying some badge is gone: it gets a message
/// with that badge, zero words and the [`CLOSED`] flag, which only the
/// kernel can set.
///
/// If the thread still owes a reply to an earlier [`CALL`], that caller is
/// released with [`SysError::PeerGone`].
pub const RECV: u64 = 4;
/// Send a message and wait for the receiver's reply. Arguments as for
/// [`SEND`]. Values: 0, four words, description of what arrived.
pub const CALL: u64 = 5;
/// Answer the last [`CALL`] this thread received, without waiting.
/// Arguments: four words, message description.
pub const REPLY: u64 = 6;
/// [`REPLY`], ignoring whether that succeeded, then [`RECV`].
/// Arguments: endpoint, four words, message description. Values as for
/// [`RECV`].
pub const REPLY_RECV: u64 = 7;

// ---- capabilities ----

/// Copy a capability within the caller's process, with equal or fewer
/// rights. Needs [`Rights::GRANT`]. Arguments: handle, rights, badge. A
/// badge can only be set on an unbadged capability; a copy of a badged one
/// keeps its badge (pass 0 or the same badge). Value: new handle.
pub const CAP_DERIVE: u64 = 8;
/// Remove every capability derived from this one, in every process, and
/// the mappings made with them. Argument: handle. Value: number removed.
pub const CAP_REVOKE: u64 = 9;
/// Remove a capability from the caller's process, and any mapping made with
/// it. Copies derived from it stay. Argument: handle.
pub const CAP_DELETE: u64 = 10;

// ---- objects ----

/// Create an endpoint. Argument: flags ([`WATCH_BADGES`] or 0). Value:
/// handle with send, receive and grant rights.
pub const ENDPOINT_CREATE: u64 = 11;
/// Create a zero-filled memory object, charged to the caller's budget.
/// Argument: size in pages. Value: handle with read, write and grant rights.
pub const MEMORY_CREATE: u64 = 12;
/// Map a whole memory object into the caller's address space. Arguments:
/// handle ([`Rights::READ`], plus [`Rights::WRITE`] for a writable mapping),
/// page-aligned address, [`MAP_WRITE`] and/or [`MAP_EXECUTE`] (not both).
///
/// Only a process with the code permission ([`PROCESS_CODE`]) may map
/// anything executable. A memory object is never writable through one
/// mapping while executable through another: such a mapping is
/// [`SysError::Denied`](crate::SysError::Denied).
pub const MAP: u64 = 13;
/// Remove the mapping that starts at this address.
pub const UNMAP: u64 = 14;
/// Change what pages of a mapping allow. Arguments: page-aligned address,
/// pages (all in one mapping), and [`MAP_WRITE`] or [`MAP_EXECUTE`] (not
/// both; neither for read-only). Writing needs a mapping made writable;
/// executing needs the code permission ([`PROCESS_CODE`]) and no other
/// writable mapping of the memory. Making pages of a mapping that was
/// writable executable is recorded as
/// [`AuditKind::CodeMade`](crate::AuditKind::CodeMade). When the call
/// returns, no processor uses the old permissions any more.
pub const PROTECT: u64 = 48;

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
/// Arguments: address (4-aligned), expected value, and a deadline in timer
/// ticks (or 0 for none). Fails with [`SysError::TryAgain`] if the value
/// differs, and with [`SysError::TimedOut`] once the deadline passes.
pub const FUTEX_WAIT: u64 = 18;
/// Wake threads waiting on an address. Arguments: address, how many at
/// most. Value: number woken. Shared memory works across processes.
pub const FUTEX_WAKE: u64 = 19;

// ---- processes ----

// A process is made in steps, by whoever starts it: created empty, given
// memory with its program in it, and started. The kernel does not know
// what a program looks like; the runtime library's loader does. (Number 20
// was a single call that did all of it in the kernel.)

/// Create a process with an empty address space and no thread. Arguments:
/// frame budget to hand over, and [`PROCESS_CODE`] or 0. Value: process
/// handle with read, write and grant rights. Until started, the process
/// ends when the last capability to it goes.
pub const PROCESS_CREATE: u64 = 43;
/// [`PROCESS_CREATE`] flag: the process may make memory executable (map
/// it so, or with [`PROTECT`]): load programs and libraries, or compile
/// code. Only a process that has the permission can give it.
pub const PROCESS_CODE: u64 = 1;
/// Create a zero-filled memory object charged to a process not yet
/// started. Arguments: process ([`Rights::WRITE`]), pages. Value: memory
/// handle, in the caller, with read, write and grant rights.
pub const PROCESS_MEMORY: u64 = 44;
/// Map a memory object into a process not yet started. Arguments: process
/// ([`Rights::WRITE`]), memory (rights as for [`MAP`]), address, flags as
/// for [`MAP`]. The mapping stays when the caller's capability goes.
pub const PROCESS_MAP: u64 = 45;
/// Start a process: its first thread. Arguments: process
/// ([`Rights::WRITE`]), entry point, top of the stack, argument for the
/// entry point, two transfers. The entry point receives the argument and
/// the handles of the transferred capabilities.
pub const PROCESS_START: u64 = 46;

// ---- time ----

/// Set the wall-clock time. Arguments: clock ([`Rights::WRITE`]), the
/// time now in seconds since 1970. The kernel keeps no clock of its own
/// but the ticks: whoever reads the hardware's tells it, and every
/// process sees the result on the information page.
pub const CLOCK_SET: u64 = 47;
/// Wait for a process to end. Arguments: process ([`Rights::READ`]), and
/// 1 to fail with [`SysError::TryAgain`] instead of waiting (else 0).
/// Values: [`EXITED`] and the exit code, [`FAULTED`] and the fault
/// number, or [`KILLED`] and the code given to [`KILL`].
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
/// control ([`Rights::READ`] and [`Rights::GRANT`]), line, flags
/// ([`IRQ_LEVEL`]). Value: handle with read and grant
/// rights. A line may have several interrupt objects (shared PCI lines):
/// each sees every interrupt on it, and each driver checks whether its
/// device raised it. They are revoked with the control capability.
pub const IRQ_CREATE: u64 = 27;
/// [`IRQ_CREATE`] flag: the line is level-triggered, as PCI devices' are;
/// without it, edge-triggered, as the legacy ISA devices' (serial, clock).
/// A level-triggered line shared by several devices stays raised while
/// any of them wants attention; as an edge-triggered line it would then
/// never fire again.
pub const IRQ_LEVEL: u64 = 1;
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
/// Arguments: notification ([`Rights::RECV`]), and a deadline in ticks (0
/// for none), at which the wait fails with [`SysError::TimedOut`] and the
/// bits stay. Value: the bits. One thread at a time may wait.
pub const NOTIFICATION_WAIT: u64 = 31;

// ---- console input ----

/// The size of a memory object, in pages. Argument: memory (any right).
pub const MEMORY_SIZE: u64 = 33;
// (32 and 34 read and wrote the console's serial port, which the terminal
// server now drives itself.)

// ---- messages, continued ----

/// Use a page of the caller's memory as the calling thread's message
/// buffer. Argument: page-aligned address, or 0 for none. The page must be
/// mapped writable when a message is sent from or delivered to it. A
/// thread without a buffer can only send and receive messages without
/// data.
pub const SET_IPC_BUFFER: u64 = 35;
/// Keep the last [`CALL`] this thread received for answering later, from
/// any thread of the process. Value: a reply capability
/// ([`Rights::SEND`]), used once with [`REPLY_TO`]. If it is deleted
/// unused, the caller is released with [`SysError::PeerGone`].
pub const REPLY_SAVE: u64 = 36;
/// Answer a saved call. Arguments: reply capability, four words, message
/// description. The capability is used up either way. Fails with
/// [`SysError::PeerGone`] if the caller is gone.
pub const REPLY_TO: u64 = 37;

/// Wait until the tick count (see the information page) reaches the
/// argument.
pub const SLEEP: u64 = 39;

// ---- devices, continued ----

/// Make a memory object of a device's registers. Arguments: device
/// authority ([`Rights::WRITE`]), physical address (page-aligned), number
/// of pages. Value: memory handle with read, write and grant rights. The
/// range must not be RAM. Mapped, it is uncached, and system calls refuse
/// it as a buffer.
pub const DEVICE_MEMORY: u64 = 40;
/// The physical address of a page of a memory object, for a device to
/// reach it directly. Arguments: device authority ([`Rights::READ`]),
/// memory ([`Rights::READ`]), page index. The page stays where it is as
/// long as the memory object lives.
pub const MEMORY_PHYSICAL: u64 = 41;

/// Move part of the caller's memory budget to another process. Arguments:
/// process ([`Rights::WRITE`]), frames. Fails with
/// [`SysError::OutOfMemory`] if the caller has fewer to spare.
pub const BUDGET_GIVE: u64 = 42;

/// End another process. Arguments: process ([`Rights::WRITE`]), a code
/// that [`WAIT`] reports with [`KILLED`].
pub const KILL: u64 = 38;

/// Longest buffer [`DEBUG_WRITE`] accepts.
pub const DEBUG_WRITE_MAX: usize = 256;
pub const NAME_MAX: usize = 16;
pub const MESSAGE_WORDS: usize = 4;
/// Most data bytes a message carries: one page, the size of a message
/// buffer.
pub const MESSAGE_DATA_MAX: usize = 4096;
/// [`ENDPOINT_CREATE`] flag: tell receivers when a badge is no longer held
/// by anyone.
pub const WATCH_BADGES: u64 = 1;
/// Received-message flag: the last capability with the message's badge
/// is gone. Set only by the kernel.
pub const CLOSED: u16 = 1;
/// Received-message flag: the data did not fit the receiver's buffer (it
/// has none) and was dropped.
pub const TRUNCATED: u16 = 2;
/// Register value meaning "no capability".
pub const NO_CAP: u64 = u64::MAX;
pub const MAP_WRITE: u64 = 1;
pub const MAP_EXECUTE: u64 = 2;
/// For device memory only: write-combining instead of uncached, so that
/// writes are gathered into bursts. For framebuffers; not for registers,
/// whose writes must arrive one by one and in order.
pub const MAP_WRITE_COMBINE: u64 = 4;
/// For device memory only: cached like ordinary memory instead of
/// uncached. For a device's window onto memory of the host (what a GPU
/// maps for the guest); never for registers. Not with
/// [`MAP_WRITE_COMBINE`].
pub const MAP_CACHED: u64 = 8;
/// [`WAIT`] result: the process exited by itself.
pub const EXITED: u64 = 0;
/// [`WAIT`] result: the kernel stopped the process.
pub const FAULTED: u64 = 1;
/// [`WAIT`] result: another process ended it with [`KILL`].
pub const KILLED: u64 = 2;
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
    /// A deadline passed.
    TimedOut = 12,
}

impl SysError {
    const ALL: [Self; 12] = [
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
        Self::TimedOut,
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

/// Low 32 bits of a message description: no capability.
const NO_HANDLE: u64 = u32::MAX as u64;

/// Describes a message to send: the capability to pass on, reduced to the
/// given rights, and the number of data bytes in the sender's message
/// buffer. `None` if the length is too large.
pub const fn pack_message(transfer: Option<(CapId, Rights)>, length: usize) -> Option<u64> {
    if length > MESSAGE_DATA_MAX {
        return None;
    }
    let low = match transfer {
        Some((cap, rights)) => pack_transfer(cap, rights),
        None => NO_HANDLE,
    };
    Some(low | (length as u64) << 48)
}

/// What a sender's message description asks for. [`NO_CAP`] means no
/// capability and no data. `None` if the description is malformed.
pub const fn unpack_message(raw: u64) -> Option<(Option<(CapId, Rights)>, usize)> {
    if raw == NO_CAP {
        return Some((None, 0));
    }
    let length = (raw >> 48) as usize;
    if length > MESSAGE_DATA_MAX {
        return None;
    }
    let low = raw & 0xffff_ffff_ffff;
    if low & NO_HANDLE == NO_HANDLE {
        return if low == NO_HANDLE {
            Some((None, length))
        } else {
            None
        };
    }
    match unpack_transfer(low) {
        Some(transfer) => Some((Some(transfer), length)),
        None => None,
    }
}

/// How the kernel describes a delivered message: the handle of the
/// received capability, flags ([`CLOSED`], [`TRUNCATED`]) and the number
/// of data bytes now in the receiver's message buffer.
pub const fn pack_received(cap: Option<CapId>, flags: u16, length: usize) -> u64 {
    let low = match cap {
        Some(cap) => cap.to_raw(),
        None => NO_HANDLE,
    };
    low | (flags as u64) << 32 | (length as u64) << 48
}

/// The parts of a delivered message's description.
pub const fn unpack_received(raw: u64) -> (Option<CapId>, u16, usize) {
    let cap = match raw & NO_HANDLE {
        NO_HANDLE => None,
        handle => CapId::from_raw(handle),
    };
    (cap, (raw >> 32) as u16, (raw >> 48) as usize)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn message_descriptions_round_trip() {
        let cap = CapId {
            index: 7,
            generation: 2,
        };
        let transfer = Some((cap, Rights::SEND | Rights::GRANT));
        let raw = pack_message(transfer, 4096).unwrap();
        assert_eq!(unpack_message(raw), Some((transfer, 4096)));
        let raw = pack_message(None, 12).unwrap();
        assert_eq!(unpack_message(raw), Some((None, 12)));
        assert_eq!(unpack_message(NO_CAP), Some((None, 0)));
        assert_eq!(pack_message(None, MESSAGE_DATA_MAX + 1), None);
        assert_eq!(unpack_message(u64::MAX - 1), None);
        let received = pack_received(Some(cap), CLOSED, 99);
        assert_eq!(unpack_received(received), (Some(cap), CLOSED, 99));
        assert_eq!(unpack_received(pack_received(None, 0, 0)), (None, 0, 0));
    }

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

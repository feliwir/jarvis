//! The system-call interface.
//!
//! A call passes its number and up to six arguments in registers and gets
//! back a status and up to six values. Which registers is up to each
//! architecture; the meaning of the numbers is defined here.

use crate::{CapId, Rights};

/// Write bytes to the kernel debug console.
/// Arguments: console capability ([`Rights::WRITE`]), pointer, length.
pub const DEBUG_WRITE: u64 = 0;
/// Let another task run.
pub const YIELD: u64 = 1;
/// End the calling task. Argument: exit code. Does not return.
pub const EXIT: u64 = 2;
/// Send a message and wait until a receiver has taken it.
/// Arguments: endpoint capability ([`Rights::SEND`]), four message words,
/// capability to pass along ([`pack_transfer`], or [`NO_CAP`]).
pub const SEND: u64 = 3;
/// Wait for a message. Argument: endpoint capability ([`Rights::RECV`]).
/// Values: sender's badge, four message words, received capability or
/// [`NO_CAP`].
pub const RECV: u64 = 4;

/// Longest buffer [`DEBUG_WRITE`] accepts.
pub const DEBUG_WRITE_MAX: usize = 256;
pub const MESSAGE_WORDS: usize = 4;
/// Register value meaning "no capability".
pub const NO_CAP: u64 = u64::MAX;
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
    /// A pointer argument is not readable memory of the caller.
    BadAddress = 5,
    InvalidArgument = 6,
    /// The receiver had no free slot for the capability sent to it. The
    /// message itself was delivered.
    CapSpaceFull = 7,
}

impl SysError {
    /// Interprets a status register.
    pub const fn check(status: u64) -> Result<(), SysError> {
        Err(match status {
            OK => return Ok(()),
            1 => Self::InvalidSyscall,
            2 => Self::InvalidCap,
            3 => Self::Denied,
            4 => Self::WrongKind,
            5 => Self::BadAddress,
            7 => Self::CapSpaceFull,
            _ => Self::InvalidArgument,
        })
    }
}

/// Encodes "pass on `cap`, reduced to `rights`" for [`SEND`].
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
        for error in [
            SysError::InvalidSyscall,
            SysError::InvalidCap,
            SysError::Denied,
            SysError::WrongKind,
            SysError::BadAddress,
            SysError::InvalidArgument,
            SysError::CapSpaceFull,
        ] {
            assert_eq!(SysError::check(error as u64), Err(error));
        }
    }
}

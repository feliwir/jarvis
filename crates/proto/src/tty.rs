//! The terminal server's protocol.
//!
//! A client connects with a connect capability (the server's endpoint,
//! unbadged, with send rights only), passing a memory object of
//! [`AREA_PAGES`] pages that both map. The reply carries a session
//! capability. Data travels through the area from [`DATA`] on.
//!
//! Reading never waits in the server. When there is nothing to read, the
//! client sleeps on the futex word at [`INPUT_COUNTER`], which the server
//! increments and wakes whenever input becomes ready.

pub const AREA_PAGES: u64 = 1;
/// Offset of a `u32` the server increments when input is ready.
pub const INPUT_COUNTER: usize = 0;
/// Offset where data starts.
pub const DATA: usize = 64;
/// Most bytes one read or write moves.
pub const DATA_MAX: usize = 4096 - DATA;

// ---- operations ----

/// Passes the area (read and write). Reply capability: the session.
pub const CONNECT: u64 = 1;
/// `[length]`, bytes at [`DATA`] → `[bytes written]`.
pub const WRITE: u64 = 2;
/// `[most bytes]` → `[bytes read, 1 at end of input]`, bytes at [`DATA`].
/// Returns 0 bytes, not at the end, when nothing is ready.
pub const READ: u64 = 3;
/// `[canonical, echo]`, each 0 or 1.
pub const SET_MODE: u64 = 4;
/// → `[canonical, echo]`.
pub const GET_MODE: u64 = 5;
pub const DISCONNECT: u64 = 6;

pub const OK: u64 = 0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u64)]
pub enum Error {
    BadRequest = 1,
    NoSession = 2,
    NoSpace = 3,
}

impl Error {
    pub fn check(status: u64) -> Result<(), Error> {
        match status {
            OK => Ok(()),
            2 => Err(Self::NoSession),
            3 => Err(Self::NoSpace),
            _ => Err(Self::BadRequest),
        }
    }
}

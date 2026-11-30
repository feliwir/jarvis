//! The file system server's protocol.
//!
//! **Sessions.** A client starts with a *connect capability*, an endpoint
//! capability whose badge names a directory, and calls [`CONNECT`] on it,
//! passing a memory object of [`AREA_PAGES`] pages that both sides map.
//! The reply carries a *session capability*: the same endpoint, badged for
//! this session. Every other request is a call on that.
//!
//! **Namespaces.** A session sees only the directory its connect
//! capability named and what is below it; paths may not contain `..`.
//! [`SHARE`] makes a connect capability for a subdirectory, to hand to
//! another process.
//!
//! **Calls.** The first word of a call is the operation, the next three
//! its arguments. Paths and file contents travel through the shared area:
//! a path starts at its beginning; [`RENAME`] puts the second path right
//! after the first. The reply's first word is [`OK`] or an error, the next
//! three are results.

/// Size of the area shared by client and server, in pages.
pub const AREA_PAGES: u64 = 4;
pub const AREA_SIZE: usize = AREA_PAGES as usize * 4096;
/// Longest path, in bytes.
pub const PATH_MAX: usize = 4096;

/// Set in the badge of a connect capability; the rest names the directory.
pub const CONNECT_BADGE: u64 = 1 << 63;

// ---- operations ----

/// On a connect capability. Passes the shared area (read and write). Reply
/// capability: the session.
pub const CONNECT: u64 = 1;
/// `[path length, flags]` → `[handle]`.
pub const OPEN: u64 = 2;
/// `[handle]`.
pub const CLOSE: u64 = 3;
/// `[handle, offset, length]` → `[bytes read]`, placed at the start of the
/// area. 0 at the end of the file.
pub const READ: u64 = 4;
/// `[handle, offset, length]`, data at the start of the area → `[bytes
/// written]`.
pub const WRITE: u64 = 5;
/// `[handle]` → `[kind, size]`. A directory's size is its entry count.
pub const STAT: u64 = 6;
/// `[handle, index]` → `[1 if found, kind, name length]`, name at the start
/// of the area.
pub const READ_DIR: u64 = 7;
/// `[path length]`.
pub const MKDIR: u64 = 8;
/// `[path length]`. Removes a file or an empty directory.
pub const UNLINK: u64 = 9;
/// `[first path length, second path length]`.
pub const RENAME: u64 = 10;
/// `[handle, size]`.
pub const TRUNCATE: u64 = 11;
/// `[path length]`. Reply capability: a connect capability for that
/// directory.
pub const SHARE: u64 = 12;
/// Ends the session; its open handles are closed.
pub const DISCONNECT: u64 = 13;

// ---- open flags ----

pub const CREATE: u64 = 1;
pub const EXCLUSIVE: u64 = 2;
pub const TRUNCATE_ON_OPEN: u64 = 4;
pub const DIRECTORY: u64 = 8;

// ---- kinds ----

pub const FILE: u64 = 0;
pub const DIR: u64 = 1;

// ---- results ----

pub const OK: u64 = 0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u64)]
pub enum Error {
    NotFound = 1,
    Exists = 2,
    NotDirectory = 3,
    IsDirectory = 4,
    NotEmpty = 5,
    InvalidPath = 6,
    TooLarge = 7,
    Busy = 8,
    /// The handle is not open in this session.
    BadHandle = 9,
    /// Unknown operation, or arguments that do not fit the area.
    BadRequest = 10,
    /// The capability names no session or directory, or the shared area
    /// is unusable.
    NoSession = 11,
    /// The server is out of memory or room for sessions.
    NoSpace = 12,
}

impl Error {
    const ALL: [Self; 12] = [
        Self::NotFound,
        Self::Exists,
        Self::NotDirectory,
        Self::IsDirectory,
        Self::NotEmpty,
        Self::InvalidPath,
        Self::TooLarge,
        Self::Busy,
        Self::BadHandle,
        Self::BadRequest,
        Self::NoSession,
        Self::NoSpace,
    ];

    /// Interprets a reply's status word.
    pub fn check(status: u64) -> Result<(), Error> {
        if status == OK {
            return Ok(());
        }
        Err(Self::ALL
            .into_iter()
            .find(|error| *error as u64 == status)
            .unwrap_or(Self::BadRequest))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_words_round_trip() {
        assert_eq!(Error::check(OK), Ok(()));
        for error in Error::ALL {
            assert_eq!(Error::check(error as u64), Err(error));
        }
        assert_eq!(Error::check(999), Err(Error::BadRequest));
    }
}

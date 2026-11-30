//! The process manager's protocol.
//!
//! The process manager starts and tracks Unix processes. Each one gets a
//! capability to it badged with its process id, which it cannot pass on;
//! that badge is how the manager knows who is asking, and its release
//! tells the manager the process is gone.
//!
//! **Starting a process** takes several calls from the parent:
//! [`SPAWN_BEGIN`], then the start block in pieces ([`SPAWN_BLOCK`]),
//! then each file the child inherits ([`SPAWN_FILE`], one capability per
//! call), then [`SPAWN_START`] with the program file. The manager reads
//! the program, starts it, and hands it its own capability to the manager.
//!
//! **A new process** fetches what its parent prepared: the start block
//! ([`STARTUP_BLOCK`]), then its files ([`STARTUP_FILE`]), then says
//! [`STARTUP_DONE`] so the manager lets go of its copies.
//!
//! Replies: first word [`OK`](crate::file::OK) or an [`Error`], then
//! results.

// ---- starting a process ----

/// `[]`. Forgets any start under way from this caller.
pub const SPAWN_BEGIN: u64 = 1;
/// Data: the next piece of the start block.
pub const SPAWN_BLOCK: u64 = 2;
/// `[slot, rights]`, capability: a file the child gets in that slot (a
/// file descriptor number, or one of the `SLOT_` values), passed on with
/// those rights (the bits of `Rights`; 0 for send and grant, as files
/// have).
pub const SPAWN_FILE: u64 = 3;
/// `[flags, memory]` ([`REPLACE`]; memory in pages, 0 for the default),
/// capability: the program file (read access) → `[process id]`.
pub const SPAWN_START: u64 = 4;
/// `[exit code]` → `[process id]`: a child that has already exited with
/// that code. Stands in for a child whose start failed before it could
/// run, so the parent can wait for it as for any other.
pub const SPAWN_EXITED: u64 = 5;
/// [`SPAWN_START`] flag: the new program replaces the caller, keeping its
/// process id; the caller ends once the new program runs (`exec`).
pub const REPLACE: u64 = 1;

// ---- a new process starting ----

/// `[offset]` → `[total size]`, data: the start block from `offset`.
pub const STARTUP_BLOCK: u64 = 10;
/// `[index]` → `[slot]`, capability: the `index`-th file. Fails with
/// [`Error::NotFound`] past the last.
pub const STARTUP_FILE: u64 = 11;
/// `[]`. The manager deletes its copies of the files.
pub const STARTUP_DONE: u64 = 12;

// ---- process control ----

/// `[process id or -1 for any child, flags]` ([`NO_HANG`]) → `[process
/// id, how, value]`: how is [`EXITED`] with the exit code or [`SIGNALED`]
/// with the signal. With [`NO_HANG`] and no child ended yet, the id is 0.
pub const WAIT: u64 = 20;
pub const NO_HANG: u64 = 1;
pub const EXITED: u64 = 0;
pub const SIGNALED: u64 = 1;
/// `[process id, signal]`; a negative id names a process group. Signal 0
/// only checks that the target exists. Any other signal ends the target.
pub const KILL: u64 = 21;
/// `[pages]`: more memory for the caller, which ran out. The manager gives
/// it from its own, up to a limit per process. Fails with
/// [`Error::NoSpace`] beyond that.
pub const GROW: u64 = 26;
/// → `[parent's process id]`.
pub const PARENT: u64 = 22;
/// `[index]` → `[next index]`, data: [`ProcessEntry`] records from that
/// index on. No data means no more processes.
pub const LIST: u64 = 27;
/// `[process id or 0 for the caller, group or 0 for its own id]`.
pub const SET_GROUP: u64 = 23;
/// `[process id or 0 for the caller]` → `[group]`.
pub const GROUP: u64 = 24;
/// → `[new session and group id]`.
pub const NEW_SESSION: u64 = 25;

/// Set in the argument a process's entry point receives when the manager
/// started it; the rest is its process id. The first capability handle is
/// its capability to the manager.
pub const STARTED: u64 = 1 << 62;

// ---- slots ----

/// Slots at or above this are not file descriptors.
pub const SLOT_SPECIAL: u64 = 1 << 32;
/// The root directory.
pub const SLOT_ROOT: u64 = SLOT_SPECIAL;
/// The pipe server's factory.
pub const SLOT_PIPES: u64 = SLOT_SPECIAL + 1;
/// The assistant (the AI daemon), for asking it.
pub const SLOT_ASSISTANT: u64 = SLOT_SPECIAL + 2;
/// The kernel's audit stream (observe right). Not inherited.
pub const SLOT_AUDIT: u64 = SLOT_SPECIAL + 3;
/// An endpoint to serve requests on, for servers started as Unix
/// programs. Not inherited.
pub const SLOT_SERVE: u64 = SLOT_SPECIAL + 4;

/// Whether a process passes a slot on to the processes it starts.
pub fn inherited(slot: u64) -> bool {
    slot < SLOT_SPECIAL || matches!(slot, SLOT_ROOT | SLOT_PIPES | SLOT_ASSISTANT)
}

/// Largest start block.
pub const BLOCK_MAX: usize = 256 * 1024;
/// Most files a process starts with.
pub const FILES_MAX: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u64)]
pub enum Error {
    BadRequest = 1,
    /// No such process, or nothing more to fetch.
    NotFound = 2,
    /// The block or the file list is too large, or memory ran out.
    NoSpace = 3,
    /// The program could not be read or is not a program.
    BadProgram = 4,
    /// Waiting for children when there are none.
    NoChildren = 5,
    /// Not allowed to act on that process.
    NotPermitted = 6,
}

impl Error {
    const ALL: [Self; 6] = [
        Self::BadRequest,
        Self::NotFound,
        Self::NoSpace,
        Self::BadProgram,
        Self::NoChildren,
        Self::NotPermitted,
    ];

    pub fn check(status: u64) -> Result<(), Self> {
        if status == crate::file::OK {
            return Ok(());
        }
        Err(Self::ALL
            .into_iter()
            .find(|error| *error as u64 == status)
            .unwrap_or(Self::BadRequest))
    }
}

/// One process in a [`LIST`] answer: a fixed header, then the name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProcessEntry {
    pub pid: u64,
    pub parent: u64,
    /// Ended but not yet waited for.
    pub ended: bool,
    pub name_len: u8,
}

impl ProcessEntry {
    pub const SIZE: usize = 18;

    pub fn to_bytes(self) -> [u8; Self::SIZE] {
        let mut bytes = [0; Self::SIZE];
        bytes[..8].copy_from_slice(&self.pid.to_le_bytes());
        bytes[8..16].copy_from_slice(&self.parent.to_le_bytes());
        bytes[16] = self.ended as u8;
        bytes[17] = self.name_len;
        bytes
    }

    /// Splits the first entry off `data`: header, name, rest.
    pub fn parse(data: &[u8]) -> Option<(Self, &[u8], &[u8])> {
        let header = data.get(..Self::SIZE)?;
        let entry = Self {
            pid: u64::from_le_bytes(header[..8].try_into().ok()?),
            parent: u64::from_le_bytes(header[8..16].try_into().ok()?),
            ended: header[16] != 0,
            name_len: header[17],
        };
        let rest = &data[Self::SIZE..];
        let len = entry.name_len as usize;
        Some((entry, rest.get(..len)?, &rest[len..]))
    }
}

/// The start block: arguments, environment and working directory, as the
/// parent sends them and the child reads them.
///
/// Layout: argument count and environment count (`u32`, little endian),
/// then that many NUL-terminated arguments, that many NUL-terminated
/// environment entries, and the NUL-terminated working directory.
pub struct Block<'a> {
    pub args: u32,
    pub env: u32,
    strings: &'a [u8],
}

/// Size of the start block's header.
pub const BLOCK_HEADER: usize = 8;

impl<'a> Block<'a> {
    pub const HEADER: usize = BLOCK_HEADER;

    /// Writes the header for `args` arguments and `env` entries.
    pub fn header(args: u32, env: u32) -> [u8; BLOCK_HEADER] {
        let mut header = [0; Self::HEADER];
        header[..4].copy_from_slice(&args.to_le_bytes());
        header[4..].copy_from_slice(&env.to_le_bytes());
        header
    }

    pub fn parse(bytes: &'a [u8]) -> Option<Self> {
        let header = bytes.get(..Self::HEADER)?;
        let args = u32::from_le_bytes(header[..4].try_into().ok()?);
        let env = u32::from_le_bytes(header[4..].try_into().ok()?);
        let block = Self {
            args,
            env,
            strings: &bytes[Self::HEADER..],
        };
        // All strings, including the directory, must be there.
        let needed = args as usize + env as usize + 1;
        (block.strings().count() >= needed).then_some(block)
    }

    /// Every string, without its NUL.
    pub fn strings(&self) -> impl Iterator<Item = &'a [u8]> {
        let mut rest = self.strings;
        core::iter::from_fn(move || {
            let nul = rest.iter().position(|&b| b == 0)?;
            let string = &rest[..nul];
            rest = &rest[nul + 1..];
            Some(string)
        })
    }

    pub fn arguments(&self) -> impl Iterator<Item = &'a [u8]> {
        self.strings().take(self.args as usize)
    }

    pub fn environment(&self) -> impl Iterator<Item = &'a [u8]> {
        self.strings()
            .skip(self.args as usize)
            .take(self.env as usize)
    }

    pub fn directory(&self) -> &'a [u8] {
        self.strings()
            .nth(self.args as usize + self.env as usize)
            .unwrap_or(b"/")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_parse() {
        let mut bytes = [0u8; 64];
        bytes[..8].copy_from_slice(&Block::header(2, 1));
        let strings = b"ls\0-l\0HOME=/home\0/tmp\0";
        bytes[8..8 + strings.len()].copy_from_slice(strings);
        let block = Block::parse(&bytes[..8 + strings.len()]).unwrap();
        let mut args = block.arguments();
        assert_eq!(args.next(), Some(&b"ls"[..]));
        assert_eq!(args.next(), Some(&b"-l"[..]));
        assert_eq!(args.next(), None);
        assert_eq!(block.environment().next(), Some(&b"HOME=/home"[..]));
        assert_eq!(block.directory(), b"/tmp");
        // Missing the directory.
        assert!(Block::parse(&bytes[..8 + strings.len() - 5]).is_none());
        assert_eq!(Error::check(5), Err(Error::NoChildren));
    }
}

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
/// `[flags, memory]` ([`REPLACE`], [`NO_CODE`]; memory in pages, 0 for
/// the default), data: the program's absolute path if known (the dynamic
/// linker of a dynamically linked program reads the program from there),
/// capability: the program file (read access) → `[process id]`.
pub const SPAWN_START: u64 = 4;
/// `[exit code]` → `[process id]`: a child that has already exited with
/// that code. Stands in for a child whose start failed before it could
/// run, so the parent can wait for it as for any other.
pub const SPAWN_EXITED: u64 = 5;
/// Data: an [`Ids`] record. The child starts with these ids instead of
/// the parent's; the parent must be allowed to change to them
/// ([`Ids::may_become`]). For a child's branch after `fork` that changed
/// its ids before `exec`.
pub const SPAWN_IDS: u64 = 6;
/// [`SPAWN_START`] flag: the new program replaces the caller, keeping its
/// process id; the caller ends once the new program runs (`exec`).
pub const REPLACE: u64 = 1;
/// [`SPAWN_START`] flag: the new program may not make memory executable,
/// so it cannot load libraries or compile code. Without the flag it may
/// if the caller may: programs started by the manager inherit it.
pub const NO_CODE: u64 = 2;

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
/// → data: the caller's [`Ids`].
pub const IDS: u64 = 28;
/// Data: an [`Ids`] record. Changes the caller's ids, if it may
/// ([`Ids::may_become`]). Only the record changes: what the process may
/// do with files is in its directory capabilities, which it changes
/// itself (`jarvis_proto::file::AS_USER`).
pub const SET_IDS: u64 = 29;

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

/// The network server (see `crate::net`).
pub const SLOT_NET: u64 = SLOT_SPECIAL + 5;

/// The screen: the framebuffer's device memory, for the display server.
/// Not inherited. Its geometry comes in the environment
/// (`JARVIS_FRAMEBUFFER`: width, height, pitch, bits per pixel).
pub const SLOT_FRAMEBUFFER: u64 = SLOT_SPECIAL + 7;

/// The screen's driver (see `crate::gpu`), for the display server, where
/// there is one: then it is used rather than the framebuffer. Not
/// inherited.
pub const SLOT_GPU: u64 = SLOT_SPECIAL + 8;

/// The host's Vulkan (the render capability of `crate::gpu`), on
/// machines whose GPU driver has it: programs open contexts on it.
pub const SLOT_RENDER: u64 = SLOT_SPECIAL + 9;

/// The local socket server: Unix domain sockets (see `crate::local`).
pub const SLOT_LOCAL: u64 = SLOT_SPECIAL + 6;

/// Whether a process passes a slot on to the processes it starts.
pub fn inherited(slot: u64) -> bool {
    slot < SLOT_SPECIAL
        || matches!(
            slot,
            SLOT_ROOT | SLOT_PIPES | SLOT_ASSISTANT | SLOT_NET | SLOT_LOCAL | SLOT_RENDER
        )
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

/// The user and group ids of a process, as Unix keeps them: real (who
/// started it), effective (whose rights it uses), saved (an effective id
/// it may return to), and the further groups.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ids {
    /// Real, effective, saved.
    pub uid: [u32; 3],
    pub gid: [u32; 3],
    groups: [u32; Ids::GROUPS_MAX],
    group_count: usize,
}

pub const REAL: usize = 0;
pub const EFFECTIVE: usize = 1;
pub const SAVED: usize = 2;

impl Ids {
    pub const GROUPS_MAX: usize = crate::file::Credentials::GROUPS_MAX;
    /// Largest record.
    pub const SIZE: usize = 28 + 4 * Self::GROUPS_MAX;
    pub const ROOT: Self = Self {
        uid: [0; 3],
        gid: [0; 3],
        groups: [0; Self::GROUPS_MAX],
        group_count: 0,
    };

    pub fn groups(&self) -> &[u32] {
        &self.groups[..self.group_count]
    }

    /// Replaces the further groups; only the first
    /// [`GROUPS_MAX`](Self::GROUPS_MAX) count.
    pub fn set_groups(&mut self, groups: &[u32]) {
        self.group_count = groups.len().min(Self::GROUPS_MAX);
        self.groups = [0; Self::GROUPS_MAX];
        self.groups[..self.group_count].copy_from_slice(&groups[..self.group_count]);
    }

    /// Who the process acts as towards files.
    pub fn effective(&self) -> crate::file::Credentials {
        crate::file::Credentials::new(self.uid[EFFECTIVE], self.gid[EFFECTIVE], self.groups())
    }

    /// Whether a process with these ids may change them to `new`, as
    /// `setresuid`, `setresgid` and `setgroups` allow: with effective user
    /// id 0 to anything; otherwise each user id only to one of its current
    /// three, each group id likewise, and the further groups not at all.
    /// Any chain of such changes ends at ids this allows in one step.
    pub fn may_become(&self, new: &Self) -> bool {
        self.uid[EFFECTIVE] == 0
            || (new.uid.iter().all(|id| self.uid.contains(id))
                && new.gid.iter().all(|id| self.gid.contains(id))
                && new.groups() == self.groups())
    }

    /// The ids after starting a program: the saved ids become the
    /// effective ones.
    pub fn after_exec(mut self) -> Self {
        self.uid[SAVED] = self.uid[EFFECTIVE];
        self.gid[SAVED] = self.gid[EFFECTIVE];
        self
    }

    /// Whether a process with these ids may send a signal to one with
    /// `target`'s: as root, or with a real or effective user id that is
    /// the target's real or saved one.
    pub fn may_signal(&self, target: &Self) -> bool {
        self.uid[EFFECTIVE] == 0
            || [self.uid[REAL], self.uid[EFFECTIVE]]
                .iter()
                .any(|id| *id == target.uid[REAL] || *id == target.uid[SAVED])
    }

    /// Writes the record into `out` (at least [`SIZE`](Self::SIZE)
    /// bytes): the three user ids, the three group ids, the count of
    /// further groups and the groups, each a little-endian `u32`. Returns
    /// its length.
    pub fn write(&self, out: &mut [u8]) -> usize {
        let count = [self.group_count as u32];
        let words = self
            .uid
            .iter()
            .chain(&self.gid)
            .chain(&count)
            .chain(self.groups());
        let mut length = 0;
        for word in words {
            out[length..length + 4].copy_from_slice(&word.to_le_bytes());
            length += 4;
        }
        length
    }

    pub fn parse(data: &[u8]) -> Option<Self> {
        let word = |index: usize| {
            data.get(index * 4..index * 4 + 4)
                .map(|bytes| u32::from_le_bytes(bytes.try_into().unwrap()))
        };
        let count = word(6)? as usize;
        if count > Self::GROUPS_MAX || data.len() != 28 + 4 * count {
            return None;
        }
        let mut ids = Self {
            uid: [word(0)?, word(1)?, word(2)?],
            gid: [word(3)?, word(4)?, word(5)?],
            groups: [0; Self::GROUPS_MAX],
            group_count: count,
        };
        for (index, group) in ids.groups[..count].iter_mut().enumerate() {
            *group = word(7 + index)?;
        }
        Some(ids)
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
    /// Effective user id.
    pub uid: u32,
}

impl ProcessEntry {
    pub const SIZE: usize = 22;

    pub fn to_bytes(self) -> [u8; Self::SIZE] {
        let mut bytes = [0; Self::SIZE];
        bytes[..8].copy_from_slice(&self.pid.to_le_bytes());
        bytes[8..16].copy_from_slice(&self.parent.to_le_bytes());
        bytes[16] = self.ended as u8;
        bytes[17] = self.name_len;
        bytes[18..22].copy_from_slice(&self.uid.to_le_bytes());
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
            uid: u32::from_le_bytes(header[18..22].try_into().ok()?),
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

    fn user(uid: [u32; 3], gid: [u32; 3], groups: &[u32]) -> Ids {
        let mut ids = Ids::ROOT;
        ids.uid = uid;
        ids.gid = gid;
        ids.set_groups(groups);
        ids
    }

    #[test]
    fn ids_round_trip() {
        let ids = user([1000, 1001, 1002], [100, 101, 102], &[7, 8]);
        let mut bytes = [0; Ids::SIZE];
        let length = ids.write(&mut bytes);
        assert_eq!(length, 36);
        assert_eq!(Ids::parse(&bytes[..length]), Some(ids));
        assert_eq!(Ids::parse(&bytes[..length - 1]), None);
        let full = user([0; 3], [0; 3], &[1; 20]);
        assert_eq!(full.groups().len(), Ids::GROUPS_MAX);
        assert_eq!(full.write(&mut bytes), Ids::SIZE);
        assert_eq!(Ids::parse(&bytes), Some(full));
    }

    #[test]
    fn ids_change_as_posix_allows() {
        let root = Ids::ROOT;
        let alice = user([1000; 3], [1000; 3], &[]);
        let bob = user([1001; 3], [1001; 3], &[]);
        // Root becomes anyone; others nobody else.
        assert!(root.may_become(&alice));
        assert!(!alice.may_become(&bob));
        assert!(!alice.may_become(&root));
        // Root with an effective id of a user: it may return, as the real
        // and saved ids are still root.
        let mut lent = Ids::ROOT;
        lent.uid[EFFECTIVE] = 1000;
        assert!(lent.may_become(&Ids::ROOT));
        assert!(!lent.may_become(&bob));
        // Only root changes the further groups.
        assert!(!alice.may_become(&user([1000; 3], [1000; 3], &[0])));
        // Signals: root to anyone, users to their own.
        assert!(root.may_signal(&alice));
        assert!(alice.may_signal(&alice));
        assert!(!alice.may_signal(&bob));
        assert!(!alice.may_signal(&root));
        assert_eq!(lent.after_exec().uid, [0, 1000, 1000]);
    }
}

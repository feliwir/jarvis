//! The file protocol, spoken by every server that hands out files: the
//! file system, the terminal and pipes.
//!
//! **Files are capabilities.** An open file is an endpoint capability
//! badged by the server for that one open file. Whoever holds a copy can
//! use it; copies share the file position and flags, like a Unix file
//! descriptor shared after `fork`. Passing a file to another process means
//! passing the capability. There is no close request: when the last copy
//! is deleted, or its holders exit, the kernel tells the server (the
//! endpoint watches badges) and the server forgets the file.
//!
//! **Calls.** The first word of a call is an operation, the next three are
//! its arguments. Paths and file contents travel as message data. The
//! reply's first word is [`OK`] or an [`Error`], the next three are
//! results, and data comes back as message data.
//!
//! **Mount points.** A directory can stand for a directory of another
//! server. An operation whose path crosses one fails with
//! [`Error::Mounted`]; the reply carries the mounted directory as its
//! capability, the rest of the path as its data and an id of the mount
//! point as its second word. The caller repeats the operation there.
//!
//! **Large reads and writes.** A message carries at most [`IO_MAX`] bytes.
//! For more, a client asks for a buffer shared with the server ([`SHARE`])
//! and then reads and writes through it ([`READ_SHARED`],
//! [`WRITE_SHARED`]), a buffer's worth per call. The server owns the
//! buffer, so a client cannot pull it away while the server copies; the
//! server takes it back when the file is closed. Servers have a few
//! buffers each and may have none left, or no support for them: the
//! client then uses [`READ`] and [`WRITE`].
//!
//! **Users.** Every open file and directory carries the credentials of a
//! user ([`Credentials`]): the user id, the group id and further groups.
//! The server checks them as Unix does: read and write bits when a file is
//! opened, search permission on each directory of a path, write and search
//! permission on the directory where something is made, removed or renamed
//! (and the sticky bit), owner or root for changing permission bits and
//! times, root for changing the owner. Whatever is opened through a
//! directory has the directory's credentials, so a process acts as the
//! user its directories say. A directory held as root can be opened again
//! as any user ([`AS_USER`]); nobody else can change credentials.
//!
//! **Directories.** An open directory can open files below it ([`OPEN`])
//! and change entries below it. Paths are relative to that directory and
//! may not contain `..`, so a process given a directory cannot reach
//! anything outside it. The C library resolves `..` itself before asking.

/// Longest path, in bytes.
pub const PATH_MAX: usize = 1024;
/// Largest data a single read or write moves; a message's data limit.
pub const IO_MAX: usize = 4096;

// ---- operations on every file ----

/// `[max length]` → `[bytes]`, data. 0 bytes means end of file (or of
/// input). Blocks until data is there, unless the file is non-blocking
/// ([`NONBLOCK`]); then fails with [`Error::WouldBlock`].
pub const READ: u64 = 1;
/// Data → `[bytes written]`. Writes everything unless the call fails.
/// With [`APPEND`], writes at the end.
pub const WRITE: u64 = 2;
/// `[offset, whence]` → `[new position]`. Whence: [`SEEK_SET`],
/// [`SEEK_CUR`], [`SEEK_END`]. Fails with [`Error::NotSeekable`] on pipes
/// and terminals.
pub const SEEK: u64 = 3;
/// → data: a [`Stat`].
pub const STAT: u64 = 4;
/// `[size]`. Regular files only.
pub const TRUNCATE: u64 = 5;
/// → `[status flags]`: [`APPEND`] and [`NONBLOCK`], plus the access mode
/// ([`READ_ACCESS`], [`WRITE_ACCESS`]).
pub const GET_FLAGS: u64 = 6;
/// `[status flags]`: only [`APPEND`] and [`NONBLOCK`] change.
pub const SET_FLAGS: u64 = 7;
/// `[mode]`: permission bits.
pub const CHMOD: u64 = 8;
/// `[modification time, seconds]`.
pub const SET_TIME: u64 = 9;
/// → `[share id, bytes]`, and a memory capability (read and write) of that
/// size: a buffer for [`READ_SHARED`] and [`WRITE_SHARED`] on this file.
/// Fails with [`Error::NoSpace`] when the server has none to spare, and
/// with [`Error::BadRequest`] where large transfers are not supported.
pub const SHARE: u64 = 10;
/// `[share id, max length]` → `[bytes]`: like [`READ`], but the data is put
/// at the start of the shared buffer. At most the buffer's size.
pub const READ_SHARED: u64 = 11;
/// `[share id, length]` → `[bytes written]`: like [`WRITE`], with the data
/// taken from the start of the shared buffer.
pub const WRITE_SHARED: u64 = 12;
/// Size of a shared buffer.
pub const SHARE_SIZE: usize = 256 * 1024;
/// `[user id, group id]`: changes the file's owner; `u32::MAX` leaves one
/// as it is. Root only, except that the owner may give the file to a group
/// it is in.
pub const CHOWN: u64 = 13;
/// `[events]` ([`READABLE`], [`WRITABLE`], [`HANGUP`]), capability: a
/// notification (send right) → `[events ready now]`. If none of `events`
/// is ready, the server keeps the notification and signals it once when
/// one becomes ready, then lets go of it (one shot; ask again to keep
/// watching). This is what `poll` and `epoll` are made of. A file whose
/// server does not know it (`NotSupported`) is always ready.
pub const WATCH: u64 = 14;

/// `[kind | owner << 8, start, length]` → `[]`: takes or gives back an
/// advisory lock on bytes `start` to `start + length` of the file (to its
/// end and past it for a length of 0), as `fcntl`'s `F_SETLK`. `kind` is
/// [`UNLOCK`], [`READ_LOCK`] or [`WRITE_LOCK`]; `owner` is the process
/// (POSIX locks are a process's). Fails with [`Error::WouldBlock`] if
/// another owner's lock is in the way: a read lock shares with other read
/// locks, a write lock with none. An owner's own locks in the range are
/// replaced. The locks taken through an open file go when it is closed:
/// a process that ends gives back all of its own.
pub const LOCK: u64 = 15;
/// `[kind | owner << 8, start, length]` → `[kind | holder << 8, start,
/// length]`: the first lock of another owner in the way of the lock
/// asked about (`fcntl`'s `F_GETLK`), or [`UNLOCK`] if there is none.
pub const TEST_LOCK: u64 = 16;

/// Kinds for [`LOCK`] and [`TEST_LOCK`].
pub const UNLOCK: u64 = 0;
pub const READ_LOCK: u64 = 1;
pub const WRITE_LOCK: u64 = 2;

/// Events for [`WATCH`]: a read would not wait, a write would not wait,
/// the other end is gone.
pub const READABLE: u64 = 1;
pub const WRITABLE: u64 = 2;
pub const HANGUP: u64 = 4;

// ---- operations on directories ----

/// `[index]` → `[next index]`, data: entries, each a [`DirEntry`] header
/// followed by the name. No data means no more entries.
pub const READ_DIR: u64 = 20;
/// `[flags, mode]`, data: path → `[]`, capability: the open file.
pub const OPEN: u64 = 21;
/// `[mode]`, data: path.
pub const MKDIR: u64 = 22;
/// `[1 to remove a directory, 0 for anything else]`, data: path.
pub const UNLINK: u64 = 23;
/// Data: old path, NUL, new path. Replaces a file at the new path.
pub const RENAME: u64 = 24;
/// Data: existing path, NUL, new path. A second name for a file.
pub const LINK: u64 = 25;
/// Data: path → data: a [`Stat`], without opening.
pub const STAT_PATH: u64 = 26;
/// Only on the root directory of the file system server: data: path of an
/// existing directory, capability: a directory of another server, which
/// then appears there.
pub const MOUNT: u64 = 27;
/// `[user id, group id]`, the further groups as data (`u32`s, at most
/// [`Credentials::GROUPS_MAX`]) → the same directory, as that user, as a
/// capability. Only for a directory held as root.
pub const AS_USER: u64 = 28;

// ---- operations on terminals ----

/// → `[mode bits]` ([`TTY_CANONICAL`], [`TTY_ECHO`]), `[rows]`,
/// `[columns]`. Only terminals answer it, so it also tells whether a file
/// is one.
pub const TTY_GET: u64 = 40;
/// `[mode bits]`.
pub const TTY_SET: u64 = 41;
/// `[process group]`: the group that Ctrl-C ends.
pub const TTY_SET_GROUP: u64 = 42;
/// → `[process group]` set with [`TTY_SET_GROUP`] (0 for none),
/// `[mode bits]`. Pseudo-terminals only.
pub const TTY_GET_GROUP: u64 = 43;
/// `[rows]`, `[columns]`: the window behind a pseudo-terminal changed
/// size. On either end.
pub const TTY_RESIZE: u64 = 44;

// ---- operations on pipes ----

/// On the pipe server's factory capability: → capability: the read end of
/// a new pipe.
pub const PIPE_CREATE: u64 = 60;
/// On a pipe's read end: → capability: a write end for the same pipe.
pub const PIPE_WRITER: u64 = 61;
/// On the pipe server's factory capability: → capability: the null
/// device, which reads as empty and takes any write.
pub const NULL_OPEN: u64 = 62;
/// On the pipe server's factory capability: → capability: a source of
/// random bytes.
pub const RANDOM_OPEN: u64 = 63;

// ---- operations on pseudo-terminals ----

/// On the pipe server's factory capability: → capability: the
/// controlling end of a new pseudo-terminal (what a terminal emulator
/// holds). Writing to it types; reading from it gives what the programs
/// wrote, and the echo.
pub const PTY_CREATE: u64 = 64;
/// On a controlling end: → capability: the terminal end, which programs
/// get as their terminal (a terminal like the console: line editing,
/// echo, [`TTY_GET`]).
pub const PTY_TERMINAL: u64 = 65;

// ---- open flags ----

pub const READ_ACCESS: u64 = 1 << 0;
pub const WRITE_ACCESS: u64 = 1 << 1;
/// Create a regular file if nothing is there.
pub const CREATE: u64 = 1 << 2;
/// With [`CREATE`]: fail if something is there.
pub const EXCLUSIVE: u64 = 1 << 3;
/// Cut a regular file to length 0.
pub const TRUNCATE_ON_OPEN: u64 = 1 << 4;
/// Fail unless it is a directory.
pub const DIRECTORY: u64 = 1 << 5;
/// Every write goes to the end.
pub const APPEND: u64 = 1 << 6;
/// Reads and writes fail with [`Error::WouldBlock`] instead of waiting.
pub const NONBLOCK: u64 = 1 << 7;
/// For a directory: nothing in it or below can be changed through it.
/// Files opened through it can only be read (and their metadata not
/// changed), directories opened through it are read-only too, and a mount
/// point below leads to a read-only view of the mounted directory.
pub const READ_ONLY: u64 = 1 << 8;

pub const SEEK_SET: u64 = 0;
pub const SEEK_CUR: u64 = 1;
pub const SEEK_END: u64 = 2;

pub const TTY_CANONICAL: u64 = 1 << 0;
pub const TTY_ECHO: u64 = 1 << 1;
/// Ctrl-C ends the terminal's foreground process group.
pub const TTY_SIGNALS: u64 = 1 << 2;

/// What a file is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum Kind {
    File = 1,
    Directory = 2,
    Pipe = 3,
    Terminal = 4,
    Socket = 5,
}

impl Kind {
    pub fn from_raw(raw: u32) -> Option<Self> {
        [
            Self::File,
            Self::Directory,
            Self::Pipe,
            Self::Terminal,
            Self::Socket,
        ]
        .into_iter()
        .find(|kind| *kind as u32 == raw)
    }
}

/// What [`STAT`] answers, as message data.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(C)]
pub struct Stat {
    /// A [`Kind`].
    pub kind: u32,
    /// Permission bits.
    pub mode: u32,
    pub size: u64,
    /// Identifies the file within its server.
    pub inode: u64,
    /// Names leading to the file.
    pub links: u64,
    /// Seconds since 1970.
    pub modified: u64,
    /// The owner, and the group.
    pub uid: u32,
    pub gid: u32,
}

impl Stat {
    pub const SIZE: usize = size_of::<Self>();

    pub fn to_bytes(self) -> [u8; Self::SIZE] {
        let mut bytes = [0; Self::SIZE];
        let fields = [
            self.kind as u64 | (self.mode as u64) << 32,
            self.size,
            self.inode,
            self.links,
            self.modified,
            self.uid as u64 | (self.gid as u64) << 32,
        ];
        for (chunk, field) in bytes.as_chunks_mut::<8>().0.iter_mut().zip(fields) {
            chunk.copy_from_slice(&field.to_le_bytes());
        }
        bytes
    }

    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        let bytes = bytes.get(..Self::SIZE)?;
        let field = |i: usize| u64::from_le_bytes(bytes[i * 8..i * 8 + 8].try_into().unwrap());
        Some(Self {
            kind: field(0) as u32,
            mode: (field(0) >> 32) as u32,
            size: field(1),
            inode: field(2),
            links: field(3),
            modified: field(4),
            uid: field(5) as u32,
            gid: (field(5) >> 32) as u32,
        })
    }
}

/// The header of one [`READ_DIR`] entry; the name follows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DirEntry {
    pub inode: u64,
    /// A [`Kind`].
    pub kind: u8,
    pub name_len: u8,
}

impl DirEntry {
    pub const SIZE: usize = 10;

    pub fn to_bytes(self) -> [u8; Self::SIZE] {
        let mut bytes = [0; Self::SIZE];
        bytes[..8].copy_from_slice(&self.inode.to_le_bytes());
        bytes[8] = self.kind;
        bytes[9] = self.name_len;
        bytes
    }

    /// Splits the first entry off `data`: header, name, rest.
    pub fn parse(data: &[u8]) -> Option<(Self, &[u8], &[u8])> {
        let header = data.get(..Self::SIZE)?;
        let entry = Self {
            inode: u64::from_le_bytes(header[..8].try_into().unwrap()),
            kind: header[8],
            name_len: header[9],
        };
        let rest = &data[Self::SIZE..];
        let len = entry.name_len as usize;
        Some((entry, rest.get(..len)?, &rest[len..]))
    }
}

/// Reply status of a successful call.
pub const OK: u64 = 0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u64)]
pub enum Error {
    /// Unknown operation, or arguments that make no sense.
    BadRequest = 1,
    NotFound = 2,
    Exists = 3,
    NotDirectory = 4,
    IsDirectory = 5,
    NotEmpty = 6,
    /// Empty, too long, or with `..`.
    InvalidPath = 7,
    TooLarge = 8,
    /// Would move a directory into itself, or remove the root.
    Busy = 9,
    /// The server is out of memory or room for more open files.
    NoSpace = 10,
    /// The file was not opened for this kind of access.
    NotPermitted = 11,
    /// The file is a pipe or terminal.
    NotSeekable = 12,
    /// The operation does not apply to this kind of file.
    NotSupported = 13,
    /// Non-blocking, and the call would have to wait.
    WouldBlock = 14,
    /// Writing to a pipe nobody can read any more.
    BrokenPipe = 15,
    /// Rename or link between different directories' servers.
    CrossDevice = 16,
    /// The path crosses a mount point; see the module documentation.
    Mounted = 17,
    /// The permission bits do not allow it for this user.
    AccessDenied = 18,
    /// Only the owner (or root) may do this.
    NotOwner = 19,
    // Sockets (see `crate::net`).
    ConnectionRefused = 20,
    ConnectionReset = 21,
    NotConnected = 22,
    AddressInUse = 23,
    TimedOut = 24,
    /// No route to the address, or the interface is not configured.
    Unreachable = 25,
    /// A non-blocking connect is under way.
    InProgress = 26,
    AlreadyConnected = 27,
}

impl Error {
    const ALL: [Self; 27] = [
        Self::BadRequest,
        Self::NotFound,
        Self::Exists,
        Self::NotDirectory,
        Self::IsDirectory,
        Self::NotEmpty,
        Self::InvalidPath,
        Self::TooLarge,
        Self::Busy,
        Self::NoSpace,
        Self::NotPermitted,
        Self::NotSeekable,
        Self::NotSupported,
        Self::WouldBlock,
        Self::BrokenPipe,
        Self::CrossDevice,
        Self::Mounted,
        Self::AccessDenied,
        Self::NotOwner,
        Self::ConnectionRefused,
        Self::ConnectionReset,
        Self::NotConnected,
        Self::AddressInUse,
        Self::TimedOut,
        Self::Unreachable,
        Self::InProgress,
        Self::AlreadyConnected,
    ];

    /// Interprets a reply's status word. Unknown codes read as
    /// [`BadRequest`](Self::BadRequest).
    pub fn check(status: u64) -> Result<(), Self> {
        if status == OK {
            return Ok(());
        }
        Err(Self::ALL
            .into_iter()
            .find(|error| *error as u64 == status)
            .unwrap_or(Self::BadRequest))
    }
}

/// Splits `old NUL new`, as [`RENAME`] and [`LINK`] carry them.
pub fn split_paths(data: &[u8]) -> Option<(&[u8], &[u8])> {
    let nul = data.iter().position(|&b| b == 0)?;
    Some((&data[..nul], &data[nul + 1..]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stat_round_trips() {
        let stat = Stat {
            kind: Kind::Directory as u32,
            mode: 0o755,
            size: 3,
            inode: 9,
            links: 2,
            modified: 1_700_000_000,
            uid: 1000,
            gid: 100,
        };
        assert_eq!(Stat::from_bytes(&stat.to_bytes()), Some(stat));
        assert_eq!(Stat::from_bytes(&[0; 8]), None);
    }

    #[test]
    fn dir_entries_parse() {
        let mut data = alloc_free_buffer();
        let header = DirEntry {
            inode: 5,
            kind: Kind::File as u8,
            name_len: 3,
        };
        data[..DirEntry::SIZE].copy_from_slice(&header.to_bytes());
        data[DirEntry::SIZE..DirEntry::SIZE + 3].copy_from_slice(b"abc");
        let (entry, name, rest) = DirEntry::parse(&data[..DirEntry::SIZE + 4]).unwrap();
        assert_eq!((entry, name, rest.len()), (header, &b"abc"[..], 1));
        assert!(DirEntry::parse(&data[..DirEntry::SIZE + 2]).is_none());
    }

    fn alloc_free_buffer() -> [u8; 32] {
        [0; 32]
    }

    #[test]
    fn errors_and_paths() {
        assert_eq!(Error::check(OK), Ok(()));
        assert_eq!(Error::check(15), Err(Error::BrokenPipe));
        assert_eq!(Error::check(999), Err(Error::BadRequest));
        assert_eq!(split_paths(b"a/b\0c"), Some((&b"a/b"[..], &b"c"[..])));
        assert_eq!(split_paths(b"ab"), None);
    }
}

/// A user, as an open file or directory carries it (see the module
/// documentation).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Credentials {
    pub uid: u32,
    pub gid: u32,
    groups: [u32; Credentials::GROUPS_MAX],
    group_count: usize,
}

/// What an access asks for, as in a permission triple.
pub const MAY_READ: u32 = 4;
pub const MAY_WRITE: u32 = 2;
/// Run a file, or search a directory.
pub const MAY_EXECUTE: u32 = 1;
/// Mode bit of a directory where only an entry's owner, the directory's
/// owner or root may remove or rename the entry.
pub const STICKY: u32 = 0o1000;

impl Credentials {
    /// Further groups a user may be in.
    pub const GROUPS_MAX: usize = 16;
    pub const ROOT: Self = Self {
        uid: 0,
        gid: 0,
        groups: [0; Self::GROUPS_MAX],
        group_count: 0,
    };

    /// A user with further `groups`, of which only the first
    /// [`GROUPS_MAX`](Self::GROUPS_MAX) count.
    pub fn new(uid: u32, gid: u32, groups: &[u32]) -> Self {
        let count = groups.len().min(Self::GROUPS_MAX);
        let mut all = [0; Self::GROUPS_MAX];
        all[..count].copy_from_slice(&groups[..count]);
        Self {
            uid,
            gid,
            groups: all,
            group_count: count,
        }
    }

    /// The further groups, as [`AS_USER`] reads them from message data.
    pub fn from_data(uid: u32, gid: u32, data: &[u8]) -> Self {
        let groups: [u32; Self::GROUPS_MAX] = core::array::from_fn(|index| {
            data.get(index * 4..index * 4 + 4)
                .map_or(0, |bytes| u32::from_le_bytes(bytes.try_into().unwrap()))
        });
        Self::new(uid, gid, &groups[..(data.len() / 4).min(Self::GROUPS_MAX)])
    }

    /// The further groups as message data for [`AS_USER`].
    pub fn groups_data(&self, out: &mut [u8]) -> usize {
        for (index, group) in self.groups().iter().enumerate() {
            out[index * 4..index * 4 + 4].copy_from_slice(&group.to_le_bytes());
        }
        self.group_count * 4
    }

    pub fn groups(&self) -> &[u32] {
        &self.groups[..self.group_count]
    }

    pub fn is_root(&self) -> bool {
        self.uid == 0
    }

    pub fn in_group(&self, gid: u32) -> bool {
        self.gid == gid || self.groups().contains(&gid)
    }

    /// Whether the permission bits `mode` of something owned by `uid` and
    /// group `gid` allow all of `want` ([`MAY_READ`], [`MAY_WRITE`],
    /// [`MAY_EXECUTE`]). Root may do anything.
    pub fn may(&self, uid: u32, gid: u32, mode: u32, want: u32) -> bool {
        if self.is_root() {
            return true;
        }
        let bits = if self.uid == uid {
            mode >> 6
        } else if self.in_group(gid) {
            mode >> 3
        } else {
            mode
        } & 0o7;
        bits & want == want
    }

    /// Whether an entry owned by `entry_uid` may be removed from, or
    /// renamed in, a directory (owned by `directory_uid`, with bits
    /// `directory_mode`) whose permission bits already allow it: the sticky
    /// bit limits it to the entry's owner, the directory's and root.
    pub fn may_remove(&self, directory_uid: u32, directory_mode: u32, entry_uid: u32) -> bool {
        directory_mode & STICKY == 0
            || self.is_root()
            || self.uid == entry_uid
            || self.uid == directory_uid
    }
}

#[cfg(test)]
mod credential_tests {
    use super::*;

    #[test]
    fn permission_bits_by_owner_group_and_others() {
        let alice = Credentials::new(1000, 1000, &[27]);
        // rw-r----- owned by 1000:100
        assert!(alice.may(1000, 100, 0o640, MAY_READ | MAY_WRITE));
        // Owned by someone else in group 27: group bits.
        assert!(alice.may(0, 27, 0o640, MAY_READ));
        assert!(!alice.may(0, 27, 0o640, MAY_WRITE));
        // Neither: other bits.
        assert!(!alice.may(0, 0, 0o640, MAY_READ));
        assert!(alice.may(0, 0, 0o755, MAY_READ | MAY_EXECUTE));
        // The owner's bits apply to the owner even when the others' allow more.
        assert!(!alice.may(1000, 0, 0o077, MAY_READ));
        assert!(Credentials::ROOT.may(5, 5, 0, MAY_READ | MAY_WRITE));
    }

    #[test]
    fn sticky_directories_protect_others_entries() {
        let alice = Credentials::new(1000, 1000, &[]);
        assert!(alice.may_remove(0, 0o777, 2000));
        assert!(!alice.may_remove(0, 0o1777, 2000));
        assert!(alice.may_remove(0, 0o1777, 1000));
        assert!(Credentials::ROOT.may_remove(0, 0o1777, 2000));
    }

    #[test]
    fn groups_travel_as_data() {
        let alice = Credentials::new(1000, 1000, &[27, 100]);
        let mut data = [0u8; 64];
        let length = alice.groups_data(&mut data);
        assert_eq!(Credentials::from_data(1000, 1000, &data[..length]), alice);
    }

    #[test]
    fn stat_carries_the_owner() {
        let stat = Stat {
            uid: 1000,
            gid: 27,
            mode: 0o640,
            ..Stat::default()
        };
        assert_eq!(Stat::from_bytes(&stat.to_bytes()), Some(stat));
    }
}

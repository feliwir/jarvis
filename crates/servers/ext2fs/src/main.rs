//! The ext2 file system server.
//!
//! Serves an ext2 file system on a disk through the file protocol
//! (`jarvis_proto::file`), like the in-memory file system server serves
//! its tree: every open file is a capability badged for it, and badge 1 is
//! the root directory. The disk is a file too, from the block driver.
//!
//! Started by init with its endpoint (all rights) and the disk file.
#![no_std]
#![no_main]

extern crate alloc;

use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use jarvis_ext2::{Error as FsError, Ext2, Inode, Kind as NodeKind, ROOT};
use jarvis_proto::block;
use jarvis_proto::file::{
    self as proto, Credentials, DirEntry, Error, Kind, MAY_EXECUTE, MAY_READ, MAY_WRITE, Stat,
};
use jarvis_proto::locks::{self, Asked, Locks};
use jarvis_user::file::File;
use jarvis_user::server::{Answer, serve};
use jarvis_user::shared::SharedBuffers;
use jarvis_user::{CapId, MessageBuffer, Received, Rights, cap_derive, exit, set_name};

const ROOT_BADGE: u64 = 1;
const MESSAGE_BUFFER: u64 = 0x0000_0020_0000_0000;
const MAX_OPEN: usize = 4096;
/// Disk chunks kept in memory: 16 MiB.
const CACHE_CHUNKS: usize = 4096;
/// Where the memory shared with the disk driver is mapped.
const SHARED: u64 = 0x0000_0030_0000_0000;
const CHUNK: u64 = 4096;
/// Where the buffers shared with clients for large reads and writes are
/// mapped, and how many there are at most.
const CLIENT_SHARED: u64 = 0x0000_0040_0000_0000;
const CLIENT_BUFFERS: usize = 16;

/// The disk, through the block driver, with a write-through cache of
/// 4 KiB chunks.
struct Disk {
    file: File,
    /// The server's message buffer. Disk calls reuse it; the server copies
    /// a request's data out before touching the file system and puts the
    /// reply's data in afterwards.
    buffer: *mut MessageBuffer,
    cache: BTreeMap<u64, Vec<u8>>,
    /// Chunks in the order they were cached, oldest first.
    order: alloc::collections::VecDeque<u64>,
    /// Chunks on the disk.
    chunks: u64,
    /// Whether the driver took shared memory, for reading many chunks at
    /// once.
    shared: bool,
}

impl Disk {
    fn buffer(&mut self) -> &mut MessageBuffer {
        // SAFETY: the buffer outlives the server and is only used from its
        // one thread, never while a request's data is still needed.
        unsafe { &mut *self.buffer }
    }

    /// Shares memory with the driver, if it takes it: reads then fill
    /// many chunks at once.
    fn attach(&mut self) {
        let Ok(memory) = jarvis_user::memory_create(block::SHARED_PAGES) else {
            return;
        };
        if jarvis_user::map(memory, SHARED, jarvis_user::syscall::MAP_WRITE).is_err() {
            return;
        }
        let pass = Some((memory, Rights::READ | Rights::WRITE | Rights::GRANT));
        let file = self.file;
        let attached = self
            .buffer()
            .call(file.cap(), [block::ATTACH, 0, 0, 0], pass, 0)
            .is_ok_and(|reply| reply.words[0] == proto::OK);
        self.shared = attached;
        if let Ok(stat) = file.stat(self.buffer()) {
            self.chunks = stat.size / CHUNK;
        }
    }

    fn insert(&mut self, index: u64, data: Vec<u8>) {
        if self.cache.len() >= CACHE_CHUNKS
            && let Some(oldest) = self.order.pop_front()
        {
            self.cache.remove(&oldest);
        }
        if self.cache.insert(index, data).is_none() {
            self.order.push_back(index);
        }
    }

    /// Reads the window of chunks around `index` in one transfer into the
    /// shared memory, and caches the ones not cached yet.
    fn read_ahead(&mut self, index: u64) -> Result<(), FsError> {
        let window = block::SHARED_PAGES;
        let first = index - index % window;
        let count = window.min(self.chunks.saturating_sub(first));
        if count == 0 {
            return Err(FsError::Io);
        }
        let sectors_per_chunk = CHUNK / block::SECTOR;
        let file = self.file;
        let reply = self
            .buffer()
            .call(
                file.cap(),
                [
                    block::READ_BLOCKS,
                    first * sectors_per_chunk,
                    count * sectors_per_chunk,
                    0,
                ],
                None,
                0,
            )
            .map_err(|_| FsError::Io)?;
        if reply.words[0] != proto::OK {
            return Err(FsError::Io);
        }
        for offset in 0..count {
            let chunk = first + offset;
            if self.cache.contains_key(&chunk) {
                continue;
            }
            // SAFETY: the shared memory is mapped here for the server's
            // life, and the driver's transfer into it has finished.
            let data = unsafe {
                core::slice::from_raw_parts((SHARED + offset * CHUNK) as *const u8, CHUNK as usize)
            };
            self.insert(chunk, data.to_vec());
        }
        Ok(())
    }

    fn chunk(&mut self, index: u64) -> Result<&mut Vec<u8>, FsError> {
        if !self.cache.contains_key(&index) && self.shared {
            self.read_ahead(index)?;
        }
        if !self.cache.contains_key(&index) {
            let mut data = vec![0u8; CHUNK as usize];
            let file = self.file;
            let buffer = self.buffer();
            file.seek(buffer, (index * CHUNK) as i64, proto::SEEK_SET)
                .map_err(|_| FsError::Io)?;
            let n = file.read_full(buffer, &mut data).map_err(|_| FsError::Io)?;
            if n != CHUNK as usize {
                return Err(FsError::Io);
            }
            self.insert(index, data);
        }
        Ok(self.cache.get_mut(&index).expect("just cached"))
    }
}

impl jarvis_ext2::Device for Disk {
    fn read(&mut self, offset: u64, buffer: &mut [u8]) -> Result<(), FsError> {
        let mut done = 0;
        while done < buffer.len() {
            let at = offset + done as u64;
            let within = (at % CHUNK) as usize;
            let n = (CHUNK as usize - within).min(buffer.len() - done);
            let chunk = self.chunk(at / CHUNK)?;
            buffer[done..done + n].copy_from_slice(&chunk[within..within + n]);
            done += n;
        }
        Ok(())
    }

    fn write(&mut self, offset: u64, data: &[u8]) -> Result<(), FsError> {
        let mut done = 0;
        while done < data.len() {
            let at = offset + done as u64;
            let index = at / CHUNK;
            let within = (at % CHUNK) as usize;
            let n = (CHUNK as usize - within).min(data.len() - done);
            let chunk = self.chunk(index)?;
            chunk[within..within + n].copy_from_slice(&data[done..done + n]);
            let whole = chunk.clone();
            let file = self.file;
            let buffer = self.buffer();
            file.seek(buffer, (index * CHUNK) as i64, proto::SEEK_SET)
                .map_err(|_| FsError::Io)?;
            file.write(buffer, &whole).map_err(|_| FsError::Io)?;
            done += n;
        }
        Ok(())
    }
}

struct Open {
    inode: Inode,
    position: u64,
    flags: u64,
    /// The user it was opened as; what is opened through it is too.
    credentials: Credentials,
}

struct Server {
    fs: Ext2<Disk>,
    endpoint: CapId,
    open: BTreeMap<u64, Open>,
    /// How many open files each inode has, so an unlinked file lives until
    /// the last is closed.
    opens: BTreeMap<Inode, u32>,
    next_badge: u64,
    shared: SharedBuffers<CLIENT_BUFFERS>,
    /// Advisory locks on files (`proto::LOCK`).
    locks: Locks,
}

type Outcome = Result<Answer, Error>;

fn fs_error(error: FsError) -> Error {
    match error {
        FsError::Io | FsError::Corrupt | FsError::Unsupported => Error::BadRequest,
        FsError::NotFound => Error::NotFound,
        FsError::Exists => Error::Exists,
        FsError::NotDirectory => Error::NotDirectory,
        FsError::IsDirectory => Error::IsDirectory,
        FsError::NotEmpty => Error::NotEmpty,
        FsError::InvalidName => Error::InvalidPath,
        FsError::NoSpace => Error::NoSpace,
        FsError::TooLarge => Error::TooLarge,
    }
}

fn now() -> u32 {
    let info = jarvis_user::system_info();
    (info.boot_time + info.ticks / info.tick_hz.max(1) as u64) as u32
}

fn text(bytes: &[u8]) -> Result<String, Error> {
    if bytes.len() > proto::PATH_MAX {
        return Err(Error::InvalidPath);
    }
    core::str::from_utf8(bytes)
        .map(String::from)
        .map_err(|_| Error::InvalidPath)
}

/// The components of a path, without empty ones and `.`; `..` is refused,
/// as everywhere in the file protocol.
fn components(path: &str) -> Result<Vec<&str>, Error> {
    let mut parts = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => return Err(Error::InvalidPath),
            name => parts.push(name),
        }
    }
    Ok(parts)
}

impl Server {
    /// Follows `parts` from `base` as `credentials`: each directory passed
    /// through must allow searching.
    fn walk(
        &mut self,
        credentials: &Credentials,
        base: Inode,
        parts: &[&str],
    ) -> Result<Inode, Error> {
        let mut current = base;
        for part in parts {
            self.check(credentials, current, MAY_EXECUTE)?;
            current = self.fs.lookup(current, part.as_bytes()).map_err(fs_error)?;
        }
        Ok(current)
    }

    /// The directory holding a path's last component, and that name.
    fn parent<'p>(
        &mut self,
        credentials: &Credentials,
        base: Inode,
        path: &'p str,
    ) -> Result<(Inode, &'p str), Error> {
        let parts = components(path)?;
        let (&name, ancestors) = parts.split_last().ok_or(Error::InvalidPath)?;
        let directory = self.walk(credentials, base, ancestors)?;
        Ok((directory, name))
    }

    /// Like [`parent`](Self::parent), for a change: the directory must
    /// allow `credentials` to write and search it.
    fn parent_for_change<'p>(
        &mut self,
        credentials: &Credentials,
        base: Inode,
        path: &'p str,
    ) -> Result<(Inode, &'p str), Error> {
        let (directory, name) = self.parent(credentials, base, path)?;
        self.check(credentials, directory, MAY_WRITE | MAY_EXECUTE)?;
        Ok((directory, name))
    }

    /// Whether `credentials` may access `inode` for `want` (`MAY_READ`, ...).
    fn check(&mut self, credentials: &Credentials, inode: Inode, want: u32) -> Result<(), Error> {
        let stat = self.fs.stat(inode).map_err(fs_error)?;
        if credentials.may(stat.uid, stat.gid, stat.mode, want) {
            Ok(())
        } else {
            Err(Error::AccessDenied)
        }
    }

    /// Only the owner and root may change an inode's bits and times.
    fn check_owner(&mut self, credentials: &Credentials, inode: Inode) -> Result<(), Error> {
        let owner = self.fs.stat(inode).map_err(fs_error)?.uid;
        if credentials.is_root() || owner == credentials.uid {
            Ok(())
        } else {
            Err(Error::NotOwner)
        }
    }

    /// Whether `credentials` may remove (or rename) the entry `name` of
    /// `directory`: the sticky bit protects other users' entries.
    fn check_remove(
        &mut self,
        credentials: &Credentials,
        directory: Inode,
        name: &str,
    ) -> Result<(), Error> {
        let entry = self
            .fs
            .lookup(directory, name.as_bytes())
            .map_err(fs_error)?;
        let entry_owner = self.fs.stat(entry).map_err(fs_error)?.uid;
        let dir = self.fs.stat(directory).map_err(fs_error)?;
        if credentials.may_remove(dir.uid, dir.mode, entry_owner) {
            Ok(())
        } else {
            Err(Error::NotOwner)
        }
    }

    /// Gives what `credentials` just made to that user.
    fn give(&mut self, credentials: &Credentials, inode: Inode) -> Result<(), Error> {
        self.fs
            .set_owner(inode, Some(credentials.uid), Some(credentials.gid))
            .map_err(fs_error)
    }

    fn stat(&mut self, inode: Inode) -> Result<Stat, Error> {
        let stat = self.fs.stat(inode).map_err(fs_error)?;
        Ok(Stat {
            kind: match stat.kind {
                NodeKind::Directory => Kind::Directory,
                _ => Kind::File,
            } as u32,
            mode: stat.mode,
            size: stat.size,
            inode: inode as u64,
            links: stat.links as u64,
            modified: stat.modified,
            uid: stat.uid,
            gid: stat.gid,
        })
    }

    fn close(&mut self, inode: Inode) {
        if let Some(count) = self.opens.get_mut(&inode) {
            *count -= 1;
            if *count == 0 {
                self.opens.remove(&inode);
                // Frees it if it lost its last name while open.
                let _ = self.fs.release(inode);
            }
        }
    }

    fn handle(&mut self, buffer: &mut MessageBuffer, request: Received) -> Answer {
        if request.closed {
            if let Some(open) = self.open.remove(&request.badge) {
                self.close(open.inode);
                self.shared.take_back(request.badge);
                self.locks.closed(request.badge);
            }
            return Answer::Later;
        }
        self.fs.now = now();
        // Files and directories never make a reader or writer wait.
        if request.words[0] == proto::WATCH {
            if let Some(cap) = request.cap {
                let _ = jarvis_user::cap_delete(cap);
            }
            let ready = request.words[1] & (proto::READABLE | proto::WRITABLE);
            return Answer::words([proto::OK, ready, 0, 0]);
        }
        // The request's data, before disk calls reuse the buffer.
        let data = buffer.data()[..request.length].to_vec();
        match self.request(&request, &data) {
            Ok((answer, reply)) => {
                buffer.data_mut()[..reply.len()].copy_from_slice(&reply);
                answer
            }
            Err(error) => Answer::status(error as u64),
        }
    }

    fn request(&mut self, request: &Received, data: &[u8]) -> Result<(Answer, Vec<u8>), Error> {
        let none = Vec::new();
        let [op, a, b, c] = request.words;
        let open = self.open.get(&request.badge).ok_or(Error::BadRequest)?;
        let (inode, position, flags) = (open.inode, open.position, open.flags);
        let credentials = open.credentials;
        // A read-only directory (`proto::READ_ONLY`), and what was opened
        // through one, changes nothing.
        let read_only = flags & proto::READ_ONLY != 0;
        let changes = |flags: u64| {
            flags & (proto::WRITE_ACCESS | proto::CREATE | proto::TRUNCATE_ON_OPEN | proto::APPEND)
                != 0
        };
        let changing = matches!(
            op,
            proto::MKDIR
                | proto::UNLINK
                | proto::RENAME
                | proto::LINK
                | proto::CHMOD
                | proto::CHOWN
                | proto::SET_TIME
        ) || (op == proto::OPEN && changes(a));
        if read_only && changing {
            return Err(Error::NotPermitted);
        }
        let done = |words: [u64; 3]| Answer::words([proto::OK, words[0], words[1], words[2]]);
        let with_data = |bytes: Vec<u8>, word: u64| {
            (
                Answer::Reply {
                    words: [proto::OK, word, 0, 0],
                    cap: None,
                    length: bytes.len(),
                },
                bytes,
            )
        };
        match op {
            proto::READ => {
                if flags & proto::READ_ACCESS == 0 {
                    return Err(Error::NotPermitted);
                }
                let mut bytes = vec![0u8; (a as usize).min(proto::IO_MAX)];
                let n = self
                    .fs
                    .read(inode, position, &mut bytes)
                    .map_err(fs_error)?;
                bytes.truncate(n);
                self.open.get_mut(&request.badge).unwrap().position += n as u64;
                Ok(with_data(bytes, n as u64))
            }
            proto::WRITE => {
                if flags & proto::WRITE_ACCESS == 0 {
                    return Err(Error::NotPermitted);
                }
                let at = if flags & proto::APPEND != 0 {
                    self.fs.stat(inode).map_err(fs_error)?.size
                } else {
                    position
                };
                let n = self.fs.write(inode, at, data).map_err(fs_error)?;
                self.open.get_mut(&request.badge).unwrap().position = at + n as u64;
                Ok((done([n as u64, 0, 0]), none))
            }
            proto::SHARE => {
                let (id, cap) = self
                    .shared
                    .lend(request.badge)
                    .map_err(|_| Error::NoSpace)?;
                let answer = Answer::ReplyWith {
                    words: [proto::OK, id, proto::SHARE_SIZE as u64, 0],
                    cap,
                    rights: Rights::READ | Rights::WRITE,
                };
                Ok((answer, none))
            }
            proto::READ_SHARED => {
                if flags & proto::READ_ACCESS == 0 {
                    return Err(Error::NotPermitted);
                }
                let shared = self.shared.get(request.badge, a).ok_or(Error::BadRequest)?;
                let want = (b as usize).min(shared.len());
                let n = self
                    .fs
                    .read(inode, position, &mut shared[..want])
                    .map_err(fs_error)?;
                self.open.get_mut(&request.badge).unwrap().position += n as u64;
                Ok((done([n as u64, 0, 0]), none))
            }
            proto::WRITE_SHARED => {
                if flags & proto::WRITE_ACCESS == 0 {
                    return Err(Error::NotPermitted);
                }
                let at = if flags & proto::APPEND != 0 {
                    self.fs.stat(inode).map_err(fs_error)?.size
                } else {
                    position
                };
                let shared = self.shared.get(request.badge, a).ok_or(Error::BadRequest)?;
                let length = (b as usize).min(shared.len());
                let n = self
                    .fs
                    .write(inode, at, &shared[..length])
                    .map_err(fs_error)?;
                self.open.get_mut(&request.badge).unwrap().position = at + n as u64;
                Ok((done([n as u64, 0, 0]), none))
            }
            proto::SEEK => {
                let base = match b {
                    proto::SEEK_SET => 0,
                    proto::SEEK_CUR => position as i64,
                    proto::SEEK_END => self.fs.stat(inode).map_err(fs_error)?.size as i64,
                    _ => return Err(Error::BadRequest),
                };
                let new = base
                    .checked_add(a as i64)
                    .filter(|&p| p >= 0)
                    .ok_or(Error::BadRequest)?;
                self.open.get_mut(&request.badge).unwrap().position = new as u64;
                Ok((done([new as u64, 0, 0]), none))
            }
            proto::STAT => {
                let stat = self.stat(inode)?;
                Ok(with_data(stat.to_bytes().to_vec(), 0))
            }
            proto::TRUNCATE => {
                if flags & proto::WRITE_ACCESS == 0 {
                    return Err(Error::NotPermitted);
                }
                self.fs.truncate(inode, a).map_err(fs_error)?;
                Ok((done([0; 3]), none))
            }
            proto::LOCK => {
                let asked = Asked::from_words(a, b, c)?;
                self.locks.set(inode as u64, request.badge, &asked)?;
                Ok((done([0; 3]), none))
            }
            proto::TEST_LOCK => {
                let asked = Asked::from_words(a, b, c)?;
                Ok((
                    done(locks::answer(self.locks.test(inode as u64, &asked))),
                    none,
                ))
            }
            proto::GET_FLAGS => Ok((done([flags, 0, 0]), none)),
            proto::SET_FLAGS => {
                let changeable = proto::APPEND | proto::NONBLOCK;
                self.open.get_mut(&request.badge).unwrap().flags =
                    (flags & !changeable) | (a & changeable);
                Ok((done([0; 3]), none))
            }
            proto::CHMOD => {
                self.check_owner(&credentials, inode)?;
                self.fs.set_mode(inode, a as u32).map_err(fs_error)?;
                Ok((done([0; 3]), none))
            }
            proto::SET_TIME => {
                self.check_owner(&credentials, inode)?;
                self.fs.set_modified(inode, a as u32).map_err(fs_error)?;
                Ok((done([0; 3]), none))
            }
            proto::CHOWN => {
                let (uid, gid) = (a as u32, b as u32);
                let owner = self.fs.stat(inode).map_err(fs_error)?.uid;
                // Root gives anything to anyone; the owner only moves it to
                // a group of its own.
                let allowed = credentials.is_root()
                    || (owner == credentials.uid
                        && (uid == u32::MAX || uid == owner)
                        && (gid == u32::MAX || credentials.in_group(gid)));
                if !allowed {
                    return Err(Error::NotOwner);
                }
                let keep = |id: u32| (id != u32::MAX).then_some(id);
                self.fs
                    .set_owner(inode, keep(uid), keep(gid))
                    .map_err(fs_error)?;
                Ok((done([0; 3]), none))
            }
            proto::AS_USER => {
                if !credentials.is_root() {
                    return Err(Error::NotOwner);
                }
                let user = Credentials::from_data(a as u32, b as u32, data);
                self.add_open(inode, flags, user)
                    .map(|answer| (answer, none))
            }
            proto::READ_DIR => {
                self.check(&credentials, inode, MAY_READ)?;
                let mut bytes = Vec::new();
                let mut index = a as usize;
                while let Some((name, child, kind)) =
                    self.fs.read_dir(inode, index).map_err(fs_error)?
                {
                    let entry = DirEntry {
                        inode: child as u64,
                        kind: match kind {
                            NodeKind::Directory => Kind::Directory,
                            _ => Kind::File,
                        } as u8,
                        name_len: name.len().min(255) as u8,
                    };
                    if bytes.len() + DirEntry::SIZE + name.len() > proto::IO_MAX {
                        break;
                    }
                    bytes.extend_from_slice(&entry.to_bytes());
                    bytes.extend_from_slice(&name[..entry.name_len as usize]);
                    index += 1;
                }
                Ok(with_data(bytes, index as u64))
            }
            proto::OPEN => {
                let path = text(data)?;
                // Below a read-only directory, everything is.
                let flags = if read_only { a | proto::READ_ONLY } else { a };
                self.open_path(&credentials, inode, &path, flags, b as u32)
                    .map(|answer| (answer, none))
            }
            proto::MKDIR => {
                let path = text(data)?;
                let (directory, name) = self.parent_for_change(&credentials, inode, &path)?;
                let made = self
                    .fs
                    .mkdir(directory, name.as_bytes(), a as u32)
                    .map_err(fs_error)?;
                self.give(&credentials, made)?;
                Ok((done([0; 3]), none))
            }
            proto::UNLINK => {
                let path = text(data)?;
                let (directory, name) = self.parent_for_change(&credentials, inode, &path)?;
                self.check_remove(&credentials, directory, name)?;
                let (target, unused) = self
                    .fs
                    .unlink(directory, name.as_bytes(), a != 0)
                    .map_err(fs_error)?;
                if unused && !self.opens.contains_key(&target) {
                    self.fs.release(target).map_err(fs_error)?;
                }
                Ok((done([0; 3]), none))
            }
            proto::RENAME | proto::LINK => {
                let (from, to) = proto::split_paths(data).ok_or(Error::BadRequest)?;
                let (from, to) = (text(from)?, text(to)?);
                let (to_dir, to_name) = self.parent_for_change(&credentials, inode, &to)?;
                let (from_dir, from_name) = if op == proto::RENAME {
                    let (dir, name) = self.parent_for_change(&credentials, inode, &from)?;
                    self.check_remove(&credentials, dir, name)?;
                    // A name it replaces must be one it may remove too.
                    if self.fs.lookup(to_dir, to_name.as_bytes()).is_ok() {
                        self.check_remove(&credentials, to_dir, to_name)?;
                    }
                    (dir, name)
                } else {
                    self.parent(&credentials, inode, &from)?
                };
                if op == proto::RENAME {
                    let orphan = self
                        .fs
                        .rename(from_dir, from_name.as_bytes(), to_dir, to_name.as_bytes())
                        .map_err(fs_error)?;
                    if let Some(orphan) = orphan
                        && !self.opens.contains_key(&orphan)
                    {
                        self.fs.release(orphan).map_err(fs_error)?;
                    }
                } else {
                    let target = self
                        .fs
                        .lookup(from_dir, from_name.as_bytes())
                        .map_err(fs_error)?;
                    self.fs
                        .link(to_dir, to_name.as_bytes(), target)
                        .map_err(fs_error)?;
                }
                Ok((done([0; 3]), none))
            }
            proto::STAT_PATH => {
                let path = text(data)?;
                let parts = components(&path)?;
                let target = self.walk(&credentials, inode, &parts)?;
                let stat = self.stat(target)?;
                Ok(with_data(stat.to_bytes().to_vec(), 0))
            }
            _ => Err(Error::NotSupported),
        }
    }

    fn open_path(
        &mut self,
        credentials: &Credentials,
        base: Inode,
        path: &str,
        flags: u64,
        mode: u32,
    ) -> Outcome {
        if self.open.len() >= MAX_OPEN {
            return Err(Error::NoSpace);
        }
        let parts = components(path)?;
        let inode = match self.walk(credentials, base, &parts) {
            Ok(_) if flags & proto::CREATE != 0 && flags & proto::EXCLUSIVE != 0 => {
                return Err(Error::Exists);
            }
            Ok(inode) => {
                let mut want = 0;
                if flags & proto::READ_ACCESS != 0 {
                    want |= MAY_READ;
                }
                if flags & (proto::WRITE_ACCESS | proto::TRUNCATE_ON_OPEN) != 0 {
                    want |= MAY_WRITE;
                }
                self.check(credentials, inode, want)?;
                inode
            }
            Err(Error::NotFound) if flags & proto::CREATE != 0 && flags & proto::DIRECTORY == 0 => {
                let (directory, name) = self.parent_for_change(credentials, base, path)?;
                let made = self
                    .fs
                    .create(directory, name.as_bytes(), mode)
                    .map_err(fs_error)?;
                self.give(credentials, made)?;
                made
            }
            Err(error) => return Err(error),
        };
        let stat = self.fs.stat(inode).map_err(fs_error)?;
        let directory = stat.kind == NodeKind::Directory;
        if directory && flags & (proto::WRITE_ACCESS | proto::TRUNCATE_ON_OPEN) != 0 {
            return Err(Error::IsDirectory);
        }
        if !directory && flags & proto::DIRECTORY != 0 {
            return Err(Error::NotDirectory);
        }
        if flags & proto::TRUNCATE_ON_OPEN != 0 {
            self.fs.truncate(inode, 0).map_err(fs_error)?;
        }
        self.add_open(inode, flags, *credentials)
    }

    /// Records `inode` as open under a new badge, as `credentials`, and
    /// answers with a capability for it.
    fn add_open(&mut self, inode: Inode, flags: u64, credentials: Credentials) -> Outcome {
        if self.open.len() >= MAX_OPEN {
            return Err(Error::NoSpace);
        }
        let badge = self.next_badge;
        let cap = cap_derive(self.endpoint, Rights::SEND | Rights::GRANT, badge)
            .map_err(|_| Error::NoSpace)?;
        self.next_badge += 1;
        let keep = proto::READ_ACCESS
            | proto::WRITE_ACCESS
            | proto::APPEND
            | proto::NONBLOCK
            | proto::READ_ONLY;
        self.open.insert(
            badge,
            Open {
                inode,
                position: 0,
                flags: flags & keep,
                credentials,
            },
        );
        *self.opens.entry(inode).or_insert(0) += 1;
        Ok(Answer::Reply {
            words: [proto::OK, 0, 0, 0],
            cap: Some(cap),
            length: 0,
        })
    }
}

#[unsafe(no_mangle)]
extern "C" fn _start(_arg: u64, endpoint: u64, disk: u64) -> ! {
    let _ = set_name("ext2");
    let (Some(endpoint), Some(disk)) = (CapId::from_raw(endpoint), CapId::from_raw(disk)) else {
        exit(1)
    };
    let Ok(mut buffer) = MessageBuffer::install(MESSAGE_BUFFER) else {
        exit(2)
    };
    let mut device = Disk {
        file: File::from_cap(disk),
        buffer: &mut buffer,
        cache: BTreeMap::new(),
        order: Default::default(),
        chunks: 0,
        shared: false,
    };
    device.attach();
    let Ok(fs) = Ext2::open(device) else { exit(3) };
    let mut server = Server {
        fs,
        endpoint,
        open: BTreeMap::new(),
        opens: BTreeMap::new(),
        next_badge: ROOT_BADGE + 1,
        shared: SharedBuffers::new(CLIENT_SHARED, proto::SHARE_SIZE),
        locks: Locks::new(),
    };
    server.open.insert(
        ROOT_BADGE,
        Open {
            inode: ROOT,
            position: 0,
            flags: proto::READ_ACCESS,
            credentials: Credentials::ROOT,
        },
    );
    server.opens.insert(ROOT, 1);
    serve(endpoint, &mut buffer, |buffer, request| {
        server.handle(buffer, request)
    })
}

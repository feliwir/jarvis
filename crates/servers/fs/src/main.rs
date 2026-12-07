//! The file system server.
//!
//! Serves an in-memory tree through the file protocol
//! (`jarvis_proto::file`): every open file or directory is a capability
//! badged for it. Badge 1 is the root directory, which init holds from the
//! start; everything else is opened from there. The endpoint watches
//! badges, so when the last copy of a file's capability goes, the server
//! hears of it and closes the file.
//!
//! Started by init with its endpoint (all rights) and, optionally, the
//! console for a start-up message.
#![no_std]
#![no_main]

extern crate alloc;

use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec::Vec;

use jarvis_proto::file::{
    self as proto, Credentials, DirEntry, Error, Kind, MAY_EXECUTE, MAY_READ, MAY_WRITE, Stat,
};
use jarvis_proto::locks::{self, Asked, Locks};
use jarvis_tmpfs::{Kind as NodeKind, NodeId, OpenFlags, Tmpfs};
use jarvis_user::server::{Answer, serve};
use jarvis_user::shared::SharedBuffers;
use jarvis_user::{CapId, MessageBuffer, Received, Rights, cap_derive, exit, println, set_name};

/// The root directory's badge.
const ROOT_BADGE: u64 = 1;
const MESSAGE_BUFFER: u64 = 0x0000_0020_0000_0000;
/// Open files at once, to bound the server's memory.
const MAX_OPEN: usize = 8192;
/// Where the buffers shared for large reads and writes are mapped.
const SHARED_BASE: u64 = 0x0000_0030_0000_0000;
/// Buffers to share at most; a client that finds none uses messages.
const SHARED_BUFFERS: usize = 16;

struct Open {
    node: NodeId,
    position: u64,
    /// Access and status flags (`proto::READ_ACCESS`, `APPEND`, ...).
    flags: u64,
    /// The user it was opened as; what is opened through it is too.
    credentials: Credentials,
}

struct Server {
    fs: Tmpfs,
    endpoint: CapId,
    open: BTreeMap<u64, Open>,
    next_badge: u64,
    /// Mount points: directory node → the mounted directory, a read-only
    /// view of it if the server gave one, and the mount's id.
    mounts: BTreeMap<NodeId, Mount>,
    shared: SharedBuffers<SHARED_BUFFERS>,
    /// Advisory locks on files (`proto::LOCK`).
    locks: Locks,
}

struct Mount {
    directory: CapId,
    read_only: Option<CapId>,
    id: u64,
}

type Outcome = Result<Answer, Error>;

/// Whether `flags` would let a file opened with them change something.
fn changes(flags: u64) -> bool {
    flags & (proto::WRITE_ACCESS | proto::CREATE | proto::TRUNCATE_ON_OPEN | proto::APPEND) != 0
}

fn done(results: [u64; 3]) -> Outcome {
    Ok(Answer::words([
        proto::OK,
        results[0],
        results[1],
        results[2],
    ]))
}

fn with_data(length: usize) -> Outcome {
    Ok(Answer::Reply {
        words: [proto::OK, length as u64, 0, 0],
        cap: None,
        length,
    })
}

fn fs_error(error: jarvis_tmpfs::Error) -> Error {
    use jarvis_tmpfs::Error as E;
    match error {
        E::NotFound => Error::NotFound,
        E::Exists => Error::Exists,
        E::NotDirectory => Error::NotDirectory,
        E::IsDirectory => Error::IsDirectory,
        E::NotEmpty => Error::NotEmpty,
        E::InvalidPath => Error::InvalidPath,
        E::TooLarge => Error::TooLarge,
        E::Busy => Error::Busy,
    }
}

/// Seconds since 1970, from the information page.
fn now() -> u64 {
    let info = jarvis_user::system_info();
    info.boot_time + info.ticks / info.tick_hz.max(1) as u64
}

fn text(bytes: &[u8]) -> Result<String, Error> {
    if bytes.len() > proto::PATH_MAX {
        return Err(Error::InvalidPath);
    }
    core::str::from_utf8(bytes)
        .map(String::from)
        .map_err(|_| Error::InvalidPath)
}

impl Server {
    fn stat(&self, node: NodeId) -> Stat {
        let stat = self.fs.stat(node);
        Stat {
            kind: match stat.kind {
                NodeKind::File => Kind::File,
                NodeKind::Directory => Kind::Directory,
            } as u32,
            mode: stat.mode,
            size: stat.size,
            inode: node as u64 + 1,
            links: stat.links as u64,
            modified: stat.modified,
            uid: stat.uid,
            gid: stat.gid,
        }
    }

    /// Whether `credentials` may access `node` for `want` (`MAY_READ`, ...).
    fn check(&self, credentials: &Credentials, node: NodeId, want: u32) -> Result<(), Error> {
        let stat = self.fs.stat(node);
        if credentials.may(stat.uid, stat.gid, stat.mode, want) {
            Ok(())
        } else {
            Err(Error::AccessDenied)
        }
    }

    /// Only the owner and root may change a node's bits and times.
    fn check_owner(&self, credentials: &Credentials, node: NodeId) -> Result<(), Error> {
        if credentials.is_root() || self.fs.stat(node).uid == credentials.uid {
            Ok(())
        } else {
            Err(Error::NotOwner)
        }
    }

    /// Walks `path` from `base` as `credentials`: each directory passed
    /// through must allow searching.
    fn resolve(
        &self,
        credentials: &Credentials,
        base: NodeId,
        path: &str,
    ) -> Result<NodeId, Error> {
        let mut current = base;
        for part in path
            .split('/')
            .filter(|part| !part.is_empty() && *part != ".")
        {
            if self.fs.stat(current).kind == NodeKind::Directory {
                self.check(credentials, current, MAY_EXECUTE)?;
            }
            current = self.fs.lookup(current, part).map_err(fs_error)?;
        }
        Ok(current)
    }

    /// The directory `path` names an entry of, which `credentials` must be
    /// allowed to change (write and search), and the entry's name.
    fn parent_for_change<'p>(
        &self,
        credentials: &Credentials,
        base: NodeId,
        path: &'p str,
    ) -> Result<(NodeId, &'p str), Error> {
        let path = path.trim_end_matches('/');
        let (directory, name) = path.rsplit_once('/').unwrap_or(("", path));
        let parent = self.resolve(credentials, base, directory)?;
        self.check(credentials, parent, MAY_WRITE | MAY_EXECUTE)?;
        Ok((parent, name))
    }

    /// Whether `credentials` may remove (or rename) the entry `name` of
    /// `parent`: the sticky bit protects other users' entries.
    fn check_remove(
        &self,
        credentials: &Credentials,
        parent: NodeId,
        name: &str,
    ) -> Result<(), Error> {
        let entry = self.fs.lookup(parent, name).map_err(fs_error)?;
        let directory = self.fs.stat(parent);
        if credentials.may_remove(directory.uid, directory.mode, self.fs.stat(entry).uid) {
            Ok(())
        } else {
            Err(Error::NotOwner)
        }
    }

    fn handle(&mut self, buffer: &mut MessageBuffer, request: Received) -> Answer {
        if request.closed {
            if let Some(open) = self.open.remove(&request.badge) {
                self.fs.close(open.node);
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
        match self.request(buffer, &request) {
            Ok(answer) => answer,
            Err(error) => Answer::status(error as u64),
        }
    }

    /// If `path` from `base` leads through a mount point, that mount point
    /// and the rest of the path.
    fn crossing(
        &self,
        credentials: &Credentials,
        base: NodeId,
        path: &str,
    ) -> Option<Result<(&Mount, String), Error>> {
        let parts: Vec<&str> = path
            .split('/')
            .filter(|part| !part.is_empty() && *part != ".")
            .collect();
        let mut current = base;
        for (index, part) in parts.iter().enumerate() {
            let directory = current;
            current = self.fs.lookup(current, part).ok()?;
            // Only a path the caller may search leads anywhere.
            if let Err(error) = self.check(credentials, directory, MAY_EXECUTE) {
                return Some(Err(error));
            }
            if let Some(mount) = self.mounts.get(&current) {
                return Some(Ok((mount, parts[index + 1..].join("/"))));
            }
        }
        None
    }

    /// The redirect to a mount point: its directory (read-only for a caller
    /// whose own directory is, and as the caller's user), the rest of the
    /// path (or paths) as data.
    fn redirect(
        &self,
        buffer: &mut MessageBuffer,
        mount: (CapId, Option<CapId>, u64),
        credentials: &Credentials,
        read_only: bool,
        rest: &[u8],
    ) -> Outcome {
        let (directory, view, id) = mount;
        let cap = match (read_only, view) {
            (false, _) => directory,
            (true, Some(view)) => view,
            (true, None) => return Err(Error::NotPermitted),
        };
        // The rest of the path, before the call below reuses the buffer.
        let rest: Vec<u8> = rest.to_vec();
        let copy = if credentials.is_root() {
            cap_derive(cap, Rights::SEND | Rights::GRANT, 0).map_err(|_| Error::NoSpace)?
        } else {
            jarvis_user::file::File::from_cap(cap)
                .as_user(buffer, credentials)
                .map_err(|_| Error::NoSpace)?
                .cap()
        };
        let rest = &rest[..];
        buffer.data_mut()[..rest.len()].copy_from_slice(rest);
        Ok(Answer::Reply {
            words: [Error::Mounted as u64, id, 0, 0],
            cap: Some(copy),
            length: rest.len(),
        })
    }

    /// Redirects a path operation that crosses a mount point.
    fn check_mounts(
        &self,
        buffer: &mut MessageBuffer,
        request: &Received,
        open: (NodeId, Credentials, bool),
    ) -> Option<Outcome> {
        let (node, credentials, read_only) = open;
        let data = buffer.data()[..request.length].to_vec();
        let mount = |mount: &Mount| (mount.directory, mount.read_only, mount.id);
        match request.words[0] {
            proto::OPEN | proto::MKDIR | proto::UNLINK | proto::STAT_PATH => {
                let path = core::str::from_utf8(&data).ok()?;
                let (target, rest) = match self.crossing(&credentials, node, path)? {
                    Ok(crossing) => crossing,
                    Err(error) => return Some(Err(error)),
                };
                Some(self.redirect(
                    buffer,
                    mount(target),
                    &credentials,
                    read_only,
                    rest.as_bytes(),
                ))
            }
            proto::RENAME | proto::LINK => {
                let (from, to) = proto::split_paths(&data)?;
                let from = self.crossing(&credentials, node, core::str::from_utf8(from).ok()?);
                let to = self.crossing(&credentials, node, core::str::from_utf8(to).ok()?);
                match (from, to) {
                    (None, None) => None,
                    (Some(Err(error)), _) | (_, Some(Err(error))) => Some(Err(error)),
                    // Both in the same mounted directory: carry on there.
                    (Some(Ok((target, from))), Some(Ok((other, to)))) if target.id == other.id => {
                        let mut both = from.into_bytes();
                        both.push(0);
                        both.extend_from_slice(to.as_bytes());
                        Some(self.redirect(buffer, mount(target), &credentials, read_only, &both))
                    }
                    _ => Some(Err(Error::CrossDevice)),
                }
            }
            _ => None,
        }
    }

    fn mount(&mut self, buffer: &mut MessageBuffer, request: &Received) -> Outcome {
        let cap = request.cap.ok_or(Error::BadRequest)?;
        let result = (|| {
            if request.badge != ROOT_BADGE {
                return Err(Error::NotPermitted);
            }
            let path = text(&buffer.data()[..request.length])?;
            let node = self.fs.lookup(Tmpfs::ROOT, &path).map_err(fs_error)?;
            if self.fs.stat(node).kind != NodeKind::Directory || node == Tmpfs::ROOT {
                return Err(Error::NotDirectory);
            }
            if self.mounts.contains_key(&node) {
                return Err(Error::Busy);
            }
            // For callers whose own directory is read-only. (The request's
            // data is read already: this reuses the buffer.)
            let flags = proto::DIRECTORY | proto::READ_ACCESS | proto::READ_ONLY;
            let read_only = jarvis_user::file::File::from_cap(cap)
                .open(buffer, "", flags, 0)
                .ok()
                .map(|view| view.cap());
            // The mount point stays as long as the mount.
            self.fs.reopen(node);
            let id = self.mounts.len() as u64 + 1;
            self.mounts.insert(
                node,
                Mount {
                    directory: cap,
                    read_only,
                    id,
                },
            );
            Ok(Answer::status(proto::OK))
        })();
        if result.is_err() {
            let _ = jarvis_user::cap_delete(cap);
        }
        result
    }

    fn request(&mut self, buffer: &mut MessageBuffer, request: &Received) -> Outcome {
        if request.words[0] == proto::MOUNT {
            return self.mount(buffer, request);
        }
        let open = self.open.get(&request.badge).ok_or(Error::BadRequest)?;
        let (node, read_only) = (open.node, open.flags & proto::READ_ONLY != 0);
        let credentials = open.credentials;
        if let Some(outcome) = self.check_mounts(buffer, request, (node, credentials, read_only)) {
            return outcome;
        }
        let changing = matches!(
            request.words[0],
            proto::MKDIR
                | proto::UNLINK
                | proto::RENAME
                | proto::LINK
                | proto::CHMOD
                | proto::CHOWN
                | proto::SET_TIME
        ) || (request.words[0] == proto::OPEN && changes(request.words[1]));
        if read_only && changing {
            return Err(Error::NotPermitted);
        }
        let [op, a, b, c] = request.words;
        let open = self.open.get_mut(&request.badge).ok_or(Error::BadRequest)?;
        let node = open.node;
        let data = &buffer.data()[..request.length];
        match op {
            proto::READ => {
                if open.flags & proto::READ_ACCESS == 0 {
                    return Err(Error::NotPermitted);
                }
                let want = (a as usize).min(proto::IO_MAX);
                let n = self
                    .fs
                    .read(node, open.position, &mut buffer.data_mut()[..want])
                    .map_err(fs_error)?;
                open.position += n as u64;
                with_data(n)
            }
            proto::WRITE => {
                if open.flags & proto::WRITE_ACCESS == 0 {
                    return Err(Error::NotPermitted);
                }
                if open.flags & proto::APPEND != 0 {
                    open.position = self.fs.stat(node).size;
                }
                let n = self.fs.write(node, open.position, data).map_err(fs_error)?;
                open.position += n as u64;
                done([n as u64, 0, 0])
            }
            proto::SHARE => {
                let (id, cap) = self
                    .shared
                    .lend(request.badge)
                    .map_err(|_| Error::NoSpace)?;
                Ok(Answer::ReplyWith {
                    words: [proto::OK, id, proto::SHARE_SIZE as u64, 0],
                    cap,
                    rights: Rights::READ | Rights::WRITE,
                })
            }
            proto::READ_SHARED => {
                if open.flags & proto::READ_ACCESS == 0 {
                    return Err(Error::NotPermitted);
                }
                let shared = self.shared.get(request.badge, a).ok_or(Error::BadRequest)?;
                let want = (b as usize).min(shared.len());
                let n = self
                    .fs
                    .read(node, open.position, &mut shared[..want])
                    .map_err(fs_error)?;
                open.position += n as u64;
                done([n as u64, 0, 0])
            }
            proto::WRITE_SHARED => {
                if open.flags & proto::WRITE_ACCESS == 0 {
                    return Err(Error::NotPermitted);
                }
                if open.flags & proto::APPEND != 0 {
                    open.position = self.fs.stat(node).size;
                }
                let shared = self.shared.get(request.badge, a).ok_or(Error::BadRequest)?;
                let length = (b as usize).min(shared.len());
                let n = self
                    .fs
                    .write(node, open.position, &shared[..length])
                    .map_err(fs_error)?;
                open.position += n as u64;
                done([n as u64, 0, 0])
            }
            proto::SEEK => {
                let base = match b {
                    proto::SEEK_SET => 0,
                    proto::SEEK_CUR => open.position as i64,
                    proto::SEEK_END => self.fs.stat(node).size as i64,
                    _ => return Err(Error::BadRequest),
                };
                let position = base
                    .checked_add(a as i64)
                    .filter(|&p| p >= 0)
                    .ok_or(Error::BadRequest)?;
                open.position = position as u64;
                done([position as u64, 0, 0])
            }
            proto::STAT => {
                let stat = self.stat(node).to_bytes();
                buffer.data_mut()[..Stat::SIZE].copy_from_slice(&stat);
                with_data(Stat::SIZE)
            }
            proto::TRUNCATE => {
                if open.flags & proto::WRITE_ACCESS == 0 {
                    return Err(Error::NotPermitted);
                }
                self.fs.truncate(node, a).map_err(fs_error)?;
                done([0; 3])
            }
            proto::LOCK => {
                let asked = Asked::from_words(a, b, c)?;
                self.locks.set(node as u64, request.badge, &asked)?;
                done([0; 3])
            }
            proto::TEST_LOCK => {
                let asked = Asked::from_words(a, b, c)?;
                done(locks::answer(self.locks.test(node as u64, &asked)))
            }
            proto::GET_FLAGS => done([open.flags, 0, 0]),
            proto::SET_FLAGS => {
                let changeable = proto::APPEND | proto::NONBLOCK;
                open.flags = (open.flags & !changeable) | (a & changeable);
                done([0; 3])
            }
            proto::CHMOD => {
                self.check_owner(&credentials, node)?;
                self.fs.set_mode(node, a as u32);
                done([0; 3])
            }
            proto::SET_TIME => {
                self.check_owner(&credentials, node)?;
                self.fs.set_modified(node, a);
                done([0; 3])
            }
            proto::CHOWN => {
                let (uid, gid) = (a as u32, b as u32);
                let owner = self.fs.stat(node).uid;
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
                self.fs.set_owner(node, keep(uid), keep(gid));
                done([0; 3])
            }
            proto::AS_USER => {
                if !credentials.is_root() {
                    return Err(Error::NotOwner);
                }
                let user = Credentials::from_data(a as u32, b as u32, data);
                let flags = open.flags;
                self.reopen_as(node, flags, user)
            }
            proto::READ_DIR => {
                self.check(&credentials, node, MAY_READ)?;
                self.read_dir(buffer, node, a)
            }
            proto::OPEN => {
                let path = text(data)?;
                // Below a read-only directory, everything is.
                let flags = if read_only { a | proto::READ_ONLY } else { a };
                self.open_file(&credentials, node, &path, flags, b as u32)
            }
            proto::MKDIR => {
                let path = text(data)?;
                let (parent, name) = self.parent_for_change(&credentials, node, &path)?;
                let dir = self.fs.mkdir(parent, name).map_err(fs_error)?;
                self.fs.set_mode(dir, a as u32);
                self.fs
                    .set_owner(dir, Some(credentials.uid), Some(credentials.gid));
                done([0; 3])
            }
            proto::UNLINK => {
                let path = text(data)?;
                let (parent, name) = self.parent_for_change(&credentials, node, &path)?;
                let target = self.fs.lookup(parent, name).map_err(fs_error)?;
                match (self.fs.stat(target).kind, a != 0) {
                    (NodeKind::Directory, false) => return Err(Error::IsDirectory),
                    (NodeKind::File, true) => return Err(Error::NotDirectory),
                    _ => {}
                }
                self.check_remove(&credentials, parent, name)?;
                self.fs.unlink(parent, name).map_err(fs_error)?;
                done([0; 3])
            }
            proto::RENAME | proto::LINK => {
                let (from, to) = proto::split_paths(data).ok_or(Error::BadRequest)?;
                let (from, to) = (text(from)?, text(to)?);
                let (to_parent, to_name) = self.parent_for_change(&credentials, node, &to)?;
                if op == proto::RENAME {
                    let (from_parent, from_name) =
                        self.parent_for_change(&credentials, node, &from)?;
                    self.check_remove(&credentials, from_parent, from_name)?;
                    // A name it replaces must be one it may remove too.
                    if self.fs.lookup(to_parent, to_name).is_ok() {
                        self.check_remove(&credentials, to_parent, to_name)?;
                    }
                    self.fs.rename(node, &from, &to)
                } else {
                    self.resolve(&credentials, node, &from)?;
                    self.fs.link(node, &from, &to)
                }
                .map_err(fs_error)?;
                done([0; 3])
            }
            proto::STAT_PATH => {
                let path = text(data)?;
                let target = self.resolve(&credentials, node, &path)?;
                let stat = self.stat(target).to_bytes();
                buffer.data_mut()[..Stat::SIZE].copy_from_slice(&stat);
                with_data(Stat::SIZE)
            }
            _ => Err(Error::NotSupported),
        }
    }

    /// Packs as many entries from `index` on as fit one message.
    fn read_dir(&mut self, buffer: &mut MessageBuffer, node: NodeId, index: u64) -> Outcome {
        if self.fs.stat(node).kind != NodeKind::Directory {
            return Err(Error::NotDirectory);
        }
        let mut length = 0;
        let mut index = index as usize;
        while let Some((name, _)) = self.fs.read_dir(node, index).map_err(fs_error)? {
            let child = self.fs.lookup(node, name).map_err(fs_error)?;
            let stat = self.stat(child);
            let entry = DirEntry {
                inode: stat.inode,
                kind: stat.kind as u8,
                name_len: name.len().min(255) as u8,
            };
            let size = DirEntry::SIZE + entry.name_len as usize;
            if length + size > proto::IO_MAX {
                break;
            }
            let out = &mut buffer.data_mut()[length..length + size];
            out[..DirEntry::SIZE].copy_from_slice(&entry.to_bytes());
            out[DirEntry::SIZE..].copy_from_slice(&name.as_bytes()[..entry.name_len as usize]);
            length += size;
            index += 1;
        }
        Ok(Answer::Reply {
            words: [proto::OK, index as u64, 0, 0],
            cap: None,
            length,
        })
    }

    fn open_file(
        &mut self,
        credentials: &Credentials,
        base: NodeId,
        path: &str,
        flags: u64,
        mode: u32,
    ) -> Outcome {
        if self.open.len() >= MAX_OPEN {
            return Err(Error::NoSpace);
        }
        let mut want = 0;
        if flags & proto::READ_ACCESS != 0 {
            want |= MAY_READ;
        }
        if flags & (proto::WRITE_ACCESS | proto::TRUNCATE_ON_OPEN) != 0 {
            want |= MAY_WRITE;
        }
        let created = match self.resolve(credentials, base, path) {
            Ok(existing) => {
                if flags & proto::CREATE == 0 || flags & proto::EXCLUSIVE == 0 {
                    self.check(credentials, existing, want)?;
                }
                false
            }
            Err(Error::NotFound) if flags & proto::CREATE != 0 => {
                self.parent_for_change(credentials, base, path)?;
                true
            }
            Err(error) => return Err(error),
        };
        let node = self
            .fs
            .open(
                base,
                path,
                OpenFlags {
                    create: flags & proto::CREATE != 0,
                    exclusive: flags & proto::EXCLUSIVE != 0,
                    truncate: flags & proto::TRUNCATE_ON_OPEN != 0,
                    directory: flags & proto::DIRECTORY != 0,
                    mode,
                },
            )
            .map_err(fs_error)?;
        if created {
            self.fs
                .set_owner(node, Some(credentials.uid), Some(credentials.gid));
        }
        if self.fs.stat(node).kind == NodeKind::Directory && flags & proto::WRITE_ACCESS != 0 {
            self.fs.close(node);
            return Err(Error::IsDirectory);
        }
        self.add_open(node, flags, *credentials)
    }

    /// `node` again, as another user (`proto::AS_USER`).
    fn reopen_as(&mut self, node: NodeId, flags: u64, credentials: Credentials) -> Outcome {
        if self.open.len() >= MAX_OPEN {
            return Err(Error::NoSpace);
        }
        self.fs.reopen(node);
        self.add_open(node, flags, credentials)
    }

    /// Records an open node (already counted open in the tree) under a new
    /// badge, and answers with a capability for it.
    fn add_open(&mut self, node: NodeId, flags: u64, credentials: Credentials) -> Outcome {
        let badge = self.next_badge;
        let Ok(cap) = cap_derive(self.endpoint, Rights::SEND | Rights::GRANT, badge) else {
            self.fs.close(node);
            return Err(Error::NoSpace);
        };
        self.next_badge += 1;
        let keep = proto::READ_ACCESS
            | proto::WRITE_ACCESS
            | proto::APPEND
            | proto::NONBLOCK
            | proto::READ_ONLY;
        self.open.insert(
            badge,
            Open {
                node,
                position: 0,
                flags: flags & keep,
                credentials,
            },
        );
        Ok(Answer::Reply {
            words: [proto::OK, 0, 0, 0],
            cap: Some(cap),
            length: 0,
        })
    }
}

#[unsafe(no_mangle)]
extern "C" fn _start(_arg: u64, endpoint: u64, console: u64) -> ! {
    let _ = set_name("fs");
    let Some(endpoint) = CapId::from_raw(endpoint) else {
        exit(1)
    };
    let Ok(mut buffer) = MessageBuffer::install(MESSAGE_BUFFER) else {
        exit(2)
    };
    let mut fs = Tmpfs::new();
    fs.now = now();
    // The root directory is open under badge 1 from the start.
    let root = fs
        .open(
            Tmpfs::ROOT,
            "",
            OpenFlags {
                directory: true,
                ..OpenFlags::default()
            },
        )
        .unwrap_or_else(|_| exit(3));
    let mut server = Server {
        fs,
        endpoint,
        open: BTreeMap::new(),
        next_badge: ROOT_BADGE + 1,
        mounts: BTreeMap::new(),
        shared: SharedBuffers::new(SHARED_BASE, proto::SHARE_SIZE),
        locks: Locks::new(),
    };
    server.open.insert(
        ROOT_BADGE,
        Open {
            node: root,
            position: 0,
            flags: proto::READ_ACCESS,
            credentials: Credentials::ROOT,
        },
    );
    if let Some(console) = CapId::from_raw(console) {
        let _ = println!(console, "serving an empty file system");
    }
    serve(endpoint, &mut buffer, |buffer, request| {
        server.handle(buffer, request)
    })
}

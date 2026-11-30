//! The file system server.
//!
//! Keeps an in-memory tree and serves it over one endpoint, following the
//! protocol in `jarvis_proto::fs`. The badge on each call says who is
//! calling: a session, or someone holding a connect capability. A session
//! reaches only the directory it was connected to and what lies below.
//!
//! Started by init with the endpoint (all rights) and, optionally, a
//! console to report on.
#![no_std]
#![no_main]

extern crate alloc;

use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use jarvis_proto::fs::{self as proto, Error};
use jarvis_tmpfs::{Kind, NodeId, OpenFlags, Tmpfs};
use jarvis_user::syscall::MAP_WRITE;
use jarvis_user::{
    CapId, Received, Rights, cap_delete, cap_derive, exit, map, memory_size, println, recv,
    reply_recv, set_name, unmap,
};

/// Where the shared areas of sessions are mapped, one per stride.
const AREA_BASE: u64 = 0x0000_0020_0000_0000;
const AREA_STRIDE: u64 = 64 * 1024;
const HANDLES_PER_SESSION: usize = 1024;
const MAX_SESSIONS: usize = 200;

struct Session {
    /// The directory the session is confined to.
    root: NodeId,
    /// Where its shared area is mapped here.
    area: u64,
    /// The memory object behind the area; deleting it unmaps the area.
    memory: CapId,
    /// Open nodes, by handle.
    handles: Vec<Option<NodeId>>,
}

struct Server {
    fs: Tmpfs,
    endpoint: CapId,
    sessions: BTreeMap<u64, Session>,
    /// Directories connect capabilities name, by index. Index 0, the root,
    /// is what an unbadged capability connects to.
    grants: Vec<NodeId>,
    next_session: u64,
}

/// What a request produces: the reply words, and a capability to pass
/// with the reply, which the server deletes once it is sent.
type Outcome = ([u64; 4], Option<CapId>);

fn failure(error: Error) -> Outcome {
    ([error as u64, 0, 0, 0], None)
}

fn success(results: [u64; 3]) -> Outcome {
    ([proto::OK, results[0], results[1], results[2]], None)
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

/// A zeroed buffer, or [`Error::NoSpace`] if memory runs out: the server
/// must keep serving others when one request is too big.
fn buffer(len: usize) -> Result<Vec<u8>, Error> {
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(len).map_err(|_| Error::NoSpace)?;
    bytes.resize(len, 0);
    Ok(bytes)
}

impl Session {
    /// Copies `len` bytes from the shared area. The client may change the
    /// area at any moment, so the server only ever works on copies.
    fn take(&self, offset: usize, len: usize) -> Result<Vec<u8>, Error> {
        let end = offset
            .checked_add(len)
            .filter(|&end| end <= proto::AREA_SIZE)
            .ok_or(Error::BadRequest)?;
        let mut bytes = buffer(end - offset)?;
        // SAFETY: the area is mapped here for the session's lifetime, and
        // the range lies within it.
        unsafe {
            core::ptr::copy_nonoverlapping(
                (self.area as *const u8).add(offset),
                bytes.as_mut_ptr(),
                len,
            )
        };
        Ok(bytes)
    }

    fn put(&self, bytes: &[u8]) {
        let len = bytes.len().min(proto::AREA_SIZE);
        // SAFETY: as in `take`.
        unsafe { core::ptr::copy_nonoverlapping(bytes.as_ptr(), self.area as *mut u8, len) };
    }

    fn path(&self, offset: usize, len: u64) -> Result<String, Error> {
        let len = usize::try_from(len)
            .ok()
            .filter(|&len| len <= proto::PATH_MAX)
            .ok_or(Error::BadRequest)?;
        String::from_utf8(self.take(offset, len)?).map_err(|_| Error::InvalidPath)
    }

    fn node(&self, handle: u64) -> Result<NodeId, Error> {
        self.handles
            .get(handle as usize)
            .copied()
            .flatten()
            .ok_or(Error::BadHandle)
    }
}

impl Server {
    fn handle(&mut self, request: Received) -> Outcome {
        let [op, a, b, c] = request.words;
        let badge = request.badge;
        let connect = badge == 0 || badge & proto::CONNECT_BADGE != 0;
        if connect && op == proto::CONNECT {
            let grant = (badge & !proto::CONNECT_BADGE) as usize;
            return self.connect(grant, request.cap);
        }
        // Only a connect takes a capability; anything else sent along is
        // dropped rather than kept.
        if let Some(cap) = request.cap {
            let _ = cap_delete(cap);
        }
        if connect {
            return failure(Error::BadRequest);
        }
        match self.session_request(badge, op, [a, b, c]) {
            Ok(outcome) => outcome,
            Err(error) => failure(error),
        }
    }

    fn connect(&mut self, grant: usize, area: Option<CapId>) -> Outcome {
        let Some(memory) = area else {
            return failure(Error::NoSession);
        };
        let refuse = |error| {
            let _ = cap_delete(memory);
            failure(error)
        };
        let Some(&root) = self.grants.get(grant) else {
            return refuse(Error::NoSession);
        };
        if memory_size(memory) != Ok(proto::AREA_PAGES) {
            return refuse(Error::NoSession);
        }
        if self.sessions.len() >= MAX_SESSIONS {
            return refuse(Error::NoSpace);
        }
        let id = self.next_session;
        let address = AREA_BASE + id * AREA_STRIDE;
        if map(memory, address, MAP_WRITE).is_err() {
            return refuse(Error::NoSession);
        }
        let Ok(session_cap) = cap_derive(self.endpoint, Rights::SEND | Rights::GRANT, id) else {
            let _ = cap_delete(memory);
            return failure(Error::NoSpace);
        };
        self.next_session += 1;
        self.fs.reopen(root);
        let session = Session {
            root,
            area: address,
            memory,
            handles: Vec::new(),
        };
        self.sessions.insert(id, session);
        ([proto::OK, 0, 0, 0], Some(session_cap))
    }

    fn session_request(&mut self, id: u64, op: u64, [a, b, c]: [u64; 3]) -> Result<Outcome, Error> {
        let session = self.sessions.get_mut(&id).ok_or(Error::NoSession)?;
        let fs = &mut self.fs;
        let root = session.root;
        Ok(match op {
            proto::OPEN => {
                let path = session.path(0, a)?;
                let flags = OpenFlags {
                    create: b & proto::CREATE != 0,
                    exclusive: b & proto::EXCLUSIVE != 0,
                    truncate: b & proto::TRUNCATE_ON_OPEN != 0,
                    directory: b & proto::DIRECTORY != 0,
                };
                let slot = match session.handles.iter().position(Option::is_none) {
                    Some(slot) => slot,
                    None if session.handles.len() < HANDLES_PER_SESSION => {
                        session.handles.push(None);
                        session.handles.len() - 1
                    }
                    None => return Err(Error::NoSpace),
                };
                session.handles[slot] = Some(fs.open(root, &path, flags).map_err(fs_error)?);
                success([slot as u64, 0, 0])
            }
            proto::CLOSE => {
                let node = session.node(a)?;
                session.handles[a as usize] = None;
                fs.close(node);
                success([0; 3])
            }
            proto::READ => {
                let node = session.node(a)?;
                let len = usize::try_from(c)
                    .ok()
                    .filter(|&len| len <= proto::AREA_SIZE)
                    .ok_or(Error::BadRequest)?;
                let mut bytes = buffer(len)?;
                let n = fs.read(node, b, &mut bytes).map_err(fs_error)?;
                session.put(&bytes[..n]);
                success([n as u64, 0, 0])
            }
            proto::WRITE => {
                let node = session.node(a)?;
                let bytes = session.take(0, usize::try_from(c).map_err(|_| Error::BadRequest)?)?;
                success([fs.write(node, b, &bytes).map_err(fs_error)? as u64, 0, 0])
            }
            proto::STAT => {
                let stat = fs.stat(session.node(a)?);
                let kind = match stat.kind {
                    Kind::File => proto::FILE,
                    Kind::Directory => proto::DIR,
                };
                success([kind, stat.size, 0])
            }
            proto::READ_DIR => {
                let index = usize::try_from(b).map_err(|_| Error::BadRequest)?;
                match fs.read_dir(session.node(a)?, index).map_err(fs_error)? {
                    Some((name, kind)) => {
                        session.put(name.as_bytes());
                        let kind = if kind == Kind::File {
                            proto::FILE
                        } else {
                            proto::DIR
                        };
                        success([1, kind, name.len() as u64])
                    }
                    None => success([0, 0, 0]),
                }
            }
            proto::MKDIR => {
                fs.mkdir(root, &session.path(0, a)?).map_err(fs_error)?;
                success([0; 3])
            }
            proto::UNLINK => {
                fs.unlink(root, &session.path(0, a)?).map_err(fs_error)?;
                success([0; 3])
            }
            proto::RENAME => {
                let from = session.path(0, a)?;
                let to = session.path(from.len(), b)?;
                fs.rename(root, &from, &to).map_err(fs_error)?;
                success([0; 3])
            }
            proto::TRUNCATE => {
                fs.truncate(session.node(a)?, b).map_err(fs_error)?;
                success([0; 3])
            }
            proto::SHARE => {
                let directory = OpenFlags {
                    directory: true,
                    ..OpenFlags::default()
                };
                let node = fs
                    .open(root, &session.path(0, a)?, directory)
                    .map_err(fs_error)?;
                let index = self.grants.len() as u64;
                let badge = proto::CONNECT_BADGE | index;
                let Ok(connect) = cap_derive(self.endpoint, Rights::SEND | Rights::GRANT, badge)
                else {
                    fs.close(node);
                    return Err(Error::NoSpace);
                };
                // The grant keeps the directory open for as long as the
                // server runs.
                self.grants.push(node);
                ([proto::OK, 0, 0, 0], Some(connect))
            }
            proto::DISCONNECT => {
                let session = self.sessions.remove(&id).expect("looked up above");
                for node in session.handles.into_iter().flatten() {
                    self.fs.close(node);
                }
                self.fs.close(session.root);
                let _ = unmap(session.area);
                let _ = cap_delete(session.memory);
                success([0; 3])
            }
            _ => return Err(Error::BadRequest),
        })
    }
}

#[unsafe(no_mangle)]
extern "C" fn _start(_arg: u64, endpoint: u64, console: u64) -> ! {
    let _ = set_name("fs");
    let Some(endpoint) = CapId::from_raw(endpoint) else {
        exit(1)
    };
    let console = CapId::from_raw(console);
    let mut server = Server {
        fs: Tmpfs::new(),
        endpoint,
        sessions: BTreeMap::new(),
        grants: vec![Tmpfs::ROOT],
        next_session: 1,
    };
    if let Some(console) = console {
        let _ = println!(console, "serving an empty file system");
    }
    let mut request = recv(endpoint);
    loop {
        let (words, cap) = match request {
            Ok(request) => server.handle(request),
            Err(_) => {
                // The caller is gone or the endpoint went away; wait for
                // the next one.
                request = recv(endpoint);
                continue;
            }
        };
        request = reply_recv(
            endpoint,
            words,
            cap.map(|cap| (cap, Rights::SEND | Rights::GRANT)),
        );
        // The copy sent with the reply belongs to the client now.
        if let Some(cap) = cap {
            let _ = cap_delete(cap);
        }
    }
}

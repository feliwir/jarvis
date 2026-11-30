//! The client side of the file system protocol (`jarvis_proto::fs`).

use jarvis_proto::fs::{self as proto};
pub use jarvis_proto::fs::{
    CREATE, DIR, DIRECTORY, EXCLUSIVE, Error as FsError, FILE, TRUNCATE_ON_OPEN,
};

use crate::syscall::MAP_WRITE;
use crate::{CapId, Rights, SysError};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// The system call itself failed: the server is gone, or a capability
    /// is wrong.
    Sys(SysError),
    /// The server refused.
    Fs(FsError),
}

impl From<SysError> for Error {
    fn from(error: SysError) -> Self {
        Self::Sys(error)
    }
}

impl From<FsError> for Error {
    fn from(error: FsError) -> Self {
        Self::Fs(error)
    }
}

/// A file or directory open in a session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Handle(u64);

/// A session with the file system server.
pub struct Session {
    cap: CapId,
    memory: CapId,
    area: u64,
}

impl Session {
    /// Connects through a connect capability. The area shared with the
    /// server is mapped at `area`, which must be free for
    /// [`proto::AREA_PAGES`] pages.
    pub fn connect(connect: CapId, area: u64) -> Result<Self, Error> {
        let memory = crate::memory_create(proto::AREA_PAGES)?;
        if let Err(error) = crate::map(memory, area, MAP_WRITE) {
            let _ = crate::cap_delete(memory);
            return Err(error.into());
        }
        let session = (|| {
            let reply = crate::call_endpoint(
                connect,
                [proto::CONNECT, 0, 0, 0],
                Some((memory, Rights::READ | Rights::WRITE)),
            )?;
            FsError::check(reply.words[0])?;
            reply.cap.ok_or(Error::Fs(FsError::NoSession))
        })();
        match session {
            Ok(cap) => Ok(Self { cap, memory, area }),
            Err(error) => {
                let _ = crate::cap_delete(memory);
                Err(error)
            }
        }
    }

    fn call(&self, op: u64, args: [u64; 3]) -> Result<[u64; 3], Error> {
        let reply = crate::call_endpoint(self.cap, [op, args[0], args[1], args[2]], None)?;
        FsError::check(reply.words[0])?;
        Ok([reply.words[1], reply.words[2], reply.words[3]])
    }

    /// Copies `bytes` into the shared area at `offset`.
    fn put(&self, offset: usize, bytes: &[u8]) -> Result<(), Error> {
        if offset + bytes.len() > proto::AREA_SIZE {
            return Err(Error::Fs(FsError::BadRequest));
        }
        // SAFETY: the area is mapped for the session's lifetime and the
        // range lies within it.
        unsafe {
            core::ptr::copy_nonoverlapping(
                bytes.as_ptr(),
                (self.area as *mut u8).add(offset),
                bytes.len(),
            )
        };
        Ok(())
    }

    fn get(&self, buffer: &mut [u8]) {
        let len = buffer.len().min(proto::AREA_SIZE);
        // SAFETY: as in `put`.
        unsafe { core::ptr::copy_nonoverlapping(self.area as *const u8, buffer.as_mut_ptr(), len) };
    }

    pub fn open(&self, path: &str, flags: u64) -> Result<Handle, Error> {
        self.put(0, path.as_bytes())?;
        let [handle, _, _] = self.call(proto::OPEN, [path.len() as u64, flags, 0])?;
        Ok(Handle(handle))
    }

    pub fn close(&self, handle: Handle) -> Result<(), Error> {
        self.call(proto::CLOSE, [handle.0, 0, 0]).map(drop)
    }

    /// Reads from `offset` until `buffer` is full or the file ends.
    /// Returns how many bytes were read.
    pub fn read(&self, handle: Handle, offset: u64, buffer: &mut [u8]) -> Result<usize, Error> {
        let mut done = 0;
        while done < buffer.len() {
            let len = (buffer.len() - done).min(proto::AREA_SIZE);
            let [n, _, _] = self.call(proto::READ, [handle.0, offset + done as u64, len as u64])?;
            let n = (n as usize).min(len);
            self.get(&mut buffer[done..done + n]);
            done += n;
            if n < len {
                break;
            }
        }
        Ok(done)
    }

    /// Writes all of `bytes` at `offset`.
    pub fn write(&self, handle: Handle, offset: u64, bytes: &[u8]) -> Result<(), Error> {
        for (index, chunk) in bytes.chunks(proto::AREA_SIZE).enumerate() {
            self.put(0, chunk)?;
            let at = offset + (index * proto::AREA_SIZE) as u64;
            self.call(proto::WRITE, [handle.0, at, chunk.len() as u64])?;
        }
        Ok(())
    }

    /// Kind ([`FILE`] or [`DIR`]) and size.
    pub fn stat(&self, handle: Handle) -> Result<(u64, u64), Error> {
        let [kind, size, _] = self.call(proto::STAT, [handle.0, 0, 0])?;
        Ok((kind, size))
    }

    /// The `index`-th entry of a directory: its kind, and its name copied
    /// into `name`, returned as the length. `None` past the last entry.
    pub fn read_dir(
        &self,
        handle: Handle,
        index: u64,
        name: &mut [u8],
    ) -> Result<Option<(u64, usize)>, Error> {
        let [found, kind, len] = self.call(proto::READ_DIR, [handle.0, index, 0])?;
        if found == 0 {
            return Ok(None);
        }
        let len = (len as usize).min(name.len());
        self.get(&mut name[..len]);
        Ok(Some((kind, len)))
    }

    pub fn mkdir(&self, path: &str) -> Result<(), Error> {
        self.put(0, path.as_bytes())?;
        self.call(proto::MKDIR, [path.len() as u64, 0, 0]).map(drop)
    }

    pub fn unlink(&self, path: &str) -> Result<(), Error> {
        self.put(0, path.as_bytes())?;
        self.call(proto::UNLINK, [path.len() as u64, 0, 0])
            .map(drop)
    }

    pub fn rename(&self, from: &str, to: &str) -> Result<(), Error> {
        self.put(0, from.as_bytes())?;
        self.put(from.len(), to.as_bytes())?;
        self.call(proto::RENAME, [from.len() as u64, to.len() as u64, 0])
            .map(drop)
    }

    pub fn truncate(&self, handle: Handle, size: u64) -> Result<(), Error> {
        self.call(proto::TRUNCATE, [handle.0, size, 0]).map(drop)
    }

    /// A connect capability for the directory at `path`, to give to
    /// another process: whoever holds it sees only that directory.
    pub fn share(&self, path: &str) -> Result<CapId, Error> {
        self.put(0, path.as_bytes())?;
        let reply = crate::call_endpoint(self.cap, [proto::SHARE, path.len() as u64, 0, 0], None)?;
        FsError::check(reply.words[0])?;
        reply.cap.ok_or(Error::Fs(FsError::NoSpace))
    }

    /// Ends the session and releases the shared area.
    pub fn disconnect(self) -> Result<(), Error> {
        let result = self.call(proto::DISCONNECT, [0; 3]).map(drop);
        let _ = crate::unmap(self.area);
        let _ = crate::cap_delete(self.memory);
        let _ = crate::cap_delete(self.cap);
        result
    }
}

/// Starts the program stored at `path`. The image is read into a memory
/// object mapped at `scratch` (which must be free for the file's size),
/// handed to the kernel, and released again; the new process runs from
/// its own copy. Arguments are as for [`crate::spawn`].
pub fn spawn_file(
    session: &Session,
    path: &str,
    scratch: u64,
    budget: u64,
    arg: u64,
    caps: [Option<(CapId, Rights)>; 2],
) -> Result<CapId, Error> {
    let file = session.open(path, 0)?;
    let result = (|| {
        let (kind, size) = session.stat(file)?;
        if kind != FILE || size == 0 {
            return Err(Error::Fs(FsError::BadRequest));
        }
        let memory = crate::memory_create(size.div_ceil(4096))?;
        let loaded = (|| {
            crate::map(memory, scratch, MAP_WRITE)?;
            // SAFETY: the memory was just mapped here, writable, and holds
            // at least `size` bytes.
            let image =
                unsafe { core::slice::from_raw_parts_mut(scratch as *mut u8, size as usize) };
            let read = session.read(file, 0, image);
            let _ = crate::unmap(scratch);
            if read? != size as usize {
                return Err(Error::Fs(FsError::BadRequest));
            }
            Ok(crate::spawn(memory, size, budget, arg, caps)?)
        })();
        let _ = crate::cap_delete(memory);
        loaded
    })();
    let _ = session.close(file);
    result
}

//! The client side of the file protocol (`jarvis_proto::file`).
//!
//! A [`File`] is a capability; every call goes through the calling
//! thread's [`MessageBuffer`].

use jarvis_proto::file as proto;
pub use jarvis_proto::file::{
    APPEND, CREATE, DIRECTORY, DirEntry, EXCLUSIVE, Error as FileError, IO_MAX, Kind, NONBLOCK,
    READ_ACCESS, READ_ONLY, Stat, TRUNCATE_ON_OPEN, TTY_CANONICAL, TTY_ECHO, WRITE_ACCESS,
};

use crate::syscall::MAP_WRITE;
use crate::{CapId, MessageBuffer, Received, Rights, SysError};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// The system call itself failed: the server is gone, or a capability
    /// is wrong.
    Sys(SysError),
    /// The server refused.
    File(FileError),
}

impl From<SysError> for Error {
    fn from(error: SysError) -> Self {
        Self::Sys(error)
    }
}

impl From<FileError> for Error {
    fn from(error: FileError) -> Self {
        Self::File(error)
    }
}

/// An open file, directory, pipe end or terminal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct File {
    cap: CapId,
}

impl File {
    pub fn from_cap(cap: CapId) -> Self {
        Self { cap }
    }

    pub fn cap(self) -> CapId {
        self.cap
    }

    /// Lets go of this copy. The server forgets the file once no copy is
    /// left anywhere.
    pub fn close(self) {
        let _ = crate::cap_delete(self.cap);
    }

    fn call(
        self,
        buffer: &mut MessageBuffer,
        op: u64,
        args: [u64; 3],
        length: usize,
    ) -> Result<Received, Error> {
        let reply = buffer.call(self.cap, [op, args[0], args[1], args[2]], None, length)?;
        FileError::check(reply.words[0])?;
        Ok(reply)
    }

    /// Calls with `bytes` as data.
    fn call_with(
        self,
        buffer: &mut MessageBuffer,
        op: u64,
        args: [u64; 3],
        bytes: &[u8],
    ) -> Result<Received, Error> {
        let length = buffer
            .put(bytes)
            .map_err(|_| Error::File(FileError::TooLarge))?;
        self.call(buffer, op, args, length)
    }

    /// A call with a path (or two) as data, following mount points: when
    /// the server says the path crosses one, the call goes again to the
    /// mounted directory with the rest of the path.
    fn path_call(
        self,
        buffer: &mut MessageBuffer,
        op: u64,
        args: [u64; 3],
        data: &[u8],
    ) -> Result<Received, Error> {
        let length = buffer
            .put(data)
            .map_err(|_| Error::File(FileError::TooLarge))?;
        self.path_call_in_place(buffer, op, args, length)
    }

    /// [`path_call`](Self::path_call) with the path already in the buffer.
    fn path_call_in_place(
        self,
        buffer: &mut MessageBuffer,
        op: u64,
        args: [u64; 3],
        mut length: usize,
    ) -> Result<Received, Error> {
        let mut target = self;
        let mut hops = 0;
        let result = loop {
            let words = [op, args[0], args[1], args[2]];
            let reply = match buffer.call(target.cap, words, None, length) {
                Ok(reply) => reply,
                Err(error) => break Err(Error::Sys(error)),
            };
            match FileError::check(reply.words[0]) {
                Ok(()) => break Ok(reply),
                Err(FileError::Mounted) if hops < 8 => {
                    let Some(mounted) = reply.cap else {
                        break Err(Error::File(FileError::BadRequest));
                    };
                    if target != self {
                        target.close();
                    }
                    // The rest of the path is already in the buffer.
                    target = File::from_cap(mounted);
                    length = reply.length;
                    hops += 1;
                }
                Err(error) => break Err(Error::File(error)),
            }
        };
        if target != self {
            target.close();
        }
        result
    }

    /// Reads at most [`IO_MAX`] bytes; 0 at the end.
    pub fn read(self, buffer: &mut MessageBuffer, out: &mut [u8]) -> Result<usize, Error> {
        let want = out.len().min(IO_MAX);
        let reply = self.call(buffer, proto::READ, [want as u64, 0, 0], 0)?;
        let n = reply.length.min(want);
        out[..n].copy_from_slice(&buffer.data()[..n]);
        Ok(n)
    }

    /// Reads until `out` is full or the file ends.
    pub fn read_full(self, buffer: &mut MessageBuffer, out: &mut [u8]) -> Result<usize, Error> {
        let mut done = 0;
        while done < out.len() {
            match self.read(buffer, &mut out[done..])? {
                0 => break,
                n => done += n,
            }
        }
        Ok(done)
    }

    /// Writes all of `bytes`.
    pub fn write(self, buffer: &mut MessageBuffer, bytes: &[u8]) -> Result<usize, Error> {
        for chunk in bytes.chunks(IO_MAX) {
            self.call_with(buffer, proto::WRITE, [0; 3], chunk)?;
        }
        Ok(bytes.len())
    }

    pub fn seek(self, buffer: &mut MessageBuffer, offset: i64, whence: u64) -> Result<u64, Error> {
        let reply = self.call(buffer, proto::SEEK, [offset as u64, whence, 0], 0)?;
        Ok(reply.words[1])
    }

    /// Access mode and status flags ([`APPEND`], [`NONBLOCK`]).
    pub fn flags(self, buffer: &mut MessageBuffer) -> Result<u64, Error> {
        Ok(self.call(buffer, proto::GET_FLAGS, [0; 3], 0)?.words[1])
    }

    /// Sets [`APPEND`] and [`NONBLOCK`]; other bits are ignored.
    pub fn set_flags(self, buffer: &mut MessageBuffer, flags: u64) -> Result<(), Error> {
        self.call(buffer, proto::SET_FLAGS, [flags, 0, 0], 0)
            .map(drop)
    }

    pub fn stat(self, buffer: &mut MessageBuffer) -> Result<Stat, Error> {
        self.call(buffer, proto::STAT, [0; 3], 0)?;
        Stat::from_bytes(buffer.data()).ok_or(Error::File(FileError::BadRequest))
    }

    pub fn truncate(self, buffer: &mut MessageBuffer, size: u64) -> Result<(), Error> {
        self.call(buffer, proto::TRUNCATE, [size, 0, 0], 0)
            .map(drop)
    }

    /// Opens `path` below this directory.
    pub fn open(
        self,
        buffer: &mut MessageBuffer,
        path: &str,
        flags: u64,
        mode: u32,
    ) -> Result<File, Error> {
        let reply = self.path_call(
            buffer,
            proto::OPEN,
            [flags, mode as u64, 0],
            path.as_bytes(),
        )?;
        reply
            .cap
            .map(File::from_cap)
            .ok_or(Error::File(FileError::NoSpace))
    }

    /// This directory again, as the user `credentials` (see
    /// `jarvis_proto::file::AS_USER`). Only a directory held as root may.
    pub fn as_user(
        self,
        buffer: &mut MessageBuffer,
        credentials: &proto::Credentials,
    ) -> Result<File, Error> {
        let mut groups = [0u8; 4 * proto::Credentials::GROUPS_MAX];
        let length = credentials.groups_data(&mut groups);
        let reply = self.call_with(
            buffer,
            proto::AS_USER,
            [credentials.uid as u64, credentials.gid as u64, 0],
            &groups[..length],
        )?;
        reply
            .cap
            .map(File::from_cap)
            .ok_or(Error::File(FileError::NoSpace))
    }

    /// Sets the permission bits.
    pub fn chmod(self, buffer: &mut MessageBuffer, mode: u32) -> Result<(), Error> {
        self.call(buffer, proto::CHMOD, [mode as u64, 0, 0], 0)
            .map(drop)
    }

    /// Gives the file to user `uid` and group `gid` (`u32::MAX` keeps one).
    pub fn chown(self, buffer: &mut MessageBuffer, uid: u32, gid: u32) -> Result<(), Error> {
        self.call(buffer, proto::CHOWN, [uid as u64, gid as u64, 0], 0)
            .map(drop)
    }

    pub fn mkdir(self, buffer: &mut MessageBuffer, path: &str, mode: u32) -> Result<(), Error> {
        self.path_call(buffer, proto::MKDIR, [mode as u64, 0, 0], path.as_bytes())
            .map(drop)
    }

    /// Removes a name; `directory` says which kind is expected.
    pub fn unlink(
        self,
        buffer: &mut MessageBuffer,
        path: &str,
        directory: bool,
    ) -> Result<(), Error> {
        self.path_call(
            buffer,
            proto::UNLINK,
            [directory as u64, 0, 0],
            path.as_bytes(),
        )
        .map(drop)
    }

    fn two_paths(
        self,
        buffer: &mut MessageBuffer,
        op: u64,
        from: &str,
        to: &str,
    ) -> Result<(), Error> {
        let length = from.len() + 1 + to.len();
        let data = buffer
            .data_mut()
            .get_mut(..length)
            .ok_or(Error::File(FileError::InvalidPath))?;
        data[..from.len()].copy_from_slice(from.as_bytes());
        data[from.len()] = 0;
        data[from.len() + 1..].copy_from_slice(to.as_bytes());
        self.path_call_in_place(buffer, op, [0; 3], length)
            .map(drop)
    }

    pub fn rename(self, buffer: &mut MessageBuffer, from: &str, to: &str) -> Result<(), Error> {
        self.two_paths(buffer, proto::RENAME, from, to)
    }

    pub fn link(self, buffer: &mut MessageBuffer, from: &str, to: &str) -> Result<(), Error> {
        self.two_paths(buffer, proto::LINK, from, to)
    }

    pub fn stat_path(self, buffer: &mut MessageBuffer, path: &str) -> Result<Stat, Error> {
        self.path_call(buffer, proto::STAT_PATH, [0; 3], path.as_bytes())?;
        Stat::from_bytes(buffer.data()).ok_or(Error::File(FileError::BadRequest))
    }

    /// Makes the directory `mounted` (of any server) appear at `path`, an
    /// existing directory. Only on the root of the file system server.
    pub fn mount(self, buffer: &mut MessageBuffer, path: &str, mounted: File) -> Result<(), Error> {
        let length = buffer
            .put(path.as_bytes())
            .map_err(|_| Error::File(FileError::TooLarge))?;
        let pass = Some((mounted.cap, Rights::SEND | Rights::GRANT));
        let reply = buffer.call(self.cap, [proto::MOUNT, 0, 0, 0], pass, length)?;
        FileError::check(reply.words[0])?;
        Ok(())
    }

    /// Calls `each` for the entries of one batch from `index` on. Returns
    /// the index to continue from, or `None` after the last entry.
    pub fn read_dir(
        self,
        buffer: &mut MessageBuffer,
        index: u64,
        mut each: impl FnMut(DirEntry, &[u8]),
    ) -> Result<Option<u64>, Error> {
        let reply = self.call(buffer, proto::READ_DIR, [index, 0, 0], 0)?;
        if reply.length == 0 {
            return Ok(None);
        }
        let mut rest = &buffer.data()[..reply.length];
        while let Some((entry, name, after)) = DirEntry::parse(rest) {
            each(entry, name);
            rest = after;
        }
        Ok(Some(reply.words[1]))
    }

    /// The terminal's mode bits, rows and columns; fails on anything but a
    /// terminal.
    pub fn tty_get(self, buffer: &mut MessageBuffer) -> Result<[u64; 3], Error> {
        let reply = self.call(buffer, proto::TTY_GET, [0; 3], 0)?;
        Ok([reply.words[1], reply.words[2], reply.words[3]])
    }

    pub fn tty_set(self, buffer: &mut MessageBuffer, mode: u64) -> Result<(), Error> {
        self.call(buffer, proto::TTY_SET, [mode, 0, 0], 0).map(drop)
    }

    /// Makes a new pipe through the pipe server's factory capability:
    /// returns the read end and the write end.
    pub fn pipe(self, buffer: &mut MessageBuffer) -> Result<(File, File), Error> {
        let reply = self.call(buffer, proto::PIPE_CREATE, [0; 3], 0)?;
        let reader = File::from_cap(reply.cap.ok_or(Error::File(FileError::NoSpace))?);
        match reader.call(buffer, proto::PIPE_WRITER, [0; 3], 0) {
            Ok(reply) => match reply.cap {
                Some(writer) => Ok((reader, File::from_cap(writer))),
                None => {
                    reader.close();
                    Err(Error::File(FileError::NoSpace))
                }
            },
            Err(error) => {
                reader.close();
                Err(error)
            }
        }
    }
}

/// Starts the program stored in `file`. The image is read into a memory
/// object mapped at `scratch` (which must be free for the file's size),
/// handed to the kernel, and released again; the new process runs from
/// its own copy. Arguments are as for [`crate::spawn_with_code`].
///
/// A dynamically linked program's interpreter is opened below `root`,
/// the root directory the program will have, and loaded with it; the
/// interpreter then gets a copy of `root` as the second capability (the
/// first is `caps[0]`; `caps[1]` must be empty), to find libraries with,
/// and `path`, the program's absolute path, as its first argument, to read
/// the program from.
#[allow(clippy::too_many_arguments)]
pub fn spawn_file(
    buffer: &mut MessageBuffer,
    file: File,
    scratch: u64,
    budget: u64,
    arg: u64,
    caps: [Option<(CapId, Rights)>; 2],
    code: bool,
    root: Option<File>,
    path: &[u8],
) -> Result<CapId, Error> {
    let (memory, size) = read_image(buffer, file, scratch)?;
    let started = (|| {
        let mut interpreter = [0u8; 256];
        let length = crate::interpreter(memory, size, &mut interpreter)?;
        if length == 0 {
            return Ok(crate::spawn_with_code(
                memory, size, budget, arg, caps, code,
            )?);
        }
        let (Some(root), None) = (root, caps[1]) else {
            return Err(Error::File(FileError::BadRequest));
        };
        // The path is absolute; `root` is where it starts.
        let interpreter = core::str::from_utf8(&interpreter[..length])
            .map_err(|_| Error::File(FileError::BadRequest))?;
        let linker = root.open(buffer, interpreter.trim_start_matches('/'), READ_ACCESS, 0)?;
        let image = read_image(buffer, linker, scratch);
        linker.close();
        let (linker_memory, linker_size) = image?;
        let caps = [caps[0], Some((root.cap(), Rights::SEND | Rights::GRANT))];
        let started = crate::spawn_linked(
            memory,
            size,
            Some((linker_memory, linker_size)),
            path,
            budget,
            arg,
            caps,
            code,
        );
        let _ = crate::cap_delete(linker_memory);
        Ok(started?)
    })();
    let _ = crate::cap_delete(memory);
    started
}

/// Reads all of `file` into a new memory object, through `scratch`.
/// Returns the memory and the file's size.
fn read_image(buffer: &mut MessageBuffer, file: File, scratch: u64) -> Result<(CapId, u64), Error> {
    let stat = file.stat(buffer)?;
    if stat.kind != Kind::File as u32 || stat.size == 0 {
        return Err(Error::File(FileError::BadRequest));
    }
    let size = stat.size;
    let memory = crate::memory_create(size.div_ceil(4096))?;
    let read = (|| {
        crate::map(memory, scratch, MAP_WRITE)?;
        // SAFETY: the memory was just mapped here, writable, and holds at
        // least `size` bytes.
        let image = unsafe { core::slice::from_raw_parts_mut(scratch as *mut u8, size as usize) };
        file.seek(buffer, 0, proto::SEEK_SET)?;
        let read = file.read_full(buffer, image);
        let _ = crate::unmap(scratch);
        if read? != size as usize {
            return Err(Error::File(FileError::BadRequest));
        }
        Ok(())
    })();
    match read {
        Ok(()) => Ok((memory, size)),
        Err(error) => {
            let _ = crate::cap_delete(memory);
            Err(error)
        }
    }
}

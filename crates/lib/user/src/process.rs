//! The client side of the process manager's protocol
//! (`jarvis_proto::process`), for native programs such as init. Unix
//! programs use the C library instead.

use jarvis_proto::process::{self as proto, Block};
pub use jarvis_proto::process::{
    EXITED, Error as ProcessError, NO_HANG, SIGNALED, SLOT_ASSISTANT, SLOT_AUDIT, SLOT_NET,
    SLOT_PIPES, SLOT_ROOT, SLOT_SERVE, STARTED,
};

use crate::file::File;
use crate::{CapId, MessageBuffer, Received, Rights, SysError};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Sys(SysError),
    Process(ProcessError),
}

impl From<SysError> for Error {
    fn from(error: SysError) -> Self {
        Self::Sys(error)
    }
}

impl From<ProcessError> for Error {
    fn from(error: ProcessError) -> Self {
        Self::Process(error)
    }
}

/// How a Unix process ended: [`EXITED`] with its code, or [`SIGNALED`]
/// with the signal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Status {
    pub pid: u64,
    pub how: u64,
    pub value: u64,
}

/// A capability to the process manager.
#[derive(Clone, Copy, Debug)]
pub struct Manager {
    cap: CapId,
}

impl Manager {
    pub fn from_cap(cap: CapId) -> Self {
        Self { cap }
    }

    fn call(
        self,
        buffer: &mut MessageBuffer,
        op: u64,
        args: [u64; 3],
        pass: Option<CapId>,
        length: usize,
    ) -> Result<Received, Error> {
        self.call_passing(
            buffer,
            op,
            args,
            pass.map(|cap| (cap, Rights::SEND | Rights::GRANT)),
            length,
        )
    }

    fn call_passing(
        self,
        buffer: &mut MessageBuffer,
        op: u64,
        args: [u64; 3],
        pass: Option<(CapId, Rights)>,
        length: usize,
    ) -> Result<Received, Error> {
        let reply = buffer.call(self.cap, [op, args[0], args[1], args[2]], pass, length)?;
        ProcessError::check(reply.words[0])?;
        Ok(reply)
    }

    /// Starts `program` with `args`, `env`, working directory `directory`
    /// and the given files (slot and capability; copies are passed).
    /// Returns the process id.
    pub fn spawn(
        self,
        buffer: &mut MessageBuffer,
        program: File,
        args: &[&str],
        env: &[&str],
        directory: &str,
        files: &[(u64, CapId)],
    ) -> Result<u64, Error> {
        self.spawn_with(buffer, program, args, env, directory, files, &[])
    }

    /// [`spawn`](Self::spawn), also passing `special` capabilities with
    /// the given rights (such as an endpoint to serve on).
    #[allow(clippy::too_many_arguments)]
    pub fn spawn_with(
        self,
        buffer: &mut MessageBuffer,
        program: File,
        args: &[&str],
        env: &[&str],
        directory: &str,
        files: &[(u64, CapId)],
        special: &[(u64, CapId, Rights)],
    ) -> Result<u64, Error> {
        self.prepare(buffer, args, env, directory, files, special)?;
        let reply = self.call(buffer, proto::SPAWN_START, [0; 3], Some(program.cap()), 0)?;
        Ok(reply.words[1])
    }

    /// [`spawn_with`](Self::spawn_with) of the program found at `path`
    /// (absolute, from the root it gets): one linked dynamically needs
    /// it, because its dynamic linker reads the program from there.
    #[allow(clippy::too_many_arguments)]
    pub fn spawn_at(
        self,
        buffer: &mut MessageBuffer,
        program: File,
        path: &str,
        args: &[&str],
        env: &[&str],
        directory: &str,
        files: &[(u64, CapId)],
        special: &[(u64, CapId, Rights)],
    ) -> Result<u64, Error> {
        if path.len() > crate::syscall::MESSAGE_DATA_MAX {
            return Err(Error::Process(ProcessError::BadRequest));
        }
        self.prepare(buffer, args, env, directory, files, special)?;
        buffer.data_mut()[..path.len()].copy_from_slice(path.as_bytes());
        let reply = self.call(
            buffer,
            proto::SPAWN_START,
            [0; 3],
            Some(program.cap()),
            path.len(),
        )?;
        Ok(reply.words[1])
    }

    fn prepare(
        self,
        buffer: &mut MessageBuffer,
        args: &[&str],
        env: &[&str],
        directory: &str,
        files: &[(u64, CapId)],
        special: &[(u64, CapId, Rights)],
    ) -> Result<(), Error> {
        self.call(buffer, proto::SPAWN_BEGIN, [0; 3], None, 0)?;
        // The block goes in message-sized pieces.
        let mut pending = 0;
        let header = Block::header(args.len() as u32, env.len() as u32);
        let strings = args.iter().chain(env).chain(core::iter::once(&directory));
        let pieces = core::iter::once(&header[..])
            .chain(strings.flat_map(|string| [string.as_bytes(), &[0u8][..]]));
        for piece in pieces {
            for &byte in piece {
                if pending == buffer.data().len() {
                    self.call(buffer, proto::SPAWN_BLOCK, [0; 3], None, pending)?;
                    pending = 0;
                }
                buffer.data_mut()[pending] = byte;
                pending += 1;
            }
        }
        self.call(buffer, proto::SPAWN_BLOCK, [0; 3], None, pending)?;
        for &(slot, cap) in files {
            self.call(buffer, proto::SPAWN_FILE, [slot, 0, 0], Some(cap), 0)?;
        }
        for &(slot, cap, rights) in special {
            let pass = Some((cap, rights | Rights::GRANT));
            self.call_passing(
                buffer,
                proto::SPAWN_FILE,
                [slot, rights.bits() as u64, 0],
                pass,
                0,
            )?;
        }
        Ok(())
    }

    /// Starts `program` in place of the calling process, which keeps its
    /// process id and ends. Returns only on failure.
    pub fn exec(
        self,
        buffer: &mut MessageBuffer,
        program: File,
        args: &[&str],
        env: &[&str],
        directory: &str,
        files: &[(u64, CapId)],
    ) -> Error {
        match self.prepare(buffer, args, env, directory, files, &[]) {
            Ok(()) => match self.call(
                buffer,
                proto::SPAWN_START,
                [proto::REPLACE, 0, 0],
                Some(program.cap()),
                0,
            ) {
                Ok(_) => Error::Process(ProcessError::BadRequest),
                Err(error) => error,
            },
            Err(error) => error,
        }
    }

    /// For a process the manager started: copies its start block into
    /// `out` and returns its length.
    pub fn startup_block(self, buffer: &mut MessageBuffer, out: &mut [u8]) -> Result<usize, Error> {
        let mut offset = 0;
        loop {
            let reply = self.call(buffer, proto::STARTUP_BLOCK, [offset as u64, 0, 0], None, 0)?;
            let total = reply.words[1] as usize;
            if total > out.len() {
                return Err(Error::Process(ProcessError::NoSpace));
            }
            out[offset..offset + reply.length].copy_from_slice(&buffer.data()[..reply.length]);
            offset += reply.length;
            if offset >= total || reply.length == 0 {
                return Ok(total);
            }
        }
    }

    /// The `index`-th file the process started with: slot and capability.
    /// `None` past the last.
    pub fn startup_file(
        self,
        buffer: &mut MessageBuffer,
        index: u64,
    ) -> Result<Option<(u64, CapId)>, Error> {
        match self.call(buffer, proto::STARTUP_FILE, [index, 0, 0], None, 0) {
            Ok(reply) => Ok(reply.cap.map(|cap| (reply.words[1], cap))),
            Err(Error::Process(ProcessError::NotFound)) => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// Tells the manager the process has fetched everything.
    pub fn startup_done(self, buffer: &mut MessageBuffer) -> Result<(), Error> {
        self.call(buffer, proto::STARTUP_DONE, [0; 3], None, 0)
            .map(drop)
    }

    /// Waits for a child (`pid`, or any with -1) to end. With [`NO_HANG`]
    /// and none ended, the status's `pid` is 0.
    pub fn wait(self, buffer: &mut MessageBuffer, pid: i64, flags: u64) -> Result<Status, Error> {
        let reply = self.call(buffer, proto::WAIT, [pid as u64, flags, 0], None, 0)?;
        Ok(Status {
            pid: reply.words[1],
            how: reply.words[2],
            value: reply.words[3],
        })
    }

    /// Sends `signal` to `pid` (a negative id names a group).
    pub fn kill(self, buffer: &mut MessageBuffer, pid: i64, signal: u64) -> Result<(), Error> {
        self.call(buffer, proto::KILL, [pid as u64, signal, 0], None, 0)
            .map(drop)
    }
}

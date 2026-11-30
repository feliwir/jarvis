//! The client side of the terminal protocol (`jarvis_proto::tty`).

use core::sync::atomic::{AtomicU32, Ordering};

pub use jarvis_proto::tty::Error as TtyError;
use jarvis_proto::tty::{self as proto};

use crate::syscall::MAP_WRITE;
use crate::{CapId, Rights, SysError};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Sys(SysError),
    Tty(TtyError),
}

impl From<SysError> for Error {
    fn from(error: SysError) -> Self {
        Self::Sys(error)
    }
}

impl From<TtyError> for Error {
    fn from(error: TtyError) -> Self {
        Self::Tty(error)
    }
}

/// A session with the terminal server.
pub struct Terminal {
    cap: CapId,
    memory: CapId,
    area: u64,
}

impl Terminal {
    /// Connects through the server's connect capability, sharing a page
    /// mapped at `area`.
    pub fn connect(connect: CapId, area: u64) -> Result<Self, Error> {
        let memory = crate::memory_create(proto::AREA_PAGES)?;
        if let Err(error) = crate::map(memory, area, MAP_WRITE) {
            let _ = crate::cap_delete(memory);
            return Err(error.into());
        }
        let pass = Some((memory, Rights::READ | Rights::WRITE));
        let session = crate::call_endpoint(connect, [proto::CONNECT, 0, 0, 0], pass)
            .map_err(Error::from)
            .and_then(|reply| {
                TtyError::check(reply.words[0])?;
                reply.cap.ok_or(Error::Tty(TtyError::NoSession))
            });
        match session {
            Ok(cap) => Ok(Self { cap, memory, area }),
            Err(error) => {
                let _ = crate::unmap(area);
                let _ = crate::cap_delete(memory);
                Err(error)
            }
        }
    }

    fn call(&self, op: u64, args: [u64; 3]) -> Result<[u64; 3], Error> {
        let reply = crate::call_endpoint(self.cap, [op, args[0], args[1], args[2]], None)?;
        TtyError::check(reply.words[0])?;
        Ok([reply.words[1], reply.words[2], reply.words[3]])
    }

    fn data(&self) -> *mut u8 {
        (self.area + proto::DATA as u64) as *mut u8
    }

    fn counter(&self) -> &AtomicU32 {
        // SAFETY: the area is mapped for the session's lifetime and the
        // counter is an aligned `u32` at its start.
        unsafe { &*((self.area + proto::INPUT_COUNTER as u64) as *const AtomicU32) }
    }

    pub fn write(&self, bytes: &[u8]) -> Result<(), Error> {
        for chunk in bytes.chunks(proto::DATA_MAX) {
            // SAFETY: the data part of the area holds `DATA_MAX` bytes.
            unsafe { core::ptr::copy_nonoverlapping(chunk.as_ptr(), self.data(), chunk.len()) };
            self.call(proto::WRITE, [chunk.len() as u64, 0, 0])?;
        }
        Ok(())
    }

    /// Reads what is ready now. Returns the byte count, and whether the
    /// end of input was reached.
    pub fn try_read(&self, buffer: &mut [u8]) -> Result<(usize, bool), Error> {
        let len = buffer.len().min(proto::DATA_MAX);
        let [n, end, _] = self.call(proto::READ, [len as u64, 0, 0])?;
        let n = (n as usize).min(len);
        // SAFETY: as in `write`.
        unsafe { core::ptr::copy_nonoverlapping(self.data(), buffer.as_mut_ptr(), n) };
        Ok((n, end != 0))
    }

    /// Reads, waiting until something is ready. Returns 0 at the end of
    /// input.
    pub fn read(&self, buffer: &mut [u8]) -> Result<usize, Error> {
        loop {
            // Note the counter before asking, so input that arrives in
            // between is not slept through.
            let seen = self.counter().load(Ordering::Acquire);
            let (n, end) = self.try_read(buffer)?;
            if n > 0 || end || buffer.is_empty() {
                return Ok(n);
            }
            let _ = crate::futex_wait(self.counter().as_ptr(), seen);
        }
    }

    pub fn set_mode(&self, canonical: bool, echo: bool) -> Result<(), Error> {
        self.call(proto::SET_MODE, [canonical as u64, echo as u64, 0])
            .map(drop)
    }

    /// Whether input is line-edited, and whether it is echoed.
    pub fn mode(&self) -> Result<(bool, bool), Error> {
        let [canonical, echo, _] = self.call(proto::GET_MODE, [0; 3])?;
        Ok((canonical != 0, echo != 0))
    }

    pub fn disconnect(self) -> Result<(), Error> {
        let result = self.call(proto::DISCONNECT, [0; 3]).map(drop);
        let _ = crate::unmap(self.area);
        let _ = crate::cap_delete(self.memory);
        let _ = crate::cap_delete(self.cap);
        result
    }
}

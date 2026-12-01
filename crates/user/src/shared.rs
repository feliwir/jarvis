//! Buffers a server shares with its clients for large reads and writes
//! (`jarvis_proto::file::SHARE`).
//!
//! The server owns them: a client cannot pull one away while the server
//! copies, which would make the server fault. Each is handed to one open
//! file (identified by its badge) at a time and taken back, by revoking
//! the client's copy, when that file is closed. The memory for a buffer is
//! made the first time it is needed and then kept for reuse.

use crate::{CapId, Rights, SysError, cap_derive, cap_revoke, map, memory_create};

#[derive(Clone, Copy)]
struct Buffer {
    memory: CapId,
    /// The open file it is lent to.
    owner: Option<u64>,
}

/// At most `N` buffers.
pub struct SharedBuffers<const N: usize> {
    /// Where buffer `i` is mapped: `base + i * size`.
    base: u64,
    size: usize,
    /// The first `made` exist.
    buffers: [Option<Buffer>; N],
    made: usize,
}

impl<const N: usize> SharedBuffers<N> {
    /// Buffers of `size` bytes, mapped from `base` on.
    pub const fn new(base: u64, size: usize) -> Self {
        Self {
            base,
            size,
            buffers: [None; N],
            made: 0,
        }
    }

    /// Lends a buffer to the open file `badge`. Returns its id and a
    /// capability to pass to the client (with read and write rights); the
    /// server deletes its copy once passed.
    pub fn lend(&mut self, badge: u64) -> Result<(u64, CapId), SysError> {
        let free = self.buffers[..self.made]
            .iter()
            .position(|b| b.is_some_and(|b| b.owner.is_none()));
        let id = match free {
            Some(id) => id,
            None if self.made < N => {
                let memory = memory_create(self.size.div_ceil(4096) as u64)?;
                let address = self.base + (self.made * self.size) as u64;
                if let Err(error) = map(memory, address, jarvis_abi::syscall::MAP_WRITE) {
                    let _ = crate::cap_delete(memory);
                    return Err(error);
                }
                self.buffers[self.made] = Some(Buffer {
                    memory,
                    owner: None,
                });
                self.made += 1;
                self.made - 1
            }
            None => return Err(SysError::LimitReached),
        };
        // Whatever the last client's file left there is not this one's.
        let address = self.base + (id * self.size) as u64;
        // SAFETY: as in `get`; no client holds this buffer now.
        unsafe { core::ptr::write_bytes(address as *mut u8, 0, self.size) };
        let buffer = self.buffers[id].as_mut().expect("made above");
        let copy = cap_derive(
            buffer.memory,
            Rights::READ | Rights::WRITE | Rights::GRANT,
            0,
        )?;
        buffer.owner = Some(badge);
        Ok((id as u64, copy))
    }

    /// Buffer `id`, if it is lent to `badge`. The client may change it at
    /// any moment: its contents are untrusted input.
    pub fn get(&mut self, badge: u64, id: u64) -> Option<&mut [u8]> {
        let index = usize::try_from(id).ok()?;
        if self.buffers.get(index)?.as_ref()?.owner != Some(badge) {
            return None;
        }
        let address = self.base + (index * self.size) as u64;
        // SAFETY: the buffer is mapped there, writable, for as long as the
        // server runs: its memory is never deleted, and revoking only takes
        // the clients' copies.
        Some(unsafe { core::slice::from_raw_parts_mut(address as *mut u8, self.size) })
    }

    /// Takes back every buffer lent to `badge`: its file was closed.
    pub fn take_back(&mut self, badge: u64) {
        for buffer in self.buffers.iter_mut().flatten() {
            if buffer.owner == Some(badge) {
                // The clients' copies go, and with them their mappings.
                let _ = cap_revoke(buffer.memory);
                buffer.owner = None;
            }
        }
    }
}

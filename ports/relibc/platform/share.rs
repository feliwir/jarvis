//! Large reads and writes through a buffer shared with the file's server
//! (see `jarvis_proto::file::SHARE`), instead of a message per 4 KiB.
//!
//! A file gets its buffer the first time it is read or written in large
//! pieces, and keeps it until it is closed. Servers without buffers to
//! spare, or without support for them, say so once; the file then keeps
//! using messages. Threads using the same file take turns with its buffer.

use alloc::{sync::Arc, vec::Vec};

use jarvis_abi::CapId;
use jarvis_proto::file as proto;

use super::{ipc, kernel, vm};
use crate::error::Result;
use crate::header::errno::EINVAL;
use crate::sync::Mutex;

/// Reads and writes at least this large use a shared buffer.
pub const THRESHOLD: usize = 16 * 1024;

struct Buffer {
    /// The server's id for it.
    id: u64,
    address: u64,
    size: usize,
}

enum Share {
    Buffer(Arc<Mutex<Buffer>>),
    /// The server has none to give.
    Unavailable,
}

/// By file capability.
static SHARES: Mutex<Vec<(CapId, Share)>> = Mutex::new(Vec::new());

/// The file's buffer, asking the server for one the first time.
fn buffer(file: CapId) -> Option<Arc<Mutex<Buffer>>> {
    let mut shares = SHARES.lock();
    if let Some((_, share)) = shares.iter().find(|(cap, _)| *cap == file) {
        return match share {
            Share::Buffer(buffer) => Some(buffer.clone()),
            Share::Unavailable => None,
        };
    }
    let share = (|| {
        let reply = ipc::file_call(file, proto::SHARE, [0; 3], &[]).ok()?;
        let memory = reply.cap?;
        let size = (reply.words[2] as usize).min(proto::SHARE_SIZE);
        match vm::map_memory(memory, size) {
            Ok(address) => Some(Arc::new(Mutex::new(Buffer {
                id: reply.words[1],
                address,
                size,
            }))),
            Err(_) => {
                kernel::cap_delete(memory);
                None
            }
        }
    })();
    let found = share.clone();
    shares.push((
        file,
        share.map_or(Share::Unavailable, Share::Buffer),
    ));
    found
}

/// Reads into `out` through the shared buffer; `None` if the file has
/// none, so the caller uses messages.
pub fn read(file: CapId, out: &mut [u8]) -> Option<Result<usize>> {
    let shared = buffer(file)?;
    let buffer = shared.lock();
    let want = out.len().min(buffer.size);
    let reply = ipc::file_call(file, proto::READ_SHARED, [buffer.id, want as u64, 0], &[]);
    let result = reply.map(|reply| {
        let n = (reply.words[1] as usize).min(want);
        // SAFETY: the buffer is mapped there for as long as the file is
        // open, and this thread holds it.
        let shared = unsafe { core::slice::from_raw_parts(buffer.address as *const u8, n) };
        out[..n].copy_from_slice(shared);
        n
    });
    drop(buffer);
    rejected(file, result)
}

/// The result, unless the server did not recognise the buffer: then the
/// buffer is dropped and `None` has the caller use messages.
fn rejected(file: CapId, result: Result<usize>) -> Option<Result<usize>> {
    match result {
        Err(error) if error.0 == EINVAL => {
            forget(file);
            None
        }
        result => Some(result),
    }
}

/// Writes `bytes` through the shared buffer, a buffer's worth per call;
/// `None` if the file has none.
pub fn write(file: CapId, bytes: &[u8]) -> Option<Result<usize>> {
    let shared = buffer(file)?;
    let buffer = shared.lock();
    let mut done = 0;
    for chunk in bytes.chunks(buffer.size) {
        // SAFETY: as in `read`.
        let shared =
            unsafe { core::slice::from_raw_parts_mut(buffer.address as *mut u8, chunk.len()) };
        shared.copy_from_slice(chunk);
        match ipc::file_call(file, proto::WRITE_SHARED, [buffer.id, chunk.len() as u64, 0], &[]) {
            Ok(reply) => {
                let n = (reply.words[1] as usize).min(chunk.len());
                done += n;
                if n < chunk.len() {
                    break;
                }
            }
            Err(error) if done == 0 => {
                drop(buffer);
                return rejected(file, Err(error));
            }
            Err(_) => break,
        }
    }
    Some(Ok(done))
}

/// Gives up the file's buffer: the file is being closed. Its server takes
/// the memory back once the file is gone.
pub fn forget(file: CapId) {
    let removed = {
        let mut shares = SHARES.lock();
        let index = shares.iter().position(|(cap, _)| *cap == file);
        index.map(|index| shares.swap_remove(index).1)
    };
    if let Some(Share::Buffer(buffer)) = removed {
        let buffer = buffer.lock();
        let _ = vm::unmap(buffer.address, buffer.size);
    }
}

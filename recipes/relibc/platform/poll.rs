//! Waiting for files to be ready: `poll`, and what `epoll` builds on.
//!
//! Each file's server is asked whether the events are ready
//! (`jarvis_proto::file::WATCH`), passing it a copy of this thread's
//! notification with a bit of its own. A server with nothing ready keeps
//! the copy and signals it once something is; the thread then sleeps on
//! the notification until a bit comes or the time is up, and asks again.
//! Servers that do not know `WATCH` count as always ready.
//!
//! Copies a server keeps but never signals (because the thread stopped
//! waiting) are let go when they fire later or are pushed out; a late
//! signal only wakes the next wait early, which then asks again.

use core::cell::Cell;

use jarvis_abi::{CapId, Rights, syscall::NO_CAP};
use jarvis_proto::file as proto;

use super::{fd, ipc, kernel};
use crate::{
    error::{Errno, Result},
    header::errno::ENOTTY,
};

/// This thread's notification, made on first use.
#[thread_local]
static NOTIFICATION: Cell<u64> = Cell::new(NO_CAP);

fn notification() -> Result<CapId> {
    if let Some(cap) = CapId::from_raw(NOTIFICATION.get()) {
        return Ok(cap);
    }
    let cap = kernel::notification_create()?;
    NOTIFICATION.set(cap.to_raw());
    Ok(cap)
}

/// What is ready on the file behind `fd` among `events` (`proto::READABLE`
/// and so on). If nothing is, the server signals bit `bit` of this
/// thread's notification once something is.
pub fn watch(fd: core::ffi::c_int, events: u64, bit: u32) -> Result<u64> {
    // An epoll instance is ready when a file it watches is.
    if let Some(ready) = super::epoll::readiness(fd, bit) {
        return ready.map(|ready| ready & events);
    }
    let file = fd::cap(fd)?;
    let copy = kernel::cap_derive(notification()?, Rights::SEND | Rights::GRANT, 1 << (bit % 64))?;
    let reply = ipc::call_raw(file, proto::WATCH, [events, 0, 0], &[], Some(copy));
    kernel::cap_delete(copy);
    let reply = reply?;
    match proto::Error::check(reply.words[0]) {
        Ok(()) => Ok(reply.words[1]),
        // Does not know WATCH: always ready, as files are.
        Err(error) if ipc::file_errno(error) == Errno(ENOTTY) => {
            Ok(events & (proto::READABLE | proto::WRITABLE))
        }
        Err(error) => Err(ipc::file_errno(error)),
    }
}

/// A deadline in ticks for a timeout in milliseconds; `None` for no
/// timeout (negative), `Some(now)` for not waiting at all (0).
pub fn deadline(timeout_ms: i64) -> Option<u64> {
    if timeout_ms < 0 {
        return None;
    }
    let info = kernel::info();
    let hz = info.tick_hz.max(1) as u64;
    Some(info.ticks + (timeout_ms as u64 * hz).div_ceil(1000))
}

/// Sleeps until a watched file may be ready or `deadline` passes. Returns
/// false once the deadline has passed.
pub fn wait(deadline: Option<u64>) -> Result<bool> {
    if let Some(deadline) = deadline
        && kernel::info().ticks >= deadline
    {
        return Ok(false);
    }
    let bits = kernel::notification_wait(notification()?, deadline)?;
    Ok(bits != 0 || deadline.is_none_or(|deadline| kernel::info().ticks < deadline))
}

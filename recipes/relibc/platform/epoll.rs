//! epoll, on the same readiness reports as `poll` (see `poll`).
//!
//! An epoll instance is a descriptor whose capability is a notification of
//! its own (so `close` works as for any file); the interest list lives
//! here, by that capability. Readiness is level-triggered; `EPOLLONESHOT`
//! disables an entry once it is reported, `EPOLLET` is taken as level.

use alloc::vec::Vec;

use super::{
    super::{PalEpoll, types::c_int},
    Sys, fd, kernel, poll,
};
use crate::{
    error::{Errno, Result},
    header::{
        bits_sigset_t::sigset_t,
        errno::{EBADF, EEXIST, EINVAL, ENOENT},
        sys_epoll::{
            EPOLL_CLOEXEC, EPOLL_CTL_ADD, EPOLL_CTL_DEL, EPOLL_CTL_MOD, EPOLLERR, EPOLLHUP, EPOLLIN,
            EPOLLONESHOT, EPOLLOUT, EPOLLRDNORM, EPOLLWRNORM, epoll_data, epoll_event,
        },
    },
    sync::Mutex,
};
use jarvis_proto::file as proto;

struct Interest {
    fd: c_int,
    events: u32,
    data: u64,
}

/// Interest lists, by the instance's capability handle.
static INSTANCES: Mutex<Vec<(u64, Vec<Interest>)>> = Mutex::new(Vec::new());

fn instance(epfd: c_int) -> Result<u64> {
    let cap = fd::cap(epfd)?.to_raw();
    if INSTANCES.lock().iter().any(|(handle, _)| *handle == cap) {
        Ok(cap)
    } else {
        Err(Errno(EINVAL))
    }
}

/// If `fd` is an epoll instance: whether any file it watches is ready
/// (`READABLE`), with each asked to signal `bit` of the caller's
/// notification once it is. `None` for other descriptors.
pub fn readiness(fd: c_int, bit: u32) -> Option<Result<u64>> {
    let handle = instance(fd).ok()?;
    let interests: Vec<(c_int, u32)> = INSTANCES
        .lock()
        .iter()
        .find(|(h, _)| *h == handle)
        .map(|(_, list)| list.iter().map(|i| (i.fd, i.events)).collect())?;
    for (target, wanted) in interests {
        let mut asked = 0;
        if wanted & (EPOLLIN | EPOLLRDNORM) != 0 {
            asked |= proto::READABLE;
        }
        if wanted & (EPOLLOUT | EPOLLWRNORM) != 0 {
            asked |= proto::WRITABLE;
        }
        if asked == 0 {
            continue;
        }
        match poll::watch(target, asked | proto::HANGUP, bit) {
            Ok(0) => {}
            Ok(_) | Err(_) => return Some(Ok(proto::READABLE)),
        }
    }
    Some(Ok(0))
}

impl PalEpoll for Sys {
    fn epoll_create1(flags: c_int) -> Result<c_int> {
        let cap = kernel::notification_create()?;
        {
            let mut instances = INSTANCES.lock();
            // A handle reused after an instance was closed starts empty.
            instances.retain(|(handle, _)| *handle != cap.to_raw());
            instances.push((cap.to_raw(), Vec::new()));
        }
        fd::insert(
            fd::Fd {
                cap,
                cloexec: flags & EPOLL_CLOEXEC != 0,
                path: None,
                memory: None,
            },
            0,
        )
    }

    fn epoll_ctl(epfd: c_int, op: c_int, target: c_int, event: Option<&mut epoll_event>) -> Result<()> {
        let handle = instance(epfd)?;
        if fd::cap(target).is_err() {
            return Err(Errno(EBADF));
        }
        let mut instances = INSTANCES.lock();
        let (_, list) = instances.iter_mut().find(|(h, _)| *h == handle).ok_or(Errno(EINVAL))?;
        let position = list.iter().position(|i| i.fd == target);
        match op {
            EPOLL_CTL_ADD | EPOLL_CTL_MOD => {
                let event = event.ok_or(Errno(EINVAL))?;
                // SAFETY: every field of the union is plain data.
                let data = unsafe { event.data.u64 };
                let interest = Interest {
                    fd: target,
                    events: event.events,
                    data,
                };
                match (op, position) {
                    (EPOLL_CTL_ADD, Some(_)) => return Err(Errno(EEXIST)),
                    (EPOLL_CTL_ADD, None) => list.push(interest),
                    (_, Some(index)) => list[index] = interest,
                    (_, None) => return Err(Errno(ENOENT)),
                }
            }
            EPOLL_CTL_DEL => {
                list.remove(position.ok_or(Errno(ENOENT))?);
            }
            _ => return Err(Errno(EINVAL)),
        }
        Ok(())
    }

    fn epoll_pwait(epfd: c_int, events: &mut [epoll_event], timeout: c_int, _sigmask: Option<&sigset_t>) -> Result<usize> {
        let handle = instance(epfd)?;
        if events.is_empty() {
            return Err(Errno(EINVAL));
        }
        let deadline = poll::deadline(timeout as i64);
        loop {
            // A copy, so the list is not locked while servers are asked.
            let interests: Vec<(c_int, u32, u64)> = INSTANCES
                .lock()
                .iter()
                .find(|(h, _)| *h == handle)
                .map(|(_, list)| list.iter().map(|i| (i.fd, i.events, i.data)).collect())
                .ok_or(Errno(EBADF))?;
            let mut count = 0;
            for (index, &(target, wanted, data)) in interests.iter().enumerate() {
                if count == events.len() {
                    break;
                }
                let mut asked = proto::HANGUP;
                if wanted & (EPOLLIN | EPOLLRDNORM) != 0 {
                    asked |= proto::READABLE;
                }
                if wanted & (EPOLLOUT | EPOLLWRNORM) != 0 {
                    asked |= proto::WRITABLE;
                }
                if wanted & (EPOLLIN | EPOLLOUT | EPOLLRDNORM | EPOLLWRNORM) == 0 {
                    continue;
                }
                let got = match poll::watch(target, asked, index as u32) {
                    Ok(now) => {
                        let mut got = 0;
                        if now & proto::READABLE != 0 {
                            got |= wanted & (EPOLLIN | EPOLLRDNORM);
                        }
                        if now & proto::WRITABLE != 0 {
                            got |= wanted & (EPOLLOUT | EPOLLWRNORM);
                        }
                        if now & proto::HANGUP != 0 {
                            got |= EPOLLHUP;
                        }
                        got
                    }
                    Err(_) => EPOLLERR,
                };
                if got != 0 {
                    events[count] = epoll_event {
                        events: got,
                        data: epoll_data { u64: data },
                        ..Default::default()
                    };
                    count += 1;
                    if wanted & EPOLLONESHOT != 0 {
                        let mut instances = INSTANCES.lock();
                        if let Some((_, list)) = instances.iter_mut().find(|(h, _)| *h == handle)
                            && let Some(interest) = list.iter_mut().find(|i| i.fd == target)
                        {
                            interest.events = 0;
                        }
                    }
                }
            }
            if count > 0 || !poll::wait(deadline)? {
                return Ok(count);
            }
        }
    }
}

//! Signals, as far as Jarvis has them: handlers are recorded, a process
//! raising a signal at itself runs its handler, and a signal sent to
//! another process ends it.

#![expect(deprecated)]

use super::{
    super::{
        PalSignal,
        types::{c_int, pid_t},
    },
    Sys, process,
};
use crate::platform::Pal;
use crate::{
    error::{Errno, Result},
    header::{
        bits_sigset_t::sigset_t,
        bits_timespec::timespec,
        errno::{EAGAIN, EINTR, EINVAL, ENOSYS},
        signal::{sigaction, siginfo_t, sigval, stack_t},
        sys_time::itimerval,
    },
};

const SIGNALS: usize = 65;

/// What `sigaction` set for a signal: handler address, flags, mask.
#[derive(Clone, Copy)]
struct Action {
    handler: usize,
    flags: c_int,
    mask: sigset_t,
}

struct Signals {
    actions: [Action; SIGNALS],
    mask: sigset_t,
}

static SIGNALS_STATE: spin::Mutex<Signals> = spin::Mutex::new(Signals {
    actions: [Action {
        handler: 0,
        flags: 0,
        mask: 0,
    }; SIGNALS],
    mask: 0,
});

fn index(sig: c_int) -> Result<usize> {
    usize::try_from(sig)
        .ok()
        .filter(|&i| i > 0 && i < SIGNALS)
        .ok_or(Errno(EINVAL))
}

impl PalSignal for Sys {
    fn getitimer(_which: c_int, out: &mut itimerval) -> Result<()> {
        // SAFETY: plain data.
        *out = unsafe { core::mem::zeroed() };
        Ok(())
    }

    fn kill(pid: pid_t, sig: c_int) -> Result<()> {
        if pid == process::pid() && sig != 0 {
            return Self::raise(sig);
        }
        process::kill(pid, sig)
    }

    fn sigqueue(pid: pid_t, sig: c_int, _val: sigval) -> Result<()> {
        Self::kill(pid, sig)
    }

    fn killpg(pgrp: pid_t, sig: c_int) -> Result<()> {
        process::kill(-pgrp, sig)
    }

    fn raise(sig: c_int) -> Result<()> {
        let action = SIGNALS_STATE.lock().actions[index(sig)?];
        match action.handler {
            // Ignored.
            1 => Ok(()),
            address if address > 1 => {
                // SAFETY: the address came from `sigaction` as a handler.
                let handler: extern "C" fn(c_int) = unsafe { core::mem::transmute(address) };
                handler(sig);
                Ok(())
            }
            // Default action: end the process, reported as this signal.
            _ => {
                let _ = process::kill(process::pid(), sig);
                Sys::exit(128 + sig)
            }
        }
    }

    fn setitimer(_which: c_int, _new: &itimerval, _old: Option<&mut itimerval>) -> Result<()> {
        Err(Errno(ENOSYS))
    }

    fn sigaction(sig: c_int, act: Option<&sigaction>, oact: Option<&mut sigaction>) -> Result<()> {
        let index = index(sig)?;
        let mut state = SIGNALS_STATE.lock();
        let old = state.actions[index];
        if let Some(act) = act {
            state.actions[index] = Action {
                handler: act.sa_handler.map_or(0, |f| f as usize),
                flags: act.sa_flags,
                mask: act.sa_mask,
            };
        }
        if let Some(oact) = oact {
            oact.sa_handler = (old.handler != 0).then(|| {
                // SAFETY: the address came from a handler, or is 1
                // (ignore), which callers only compare.
                unsafe { core::mem::transmute::<usize, extern "C" fn(c_int)>(old.handler) }
            });
            oact.sa_flags = old.flags;
            oact.sa_mask = old.mask;
        }
        Ok(())
    }

    unsafe fn sigaltstack(_ss: Option<&stack_t>, _old_ss: Option<&mut stack_t>) -> Result<()> {
        Ok(())
    }

    fn sigpending(set: &mut sigset_t) -> Result<()> {
        *set = 0;
        Ok(())
    }

    fn sigprocmask(how: c_int, set: Option<&sigset_t>, oset: Option<&mut sigset_t>) -> Result<()> {
        use crate::header::signal::{SIG_BLOCK, SIG_SETMASK, SIG_UNBLOCK};
        let mut state = SIGNALS_STATE.lock();
        if let Some(oset) = oset {
            *oset = state.mask;
        }
        if let Some(&set) = set {
            state.mask = match how {
                SIG_BLOCK => state.mask | set,
                SIG_UNBLOCK => state.mask & !set,
                SIG_SETMASK => set,
                _ => return Err(Errno(EINVAL)),
            };
        }
        Ok(())
    }

    fn sigsuspend(_mask: &sigset_t) -> Errno {
        Errno(EINTR)
    }

    fn sigtimedwait(_set: &sigset_t, _sig: Option<&mut siginfo_t>, _tp: Option<&timespec>) -> Result<c_int> {
        Err(Errno(EAGAIN))
    }
}

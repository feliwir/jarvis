//! `ioctl` on Jarvis: terminal control through the file protocol.

use crate::{
    error::{Errno, Result},
    header::{
        bits_winsize::winsize,
        errno::ENOTTY,
        fcntl,
        sys_ioctl::constants::{
            FIONBIO, TCFLSH, TCGETS, TCSBRK, TCSETS, TCSETSF, TCSETSW, TCXONC, TIOCGPGRP,
            TIOCGWINSZ, TIOCSCTTY, TIOCSPGRP, TIOCSWINSZ,
        },
        termios::{self as tty, tcflag_t, termios as Termios},
    },
    platform::{
        Pal, Sys, sys,
        types::{c_int, c_ulong, c_ulonglong, c_void, pid_t},
    },
};

/// The settings last set, so that what Jarvis terminals do not keep comes
/// back as it was set.
static SETTINGS: spin::Mutex<Option<Termios>> = spin::Mutex::new(None);

fn default_settings() -> Termios {
    // SAFETY: plain data.
    let mut value: Termios = unsafe { core::mem::zeroed() };
    value.c_iflag = (tty::ICRNL | tty::IXON) as tcflag_t;
    value.c_oflag = (tty::OPOST | tty::ONLCR) as tcflag_t;
    value.c_cflag = (tty::CS8 | tty::CREAD | tty::B38400) as tcflag_t;
    value.c_lflag = (tty::ISIG | tty::ICANON | tty::ECHO | tty::ECHOE
        | tty::ECHOK | tty::IEXTEN) as tcflag_t;
    value.c_cc[tty::VINTR] = 3;
    value.c_cc[tty::VERASE] = 0x7f;
    value.c_cc[tty::VKILL] = 0x15;
    value.c_cc[tty::VEOF] = 4;
    value.c_cc[tty::VMIN] = 1;
    value
}

pub unsafe fn ioctl_inner(fd: c_int, request: c_ulong, out: *mut c_void) -> Result<c_int> {
    match request {
        FIONBIO => {
            let mut flags = Sys::fcntl(fd, fcntl::F_GETFL, 0)?;
            flags = if unsafe { *out.cast::<c_int>() } == 0 {
                flags & !fcntl::O_NONBLOCK
            } else {
                flags | fcntl::O_NONBLOCK
            };
            Sys::fcntl(fd, fcntl::F_SETFL, flags as c_ulonglong)?;
        }
        TCGETS => {
            let mode = sys::terminal_mode(fd)?;
            // SAFETY: `termios` is plain data.
            let mut value = SETTINGS
                .lock()
                .as_ref()
                .map(|saved| unsafe { core::ptr::read(saved) })
                .unwrap_or_else(default_settings);
            let canonical = tty::ICANON as tcflag_t;
            let echo = tty::ECHO as tcflag_t;
            value.c_lflag &= !(canonical | echo);
            if mode & jarvis_proto::file::TTY_CANONICAL != 0 {
                value.c_lflag |= canonical;
            }
            if mode & jarvis_proto::file::TTY_ECHO != 0 {
                value.c_lflag |= echo;
            }
            unsafe { out.cast::<Termios>().write(value) };
        }
        TCSETS | TCSETSW | TCSETSF => {
            let value = unsafe { out.cast::<Termios>().read() };
            let mut mode = 0;
            if value.c_lflag & tty::ICANON as tcflag_t != 0 {
                mode |= jarvis_proto::file::TTY_CANONICAL;
            }
            if value.c_lflag & tty::ECHO as tcflag_t != 0 {
                mode |= jarvis_proto::file::TTY_ECHO;
            }
            sys::set_terminal_mode(fd, mode)?;
            *SETTINGS.lock() = Some(value);
        }
        TIOCGWINSZ => {
            let (rows, columns) = sys::terminal_size(fd)?;
            // `winsize` is rows, columns and two pixel sizes, all `u16`.
            const _: () = assert!(core::mem::size_of::<winsize>() == 8);
            unsafe { out.cast::<[u16; 4]>().write([rows, columns, 0, 0]) };
        }
        TIOCGPGRP => {
            sys::terminal_mode(fd)?;
            let group = Sys::getpgid(0)?;
            unsafe { out.cast::<pid_t>().write(group) };
        }
        TCFLSH | TCSBRK | TCXONC | TIOCSCTTY | TIOCSPGRP | TIOCSWINSZ => {
            sys::terminal_mode(fd)?;
        }
        _ => return Err(Errno(ENOTTY)),
    }
    Ok(0)
}

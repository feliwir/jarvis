//! Runtime for native userspace programs.
//!
//! A program defines `_start` (see [`jarvis_abi::syscall`] for what the
//! kernel passes it) and uses the functions here to talk to the kernel.
#![no_std]

use core::fmt;

pub use jarvis_abi::syscall::{self, SysError};
use jarvis_abi::syscall::{MESSAGE_WORDS, NO_CAP};
pub use jarvis_abi::{CapId, Rights};

/// Makes a system call: number and six arguments in, status and six values
/// out.
#[cfg(target_arch = "x86_64")]
pub fn raw_syscall(number: u64, args: [u64; 6]) -> (u64, [u64; 6]) {
    let status;
    let mut values = args;
    // SAFETY: the kernel treats every argument as untrusted, touches only
    // these registers, and does not use the caller's stack.
    unsafe {
        core::arch::asm!(
            "int 0x80",
            inlateout("rax") number => status,
            inlateout("rdi") values[0],
            inlateout("rsi") values[1],
            inlateout("rdx") values[2],
            inlateout("r10") values[3],
            inlateout("r8") values[4],
            inlateout("r9") values[5],
            options(nostack),
        );
    }
    (status, values)
}

fn call(number: u64, args: [u64; 6]) -> Result<[u64; 6], SysError> {
    let (status, values) = raw_syscall(number, args);
    SysError::check(status).map(|()| values)
}

/// Writes to the kernel debug console. At most
/// [`syscall::DEBUG_WRITE_MAX`] bytes of UTF-8.
pub fn debug_write(console: CapId, text: &str) -> Result<(), SysError> {
    call(
        syscall::DEBUG_WRITE,
        [
            console.to_raw(),
            text.as_ptr() as u64,
            text.len() as u64,
            0,
            0,
            0,
        ],
    )
    .map(drop)
}

pub fn yield_now() {
    let _ = call(syscall::YIELD, [0; 6]);
}

pub fn exit(code: u64) -> ! {
    loop {
        let _ = call(syscall::EXIT, [code, 0, 0, 0, 0, 0]);
    }
}

/// Sends `words` over `endpoint` and waits until a receiver has taken them.
/// With `pass`, the receiver also gets a copy of that capability, reduced
/// to the given rights.
pub fn send(
    endpoint: CapId,
    words: [u64; MESSAGE_WORDS],
    pass: Option<(CapId, Rights)>,
) -> Result<(), SysError> {
    let pass = pass.map_or(NO_CAP, |(cap, rights)| syscall::pack_transfer(cap, rights));
    let [a, b, c, d] = words;
    call(syscall::SEND, [endpoint.to_raw(), a, b, c, d, pass]).map(drop)
}

#[derive(Debug)]
pub struct Received {
    /// Identifies which capability the sender used; set by whoever handed
    /// it out, not by the sender.
    pub badge: u64,
    pub words: [u64; MESSAGE_WORDS],
    pub cap: Option<CapId>,
}

/// Waits for a message on `endpoint`.
pub fn recv(endpoint: CapId) -> Result<Received, SysError> {
    let [badge, a, b, c, d, cap] = call(syscall::RECV, [endpoint.to_raw(), 0, 0, 0, 0, 0])?;
    Ok(Received {
        badge,
        words: [a, b, c, d],
        cap: CapId::from_raw(cap),
    })
}

/// Formats into a fixed buffer for [`debug_write`]; output that does not
/// fit is cut off.
pub struct LineBuffer {
    bytes: [u8; syscall::DEBUG_WRITE_MAX],
    len: usize,
}

impl Default for LineBuffer {
    fn default() -> Self {
        Self {
            bytes: [0; syscall::DEBUG_WRITE_MAX],
            len: 0,
        }
    }
}

impl LineBuffer {
    pub fn as_str(&self) -> &str {
        // Only whole `str`s are appended, cut at character boundaries.
        core::str::from_utf8(&self.bytes[..self.len]).unwrap_or("")
    }
}

impl fmt::Write for LineBuffer {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        let mut take = text.len().min(self.bytes.len() - self.len);
        while !text.is_char_boundary(take) {
            take -= 1;
        }
        self.bytes[self.len..self.len + take].copy_from_slice(&text.as_bytes()[..take]);
        self.len += take;
        Ok(())
    }
}

/// Formats and writes one line to the debug console through `console`.
#[macro_export]
macro_rules! println {
    ($console:expr, $($arg:tt)*) => {{
        use core::fmt::Write as _;
        let mut line = $crate::LineBuffer::default();
        let _ = write!(line, $($arg)*);
        $crate::debug_write($console, line.as_str())
    }};
}

/// Exit code of a program that panicked.
pub const PANIC_EXIT_CODE: u64 = 0xdead;

#[cfg(target_os = "none")]
#[panic_handler]
fn panic(_info: &core::panic::PanicInfo) -> ! {
    exit(PANIC_EXIT_CODE)
}

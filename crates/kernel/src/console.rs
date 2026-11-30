//! Kernel debug console.

use core::fmt;

/// Writes to the architecture's debug console.
///
/// Needs no lock yet: the kernel runs on one CPU with interrupts off.
pub struct Console;

impl fmt::Write for Console {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for byte in s.bytes() {
            if byte == b'\n' {
                crate::arch::console_putc(b'\r');
            }
            crate::arch::console_putc(byte);
        }
        Ok(())
    }
}

#[macro_export]
macro_rules! kprintln {
    ($($arg:tt)*) => {{
        use core::fmt::Write as _;
        let _ = writeln!($crate::console::Console, $($arg)*);
    }};
}

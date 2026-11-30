//! Everything that depends on the CPU architecture or the boot protocol.
//!
//! Each architecture module provides the same items:
//!
//! - `NAME: &str`
//! - `console_putc(u8)`: blocking write to the debug console
//! - `shutdown(success: bool) -> !`: power off, or halt where that is impossible
//! - `halt() -> !`: stop this CPU for good
//! - `start_timer(hz)`: periodic interrupt that calls [`crate::time::tick`]
//! - `interrupts_enable()`
//! - `self_check()`: exercise the trap path on the running machine
//!
//! and calls [`crate::kmain`] once the machine is in a state where portable
//! Rust can run: traps are handled, interrupts are still off.

#[cfg(target_arch = "x86_64")]
mod x86_64;
#[cfg(target_arch = "x86_64")]
pub use x86_64::*;

/// What the boot code learned before handing over to [`crate::kmain`].
pub struct BootInfo {
    /// Bytes of RAM free for the kernel to manage.
    pub usable_bytes: u64,
    /// Number of separate usable RAM regions.
    pub usable_regions: usize,
}

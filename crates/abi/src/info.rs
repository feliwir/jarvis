//! The system information page.
//!
//! The kernel maps one page, read-only, at [`ADDRESS`] in every process and
//! keeps it up to date, so programs can read the time and a few counters
//! without a system call. Fields can change at any moment; read them with
//! volatile reads.

/// Where the page is mapped in every process.
pub const ADDRESS: u64 = 0x0000_7fff_fff0_0000;
/// Value of [`SystemInfo::layout`] for this definition.
pub const LAYOUT: u32 = 2;

#[repr(C)]
pub struct SystemInfo {
    /// Changes whenever fields are added; older readers stop at [`LAYOUT`].
    pub layout: u32,
    /// Timer interrupts per second.
    pub tick_hz: u32,
    /// Timer interrupts since boot.
    pub ticks: u64,
    /// Physical frames not in use.
    pub free_frames: u64,
    /// Times the timer took the CPU from one thread to give it to another.
    pub preemptions: u64,
    /// Times the CPU had nothing to run and waited for an interrupt.
    pub idle_waits: u64,
    /// Seconds since 1970-01-01 00:00 UTC at tick 0, from the real-time
    /// clock; 0 if it could not be read.
    pub boot_time: u64,
}

const _: () = assert!(size_of::<SystemInfo>() <= 4096);

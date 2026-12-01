//! The system information page.
//!
//! The kernel maps one page, read-only, at [`ADDRESS`] in every process and
//! keeps it up to date, so programs can read the time and a few counters
//! without a system call. Fields can change at any moment; read them with
//! volatile reads.

/// Where the page is mapped in every process.
pub const ADDRESS: u64 = 0x0000_7fff_fff0_0000;
/// Value of [`SystemInfo::layout`] for this definition.
pub const LAYOUT: u32 = 4;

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
    /// Processors the kernel runs threads on. From layout 3.
    pub cpus: u64,
    /// Threads ready to run that no processor runs or is about to: 0 means
    /// a yield has nothing to give way to, so a program can skip the
    /// system call and only pause ([`YIELD_PAUSE`]). From layout 4.
    pub unserved: u64,
}

/// How long a yield with nothing to give way to should take, in
/// time-stamp counter cycles (some 2 µs at a few GHz), about as long as
/// one takes on Linux. Parallel programs spin on yields for a fixed number
/// of rounds before they sleep (rayon yields 32 times), and sleeping costs
/// two system calls and a wake-up; a yield that returned at once would
/// make those rounds too short to bridge the gap between two parallel
/// steps. (With candle on 16 processors: 21 tokens/s without the pause,
/// 32 with.)
pub const YIELD_PAUSE: u64 = 10_000;

/// Whether a yield now has nothing to give way to, read from the page
/// without copying all of it.
///
/// # Safety
/// The page must be mapped at [`ADDRESS`], as it is in every process.
pub unsafe fn nothing_to_yield_to() -> bool {
    let page = ADDRESS as *const SystemInfo;
    // SAFETY: forwarded to the caller; the kernel writes whole fields.
    unsafe {
        (&raw const (*page).layout).read_volatile() >= 4
            && (&raw const (*page).unserved).read_volatile() == 0
    }
}

const _: () = assert!(size_of::<SystemInfo>() <= 4096);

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
//! - `KERNEL_HEAP_BASE`: start of the virtual range reserved for the heap
//! - `paging::{map_page, unmap_page, translate}`: edit the kernel address
//!   space one page at a time
//!
//! and calls [`crate::kmain`] once the machine is in a state where portable
//! Rust can run: traps are handled, interrupts are still off.

#[cfg(target_arch = "x86_64")]
mod x86_64;
#[cfg(target_arch = "x86_64")]
pub use x86_64::*;

/// Size of a page and of a physical frame, on every supported architecture.
pub const PAGE_SIZE: u64 = 4096;

/// A range of physical memory.
#[derive(Clone, Copy, Default)]
pub struct MemRegion {
    pub base: u64,
    pub length: u64,
}

/// What the boot code learned before handing over to [`crate::kmain`].
pub struct BootInfo {
    /// RAM free for the kernel to manage. Page-aligned and non-overlapping.
    pub usable: [MemRegion; BootInfo::MAX_REGIONS],
    pub usable_count: usize,
    /// Physical address `p` in usable RAM is mapped at `direct_map_offset + p`.
    pub direct_map_offset: u64,
}

impl BootInfo {
    pub const MAX_REGIONS: usize = 64;

    pub fn usable(&self) -> &[MemRegion] {
        &self.usable[..self.usable_count]
    }
}

/// Permissions for a kernel mapping. Readable is implied.
#[derive(Clone, Copy)]
pub struct MapFlags {
    pub writable: bool,
    pub executable: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MapError {
    /// No frame was available for a page table.
    OutOfFrames,
    AlreadyMapped,
    /// The address lies inside a large-page mapping.
    LargePage,
}

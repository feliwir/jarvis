//! Everything that depends on the CPU architecture or the boot protocol.
//!
//! Each architecture module provides the same items:
//!
//! - `NAME: &str`
//! - `console_putc(u8)`: blocking write to the debug console (reading it
//!   is a driver's business, in userspace)
//! - `shutdown(success: bool) -> !`: power off, or halt where that is impossible
//! - `halt() -> !`: stop this CPU for good
//! - `is_device_range(base, length)`: whether a physical range is free of
//!   RAM, so it may be mapped as device memory
//! - `start_timer(hz)`: periodic interrupt that calls [`crate::time::tick`]
//!   and [`crate::sys::on_timer`]; other interrupts call
//!   [`crate::sys::on_irq`]
//! - `irq_line_assignable`, `irq_mask`, `irq_unmask`: interrupt lines for
//!   userspace drivers
//! - `port_read`, `port_write`, `port_reserved`, `PORT_COUNT`: I/O ports,
//!   where the architecture has them
//! - `Context`: saved registers of a thread, with `user`, `idle`,
//!   `syscall` and `set_result`
//! - `FpuState`: saved floating-point registers, with `save` and `restore`
//! - `set_thread_pointer(u64)`
//! - `resume(&Context) -> !`: start running a context
//! - `USER_STACK_TOP`, `ELF_MACHINE`
//! - `self_check()`: exercise the trap path on the running machine
//! - `KERNEL_HEAP_BASE`: start of the virtual range reserved for the heap
//! - `USER_END`: first address above the user half of an address space
//! - `paging::AddressSpace`: create, edit, activate and destroy page tables
//! - processors: `cpu_count()`, `cpu_index()`,
//!   `start_other_cpus()` (each then calls [`crate::sys::enter_secondary`]),
//!   `wake_cpus(mask)` (which calls [`crate::sys::on_wakeup`] there),
//!   `shoot_down(mask, evict root)` and `poll_requests()` (see the x86_64
//!   `smp` module); every processor's timer calls [`crate::sys::on_timer`],
//!   the first one's also [`crate::time::tick`]
//! - `yield_pause()`: wait as long as a yield with nothing to switch to
//!   should take
//! - `missing_page(&Fault)`: whether a fault is a user access to an
//!   unmapped page, which the kernel may fill in
//!
//! and calls [`crate::kmain`] once the machine is in a state where portable
//! Rust can run: traps are handled, interrupts are still off.

#[cfg(all(target_arch = "x86_64", target_os = "none"))]
mod x86_64;
#[cfg(all(target_arch = "x86_64", target_os = "none"))]
pub use x86_64::*;

// Not a machine: the kernel's logic as a program on the development
// machine, for tests.
#[cfg(not(target_os = "none"))]
mod host;
#[cfg(not(target_os = "none"))]
pub use host::*;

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
    /// Files loaded with the kernel, in boot-configuration order.
    /// File name and contents of each.
    pub modules: [(&'static str, &'static [u8]); BootInfo::MAX_MODULES],
    pub module_count: usize,
    /// The kernel command line from the boot configuration.
    pub command_line: &'static str,
    /// The screen the firmware set up, if any.
    pub framebuffer: jarvis_abi::boot::Framebuffer,
}

impl BootInfo {
    pub const MAX_REGIONS: usize = 64;
    /// What the boot table has room for beside the kernel's own entries.
    pub const MAX_MODULES: usize = 40;

    pub fn modules(&self) -> &[(&'static str, &'static [u8])] {
        &self.modules[..self.module_count]
    }

    pub fn usable(&self) -> &[MemRegion] {
        &self.usable[..self.usable_count]
    }
}

/// Permissions for a kernel mapping. Readable is implied.
#[derive(Clone, Copy)]
pub struct MapFlags {
    pub writable: bool,
    pub executable: bool,
    /// Reachable from user mode. Must be set exactly for addresses below
    /// `USER_END`.
    pub user: bool,
    /// Device registers: uncached, and never used as a system-call buffer.
    pub device: bool,
    /// With `device`: write-combining rather than uncached (framebuffers).
    pub write_combining: bool,
    /// With `device`: cached like memory. For a device's window onto
    /// memory of the host (what a GPU maps for the guest), not registers.
    pub cached: bool,
}

impl MapFlags {
    pub const KERNEL_DATA: Self = Self {
        writable: true,
        executable: false,
        user: false,
        device: false,
        write_combining: false,
        cached: false,
    };
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MapError {
    /// No frame was available for a page table.
    OutOfFrames,
    AlreadyMapped,
    /// The address lies inside a large-page mapping.
    LargePage,
}

/// Why the CPU refused to continue running a task.
#[derive(Clone, Copy, Debug)]
pub struct Fault {
    /// The architecture's exception number.
    pub number: u64,
    /// The architecture's error code for the exception.
    pub error: u64,
    /// The memory address involved, for faults that have one.
    pub address: Option<u64>,
    /// The instruction that faulted.
    pub ip: u64,
}

//! The kernel's logic as an ordinary program, for tests on the development
//! machine.
//!
//! Nothing here is hardware. Memory is a block of the host's (see
//! `mm::init_host`), on which the real page-table code runs; there is one
//! processor, whose address-space register is a variable; traps do not
//! happen, the tests call the system directly; devices do nothing.

use core::sync::atomic::{AtomicU64, Ordering};

use super::Fault;

/// The page-table code of x86_64, unchanged: it only needs memory and the
/// few processor operations in [`mmu`].
#[path = "../x86_64/paging.rs"]
pub mod paging;

mod mmu {
    use super::{AtomicU64, Ordering};

    static ROOT: AtomicU64 = AtomicU64::new(0);

    pub fn root() -> u64 {
        ROOT.load(Ordering::Relaxed)
    }

    /// # Safety
    /// None needed here; unsafe to match the real one.
    pub unsafe fn set_root(root: u64) {
        ROOT.store(root, Ordering::Relaxed);
    }

    pub fn invalidate(_virt: u64) {}
}

/// Gives the one processor an address space to start in: an empty root
/// table, standing for the kernel's own.
pub fn init_address_space() {
    let root = crate::mm::alloc_zeroed_frame().expect("memory for the kernel's root table");
    // SAFETY: nothing runs through these tables.
    unsafe { mmu::set_root(root) };
    paging::remember_kernel_space();
}

pub const NAME: &str = "host";
pub const MAX_CPUS: usize = 16;
pub const KERNEL_HEAP_BASE: u64 = 0xffff_c000_0000_0000;
pub const KERNEL_WINDOW: u64 = 0xffff_d000_0000_0000;
pub const KERNEL_WINDOW_SIZE: u64 = 64 * 1024 * 1024;
pub const USER_END: u64 = 0x0000_8000_0000_0000;
pub const USER_STACK_TOP: u64 = 0x0000_7fff_ffff_f000;
pub const ELF_MACHINE: u16 = jarvis_kcore::elf::MACHINE_X86_64;
pub const CONSOLE_IRQ_LINE: u8 = 4;
pub const PORT_COUNT: u32 = 0x1_0000;

/// What a thread would have in its registers, as far as the system looks:
/// the system call it makes and what it gets back.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Context {
    pub ip: u64,
    pub sp: u64,
    pub number: u64,
    pub args: [u64; 6],
    pub status: u64,
    pub values: [u64; 6],
    pub idle: bool,
}

impl Context {
    pub fn user(entry: u64, stack_top: u64, args: [u64; 5]) -> Self {
        Self {
            ip: entry,
            sp: stack_top - 8,
            args: [args[0], args[1], args[2], args[3], args[4], 0],
            ..Self::default()
        }
    }

    pub fn idle() -> Self {
        Self {
            idle: true,
            ..Self::default()
        }
    }

    pub fn syscall(&self) -> (u64, [u64; 6]) {
        (self.number, self.args)
    }

    pub fn set_result(&mut self, status: u64, values: [u64; 6]) {
        self.status = status;
        self.values = values;
    }
}

/// No registers to save here; a field, so that it is made as on a machine.
#[derive(Default)]
pub struct FpuState(());

impl FpuState {
    pub fn size() -> usize {
        512
    }

    pub fn save(&mut self) {}

    pub fn restore(&self) {}
}

pub fn console_putc(_byte: u8) {}

pub fn console_getc() -> Option<u8> {
    None
}

pub fn console_enable_input() {}

/// The tests keep init alive, so the system never asks for this.
pub fn shutdown(success: bool) -> ! {
    panic!("the system shut down (success: {success})")
}

pub fn halt() -> ! {
    panic!("the processor was halted")
}

pub fn wall_clock() -> Option<u64> {
    None
}

/// Nothing above the simulated memory is RAM.
pub fn is_device_range(base: u64, _length: u64) -> bool {
    base >= 1 << 40
}

pub fn irq_line_assignable(line: u8) -> bool {
    line < 16 && ![0, 2, CONSOLE_IRQ_LINE].contains(&line)
}

pub fn irq_mask(_line: u8) {}

pub fn irq_unmask(_line: u8) {}

pub fn port_reserved(port: u16, _width: u8) -> bool {
    port < 0x100
}

/// # Safety
/// None needed here; unsafe to match the real one.
pub unsafe fn port_read(_port: u16, width: u8) -> Option<u32> {
    matches!(width, 1 | 2 | 4).then_some(0)
}

/// # Safety
/// None needed here; unsafe to match the real one.
pub unsafe fn port_write(_port: u16, width: u8, _value: u32) -> bool {
    matches!(width, 1 | 2 | 4)
}

pub fn set_thread_pointer(address: u64) {
    assert!(address < USER_END, "thread pointer outside user memory");
}

pub fn resume(_context: &Context) -> ! {
    unreachable!("the tests call the system; nothing runs threads")
}

pub fn cpu_count() -> usize {
    1
}

pub fn cpu_index() -> usize {
    0
}

pub fn start_other_cpus() {}

pub fn wake_cpus(_cpus: u64) {}

pub fn shoot_down(cpus: u64, _evict: Option<u64>) {
    assert_eq!(cpus, 0, "there is no other processor");
}

pub fn poll_requests() {}

pub fn yield_pause() {}

pub fn missing_page(fault: &Fault) -> Option<(u64, bool)> {
    (fault.number == 14).then_some((fault.address?, fault.error & 2 != 0))
}

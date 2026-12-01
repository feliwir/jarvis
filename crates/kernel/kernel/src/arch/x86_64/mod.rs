mod apic;
mod fpu;
mod gdt;
mod limine;
mod mmu;
pub mod paging;
mod pic;
mod port;
mod rtc;
mod smp;
mod syscall;
mod trap;

use core::arch::asm;

use super::{BootInfo, MemRegion};

pub use fpu::FpuState;
pub use smp::{
    MAX_CPUS, count as cpu_count, index as cpu_index, poll_requests, shoot_down,
    start_others as start_other_cpus, wake_many as wake_cpus,
};
pub use trap::{TrapFrame as Context, resume};

pub const NAME: &str = "x86_64";

/// The heap's virtual range. Far from both the direct map at the bottom of
/// the kernel half and the kernel image in the top 2 GiB.
pub const KERNEL_HEAP_BASE: u64 = 0xffff_c000_0000_0000;
/// Where the kernel temporarily maps memory objects it needs to read as one
/// piece, such as a program image.
pub const KERNEL_WINDOW: u64 = 0xffff_d000_0000_0000;
pub const KERNEL_WINDOW_SIZE: u64 = 64 * 1024 * 1024;
/// End of the lower canonical half.
pub const USER_END: u64 = 0x0000_8000_0000_0000;
/// Where a new process's stack ends. The page above stays unmapped.
pub const USER_STACK_TOP: u64 = 0x0000_7fff_ffff_f000;
pub const ELF_MACHINE: u16 = jarvis_kcore::elf::MACHINE_X86_64;

const COM1: u16 = 0x3f8;
/// QEMU `isa-debug-exit` device; absent on real hardware, where writes to it
/// are ignored.
const DEBUG_EXIT: u16 = 0xf4;

fn serial_init() {
    // SAFETY: COM1 is a fixed legacy port range owned by the kernel console.
    unsafe {
        port::outb(COM1 + 1, 0x00); // no interrupts
        port::outb(COM1 + 3, 0x80); // divisor latch on
        port::outb(COM1, 0x01); // 115200 baud
        port::outb(COM1 + 1, 0x00);
        port::outb(COM1 + 3, 0x03); // 8N1, divisor latch off
        port::outb(COM1 + 2, 0xc7); // FIFOs on and cleared
        port::outb(COM1 + 4, 0x03); // DTR + RTS
    }
}

/// Interrupt line of the console's input.
pub const CONSOLE_IRQ_LINE: u8 = 4;

/// Lets the console interrupt when input arrives.
pub fn console_enable_input() {
    // SAFETY: COM1 belongs to the kernel console.
    unsafe { port::outb(COM1 + 1, 0x01) };
    pic::unmask(CONSOLE_IRQ_LINE);
}

/// A byte typed on the console, if one is waiting.
pub fn console_getc() -> Option<u8> {
    // SAFETY: as in `serial_init`.
    unsafe { (port::inb(COM1 + 5) & 0x01 != 0).then(|| port::inb(COM1)) }
}

pub fn console_putc(byte: u8) {
    // SAFETY: as in `serial_init`.
    unsafe {
        // Wait for the transmit holding register to empty.
        while port::inb(COM1 + 5) & 0x20 == 0 {
            core::hint::spin_loop();
        }
        port::outb(COM1, byte);
    }
}

/// Whether `[base, base + length)` may be handed out as device memory: it
/// must not overlap anything in the memory map but reserved ranges and the
/// framebuffer. RAM in any use (free, the kernel's, the bootloader's,
/// firmware tables) is refused.
pub fn is_device_range(base: u64, length: u64) -> bool {
    const RESERVED: u64 = 1;
    const FRAMEBUFFER: u64 = 7;
    let Some(end) = base.checked_add(length) else {
        return false;
    };
    let Some(regions) = limine::memory_map() else {
        return false;
    };
    regions.iter().all(|region| {
        let overlaps = base < region.base + region.length && region.base < end;
        !overlaps || matches!(region.kind, RESERVED | FRAMEBUFFER)
    })
}

/// Unix time from the hardware clock, if it can be read.
pub fn wall_clock() -> Option<u64> {
    rtc::now()
}

pub fn shutdown(success: bool) -> ! {
    // QEMU exits with status `(value << 1) | 1`: 33 on success, 35 on failure.
    // SAFETY: the port is either QEMU's exit device or unassigned.
    unsafe { port::outl(DEBUG_EXIT, if success { 0x10 } else { 0x11 }) };
    halt()
}

/// Starts a periodic interrupt that calls [`crate::time::tick`].
pub fn start_timer(hz: u32) {
    pic::start_timer(hz);
}

/// Interrupt lines that can be handed to userspace drivers: all but the
/// timer and the cascade.
pub fn irq_line_assignable(line: u8) -> bool {
    (line as u64) < pic::LINES
        && ![pic::TIMER_LINE, pic::CASCADE_LINE, CONSOLE_IRQ_LINE].contains(&line)
}

pub fn irq_mask(line: u8) {
    pic::mask(line);
}

pub fn irq_unmask(line: u8) {
    pic::unmask(line);
}

/// Number of I/O ports.
pub const PORT_COUNT: u32 = 0x1_0000;

/// Ports the kernel drives itself, which no capability may reach.
const RESERVED_PORTS: [(u16, u16); 7] = [
    (0x20, 2), // primary interrupt controller
    (0x40, 4), // interval timer
    (0x61, 1), // gate of the timer channel used to calibrate the others
    (0xa0, 2), // secondary interrupt controller
    (DEBUG_EXIT, 4),
    (COM1, 8),  // kernel console
    (0x4d0, 2), // interrupt trigger mode
];

/// Whether any of `width` ports from `port` belongs to the kernel.
pub fn port_reserved(port: u16, width: u8) -> bool {
    let (start, end) = (port as u32, port as u32 + width as u32);
    RESERVED_PORTS
        .iter()
        .any(|&(base, count)| start < base as u32 + count as u32 && (base as u32) < end)
}

/// Reads `width` bytes (1, 2 or 4) from an I/O port.
///
/// # Safety
/// The caller must have authority over the port.
pub unsafe fn port_read(port: u16, width: u8) -> Option<u32> {
    // SAFETY: forwarded to the caller.
    unsafe {
        match width {
            1 => Some(port::inb(port) as u32),
            2 => Some(port::inw(port) as u32),
            4 => Some(port::inl(port)),
            _ => None,
        }
    }
}

/// Writes `width` bytes (1, 2 or 4) to an I/O port. Returns false for any
/// other width.
///
/// # Safety
/// The caller must have authority over the port.
pub unsafe fn port_write(port: u16, width: u8, value: u32) -> bool {
    // SAFETY: forwarded to the caller.
    unsafe {
        match width {
            1 => port::outb(port, value as u8),
            2 => port::outw(port, value as u16),
            4 => port::outl(port, value),
            _ => return false,
        }
    }
    true
}

/// Sets the thread pointer user code reaches through the `fs` segment.
/// Must be below [`USER_END`].
pub fn set_thread_pointer(address: u64) {
    const FS_BASE: u32 = 0xc000_0100;
    assert!(address < USER_END, "thread pointer outside user memory");
    // SAFETY: a canonical address in FS_BASE only affects `fs`-relative
    // accesses, which the kernel does not make.
    unsafe {
        asm!("wrmsr", in("ecx") FS_BASE, in("eax") address as u32, in("edx") (address >> 32) as u32, options(nostack, preserves_flags));
    }
}

/// Turns on the CPU's protections against the kernel being tricked into
/// using user memory, where the CPU has them. Returns their names.
pub(super) fn harden() -> [Option<&'static str>; 3] {
    const CR4_UMIP: u64 = 1 << 11;
    const CR4_SMEP: u64 = 1 << 20;
    const CR4_SMAP: u64 = 1 << 21;
    use core::arch::x86_64::{__cpuid, __cpuid_count};

    let mut enabled = [None; 3];
    if __cpuid(0).eax < 7 {
        return enabled;
    }
    let features = __cpuid_count(7, 0);
    let mut bits = 0;
    // Kernel never executes user pages.
    if features.ebx & 1 << 7 != 0 {
        bits |= CR4_SMEP;
        enabled[0] = Some("smep");
    }
    // Kernel never reads or writes user pages; it reaches user memory
    // through the direct map after checking the task's page tables.
    if features.ebx & 1 << 20 != 0 {
        bits |= CR4_SMAP;
        enabled[1] = Some("smap");
    }
    // User code cannot read the addresses of kernel tables.
    if features.ecx & 1 << 2 != 0 {
        bits |= CR4_UMIP;
        enabled[2] = Some("umip");
    }
    // SAFETY: each bit is set only if the CPU reports the feature, and the
    // kernel does none of the things they forbid.
    unsafe {
        asm!("mov {tmp}, cr4", "or {tmp}, {bits}", "mov cr4, {tmp}", tmp = out(reg) _, bits = in(reg) bits, options(nostack));
    }
    enabled
}

/// Checks that an exception enters the handler and returns to the code that
/// raised it with its state intact.
pub fn self_check() {
    let before = trap::breakpoints();
    let sent: u64 = 0x0123_4567_89ab_cdef;
    let value: u64;
    // SAFETY: the breakpoint handler only counts and returns.
    unsafe { asm!("int3", "mov {out}, {inp}", inp = in(reg) sent, out = out(reg) value) };
    assert_eq!(
        trap::breakpoints(),
        before + 1,
        "breakpoint did not reach its handler"
    );
    assert_eq!(value, sent, "registers not preserved across a trap");
}

/// If `fault` is an access to a page with no mapping at all (rather than
/// one the mapping does not allow), the address and whether it was a write.
pub fn missing_page(fault: &crate::arch::Fault) -> Option<(u64, bool)> {
    const PAGE_FAULT: u64 = 14;
    const PRESENT: u64 = 1 << 0;
    const WRITE: u64 = 1 << 1;
    if fault.number != PAGE_FAULT || fault.error & PRESENT != 0 {
        return None;
    }
    Some((fault.address?, fault.error & WRITE != 0))
}

/// Waits as long as a yield with nothing to yield to should take (see
/// [`jarvis_abi::info::YIELD_PAUSE`]).
pub fn yield_pause() {
    // SAFETY: reading the time-stamp counter has no side effects.
    let start = unsafe { core::arch::x86_64::_rdtsc() };
    // SAFETY: as above.
    while unsafe { core::arch::x86_64::_rdtsc() } - start < jarvis_abi::info::YIELD_PAUSE {
        core::hint::spin_loop();
    }
}

pub fn halt() -> ! {
    loop {
        // SAFETY: stopping the CPU with interrupts off has no memory effects.
        unsafe { asm!("cli", "hlt", options(nomem, nostack)) };
    }
}

/// Entered by Limine in 64-bit long mode, interrupts off, on a bootloader
/// stack, with the kernel mapped at its link address.
#[unsafe(no_mangle)]
extern "C" fn _start() -> ! {
    serial_init();
    paging::remember_kernel_space();
    gdt::init(0);
    smp::init_boot_cpu();
    trap::init();
    syscall::init();
    pic::init();
    let vectors = fpu::init();
    let protections = harden();
    if !limine::supported() {
        panic!(
            "bootloader does not speak Limine base revision {}",
            limine::BASE_REVISION
        );
    }
    if !limine::stack_size_granted() {
        panic!(
            "bootloader did not provide a {} KiB stack",
            limine::BOOT_STACK_SIZE / 1024
        );
    }
    let (Some(regions), Some(direct_map_offset)) =
        (limine::memory_map(), limine::direct_map_offset())
    else {
        panic!("bootloader did not provide a memory map and direct map");
    };

    let mut boot = BootInfo {
        usable: [MemRegion::default(); BootInfo::MAX_REGIONS],
        usable_count: 0,
        direct_map_offset,
        modules: [("", &[]); BootInfo::MAX_MODULES],
        module_count: 0,
        command_line: limine::command_line(),
    };
    for module in limine::modules() {
        let Some(slot) = boot.modules.get_mut(boot.module_count) else {
            crate::kprintln!(
                "boot: more than {} programs; {} left out",
                BootInfo::MAX_MODULES,
                module.0
            );
            continue;
        };
        *slot = module;
        boot.module_count += 1;
    }
    for region in regions.iter().filter(|r| r.kind == limine::MEMMAP_USABLE) {
        // Regions beyond the table are left unused rather than failing boot.
        if let Some(slot) = boot.usable.get_mut(boot.usable_count) {
            *slot = MemRegion {
                base: region.base,
                length: region.length,
            };
            boot.usable_count += 1;
        }
    }
    let cpus = smp::detect(crate::time::TICK_HZ);
    crate::kprintln!(
        "cpu: {cpus} processor{}, protections:{}",
        if cpus == 1 { "" } else { "s" },
        Protections(protections)
    );
    crate::kprintln!(
        "cpu: vector registers for programs: sse{}{}, {} bytes saved per thread",
        if vectors.avx { " avx" } else { "" },
        if vectors.avx512 { " avx-512" } else { "" },
        vectors.size
    );
    crate::kmain(&boot)
}

struct Protections([Option<&'static str>; 3]);

impl core::fmt::Display for Protections {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        if self.0.iter().all(Option::is_none) {
            return f.write_str(" none");
        }
        self.0
            .iter()
            .flatten()
            .try_for_each(|name| write!(f, " {name}"))
    }
}

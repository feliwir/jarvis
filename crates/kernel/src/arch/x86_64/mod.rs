mod gdt;
mod limine;
pub mod paging;
mod pic;
mod port;
mod trap;

use core::arch::asm;

use super::{BootInfo, MemRegion};

pub const NAME: &str = "x86_64";

/// The heap's virtual range. Far from both the direct map at the bottom of
/// the kernel half and the kernel image in the top 2 GiB.
pub const KERNEL_HEAP_BASE: u64 = 0xffff_c000_0000_0000;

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

pub fn interrupts_enable() {
    // SAFETY: the IDT is loaded before `kmain` runs, so every interrupt has
    // a handler.
    unsafe { asm!("sti", options(nomem, nostack)) };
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
    gdt::init();
    trap::init();
    pic::init();
    if !limine::supported() {
        panic!(
            "bootloader does not speak Limine base revision {}",
            limine::BASE_REVISION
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
    };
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
    crate::kmain(&boot)
}

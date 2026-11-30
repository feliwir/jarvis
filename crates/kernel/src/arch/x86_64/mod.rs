mod limine;
mod port;

use core::arch::asm;

use super::BootInfo;

pub const NAME: &str = "x86_64";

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
    let Some(regions) = limine::memory_map() else {
        panic!(
            "bootloader does not speak Limine base revision {}",
            limine::BASE_REVISION
        );
    };
    let usable = regions.iter().filter(|r| r.kind == limine::MEMMAP_USABLE);
    let boot = BootInfo {
        usable_bytes: usable.clone().map(|r| r.length).sum(),
        usable_regions: usable.count(),
    };
    crate::kmain(&boot)
}

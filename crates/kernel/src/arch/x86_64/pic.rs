//! Legacy interrupt controller (two cascaded 8259s) and interval timer (8254).
//!
//! Enough to get a periodic tick on one CPU. Multiprocessor support needs the
//! local APIC instead.

use super::port::{inb, outb};
use super::trap::IRQ_BASE;

const PRIMARY_COMMAND: u16 = 0x20;
const PRIMARY_DATA: u16 = 0x21;
const SECONDARY_COMMAND: u16 = 0xa0;
const SECONDARY_DATA: u16 = 0xa1;
const END_OF_INTERRUPT: u8 = 0x20;
const READ_IN_SERVICE: u8 = 0x0b;

const TIMER_COMMAND: u16 = 0x43;
const TIMER_CHANNEL0: u16 = 0x40;
const TIMER_INPUT_HZ: u32 = 1_193_182;

/// Number of interrupt lines across both controllers.
pub const LINES: u64 = 16;
pub const TIMER_LINE: u8 = 0;

/// Moves the controllers' vectors out of the CPU exception range and masks
/// every line.
pub fn init() {
    // SAFETY: fixed legacy ports owned by this module.
    unsafe {
        // Start initialisation; expect a fourth configuration byte.
        outb(PRIMARY_COMMAND, 0x11);
        outb(SECONDARY_COMMAND, 0x11);
        outb(PRIMARY_DATA, IRQ_BASE);
        outb(SECONDARY_DATA, IRQ_BASE + 8);
        // Secondary controller hangs off primary line 2.
        outb(PRIMARY_DATA, 1 << 2);
        outb(SECONDARY_DATA, 2);
        // 8086 mode.
        outb(PRIMARY_DATA, 0x01);
        outb(SECONDARY_DATA, 0x01);
        outb(PRIMARY_DATA, 0xff);
        outb(SECONDARY_DATA, 0xff);
    }
}

/// Programs the interval timer to interrupt `hz` times a second and unmasks
/// its line.
pub fn start_timer(hz: u32) {
    let divisor = (TIMER_INPUT_HZ / hz).clamp(1, u16::MAX as u32) as u16;
    // SAFETY: as in `init`.
    unsafe {
        // Channel 0, low byte then high byte, rate generator.
        outb(TIMER_COMMAND, 0x34);
        outb(TIMER_CHANNEL0, divisor as u8);
        outb(TIMER_CHANNEL0, (divisor >> 8) as u8);
        outb(PRIMARY_DATA, !(1 << TIMER_LINE));
    }
}

/// Called on entry to an interrupt on `line`. Returns false if it is
/// spurious, in which case the caller must skip handling and [`end`].
pub fn begin(line: u8) -> bool {
    // The controllers signal a spurious interrupt on their lowest-priority
    // line without setting its in-service bit.
    if line != 7 && line != 15 {
        return true;
    }
    let command = if line == 7 {
        PRIMARY_COMMAND
    } else {
        SECONDARY_COMMAND
    };
    // SAFETY: as in `init`.
    unsafe {
        outb(command, READ_IN_SERVICE);
        let real = inb(command) & 0x80 != 0;
        if !real && line == 15 {
            // The primary saw a real interrupt on its cascade line.
            outb(PRIMARY_COMMAND, END_OF_INTERRUPT);
        }
        real
    }
}

/// Acknowledges the interrupt on `line` so the controller delivers the next.
pub fn end(line: u8) {
    // SAFETY: as in `init`.
    unsafe {
        if line >= 8 {
            outb(SECONDARY_COMMAND, END_OF_INTERRUPT);
        }
        outb(PRIMARY_COMMAND, END_OF_INTERRUPT);
    }
}

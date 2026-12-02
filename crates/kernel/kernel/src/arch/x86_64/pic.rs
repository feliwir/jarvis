//! Legacy interrupt controller (two cascaded 8259s) and interval timer (8254).
//!
//! Enough for a periodic tick and a handful of device interrupts on one
//! CPU. Multiprocessor support needs the local and I/O APICs instead.

use core::sync::atomic::{AtomicU16, Ordering};

use super::port::{inb, outb};
use super::trap::IRQ_BASE;

const PRIMARY_COMMAND: u16 = 0x20;
const PRIMARY_DATA: u16 = 0x21;
const SECONDARY_COMMAND: u16 = 0xa0;
const SECONDARY_DATA: u16 = 0xa1;
const END_OF_INTERRUPT: u8 = 0x20;
const READ_IN_SERVICE: u8 = 0x0b;
/// Edge/level control: a bit per line, set for level-triggered; lines 0-7
/// at the first port, 8-15 at the second. Firmware may leave PCI lines
/// edge-triggered.
const TRIGGER_MODE: u16 = 0x4d0;

const TIMER_COMMAND: u16 = 0x43;
const TIMER_CHANNEL0: u16 = 0x40;
const TIMER_INPUT_HZ: u32 = 1_193_182;

/// Number of interrupt lines across both controllers.
pub const LINES: u64 = 16;
pub const TIMER_LINE: u8 = 0;
/// The primary line the secondary controller is wired to.
pub const CASCADE_LINE: u8 = 2;

/// Set bits are masked lines; bit `n` is line `n`.
static MASK: AtomicU16 = AtomicU16::new(0xffff);

fn write_mask(mask: u16) {
    MASK.store(mask, Ordering::Relaxed);
    // SAFETY: fixed legacy ports owned by this module.
    unsafe {
        outb(PRIMARY_DATA, mask as u8);
        outb(SECONDARY_DATA, (mask >> 8) as u8);
    }
}

/// Moves the controllers' vectors out of the CPU exception range and masks
/// every line.
pub fn init() {
    // SAFETY: as in `write_mask`.
    unsafe {
        // Start initialisation; expect a fourth configuration byte.
        outb(PRIMARY_COMMAND, 0x11);
        outb(SECONDARY_COMMAND, 0x11);
        outb(PRIMARY_DATA, IRQ_BASE);
        outb(SECONDARY_DATA, IRQ_BASE + 8);
        // Secondary controller hangs off the cascade line.
        outb(PRIMARY_DATA, 1 << CASCADE_LINE);
        outb(SECONDARY_DATA, CASCADE_LINE);
        // 8086 mode.
        outb(PRIMARY_DATA, 0x01);
        outb(SECONDARY_DATA, 0x01);
    }
    write_mask(0xffff);
}

pub fn mask(line: u8) {
    write_mask(MASK.load(Ordering::Relaxed) | 1 << line);
}

/// Lets `line` interrupt; for a line on the secondary controller, also the
/// cascade.
pub fn unmask(line: u8) {
    let mut mask = MASK.load(Ordering::Relaxed) & !(1 << line);
    if line >= 8 {
        mask &= !(1 << CASCADE_LINE);
    }
    write_mask(mask);
}

/// Makes `line` level-triggered, as PCI interrupts are: it interrupts for
/// as long as a device holds it raised (and is unmasked), so a device that
/// raises it while another sharing it already does is not missed.
pub fn set_level(line: u8) {
    // The timer, keyboard, cascade and clock lines must stay edge-triggered.
    if [0, 1, 2, 8, 13].contains(&line) {
        return;
    }
    let port = TRIGGER_MODE + (line / 8) as u16;
    // SAFETY: the trigger-mode ports are reserved to this module.
    unsafe {
        let mode = inb(port) | 1 << (line % 8);
        outb(port, mode);
    }
}

/// Programs the interval timer to interrupt `hz` times a second and unmasks
/// its line.
pub fn start_timer(hz: u32) {
    let divisor = (TIMER_INPUT_HZ / hz).clamp(1, u16::MAX as u32) as u16;
    // SAFETY: as in `write_mask`.
    unsafe {
        // Channel 0, low byte then high byte, rate generator.
        outb(TIMER_COMMAND, 0x34);
        outb(TIMER_CHANNEL0, divisor as u8);
        outb(TIMER_CHANNEL0, (divisor >> 8) as u8);
    }
    unmask(TIMER_LINE);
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
    // SAFETY: as in `write_mask`.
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
    // SAFETY: as in `write_mask`.
    unsafe {
        if line >= 8 {
            outb(SECONDARY_COMMAND, END_OF_INTERRUPT);
        }
        outb(PRIMARY_COMMAND, END_OF_INTERRUPT);
    }
}

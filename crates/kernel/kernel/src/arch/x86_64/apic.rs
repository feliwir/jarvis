//! Each processor's local interrupt controller, in x2APIC mode: reached
//! through MSRs, so it needs no mapping. Used for interrupts between
//! processors and for the timer of every processor but the first, which
//! keeps the legacy interval timer.

use core::sync::atomic::{AtomicU32, Ordering};

use super::port::{inb, outb};
use super::syscall::{read_msr, write_msr};

const APIC_BASE: u32 = 0x1b;
const APIC_ENABLE: u64 = 1 << 11;
const X2APIC_ENABLE: u64 = 1 << 10;

const EOI: u32 = 0x80b;
const SPURIOUS: u32 = 0x80f;
const ICR: u32 = 0x830;
const LVT_TIMER: u32 = 0x832;
const TIMER_INITIAL: u32 = 0x838;
const TIMER_CURRENT: u32 = 0x839;
const TIMER_DIVIDE: u32 = 0x83e;

/// Software-enables the controller in the spurious-vector register.
const SOFTWARE_ENABLE: u64 = 1 << 8;
const LVT_MASKED: u64 = 1 << 16;
const TIMER_PERIODIC: u64 = 1 << 17;
/// Divide the bus clock by 16.
const DIVIDE_BY_16: u64 = 0b0011;
/// Interrupt command: fixed delivery, physical destination, asserted.
const ICR_ASSERT: u64 = 1 << 14;

/// Vectors, above the legacy controllers' 32..48.
pub const TIMER_VECTOR: u64 = 0xe0;
/// Another processor made a thread ready: look for work.
pub const WAKE_VECTOR: u64 = 0xe1;
/// Another processor posted a request (see [`super::smp`]).
pub const REQUEST_VECTOR: u64 = 0xe2;
/// Delivered when an interrupt vanishes before it is taken; needs no
/// acknowledgement.
pub const SPURIOUS_VECTOR: u64 = 0xff;

/// Timer counts per tick, measured on the first processor.
static COUNTS_PER_TICK: AtomicU32 = AtomicU32::new(0);

/// Turns this processor's controller on in x2APIC mode. The bootloader
/// has done so already when it reports x2APIC; this only makes sure.
pub fn enable() {
    // SAFETY: the caller checked that the processor has an x2APIC. Going
    // from disabled to x2APIC mode must pass through the enabled xAPIC
    // state. Masking the timer and setting the spurious vector have no
    // other effects.
    unsafe {
        let base = read_msr(APIC_BASE);
        if base & APIC_ENABLE == 0 {
            write_msr(APIC_BASE, base | APIC_ENABLE);
        }
        write_msr(APIC_BASE, base | APIC_ENABLE | X2APIC_ENABLE);
        write_msr(SPURIOUS, SOFTWARE_ENABLE | SPURIOUS_VECTOR);
        write_msr(LVT_TIMER, LVT_MASKED | TIMER_VECTOR);
    }
}

/// Acknowledges the interrupt being handled.
pub fn end_of_interrupt() {
    // SAFETY: writing 0 to EOI only acknowledges.
    unsafe { write_msr(EOI, 0) };
}

/// Destination mode: logical (x2APIC clusters) instead of physical.
const ICR_LOGICAL: u64 = 1 << 11;

/// Sends `vector` to the processors of x2APIC cluster `cluster` whose
/// bits are set in `members`, with a single write: their logical ids are
/// the cluster in the upper half and one bit each in the lower (Intel SDM
/// 10.12.10.2).
pub fn send_cluster(cluster: u32, members: u16, vector: u64) {
    let destination = (cluster as u64) << 16 | members as u64;
    // SAFETY: a fixed interrupt to a vector the kernel handles.
    unsafe { write_msr(ICR, destination << 32 | ICR_LOGICAL | ICR_ASSERT | vector) };
}

/// Sends `vector` to the processor with local APIC id `apic_id`.
pub fn send(apic_id: u32, vector: u64) {
    // SAFETY: a fixed interrupt to a vector the kernel handles.
    unsafe { write_msr(ICR, (apic_id as u64) << 32 | ICR_ASSERT | vector) };
}

/// Measures how far the timer counts in one tick at `hz`, against the
/// legacy interval timer's channel 2 (which only gates the PC speaker).
/// Run once, on the first processor, before anything else uses channel 2.
pub fn calibrate(hz: u32) {
    const SPEAKER: u16 = 0x61;
    const TIMER_COMMAND: u16 = 0x43;
    const CHANNEL2: u16 = 0x42;
    const GATE: u8 = 1 << 0;
    const SPEAKER_ON: u8 = 1 << 1;
    const OUT: u8 = 1 << 5;
    /// 10 ms at the interval timer's 1.193182 MHz.
    const WINDOW: u16 = 11_932;
    const WINDOWS_PER_SECOND: u64 = 100;
    // SAFETY: channel 2 and the speaker port belong to the kernel; the
    // controller's timer is masked, so counting raises no interrupt.
    let counted = unsafe {
        let saved = inb(SPEAKER);
        outb(SPEAKER, (saved & !SPEAKER_ON) & !GATE);
        // Channel 2, low then high byte, interrupt on terminal count.
        outb(TIMER_COMMAND, 0xb0);
        outb(CHANNEL2, WINDOW as u8);
        outb(CHANNEL2, (WINDOW >> 8) as u8);
        write_msr(TIMER_DIVIDE, DIVIDE_BY_16);
        write_msr(LVT_TIMER, LVT_MASKED | TIMER_VECTOR);
        // Raising the gate starts the window; the timer starts with it.
        outb(SPEAKER, (saved & !SPEAKER_ON) | GATE);
        write_msr(TIMER_INITIAL, u32::MAX as u64);
        while inb(SPEAKER) & OUT == 0 {
            core::hint::spin_loop();
        }
        let left = read_msr(TIMER_CURRENT);
        write_msr(TIMER_INITIAL, 0);
        outb(SPEAKER, saved);
        u32::MAX as u64 - left
    };
    let per_tick = counted * WINDOWS_PER_SECOND / hz.max(1) as u64;
    COUNTS_PER_TICK.store(per_tick.clamp(1, u32::MAX as u64) as u32, Ordering::Relaxed);
}

/// Starts this processor's periodic timer at the rate [`calibrate`]
/// measured for.
pub fn start_timer() {
    // SAFETY: the timer interrupts on a vector the kernel handles.
    unsafe {
        write_msr(TIMER_DIVIDE, DIVIDE_BY_16);
        write_msr(LVT_TIMER, TIMER_PERIODIC | TIMER_VECTOR);
        write_msr(
            TIMER_INITIAL,
            COUNTS_PER_TICK.load(Ordering::Relaxed) as u64,
        );
    }
}

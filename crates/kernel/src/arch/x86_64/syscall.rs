//! Fast system-call entry through the `syscall` instruction.
//!
//! `syscall` jumps to the kernel without touching the stack: the CPU only
//! saves the return address in `rcx` and the flags in `r11`, switches to
//! ring 0, and clears the flags in `SFMASK` (interrupts among them, so
//! nothing can arrive while the user stack is still in use). The entry code
//! switches to the kernel stack and builds the same frame an interrupt
//! would, so the rest of the kernel handles both alike and returns through
//! `iretq`.
//!
//! Each processor's kernel stack is in its block of per-processor data,
//! which `KERNEL_GS_BASE` points to. The entry swaps it in with `swapgs`
//! only for the few instructions that need it and swaps back, so the
//! kernel never runs on a `gs` that user code could have set.

use core::arch::{asm, global_asm};

use super::gdt;
use super::smp::{PER_CPU_KERNEL_RSP, PER_CPU_USER_RSP};
use super::trap::SYSCALL_VECTOR;

const EFER: u32 = 0xc000_0080;
const STAR: u32 = 0xc000_0081;
const LSTAR: u32 = 0xc000_0082;
const SFMASK: u32 = 0xc000_0084;
const EFER_SCE: u64 = 1 << 0;

/// Flags cleared on entry: trap, interrupt, direction, alignment check
/// (which would otherwise let user code switch off SMAP), nested task.
const ENTRY_CLEARS: u64 = 1 << 8 | 1 << 9 | 1 << 10 | 1 << 14 | 1 << 18;

global_asm!(
    r#"
    .section .text
    .global syscall_entry
syscall_entry:
    swapgs
    mov qword ptr gs:[{user_rsp}], rsp
    mov rsp, qword ptr gs:[{kernel_rsp}]
    // The frame the CPU pushes for an interrupt from user mode...
    push {user_data}
    push qword ptr gs:[{user_rsp}]
    swapgs
    push r11
    push {user_code}
    push rcx
    // ...and what the entry stubs add: no error code, the vector.
    push 0
    push {vector}
    jmp trap_common
"#,
    user_rsp = const PER_CPU_USER_RSP,
    kernel_rsp = const PER_CPU_KERNEL_RSP,
    user_data = const gdt::USER_DATA as u64,
    user_code = const gdt::USER_CODE as u64,
    vector = const SYSCALL_VECTOR,
);

unsafe extern "C" {
    fn syscall_entry();
}

pub(super) unsafe fn read_msr(msr: u32) -> u64 {
    let (low, high): (u32, u32);
    // SAFETY: forwarded to the caller.
    unsafe {
        asm!("rdmsr", in("ecx") msr, out("eax") low, out("edx") high, options(nomem, nostack, preserves_flags))
    };
    (high as u64) << 32 | low as u64
}

pub(super) unsafe fn write_msr(msr: u32, value: u64) {
    // SAFETY: forwarded to the caller.
    unsafe {
        asm!("wrmsr", in("ecx") msr, in("eax") value as u32, in("edx") (value >> 32) as u32, options(nostack, preserves_flags));
    }
}

/// Turns on `syscall` on this processor. The GDT and the per-processor
/// block must be set up first.
pub fn init() {
    // `syscall` loads the kernel code selector and the one after it for
    // the stack; `sysret` would load the two after the base it is given,
    // which the GDT lays out as user data, then user code.
    let star = (gdt::KERNEL_DATA as u64) << 48 | (gdt::KERNEL_CODE as u64) << 32;
    // SAFETY: the selectors match the loaded GDT and the entry point is the
    // code above.
    unsafe {
        write_msr(STAR, star);
        write_msr(LSTAR, syscall_entry as *const () as usize as u64);
        write_msr(SFMASK, ENTRY_CLEARS);
        write_msr(EFER, read_msr(EFER) | EFER_SCE);
    }
}

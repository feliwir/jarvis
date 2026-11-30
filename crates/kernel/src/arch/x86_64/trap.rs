//! Interrupt descriptor table and exception handling.

use core::arch::{asm, global_asm};
use core::sync::atomic::{AtomicU64, Ordering};

use super::{gdt, pic};

const BREAKPOINT: u64 = 3;
const DOUBLE_FAULT: usize = 8;
const PAGE_FAULT: u64 = 14;
/// First vector used for hardware interrupts; 0..32 are CPU exceptions.
pub const IRQ_BASE: u8 = 32;

/// Each stub is padded to this size, so stub `n` sits at `trap_stubs + n * 16`.
const STUB_SIZE: u64 = 16;

// One entry stub per vector. The CPU pushes an error code for some exceptions
// only; the stubs push a zero for the others so every vector produces the
// same frame, then the vector number, and join the common path.
global_asm!(
    r#"
    .section .text
    .global trap_stubs
    .balign 16
trap_stubs:
    .set vector, 0
    .rept 256
        .balign 16
        .if (vector == 8) || ((vector >= 10) && (vector <= 14)) || (vector == 17) || (vector == 21) || (vector == 29) || (vector == 30)
        .else
            pushq $0
        .endif
        pushq $vector
        jmp trap_common
        .set vector, vector + 1
    .endr

    .balign 16
trap_common:
    pushq %rax
    pushq %rbx
    pushq %rcx
    pushq %rdx
    pushq %rsi
    pushq %rdi
    pushq %rbp
    pushq %r8
    pushq %r9
    pushq %r10
    pushq %r11
    pushq %r12
    pushq %r13
    pushq %r14
    pushq %r15
    movq %rsp, %rdi
    cld
    call trap_handler
    popq %r15
    popq %r14
    popq %r13
    popq %r12
    popq %r11
    popq %r10
    popq %r9
    popq %r8
    popq %rbp
    popq %rdi
    popq %rsi
    popq %rdx
    popq %rcx
    popq %rbx
    popq %rax
    addq $16, %rsp
    iretq
"#,
    options(att_syntax)
);

unsafe extern "C" {
    static trap_stubs: u8;
}

/// Machine state saved by the entry stubs, lowest address first.
#[repr(C)]
#[derive(Debug)]
pub struct TrapFrame {
    pub r15: u64,
    pub r14: u64,
    pub r13: u64,
    pub r12: u64,
    pub r11: u64,
    pub r10: u64,
    pub r9: u64,
    pub r8: u64,
    pub rbp: u64,
    pub rdi: u64,
    pub rsi: u64,
    pub rdx: u64,
    pub rcx: u64,
    pub rbx: u64,
    pub rax: u64,
    pub vector: u64,
    pub error: u64,
    // Pushed by the CPU.
    pub rip: u64,
    pub cs: u64,
    pub rflags: u64,
    pub rsp: u64,
    pub ss: u64,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Gate {
    offset_low: u16,
    selector: u16,
    ist: u8,
    /// Present, ring 0, interrupt gate (interrupts stay off in the handler).
    kind: u8,
    offset_mid: u16,
    offset_high: u32,
    reserved: u32,
}

impl Gate {
    const MISSING: Self = Self {
        offset_low: 0,
        selector: 0,
        ist: 0,
        kind: 0,
        offset_mid: 0,
        offset_high: 0,
        reserved: 0,
    };

    fn new(handler: u64, ist: u8) -> Self {
        Self {
            offset_low: handler as u16,
            selector: gdt::KERNEL_CODE,
            ist,
            kind: 0x8e,
            offset_mid: (handler >> 16) as u16,
            offset_high: (handler >> 32) as u32,
            reserved: 0,
        }
    }
}

#[repr(C, packed)]
struct TablePointer {
    limit: u16,
    base: u64,
}

// Written once in `init` on the boot CPU with interrupts off.
static mut IDT: [Gate; 256] = [Gate::MISSING; 256];

static BREAKPOINTS: AtomicU64 = AtomicU64::new(0);

/// Installs handlers for every vector.
pub fn init() {
    // SAFETY: single-threaded boot, interrupts off; the stubs are valid entry
    // points for the gates that point at them.
    unsafe {
        let stubs = &raw const trap_stubs as u64;
        let idt = &raw mut IDT;
        for vector in 0..256 {
            // A double fault may mean the kernel stack is gone, so it gets
            // its own.
            let ist = if vector == DOUBLE_FAULT {
                gdt::DOUBLE_FAULT_IST
            } else {
                0
            };
            (*idt)[vector] = Gate::new(stubs + vector as u64 * STUB_SIZE, ist);
        }
        let pointer = TablePointer {
            limit: (size_of_val(&*idt) - 1) as u16,
            base: idt as u64,
        };
        asm!("lidt [{}]", in(reg) &pointer, options(readonly, nostack, preserves_flags));
    }
}

/// Number of breakpoint exceptions taken so far.
pub fn breakpoints() -> u64 {
    BREAKPOINTS.load(Ordering::Relaxed)
}

/// Rust side of every trap. Runs with interrupts off.
#[unsafe(no_mangle)]
extern "C" fn trap_handler(frame: &mut TrapFrame) {
    let irq_base = IRQ_BASE as u64;
    match frame.vector {
        BREAKPOINT => {
            BREAKPOINTS.fetch_add(1, Ordering::Relaxed);
        }
        PAGE_FAULT => {
            let address: u64;
            // SAFETY: reading CR2 has no side effects.
            unsafe {
                asm!("mov {}, cr2", out(reg) address, options(nomem, nostack, preserves_flags))
            };
            panic!(
                "page fault at {address:#x} (error {:#x}) from rip {:#x}\n{frame:#x?}",
                frame.error, frame.rip
            );
        }
        vector if vector < irq_base => {
            panic!(
                "CPU exception {vector} (error {:#x}) at rip {:#x}\n{frame:#x?}",
                frame.error, frame.rip
            );
        }
        vector if vector < irq_base + pic::LINES => {
            let line = (vector - irq_base) as u8;
            if pic::begin(line) {
                if line == pic::TIMER_LINE {
                    crate::time::tick();
                }
                pic::end(line);
            }
        }
        vector => panic!("unexpected interrupt vector {vector}"),
    }
}

//! Interrupt descriptor table and exception handling.

use core::arch::{asm, global_asm};
use core::sync::atomic::{AtomicU64, Ordering};

use super::{apic, gdt, pic, smp};
use crate::arch::{Fault, USER_END};

const BREAKPOINT: u64 = 3;
const DOUBLE_FAULT: usize = 8;
const GENERAL_PROTECTION: u64 = 13;
const PAGE_FAULT: u64 = 14;
/// Software interrupt user code raises to make a system call.
/// Vector number the `syscall` entry puts in the frame. No interrupt uses
/// it, and user code cannot raise it with `int`.
pub const SYSCALL_VECTOR: u64 = 0x80;
/// Interrupts enabled; bit 1 is always set.
const RFLAGS_USER: u64 = 0x202;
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
    .global trap_common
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
trap_return:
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

    // Resumes the context at %rdi without having come from a trap.
    .global trap_resume
trap_resume:
    movq %rdi, %rsp
    jmp trap_return
"#,
    options(att_syntax)
);

unsafe extern "C" {
    static trap_stubs: u8;
    fn trap_resume(frame: *const TrapFrame) -> !;
}

/// Machine state saved by the entry stubs, lowest address first. This is
/// also what the kernel keeps for a thread that is not running.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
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

impl TrapFrame {
    /// The state of a thread about to run `entry` in user mode for the first
    /// time, as if called with `args`.
    pub fn user(entry: u64, stack_top: u64, args: [u64; 5]) -> Self {
        Self {
            rip: entry,
            cs: gdt::USER_CODE as u64,
            rflags: RFLAGS_USER,
            // What a function sees on entry: 8 below a 16-byte boundary.
            rsp: stack_top - 8,
            ss: gdt::USER_DATA as u64,
            rdi: args[0],
            rsi: args[1],
            rdx: args[2],
            rcx: args[3],
            r8: args[4],
            ..Self::default()
        }
    }

    /// Waits in the kernel for the next interrupt. Carries no state: it is
    /// built afresh every time there is nothing to run.
    pub fn idle() -> Self {
        Self {
            rip: idle_loop as extern "C" fn() -> ! as usize as u64,
            cs: gdt::KERNEL_CODE as u64,
            rflags: RFLAGS_USER,
            // Nothing else uses the trap stack while idling: an interrupt
            // from here pushes its frame below this point.
            rsp: gdt::kernel_stack_top(smp::index()) - 8,
            ss: gdt::KERNEL_DATA as u64,
            ..Self::default()
        }
    }

    /// System-call number and arguments.
    pub fn syscall(&self) -> (u64, [u64; 6]) {
        (
            self.rax,
            [self.rdi, self.rsi, self.rdx, self.r10, self.r8, self.r9],
        )
    }

    /// Sets what the thread sees when its system call returns.
    pub fn set_result(&mut self, status: u64, values: [u64; 6]) {
        self.rax = status;
        [self.rdi, self.rsi, self.rdx, self.r10, self.r8, self.r9] = values;
    }

    pub(super) fn is_from_user(&self) -> bool {
        self.cs & 3 == 3
    }
}

extern "C" fn idle_loop() -> ! {
    loop {
        // SAFETY: interrupts are on here, so `hlt` wakes on the next one.
        unsafe { asm!("hlt", options(nomem, nostack)) };
    }
}

/// Starts running `context`, abandoning the current stack.
pub fn resume(context: &TrapFrame) -> ! {
    // SAFETY: the frame is a complete saved state, and `trap_resume` only
    // reads it.
    unsafe { trap_resume(context) }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Gate {
    offset_low: u16,
    selector: u16,
    ist: u8,
    /// Present, ring 0 only, interrupt gate (interrupts stay off in the
    /// handler). User code raising any vector with `int` gets a protection
    /// fault; it enters the kernel through `syscall`.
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

/// Fills in the table with a handler for every vector and loads it.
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
    }
    load();
}

/// Makes this processor use the table, which [`init`] filled in.
pub fn load() {
    // SAFETY: the table is complete and never changes after `init`.
    unsafe {
        let idt = &raw const IDT;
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

/// Rust side of every trap. Runs with interrupts off. On return, the state
/// in `frame` is resumed, which need not be the one that trapped.
#[unsafe(no_mangle)]
extern "C" fn trap_handler(frame: &mut TrapFrame) {
    let irq_base = IRQ_BASE as u64;
    match frame.vector {
        // A `syscall` in the last bytes of user memory leaves a return
        // address just past it. Returning there would fault in the kernel,
        // on `iretq`; the thread gets the fault it would have got by
        // running off the end instead.
        SYSCALL_VECTOR if frame.is_from_user() && frame.rip >= USER_END => {
            let fault = Fault {
                number: GENERAL_PROTECTION,
                error: 0,
                address: None,
                ip: frame.rip,
            };
            crate::sys::on_fault(frame, fault);
        }
        SYSCALL_VECTOR if frame.is_from_user() => crate::sys::on_syscall(frame),
        vector if vector < irq_base && frame.is_from_user() => {
            let address = (vector == PAGE_FAULT).then(fault_address);
            let fault = Fault {
                number: vector,
                error: frame.error,
                address,
                ip: frame.rip,
            };
            crate::sys::on_fault(frame, fault);
        }
        BREAKPOINT => {
            BREAKPOINTS.fetch_add(1, Ordering::Relaxed);
        }
        PAGE_FAULT => {
            panic!(
                "page fault at {:#x} (error {:#x}) from rip {:#x}\n{frame:#x?}",
                fault_address(),
                frame.error,
                frame.rip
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
                // Acknowledge first: the handlers may switch threads.
                pic::end(line);
                if line == pic::TIMER_LINE {
                    crate::time::tick();
                    crate::sys::on_timer(frame);
                } else {
                    crate::sys::on_irq(frame, line);
                }
            }
        }
        apic::TIMER_VECTOR => {
            apic::end_of_interrupt();
            crate::sys::on_timer(frame);
        }
        apic::WAKE_VECTOR => {
            apic::end_of_interrupt();
            crate::sys::on_wakeup(frame);
        }
        apic::REQUEST_VECTOR => {
            apic::end_of_interrupt();
            smp::handle_requests(Some(frame));
        }
        apic::SPURIOUS_VECTOR => {}
        vector => panic!("unexpected interrupt vector {vector}"),
    }
}

fn fault_address() -> u64 {
    let address: u64;
    // SAFETY: reading CR2 has no side effects.
    unsafe { asm!("mov {}, cr2", out(reg) address, options(nomem, nostack, preserves_flags)) };
    address
}

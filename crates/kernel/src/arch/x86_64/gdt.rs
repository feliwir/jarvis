//! Segment descriptors and the task state segment.
//!
//! Long mode ignores almost all of segmentation, but the CPU still needs a
//! code segment, a data segment, and a TSS to find the stack it switches to
//! for a double fault.

use core::arch::asm;

pub const KERNEL_CODE: u16 = 0x08;
pub const KERNEL_DATA: u16 = 0x10;
// The low two bits request ring 3.
pub const USER_DATA: u16 = 0x18 | 3;
pub const USER_CODE: u16 = 0x20 | 3;
const TSS_SELECTOR: u16 = 0x28;

/// Stack the CPU switches to when a trap arrives from user mode. The kernel
/// handles one trap at a time and never blocks inside one, so a single
/// stack serves every task.
const KERNEL_STACK_SIZE: usize = 32 * 1024;

/// Interrupt-stack-table slot used for double faults (1-based, as in the IDT).
pub const DOUBLE_FAULT_IST: u8 = 1;
const DOUBLE_FAULT_STACK_SIZE: usize = 16 * 1024;

#[repr(C, packed)]
struct Tss {
    reserved0: u32,
    /// Stacks for privilege changes. Only ring 0's is used.
    rsp: [u64; 3],
    reserved1: u64,
    ist: [u64; 7],
    reserved2: u64,
    reserved3: u16,
    io_map_base: u16,
}

#[repr(C, packed)]
struct TablePointer {
    limit: u16,
    base: u64,
}

#[repr(C, align(16))]
struct Stack<const N: usize>([u8; N]);

// These are written once in `init`, before interrupts are on and while only
// the boot CPU runs, then only read by the CPU itself.
static mut DOUBLE_FAULT_STACK: Stack<DOUBLE_FAULT_STACK_SIZE> = Stack([0; DOUBLE_FAULT_STACK_SIZE]);
static mut KERNEL_STACK: Stack<KERNEL_STACK_SIZE> = Stack([0; KERNEL_STACK_SIZE]);
static mut TSS: Tss = Tss {
    reserved0: 0,
    rsp: [0; 3],
    reserved1: 0,
    ist: [0; 7],
    reserved2: 0,
    reserved3: 0,
    // Past the end of the TSS: no I/O permission bitmap.
    io_map_base: size_of::<Tss>() as u16,
};
static mut GDT: [u64; 7] = [
    0,
    0x00af_9a00_0000_ffff, // kernel code: present, ring 0, 64-bit
    0x00cf_9200_0000_ffff, // kernel data: present, ring 0, writable
    0x00cf_f200_0000_ffff, // user data: present, ring 3, writable
    0x00af_fa00_0000_ffff, // user code: present, ring 3, 64-bit
    0,                     // TSS descriptor, low half
    0,                     // TSS descriptor, high half
];

/// Top of the stack used for traps from user mode.
pub fn kernel_stack_top() -> u64 {
    // SAFETY: only the address is taken.
    unsafe { (&raw const KERNEL_STACK).add(1) as u64 }
}

/// Loads the kernel's own GDT and TSS, replacing the bootloader's.
pub fn init() {
    // SAFETY: runs once on the boot CPU with interrupts off, so nothing else
    // touches the statics. The descriptors are valid for long mode, and the
    // code after the far return keeps running at the same address under the
    // new code segment.
    unsafe {
        let stack_top = (&raw mut DOUBLE_FAULT_STACK).add(1) as u64;
        (&raw mut TSS.ist[(DOUBLE_FAULT_IST - 1) as usize]).write_unaligned(stack_top);
        (&raw mut TSS.rsp[0]).write_unaligned(kernel_stack_top());

        let tss = &raw const TSS as u64;
        let limit = (size_of::<Tss>() - 1) as u64;
        let gdt = &raw mut GDT;
        (*gdt)[5] = limit | (tss & 0x00ff_ffff) << 16 | 0x89 << 40 | (tss >> 24 & 0xff) << 56;
        (*gdt)[6] = tss >> 32;

        let pointer = TablePointer {
            limit: (size_of_val(&*gdt) - 1) as u16,
            base: gdt as u64,
        };
        asm!(
            "lgdt [{pointer}]",
            // Reload CS with a far return to the next instruction.
            "push {code}",
            "lea {tmp}, [rip + 2f]",
            "push {tmp}",
            "retfq",
            "2:",
            "mov ds, {data:x}",
            "mov es, {data:x}",
            "mov ss, {data:x}",
            "mov fs, {null:x}",
            "mov gs, {null:x}",
            "ltr {tss:x}",
            pointer = in(reg) &pointer,
            code = const KERNEL_CODE as u64,
            tmp = out(reg) _,
            data = in(reg) KERNEL_DATA,
            null = in(reg) 0u16,
            tss = in(reg) TSS_SELECTOR,
        );
    }
}

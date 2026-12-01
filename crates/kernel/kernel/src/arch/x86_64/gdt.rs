//! Segment descriptors and the task state segment.
//!
//! Long mode ignores almost all of segmentation, but the CPU still needs a
//! code segment, a data segment, and a TSS to find the stack it switches to
//! for a double fault. Each processor has its own GDT, TSS and stacks.

use core::arch::asm;

use super::smp::MAX_CPUS;

pub const KERNEL_CODE: u16 = 0x08;
pub const KERNEL_DATA: u16 = 0x10;
// The low two bits request ring 3.
pub const USER_DATA: u16 = 0x18 | 3;
pub const USER_CODE: u16 = 0x20 | 3;
const TSS_SELECTOR: u16 = 0x28;

/// Stack a processor switches to when a trap arrives from user mode. The
/// kernel handles one trap at a time on each processor and never blocks
/// inside one, so one stack per processor serves every task.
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

// Entry `n` is written once by processor `n` in `init`, with interrupts
// off, before it runs anything else; afterwards only that processor's CPU
// reads it.
static mut DOUBLE_FAULT_STACKS: [Stack<DOUBLE_FAULT_STACK_SIZE>; MAX_CPUS] =
    [const { Stack([0; DOUBLE_FAULT_STACK_SIZE]) }; MAX_CPUS];
static mut KERNEL_STACKS: [Stack<KERNEL_STACK_SIZE>; MAX_CPUS] =
    [const { Stack([0; KERNEL_STACK_SIZE]) }; MAX_CPUS];
static mut TSSS: [Tss; MAX_CPUS] = [const {
    Tss {
        reserved0: 0,
        rsp: [0; 3],
        reserved1: 0,
        ist: [0; 7],
        reserved2: 0,
        reserved3: 0,
        // Past the end of the TSS: no I/O permission bitmap.
        io_map_base: size_of::<Tss>() as u16,
    }
}; MAX_CPUS];
static mut GDTS: [[u64; 7]; MAX_CPUS] = [[
    0,
    0x00af_9a00_0000_ffff, // kernel code: present, ring 0, 64-bit
    0x00cf_9200_0000_ffff, // kernel data: present, ring 0, writable
    0x00cf_f200_0000_ffff, // user data: present, ring 3, writable
    0x00af_fa00_0000_ffff, // user code: present, ring 3, 64-bit
    0,                     // TSS descriptor, low half
    0,                     // TSS descriptor, high half
]; MAX_CPUS];

/// Top of the stack processor `cpu` uses for traps from user mode.
pub fn kernel_stack_top(cpu: usize) -> u64 {
    // SAFETY: only the address is taken.
    unsafe { (&raw const KERNEL_STACKS[cpu]).add(1) as u64 }
}

/// The processor whose kernel stack `address` lies in, if any.
pub fn stack_owner(address: u64) -> Option<usize> {
    let base = (&raw const KERNEL_STACKS) as u64;
    let cpu = address.checked_sub(base)? / KERNEL_STACK_SIZE as u64;
    (cpu < MAX_CPUS as u64).then_some(cpu as usize)
}

/// Loads processor `cpu`'s own GDT and TSS, replacing the bootloader's.
pub fn init(cpu: usize) {
    // SAFETY: runs once on each processor, for its own entries, with
    // interrupts off, so nothing else touches them. The descriptors are
    // valid for long mode, and the code after the far return keeps running
    // at the same address under the new code segment.
    unsafe {
        let tss = &raw mut TSSS[cpu];
        let stack_top = (&raw mut DOUBLE_FAULT_STACKS[cpu]).add(1) as u64;
        (&raw mut (*tss).ist[(DOUBLE_FAULT_IST - 1) as usize]).write_unaligned(stack_top);
        (&raw mut (*tss).rsp[0]).write_unaligned(kernel_stack_top(cpu));

        let tss = tss as u64;
        let limit = (size_of::<Tss>() - 1) as u64;
        let gdt = &raw mut GDTS[cpu];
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

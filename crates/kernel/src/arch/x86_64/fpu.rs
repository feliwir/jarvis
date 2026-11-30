//! Floating-point and SIMD register state.
//!
//! The kernel itself never touches these registers (it is built without
//! them), so the state in the CPU always belongs to the last thread that
//! ran in user mode. It is swapped only when a different thread runs next.
//! Only the SSE state is enabled; AVX and later extensions stay off.

use core::arch::asm;

/// Saved x87 and SSE registers, in the `fxsave` layout.
#[repr(C, align(16))]
pub struct FpuState([u8; 512]);

impl Default for FpuState {
    /// The state a new thread starts with: everything zero, exceptions
    /// masked, round-to-nearest.
    fn default() -> Self {
        let mut state = Self([0; 512]);
        // x87 control word.
        state.0[0..2].copy_from_slice(&0x037f_u16.to_le_bytes());
        // SSE control and status.
        state.0[24..28].copy_from_slice(&0x1f80_u32.to_le_bytes());
        state
    }
}

impl FpuState {
    /// Stores the CPU's current registers here.
    pub fn save(&mut self) {
        // SAFETY: the buffer has the size and alignment `fxsave` needs.
        unsafe {
            asm!("fxsave64 [{}]", in(reg) self.0.as_mut_ptr(), options(nostack, preserves_flags))
        };
    }

    /// Loads these registers into the CPU.
    pub fn restore(&self) {
        // SAFETY: the buffer holds a state written by `fxsave` or `default`,
        // whose reserved fields are zero.
        unsafe {
            asm!("fxrstor64 [{}]", in(reg) self.0.as_ptr(), options(readonly, nostack, preserves_flags))
        };
    }
}

/// Lets user code use SSE, with its state saved through `fxsave`.
pub fn init() {
    const CR0_MP: u64 = 1 << 1;
    const CR0_EM: u64 = 1 << 2;
    const CR0_TS: u64 = 1 << 3;
    const CR4_OSFXSR: u64 = 1 << 9;
    const CR4_OSXMMEXCPT: u64 = 1 << 10;
    // SAFETY: every x86_64 CPU has SSE and fxsave; these bits only enable
    // them.
    unsafe {
        asm!(
            "mov {tmp}, cr0",
            "and {tmp}, {clear0}",
            "or {tmp}, {set0}",
            "mov cr0, {tmp}",
            "mov {tmp}, cr4",
            "or {tmp}, {set4}",
            "mov cr4, {tmp}",
            "fninit",
            tmp = out(reg) _,
            clear0 = in(reg) !(CR0_EM | CR0_TS),
            set0 = in(reg) CR0_MP,
            set4 = in(reg) CR4_OSFXSR | CR4_OSXMMEXCPT,
            options(nostack),
        );
    }
}

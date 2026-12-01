//! Floating-point and SIMD register state.
//!
//! The kernel itself never touches these registers (it is built without
//! them), so the state in the CPU always belongs to the last thread that
//! ran in user mode. It is swapped only when a different thread runs next.
//!
//! Where the CPU has `xsave`, the kernel enables every vector extension it
//! knows how to save (AVX, and AVX-512 where present) and keeps each
//! thread's state in an area of the size the CPU reports. Otherwise only
//! SSE is enabled and saved with `fxsave`.

use alloc::boxed::Box;
use alloc::vec;
use core::arch::asm;
use core::arch::x86_64::__cpuid_count;
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

/// Whether state is saved with `xsave` (else `fxsave`).
static XSAVE: AtomicBool = AtomicBool::new(false);
/// Bytes of a thread's saved state.
static SIZE: AtomicUsize = AtomicUsize::new(512);

/// State components: x87, SSE, AVX, and AVX-512's opmask and upper halves.
const X87: u64 = 1 << 0;
const SSE: u64 = 1 << 1;
const AVX: u64 = 1 << 2;
const AVX512: u64 = 0b111 << 5;

#[derive(Clone, Copy)]
#[repr(C, align(64))]
struct Block([u8; 64]);

/// Saved vector registers of one thread, in the `xsave` (or `fxsave`)
/// layout.
pub struct FpuState(Box<[Block]>);

impl Default for FpuState {
    /// The state a new thread starts with: everything zero, exceptions
    /// masked, round-to-nearest. The `xsave` header is zero, which means
    /// every extended component starts in its initial state.
    fn default() -> Self {
        let blocks = SIZE.load(Ordering::Relaxed).div_ceil(64);
        let mut state = Self(vec![Block([0; 64]); blocks].into_boxed_slice());
        let legacy = &mut state.0[0].0;
        // x87 control word.
        legacy[0..2].copy_from_slice(&0x037f_u16.to_le_bytes());
        // SSE control and status.
        legacy[24..28].copy_from_slice(&0x1f80_u32.to_le_bytes());
        state
    }
}

impl FpuState {
    /// Bytes each thread's saved state takes.
    pub fn size() -> usize {
        SIZE.load(Ordering::Relaxed)
    }

    /// Stores the CPU's current registers here.
    pub fn save(&mut self) {
        let area = self.0.as_mut_ptr().cast::<u8>();
        // SAFETY: the area has the size the CPU asked for and 64-byte
        // alignment; all components are saved (edx:eax all ones).
        unsafe {
            if XSAVE.load(Ordering::Relaxed) {
                asm!("xsave64 [{}]", in(reg) area, in("eax") u32::MAX, in("edx") u32::MAX,
                     options(nostack, preserves_flags));
            } else {
                asm!("fxsave64 [{}]", in(reg) area, options(nostack, preserves_flags));
            }
        }
    }

    /// Loads these registers into the CPU.
    pub fn restore(&self) {
        let area = self.0.as_ptr().cast::<u8>();
        // SAFETY: the area holds a state written by `save` or `default`,
        // whose reserved fields and header are valid.
        unsafe {
            if XSAVE.load(Ordering::Relaxed) {
                asm!("xrstor64 [{}]", in(reg) area, in("eax") u32::MAX, in("edx") u32::MAX,
                     options(readonly, nostack, preserves_flags));
            } else {
                asm!("fxrstor64 [{}]", in(reg) area, options(readonly, nostack, preserves_flags));
            }
        }
    }
}

/// What the kernel enabled, for the boot message.
pub struct Enabled {
    pub avx: bool,
    pub avx512: bool,
    pub size: usize,
}

/// Lets user code use SSE and, where the CPU can save them, AVX and
/// AVX-512.
pub fn init() -> Enabled {
    const CR0_MP: u64 = 1 << 1;
    const CR0_EM: u64 = 1 << 2;
    const CR0_TS: u64 = 1 << 3;
    const CR4_OSFXSR: u64 = 1 << 9;
    const CR4_OSXMMEXCPT: u64 = 1 << 10;
    const CR4_OSXSAVE: u64 = 1 << 18;
    let features = __cpuid_count(1, 0);
    let has_xsave = features.ecx & (1 << 26) != 0;
    let has_avx = features.ecx & (1 << 28) != 0;
    let mut cr4 = CR4_OSFXSR | CR4_OSXMMEXCPT;
    if has_xsave {
        cr4 |= CR4_OSXSAVE;
    }
    // SAFETY: every x86_64 CPU has SSE and fxsave, and `xsave` was checked;
    // these bits only enable them.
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
            set4 = in(reg) cr4,
            options(nostack),
        );
    }
    if !has_xsave {
        return Enabled {
            avx: false,
            avx512: false,
            size: 512,
        };
    }
    // Leaf 0xd exists on CPUs with `xsave`.
    let supported = __cpuid_count(0xd, 0);
    let supported = supported.eax as u64 | (supported.edx as u64) << 32;
    let mut components = X87 | SSE;
    if has_avx && supported & AVX != 0 {
        components |= AVX;
        if supported & AVX512 == AVX512 {
            components |= AVX512;
        }
    }
    // SAFETY: OSXSAVE is set, and only supported components are enabled
    // (x87 and SSE always are).
    unsafe {
        asm!("xsetbv", in("ecx") 0, in("eax") components as u32,
             in("edx") (components >> 32) as u32, options(nostack));
    }
    // Now ebx reports the size for what is enabled.
    let size = __cpuid_count(0xd, 0).ebx as usize;
    SIZE.store(size.max(576), Ordering::Relaxed);
    XSAVE.store(true, Ordering::Relaxed);
    Enabled {
        avx: components & AVX != 0,
        avx512: components & AVX512 != 0,
        size,
    }
}

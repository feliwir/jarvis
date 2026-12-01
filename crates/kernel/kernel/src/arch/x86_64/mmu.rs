//! The processor's side of paging: the register that names the active
//! address space, and the cache of translations.

use core::arch::asm;

/// The address-space register: the root table's address, and flag bits.
pub fn root() -> u64 {
    let cr3: u64;
    // SAFETY: reading CR3 has no side effects.
    unsafe { asm!("mov {}, cr3", out(reg) cr3, options(nomem, nostack, preserves_flags)) };
    cr3
}

/// Loads the address space with root table `root`, dropping the cached
/// translations of everything not marked global.
///
/// # Safety
/// `root` must be the root of page tables that map the kernel as the
/// active ones do, so that the code and stack in use stay valid.
pub unsafe fn set_root(root: u64) {
    // SAFETY: forwarded to the caller.
    unsafe { asm!("mov cr3, {}", in(reg) root, options(nostack, preserves_flags)) };
}

/// Drops this processor's cached translation of the page at `virt`.
pub fn invalidate(virt: u64) {
    // SAFETY: `invlpg` only empties a cache entry.
    unsafe { asm!("invlpg [{}]", in(reg) virt, options(nostack, preserves_flags)) };
}

/// The page attribute table: the memory type each combination of a page
/// entry's PAT, no-cache and write-through bits selects.
const PAT_MSR: u32 = 0x277;
/// Entries 0-3 as the processor starts (write-back, write-through,
/// uncached-minus, uncached), so ordinary mappings mean what they always
/// did; entry 4 write-combining, for framebuffers; 5-7 as 1-3.
const PAT: u64 = 0x0007_0401_0007_0406;

/// Sets this processor's page attribute table to [`PAT`]. Every processor
/// must have the same one before it uses a mapping that selects entry 4.
pub fn set_memory_types() {
    // SAFETY: only entry 4 changes, from write-back to write-combining,
    // and no mapping selects it before this has run on every processor.
    unsafe {
        asm!(
            "wrmsr",
            in("ecx") PAT_MSR,
            in("eax") PAT as u32,
            in("edx") (PAT >> 32) as u32,
            options(nostack, preserves_flags)
        )
    };
}

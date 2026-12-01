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

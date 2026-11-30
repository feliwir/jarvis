//! Four-level page tables.
//!
//! These functions edit the address space the CPU is currently running in,
//! which for now is the one the bootloader built: the kernel image at its
//! link address and all usable RAM in the direct map. Page-table frames are
//! reached through the direct map.

use core::arch::asm;

use crate::arch::{MapError, MapFlags, PAGE_SIZE};
use crate::mm;

const PRESENT: u64 = 1 << 0;
const WRITABLE: u64 = 1 << 1;
const LARGE: u64 = 1 << 7;
const NO_EXECUTE: u64 = 1 << 63;
const ADDRESS: u64 = 0x000f_ffff_ffff_f000;

const ENTRIES: usize = 512;
type Table = [u64; ENTRIES];

/// Index into the table at `level` (3 is the root, 0 holds the pages).
fn index(virt: u64, level: u32) -> usize {
    (virt >> (12 + 9 * level)) as usize % ENTRIES
}

fn root() -> *mut Table {
    let cr3: u64;
    // SAFETY: reading CR3 has no side effects.
    unsafe { asm!("mov {}, cr3", out(reg) cr3, options(nomem, nostack, preserves_flags)) };
    mm::phys_to_virt(cr3 & ADDRESS).cast()
}

/// Walks to the lowest-level table for `virt`. Returns a pointer to the
/// page's entry, or the error that stopped the walk. With `alloc_frame`,
/// missing tables are created; without, a missing table is `Ok(None)`.
///
/// # Safety
/// The active page tables must be well-formed and reachable through the
/// direct map, and nothing else may be editing them.
unsafe fn walk(
    virt: u64,
    mut alloc_frame: Option<&mut dyn FnMut() -> Option<u64>>,
) -> Result<Option<*mut u64>, MapError> {
    let mut table = root();
    for level in [3, 2, 1] {
        // SAFETY: `table` is a live page table per this function's contract.
        let entry = unsafe { &mut (*table)[index(virt, level)] };
        if *entry & PRESENT == 0 {
            let Some(alloc_frame) = alloc_frame.as_mut() else {
                return Ok(None);
            };
            let frame = alloc_frame().ok_or(MapError::OutOfFrames)?;
            // SAFETY: the frame is fresh from the allocator, so nothing else
            // refers to it, and it is in the direct map.
            unsafe { mm::phys_to_virt(frame).write_bytes(0, PAGE_SIZE as usize) };
            // Permissions are enforced at the page entry, so tables allow
            // everything the kernel may need below them.
            *entry = frame | PRESENT | WRITABLE;
        } else if *entry & LARGE != 0 {
            return Err(MapError::LargePage);
        }
        table = mm::phys_to_virt(*entry & ADDRESS).cast();
    }
    // SAFETY: as above.
    Ok(Some(unsafe { &raw mut (*table)[index(virt, 0)] }))
}

/// Maps the page at `virt` to the frame at `phys`. Page tables that do not
/// exist yet are taken from `alloc_frame`.
///
/// # Safety
/// The mapping must not alias memory in a way that breaks Rust's rules:
/// `phys` must be a frame the caller owns. See also [`walk`].
pub unsafe fn map_page(
    virt: u64,
    phys: u64,
    flags: MapFlags,
    alloc_frame: &mut dyn FnMut() -> Option<u64>,
) -> Result<(), MapError> {
    assert!(
        virt.is_multiple_of(PAGE_SIZE) && phys.is_multiple_of(PAGE_SIZE),
        "unaligned mapping"
    );
    // SAFETY: forwarded to the caller.
    let entry = unsafe { walk(virt, Some(alloc_frame))? }.expect("walk creates missing tables");
    // SAFETY: `walk` returned a pointer into a live table.
    unsafe {
        if *entry & PRESENT != 0 {
            return Err(MapError::AlreadyMapped);
        }
        let mut bits = phys | PRESENT;
        if flags.writable {
            bits |= WRITABLE;
        }
        if !flags.executable {
            bits |= NO_EXECUTE;
        }
        // The entry was not present, so no stale translation can be cached.
        *entry = bits;
    }
    Ok(())
}

/// Removes the mapping of the page at `virt` and returns the frame it
/// pointed to. Page tables are left in place.
///
/// # Safety
/// Nothing may use the page afterwards. See also [`walk`].
pub unsafe fn unmap_page(virt: u64) -> Option<u64> {
    // SAFETY: forwarded to the caller.
    let entry = unsafe { walk(virt, None) }.ok()??;
    // SAFETY: `walk` returned a pointer into a live table.
    unsafe {
        if *entry & PRESENT == 0 {
            return None;
        }
        let phys = *entry & ADDRESS;
        *entry = 0;
        asm!("invlpg [{}]", in(reg) virt, options(nostack, preserves_flags));
        Some(phys)
    }
}

/// The physical address `virt` is mapped to, if any.
pub fn translate(virt: u64) -> Option<u64> {
    let mut table = root();
    for level in [3, 2, 1, 0] {
        // SAFETY: the active tables are well-formed and only read here.
        let entry = unsafe { (*table)[index(virt, level)] };
        if entry & PRESENT == 0 {
            return None;
        }
        if level == 0 || entry & LARGE != 0 {
            let page_mask = (1u64 << (12 + 9 * level)) - 1;
            return Some((entry & ADDRESS & !page_mask) | (virt & page_mask));
        }
        table = mm::phys_to_virt(entry & ADDRESS).cast();
    }
    unreachable!("level 0 always returns")
}

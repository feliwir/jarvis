//! Four-level page tables.
//!
//! The upper half of every address space is the kernel's and is shared: all
//! spaces point at the same kernel page tables. The lower half belongs to
//! the task. Page-table frames are reached through the direct map.
//!
//! The tables are plain memory; only loading one and dropping cached
//! translations touch the processor, through `mmu`. The host build, which
//! runs the kernel's logic in tests, uses this same code over its own
//! `mmu` and simulated memory.

use super::mmu;
use core::sync::atomic::{AtomicU64, Ordering};

use crate::arch::{MapError, MapFlags, PAGE_SIZE, USER_END};
use crate::mm;

const PRESENT: u64 = 1 << 0;
const WRITABLE: u64 = 1 << 1;
const USER: u64 = 1 << 2;
const WRITE_THROUGH: u64 = 1 << 3;
const NO_CACHE: u64 = 1 << 4;
const LARGE: u64 = 1 << 7;
/// In a lowest-level entry, bit 7 is the PAT bit: with write-through and
/// no-cache clear it selects PAT entry 4, which `mmu::set_memory_types`
/// makes write-combining.
const PAT_4: u64 = 1 << 7;
/// Ignored by the CPU; marks device registers, which the kernel must not
/// touch on behalf of a process.
const DEVICE: u64 = 1 << 9;
const NO_EXECUTE: u64 = 1 << 63;
const ADDRESS: u64 = 0x000f_ffff_ffff_f000;

const ENTRIES: usize = 512;
/// What one lowest-level table maps.
const TABLE_SPAN: u64 = ENTRIES as u64 * PAGE_SIZE;
/// Root-table entries below this index map the user half.
const USER_ROOT_ENTRIES: usize = ENTRIES / 2;
type Table = [u64; ENTRIES];

/// Root of the address space the kernel booted in, which has no user half.
static KERNEL_ROOT: AtomicU64 = AtomicU64::new(0);

/// Remembers the active address space as the kernel's own. Called once,
/// at boot.
pub fn remember_kernel_space() {
    KERNEL_ROOT.store(active_root(), Ordering::Relaxed);
}

/// Whether this processor runs in the address space with root `root`.
pub fn is_active(root: u64) -> bool {
    active_root() == root
}

/// Switches this processor to the kernel's own address space.
pub fn activate_kernel_space() {
    let root = KERNEL_ROOT.load(Ordering::Relaxed);
    if root != 0 && active_root() != root {
        // SAFETY: as in `AddressSpace::activate`.
        unsafe { mmu::set_root(root) };
    }
}

/// Drops this processor's cached translations of the user half (and of
/// any kernel page not marked global).
pub fn flush_user() {
    // SAFETY: loading the root that is loaded already only empties the
    // translation cache.
    unsafe { mmu::set_root(mmu::root()) };
}

/// Index into the table at `level` (3 is the root, 0 holds the pages).
fn index(virt: u64, level: u32) -> usize {
    (virt >> (12 + 9 * level)) as usize % ENTRIES
}

fn table(phys: u64) -> *mut Table {
    mm::phys_to_virt(phys).cast()
}

fn active_root() -> u64 {
    mmu::root() & ADDRESS
}

/// A set of page tables. This is a handle: dropping it frees nothing, see
/// [`destroy`](Self::destroy).
#[derive(Debug, PartialEq, Eq)]
pub struct AddressSpace {
    /// Physical address of the root table.
    root: u64,
}

impl AddressSpace {
    /// The address space the CPU is running in.
    pub fn active() -> Self {
        Self {
            root: active_root(),
        }
    }

    /// Creates an address space with the kernel half of the active one and
    /// an empty user half. `None` if no frame is free.
    ///
    /// Kernel mappings added later are visible here only if they fall under
    /// a root entry that already exists, which holds for the kernel image,
    /// the direct map and the heap.
    pub fn new_user() -> Option<Self> {
        let root = mm::alloc_frame()?;
        // SAFETY: the new frame is unaliased and in the direct map; the
        // active root is a live table that is only read.
        unsafe {
            let (new, active) = (&mut *table(root), &*table(active_root()));
            new[..USER_ROOT_ENTRIES].fill(0);
            new[USER_ROOT_ENTRIES..].copy_from_slice(&active[USER_ROOT_ENTRIES..]);
        }
        Some(Self { root })
    }

    /// The address space with root table `root`.
    ///
    /// # Safety
    /// `root` must be the root of a live address space, which must stay
    /// live while the handle is used.
    pub unsafe fn from_root(root: u64) -> Self {
        Self { root }
    }

    /// Physical address of the root table, for [`from_root`](Self::from_root).
    pub fn root(&self) -> u64 {
        self.root
    }

    /// Makes the CPU run in this address space.
    pub fn activate(&self) {
        if active_root() != self.root {
            // SAFETY: every address space maps the kernel identically, so
            // the code and stack in use stay valid across the switch.
            unsafe { mmu::set_root(self.root) };
        }
    }

    /// Makes the CPU run in this address space, dropping any translations
    /// it holds for it, even if it is the active one.
    pub fn activate_flushing(&self) {
        // SAFETY: as in `activate`.
        unsafe { mmu::set_root(self.root) };
    }

    /// Walks to the entry for the page at `virt`. With `create`, missing
    /// tables are allocated; without, a missing table is `Ok(None)`.
    ///
    /// # Safety
    /// The tables must be well-formed and nothing else may be editing them.
    unsafe fn walk(&self, virt: u64, create: bool) -> Result<Option<*mut u64>, MapError> {
        // SAFETY: forwarded to the caller.
        unsafe { self.walk_counting(virt, create, &mut 0) }
    }

    /// As [`walk`](Self::walk), adding the tables it allocates to `created`.
    ///
    /// # Safety
    /// As for [`walk`](Self::walk).
    unsafe fn walk_counting(
        &self,
        virt: u64,
        create: bool,
        created: &mut u64,
    ) -> Result<Option<*mut u64>, MapError> {
        let user = virt < USER_END;
        let mut current = table(self.root);
        for level in [3, 2, 1] {
            // SAFETY: `current` is a live page table per this function's contract.
            let entry = unsafe { &mut (*current)[index(virt, level)] };
            if *entry & PRESENT == 0 {
                if !create {
                    return Ok(None);
                }
                let frame = mm::alloc_frame().ok_or(MapError::OutOfFrames)?;
                // SAFETY: the frame is fresh from the allocator, so nothing
                // else refers to it, and it is in the direct map.
                unsafe { mm::phys_to_virt(frame).write_bytes(0, PAGE_SIZE as usize) };
                *created += 1;
                // Permissions are enforced at the page entry, so tables allow
                // everything that may be needed below them. Only tables in
                // the user half are reachable from user mode.
                *entry = frame | PRESENT | WRITABLE | if user { USER } else { 0 };
            } else if *entry & LARGE != 0 {
                return Err(MapError::LargePage);
            }
            current = table(*entry & ADDRESS);
        }
        // SAFETY: as above.
        Ok(Some(unsafe { &raw mut (*current)[index(virt, 0)] }))
    }

    /// How many page tables mapping pages anywhere in `[start, end)` would
    /// still need: what [`create_tables`](Self::create_tables) would
    /// allocate.
    pub fn tables_missing(&self, start: u64, end: u64) -> u64 {
        let first = start - start % TABLE_SPAN;
        let mut missing = 0;
        let mut virt = first;
        while virt < end {
            let mut current = Some(table(self.root));
            for level in [3, 2, 1] {
                let below = current.and_then(|table_at| {
                    // SAFETY: the tables are well-formed and only read here.
                    let entry = unsafe { (*table_at)[index(virt, level)] };
                    (entry & PRESENT != 0).then(|| table(entry & ADDRESS))
                });
                // A missing table serves every span under its entry: it
                // is counted at the first of them the range reaches.
                let entry_span = 1u64 << (12 + 9 * level);
                if below.is_none() && (virt == first || virt.is_multiple_of(entry_span)) {
                    missing += 1;
                }
                current = below;
            }
            virt += TABLE_SPAN;
        }
        missing
    }

    /// Allocates the page tables for the pages in `[start, end)`, so that
    /// mapping any of them later allocates nothing. Returns how many it
    /// allocated, also when it ran out of frames part-way: what it made
    /// stays.
    ///
    /// # Safety
    /// As for [`walk`](Self::walk).
    pub unsafe fn create_tables(&self, start: u64, end: u64) -> (u64, Result<(), MapError>) {
        let mut created = 0;
        let mut virt = start - start % TABLE_SPAN;
        while virt < end {
            // SAFETY: forwarded to the caller.
            if let Err(error) = unsafe { self.walk_counting(virt, true, &mut created) } {
                return (created, Err(error));
            }
            virt += TABLE_SPAN;
        }
        (created, Ok(()))
    }

    /// Maps the page at `virt` to the frame at `phys`.
    ///
    /// # Panics
    /// If an address is unaligned, or `flags.user` does not match the half
    /// of the address space `virt` lies in.
    ///
    /// # Safety
    /// For a kernel mapping, `phys` must be a frame the caller owns, so the
    /// mapping does not alias memory Rust code relies on. See also [`walk`].
    pub unsafe fn map_page(&self, virt: u64, phys: u64, flags: MapFlags) -> Result<(), MapError> {
        assert!(
            virt.is_multiple_of(PAGE_SIZE) && phys.is_multiple_of(PAGE_SIZE),
            "unaligned mapping of {virt:#x} to {phys:#x}"
        );
        assert_eq!(
            flags.user,
            virt < USER_END,
            "mapping {virt:#x} in the wrong half"
        );
        // SAFETY: forwarded to the caller.
        let entry = unsafe { self.walk(virt, true)? }.expect("walk creates missing tables");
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
            if flags.user {
                bits |= USER;
            }
            if flags.device && flags.cached {
                bits |= DEVICE;
            } else if flags.device && flags.write_combining {
                bits |= DEVICE | PAT_4;
            } else if flags.device {
                bits |= DEVICE | NO_CACHE | WRITE_THROUGH;
            }
            *entry = bits;
            // The entry was not present, but this processor may still hold
            // a translation from when it was, made while another processor
            // had it mapped. User mappings are covered by the flush the
            // kernel requests whenever it unmaps; kernel ones are not.
            if !flags.user {
                mmu::invalidate(virt);
            }
        }
        Ok(())
    }

    /// Removes the mapping of the page at `virt` and returns the frame it
    /// pointed to. Page tables are left in place.
    ///
    /// # Safety
    /// Nothing may use the page afterwards. See also [`walk`].
    pub unsafe fn unmap_page(&self, virt: u64) -> Option<u64> {
        // SAFETY: forwarded to the caller.
        let entry = unsafe { self.walk(virt, false) }.ok()??;
        // SAFETY: `walk` returned a pointer into a live table.
        unsafe {
            if *entry & PRESENT == 0 {
                return None;
            }
            let phys = *entry & ADDRESS;
            *entry = 0;
            mmu::invalidate(virt);
            Some(phys)
        }
    }

    /// Sets whether the page at `virt`, if it is mapped, may be written
    /// and executed. This processor's cached translation goes; others'
    /// are the caller's to flush. Returns whether the page was mapped.
    ///
    /// # Safety
    /// Nothing may rely on the page's old permissions. See also [`walk`].
    pub unsafe fn protect_page(&self, virt: u64, writable: bool, executable: bool) -> bool {
        // SAFETY: forwarded to the caller.
        let Some(entry) = unsafe { self.walk(virt, false) }.ok().flatten() else {
            return false;
        };
        // SAFETY: `walk` returned a pointer into a live table.
        unsafe {
            if *entry & PRESENT == 0 {
                return false;
            }
            let mut bits = *entry & !(WRITABLE | NO_EXECUTE);
            if writable {
                bits |= WRITABLE;
            }
            if !executable {
                bits |= NO_EXECUTE;
            }
            *entry = bits;
            mmu::invalidate(virt);
        }
        true
    }

    /// The physical address `virt` is mapped to, if any.
    pub fn translate(&self, virt: u64) -> Option<u64> {
        self.lookup(virt, 0).map(|(phys, _)| phys)
    }

    /// Like [`translate`](Self::translate), but only for memory that code
    /// running in user mode can read, or with `writable`, write.
    pub fn translate_user(&self, virt: u64, writable: bool) -> Option<u64> {
        if virt >= USER_END {
            return None;
        }
        self.lookup(virt, USER | if writable { WRITABLE } else { 0 })
            .filter(|&(_, entry)| entry & DEVICE == 0)
            .map(|(phys, _)| phys)
    }

    /// Translates `virt`, requiring `required` bits at every level. Returns
    /// the physical address and the last entry.
    fn lookup(&self, virt: u64, required: u64) -> Option<(u64, u64)> {
        let mut current = table(self.root);
        for level in [3, 2, 1, 0] {
            // SAFETY: the tables are well-formed and only read here.
            let entry = unsafe { (*current)[index(virt, level)] };
            if entry & (PRESENT | required) != PRESENT | required {
                return None;
            }
            if level == 0 || entry & LARGE != 0 {
                let page_mask = (1u64 << (12 + 9 * level)) - 1;
                return Some(((entry & ADDRESS & !page_mask) | (virt & page_mask), entry));
            }
            current = table(entry & ADDRESS);
        }
        unreachable!("level 0 always returns")
    }

    /// Frees the page tables of the user half, including the root. The
    /// frames mapped there are left alone: they belong to whoever mapped
    /// them.
    ///
    /// # Panics
    /// If this is the active address space.
    ///
    /// # Safety
    /// Nothing may use the address space afterwards.
    pub unsafe fn destroy(self) {
        assert_ne!(
            active_root(),
            self.root,
            "destroying the active address space"
        );
        // SAFETY: forwarded to the caller; the kernel half is not touched.
        unsafe {
            for entry in &(&*table(self.root))[..USER_ROOT_ENTRIES] {
                if entry & PRESENT != 0 {
                    free_subtree(entry & ADDRESS, 2);
                }
            }
        }
        mm::free_frame(self.root);
    }
}

/// Frees the table at `phys` on `level` and the tables below it.
///
/// # Safety
/// As for [`AddressSpace::destroy`].
unsafe fn free_subtree(phys: u64, level: u32) {
    if level > 0 {
        // SAFETY: `phys` is a live page table owned by the space being
        // destroyed.
        for entry in unsafe { &*table(phys) } {
            if entry & PRESENT != 0 {
                // SAFETY: as above, one level down. User mappings never use
                // large pages, so every present entry is a table.
                unsafe { free_subtree(entry & ADDRESS, level - 1) };
            }
        }
    }
    mm::free_frame(phys);
}

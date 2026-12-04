//! The address space: mappings of memory objects, as `mmap` sees them.
//!
//! Every mapping is a memory object of its own. The bookkeeping lives in a
//! fixed table, because the heap itself grows through here.

use core::sync::atomic::{AtomicBool, Ordering};

use jarvis_abi::CapId;

use super::kernel;
use crate::error::{Errno, Result};
use crate::header::errno::{EEXIST, EFAULT, EINVAL, ENOMEM};
use jarvis_abi::syscall::MAP_WRITE;

pub const PAGE: usize = 4096;
/// Where mappings go: far from the program, its stack and the heap of
/// native programs.
const BASE: u64 = 0x0000_2000_0000_0000;
const END: u64 = 0x0000_6000_0000_0000;
/// Pages to ask for at least when the budget runs out: 64 MiB.
const GROW_STEP: u64 = 16384;
/// The kernel allows 8192 mappings per process; a few are the program's
/// own.
const SLOTS: usize = 8000;

#[derive(Clone, Copy)]
struct Mapping {
    start: u64,
    pages: u64,
    memory: CapId,
}

struct Space {
    mappings: [Option<Mapping>; SLOTS],
    /// Address ranges given back, for reuse.
    free: [(u64, u64); 64],
    next: u64,
}

static LOCK: AtomicBool = AtomicBool::new(false);
static mut SPACE: Space = Space {
    mappings: [None; SLOTS],
    free: [(0, 0); 64],
    next: BASE,
};

fn with_space<T>(f: impl FnOnce(&mut Space) -> T) -> T {
    while LOCK
        .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
        .is_err()
    {
        core::hint::spin_loop();
    }
    // SAFETY: the lock gives exclusive access.
    let result = f(unsafe { &mut *core::ptr::addr_of_mut!(SPACE) });
    LOCK.store(false, Ordering::Release);
    result
}

impl Space {
    fn reserve(&mut self, pages: u64) -> Option<u64> {
        let size = pages * PAGE as u64;
        for slot in self.free.iter_mut() {
            if slot.1 >= size {
                let start = slot.0;
                slot.0 += size;
                slot.1 -= size;
                return Some(start);
            }
        }
        let start = self.next;
        // One unmapped page between mappings catches overruns.
        let next = start.checked_add(size + PAGE as u64)?;
        if next > END {
            return None;
        }
        self.next = next;
        Some(start)
    }

    fn release(&mut self, start: u64, pages: u64) {
        let size = pages * PAGE as u64;
        if let Some(slot) = self.free.iter_mut().find(|slot| slot.1 == 0) {
            *slot = (start, size);
        }
    }
}

/// Maps `len` bytes of fresh zeroed memory, writable, at `fixed` if
/// given (replacing what was mapped there). Returns the address.
pub fn map_anonymous(len: usize, fixed: Option<u64>) -> Result<u64> {
    map_anonymous_flags(len, fixed, true, MAP_WRITE)
}

/// [`map_anonymous`] with the kernel's map `flags` (`MAP_WRITE`,
/// `MAP_EXECUTE`), and at `fixed` only if nothing is mapped there unless
/// `replace`.
pub fn map_anonymous_flags(
    len: usize,
    fixed: Option<u64>,
    replace: bool,
    flags: u64,
) -> Result<u64> {
    if len == 0 {
        return Err(Errno(EINVAL));
    }
    let pages = len.div_ceil(PAGE) as u64;
    // The memory first, outside the lock: asking the process manager for
    // more budget is a message, which may itself need memory mapped (the
    // thread's message buffer).
    let memory = create(pages)?;
    let mapped = with_budget(|| map_new(memory, pages, fixed, replace, flags));
    if mapped.is_err() {
        kernel::cap_delete(memory);
    }
    mapped
}

fn map_new(
    memory: CapId,
    pages: u64,
    fixed: Option<u64>,
    replace: bool,
    flags: u64,
) -> Result<u64> {
    with_space(|space| {
        let start = match fixed {
            Some(address) if !replace => {
                let end = address.saturating_add(pages * PAGE as u64);
                if space
                    .mappings
                    .iter()
                    .flatten()
                    .any(|m| m.start < end && address < m.start + m.pages * PAGE as u64)
                {
                    return Err(Errno(EEXIST));
                }
                address
            }
            Some(address) => {
                unmap_range(space, address, pages * PAGE as u64, false);
                address
            }
            None => space.reserve(pages).ok_or(Errno(ENOMEM))?,
        };
        let slot = space
            .mappings
            .iter()
            .position(Option::is_none)
            .ok_or(Errno(ENOMEM))?;
        if let Err(error) = kernel::map_flags(memory, start, flags) {
            if fixed.is_none() {
                space.release(start, pages);
            }
            return Err(error);
        }
        space.mappings[slot] = Some(Mapping {
            start,
            pages,
            memory,
        });
        Ok(start)
    })
}

/// Maps the memory object `memory` (`len` bytes), writable, at a free
/// address, and returns it. The mapping owns the capability from then on;
/// [`unmap`] deletes it.
pub fn map_memory(memory: CapId, len: usize) -> Result<u64> {
    map_memory_flags(memory, len, jarvis_abi::syscall::MAP_WRITE)
}

/// [`map_memory`] with the kernel's map flags: for device memory, which
/// can be mapped write-combining or cached.
pub fn map_memory_flags(memory: CapId, len: usize, flags: u64) -> Result<u64> {
    let pages = len.div_ceil(PAGE) as u64;
    with_budget(|| map_existing(memory, pages, flags))
}

fn map_existing(memory: CapId, pages: u64, flags: u64) -> Result<u64> {
    with_space(|space| {
        let slot = space
            .mappings
            .iter()
            .position(Option::is_none)
            .ok_or(Errno(ENOMEM))?;
        let start = space.reserve(pages).ok_or(Errno(ENOMEM))?;
        if let Err(error) = kernel::map_flags(memory, start, flags) {
            space.release(start, pages);
            return Err(error);
        }
        space.mappings[slot] = Some(Mapping {
            start,
            pages,
            memory,
        });
        Ok(start)
    })
}

/// Whether this thread is asking for more memory already.
#[thread_local]
static GROWING: core::cell::Cell<bool> = core::cell::Cell::new(false);

/// A memory object of `pages` pages; when the budget is spent, asks the
/// process manager for more (with room to spare, so that it is not asked
/// for every allocation) and tries again.
fn create(pages: u64) -> Result<CapId> {
    match kernel::memory_create(pages) {
        Err(error) if error.0 == ENOMEM && super::process::can_grow() && !GROWING.get() => {
            GROWING.set(true);
            let grown = super::process::grow(pages.max(GROW_STEP));
            GROWING.set(false);
            grown?;
            kernel::memory_create(pages)
        }
        result => result,
    }
}

/// Pages to ask for when a mapping or a new thread finds the budget
/// spent: they cost a little of it too, for the kernel's page tables and
/// records.
const MAP_STEP: u64 = 64;

/// Runs `map`, and once more after asking the process manager for more
/// budget if the first try ran out of it. Outside the lock on the address
/// space: asking is a message, which may itself need memory mapped.
pub fn with_budget(mut map: impl FnMut() -> Result<u64>) -> Result<u64> {
    match map() {
        Err(error) if error.0 == ENOMEM && super::process::can_grow() && !GROWING.get() => {
            GROWING.set(true);
            let grown = super::process::grow(MAP_STEP);
            GROWING.set(false);
            grown?;
            map()
        }
        result => result,
    }
}

/// Removes the mappings that lie wholly within the range. Parts of a
/// mapping stay; the memory is released with the whole mapping only.
/// Returns whether any mapping overlaps the range only in part; then, if
/// `all_or_nothing`, nothing is removed.
fn unmap_range(space: &mut Space, address: u64, len: u64, all_or_nothing: bool) -> bool {
    let end = address.saturating_add(len);
    let partial = space.mappings.iter().flatten().any(|m| {
        let m_end = m.start + m.pages * PAGE as u64;
        m.start < end && address < m_end && !(m.start >= address && m_end <= end)
    });
    // All or nothing: a caller told the range could not be given back
    // goes on using all of it (the allocator does), so none of it may be
    // gone.
    if partial && all_or_nothing {
        return true;
    }
    for index in 0..SLOTS {
        let Some(mapping) = space.mappings[index] else {
            continue;
        };
        let mapping_end = mapping.start + mapping.pages * PAGE as u64;
        if mapping.start >= address && mapping_end <= end {
            kernel::unmap(mapping.start);
            kernel::cap_delete(mapping.memory);
            space.mappings[index] = None;
            space.release(mapping.start, mapping.pages);
        }
    }
    partial
}

/// Changes what the pages of `len` bytes at `address` allow: the
/// kernel's `MAP_WRITE`, `MAP_EXECUTE` or neither. The range may span
/// mappings, made here or by the loader.
pub fn protect(address: u64, len: usize, flags: u64) -> Result<()> {
    if !address.is_multiple_of(PAGE as u64) {
        return Err(Errno(EINVAL));
    }
    let pages = len.div_ceil(PAGE) as u64;
    if pages == 0 {
        return Ok(());
    }
    // Mostly within one mapping; across several the kernel wants each
    // part on its own, and page by page finds them.
    match kernel::protect(address, pages, flags) {
        Err(error) if error.0 == EFAULT && pages > 1 => {
            for page in 0..pages {
                kernel::protect(address + page * PAGE as u64, 1, flags)
                    .map_err(|error| if error.0 == EFAULT { Errno(ENOMEM) } else { error })?;
            }
            Ok(())
        }
        Err(error) if error.0 == EFAULT => Err(Errno(ENOMEM)),
        result => result,
    }
}

/// Unmaps the mappings within the range. Fails if the range covers a
/// mapping only in part, which cannot be given back: the caller (the
/// allocator trimming a segment) then knows the memory is still there and
/// keeps using it, instead of losing it.
pub fn unmap(address: u64, len: usize) -> Result<()> {
    let partial =
        with_space(|space| unmap_range(space, address, len.div_ceil(PAGE) as u64 * PAGE as u64, true));
    if partial { Err(Errno(EINVAL)) } else { Ok(()) }
}

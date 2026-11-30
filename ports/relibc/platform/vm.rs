//! The address space: mappings of memory objects, as `mmap` sees them.
//!
//! Every mapping is a memory object of its own. The bookkeeping lives in a
//! fixed table, because the heap itself grows through here.

use core::sync::atomic::{AtomicBool, Ordering};

use jarvis_abi::CapId;

use super::kernel;
use crate::error::{Errno, Result};
use crate::header::errno::{EINVAL, ENOMEM};

pub const PAGE: usize = 4096;
/// Where mappings go: far from the program, its stack and the heap of
/// native programs.
const BASE: u64 = 0x0000_2000_0000_0000;
const END: u64 = 0x0000_6000_0000_0000;
/// Pages to ask for at least when the budget runs out: 64 MiB.
const GROW_STEP: u64 = 16384;
/// The kernel allows this many mappings per process.
const SLOTS: usize = 1000;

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

/// Maps `len` bytes of fresh zeroed memory, at `fixed` if given. Returns
/// the address.
pub fn map_anonymous(len: usize, fixed: Option<u64>) -> Result<u64> {
    if len == 0 {
        return Err(Errno(EINVAL));
    }
    let pages = len.div_ceil(PAGE) as u64;
    with_space(|space| {
        let start = match fixed {
            Some(address) => {
                unmap_range(space, address, pages * PAGE as u64);
                address
            }
            None => space.reserve(pages).ok_or(Errno(ENOMEM))?,
        };
        let slot = space
            .mappings
            .iter()
            .position(Option::is_none)
            .ok_or(Errno(ENOMEM))?;
        let created = kernel::memory_create(pages).or_else(|error| {
            // Out of budget: ask the process manager for more, with room
            // to spare so that it is not asked for every allocation.
            if error.0 != ENOMEM || !super::process::can_grow() {
                return Err(error);
            }
            super::process::grow(pages.max(GROW_STEP))?;
            kernel::memory_create(pages)
        });
        let memory = match created {
            Ok(memory) => memory,
            Err(error) => {
                if fixed.is_none() {
                    space.release(start, pages);
                }
                return Err(error);
            }
        };
        if let Err(error) = kernel::map(memory, start, true, false) {
            kernel::cap_delete(memory);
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

/// Removes the mappings that lie wholly within the range. Parts of a
/// mapping stay; the memory is released with the whole mapping only.
fn unmap_range(space: &mut Space, address: u64, len: u64) {
    let end = address.saturating_add(len);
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
}

pub fn unmap(address: u64, len: usize) {
    with_space(|space| unmap_range(space, address, len.div_ceil(PAGE) as u64 * PAGE as u64));
}

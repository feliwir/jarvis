//! Kernel heap allocator.

use core::alloc::Layout;
use core::ptr::null_mut;

/// Every block is a multiple of this size and aligned to it, so any free
/// block can hold a [`Free`] header and splitting never leaves a remainder
/// too small to track.
const GRAIN: usize = 16;

/// Header stored at the start of each free block.
#[repr(C)]
struct Free {
    size: usize,
    next: *mut Free,
}

const _: () = assert!(size_of::<Free>() <= GRAIN && align_of::<Free>() <= GRAIN);

/// A first-fit allocator over an address-ordered free list.
///
/// Neighbouring free blocks are merged on every free, so memory that is
/// entirely freed becomes one block again. Allocation and free are linear in
/// the number of free blocks.
pub struct Heap {
    head: *mut Free,
    free_bytes: usize,
}

// SAFETY: the heap owns the memory its raw pointers refer to.
unsafe impl Send for Heap {}

impl Default for Heap {
    fn default() -> Self {
        Self::empty()
    }
}

impl Heap {
    pub const fn empty() -> Self {
        Self {
            head: null_mut(),
            free_bytes: 0,
        }
    }

    pub fn free_bytes(&self) -> usize {
        self.free_bytes
    }

    /// Gives the heap `len` bytes at `start` to allocate from.
    ///
    /// # Safety
    /// The range must be valid for reads and writes, unused by anything else
    /// for as long as the heap lives, and not overlap a range added before.
    pub unsafe fn add_region(&mut self, start: *mut u8, len: usize) {
        let pad = start.align_offset(GRAIN);
        if len < pad + GRAIN {
            return;
        }
        let size = (len - pad) & !(GRAIN - 1);
        // SAFETY: the trimmed range lies inside the caller's range.
        unsafe { self.insert(start.add(pad), size) };
    }

    /// Returns null if no free block fits.
    pub fn alloc(&mut self, layout: Layout) -> *mut u8 {
        let Some((size, align)) = grain(layout) else {
            return null_mut();
        };
        let mut link: *mut *mut Free = &mut self.head;
        // SAFETY: every pointer in the list is a live free block owned by the
        // heap, and `link` points either at `self.head` or into such a block.
        unsafe {
            while !(*link).is_null() {
                let block = *link;
                let (start, end) = (block as usize, block as usize + (*block).size);
                let data = start.next_multiple_of(align);
                if let Some(data_end) = data.checked_add(size).filter(|&e| e <= end) {
                    // Both remainders are multiples of GRAIN, so each is
                    // either empty or big enough for a header.
                    let (front, tail) = (data - start, end - data_end);
                    let mut next = (*block).next;
                    if tail > 0 {
                        let tail_block = block.byte_add(front + size);
                        tail_block.write(Free { size: tail, next });
                        next = tail_block;
                    }
                    if front > 0 {
                        (*block).size = front;
                        (*block).next = next;
                    } else {
                        *link = next;
                    }
                    self.free_bytes -= size;
                    return block.byte_add(front).cast();
                }
                link = &raw mut (*block).next;
            }
        }
        null_mut()
    }

    /// # Safety
    /// `ptr` must come from [`alloc`](Self::alloc) on this heap with the same
    /// `layout`, and must not have been freed already.
    pub unsafe fn dealloc(&mut self, ptr: *mut u8, layout: Layout) {
        let (size, _) = grain(layout).expect("layout was accepted by alloc");
        // SAFETY: the caller returns a block this heap handed out.
        unsafe { self.insert(ptr, size) };
    }

    /// Adds a free block, keeping the list ordered and merging neighbours.
    ///
    /// # Safety
    /// `[addr, addr + size)` must be owned by the heap, not in the free list,
    /// and GRAIN-aligned in both address and size.
    unsafe fn insert(&mut self, addr: *mut u8, size: usize) {
        let new: *mut Free = addr.cast();
        let mut prev: *mut Free = null_mut();
        let mut link: *mut *mut Free = &mut self.head;
        // SAFETY: as in `alloc`; `new` is owned per this function's contract.
        unsafe {
            while !(*link).is_null() && *link < new {
                prev = *link;
                link = &raw mut (*prev).next;
            }
            let mut merged = size;
            let mut next = *link;
            if !next.is_null() && new.byte_add(merged) == next {
                merged += (*next).size;
                next = (*next).next;
            }
            if !prev.is_null() && prev.byte_add((*prev).size) == new {
                (*prev).size += merged;
                (*prev).next = next;
            } else {
                new.write(Free { size: merged, next });
                *link = new;
            }
        }
        self.free_bytes += size;
    }
}

/// Rounds a layout up to the block grain. `None` on overflow.
fn grain(layout: Layout) -> Option<(usize, usize)> {
    let size = layout.size().max(1).checked_next_multiple_of(GRAIN)?;
    Some((size, layout.align().max(GRAIN)))
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::boxed::Box;
    use std::vec::Vec;

    const ARENA: usize = 64 * 1024;

    #[repr(align(4096))]
    struct Arena(#[allow(dead_code)] [u8; ARENA]);

    /// A heap over memory of its own, with that memory's address. The
    /// memory is leaked: the heap keeps pointers into it, and handing its
    /// owner around (as a `Box`, say) would claim it back from them.
    fn heap() -> (Heap, *mut u8) {
        let arena = Box::into_raw(Box::new(Arena([0; ARENA]))).cast::<u8>();
        let mut heap = Heap::empty();
        unsafe { heap.add_region(arena, ARENA) };
        (heap, arena)
    }

    fn layout(size: usize, align: usize) -> Layout {
        Layout::from_size_align(size, align).unwrap()
    }

    #[test]
    fn empty_heap_allocates_nothing() {
        assert!(Heap::empty().alloc(layout(1, 1)).is_null());
    }

    #[test]
    fn respects_alignment() {
        let (mut heap, _arena) = heap();
        // An odd-sized allocation first, so later ones need front padding.
        assert!(!heap.alloc(layout(24, 8)).is_null());
        for align in [1, 16, 64, 1024, 4096] {
            let p = heap.alloc(layout(40, align));
            assert!(!p.is_null());
            assert_eq!(p as usize % align, 0, "align {align}");
        }
    }

    #[test]
    fn freeing_everything_restores_one_block() {
        let (mut heap, _arena) = heap();
        let sizes = [1, 16, 17, 100, 4096, 33, 2000];
        let blocks: Vec<_> = sizes
            .iter()
            .map(|&s| (heap.alloc(layout(s, 8)), s))
            .collect();
        assert!(blocks.iter().all(|(p, _)| !p.is_null()));
        // Free in an order that exercises merging with both neighbours.
        for i in [1, 5, 3, 0, 6, 2, 4] {
            let (p, s) = blocks[i];
            unsafe { heap.dealloc(p, layout(s, 8)) };
        }
        assert_eq!(heap.free_bytes(), ARENA);
        // Only possible if the free list is a single block again.
        let whole = heap.alloc(layout(ARENA, 16));
        assert!(!whole.is_null());
        assert_eq!(heap.free_bytes(), 0);
    }

    #[test]
    fn exhaustion_returns_null_and_recovers() {
        let (mut heap, _arena) = heap();
        let l = layout(1024, 16);
        let blocks: Vec<_> =
            core::iter::from_fn(|| Some(heap.alloc(l)).filter(|p| !p.is_null())).collect();
        assert_eq!(blocks.len(), ARENA / 1024);
        assert!(heap.alloc(layout(1, 1)).is_null());
        unsafe { heap.dealloc(blocks[3], l) };
        assert_eq!(heap.alloc(l), blocks[3]);
    }

    #[test]
    fn oversized_request_fails_cleanly() {
        let (mut heap, _arena) = heap();
        assert!(heap.alloc(layout(ARENA + 1, 8)).is_null());
        assert!(
            heap.alloc(layout(isize::MAX as usize - 4096, 4096))
                .is_null()
        );
        assert_eq!(heap.free_bytes(), ARENA);
    }

    #[test]
    fn unaligned_region_is_trimmed() {
        let arena = Box::into_raw(Box::new(Arena([0; ARENA]))).cast::<u8>();
        let mut heap = Heap::empty();
        unsafe { heap.add_region(arena.add(3), 100) };
        // 13 bytes of padding to the grain, then 87 rounded down to 80.
        assert_eq!(heap.free_bytes(), 80);
        let p = heap.alloc(layout(80, 16));
        assert_eq!(p as usize, arena as usize + 16);
    }

    /// Random allocations and frees. Each live block is filled with its own
    /// byte, so any overlap or header written into live memory shows up.
    #[test]
    fn random_workload_keeps_blocks_intact() {
        let (mut heap, _arena) = heap();
        let mut state = 0x2545_f491_4f6c_dd1du64;
        let mut rand = move |n: usize| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state % n as u64) as usize
        };
        let mut live: Vec<(*mut u8, Layout, u8)> = Vec::new();
        for round in 0..if cfg!(miri) { 300 } else { 20_000 } {
            if live.is_empty() || rand(3) > 0 {
                let l = layout(1 + rand(600), 1 << rand(8));
                let p = heap.alloc(l);
                if !p.is_null() {
                    assert_eq!(p as usize % l.align(), 0);
                    let tag = round as u8;
                    unsafe { p.write_bytes(tag, l.size()) };
                    live.push((p, l, tag));
                }
            } else {
                let (p, l, tag) = live.swap_remove(rand(live.len()));
                let bytes = unsafe { core::slice::from_raw_parts(p, l.size()) };
                assert!(bytes.iter().all(|&b| b == tag), "block corrupted");
                unsafe { heap.dealloc(p, l) };
            }
        }
        for (p, l, _) in live {
            unsafe { heap.dealloc(p, l) };
        }
        assert_eq!(heap.free_bytes(), ARENA);
        assert!(!heap.alloc(layout(ARENA, 4096)).is_null());
    }
}

//! A global allocator for userspace programs.
//!
//! The heap starts empty and grows by creating memory objects, charged to
//! the process's budget, and mapping them one after another from
//! [`HEAP_START`]. It never shrinks.

use core::alloc::{GlobalAlloc, Layout};
use core::sync::atomic::{AtomicU64, Ordering};

use jarvis_kcore::heap::Heap;
use jarvis_kcore::sync::SpinLock;

use crate::syscall::MAP_WRITE;

/// Where the heap begins in every program that uses it.
pub const HEAP_START: u64 = 0x0000_0010_0000_0000;
/// The heap grows by at least this much at a time, so that the number of
/// mappings stays small.
const GROWTH_PAGES: u64 = 64;
const PAGE: u64 = 4096;

static HEAP: SpinLock<Heap> = SpinLock::new(Heap::empty());
/// End of the mapped heap.
static END: AtomicU64 = AtomicU64::new(HEAP_START);

struct Allocator;

#[global_allocator]
static ALLOCATOR: Allocator = Allocator;

// SAFETY: `Heap` hands out non-overlapping blocks that satisfy the layout,
// the lock serialises access, and grown memory is mapped before it is added.
unsafe impl GlobalAlloc for Allocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let mut heap = HEAP.lock();
        let block = heap.alloc(layout);
        if !block.is_null() {
            return block;
        }
        // Enough for the request even after aligning it.
        let needed = (layout.size() + layout.align() + 64).div_ceil(PAGE as usize) as u64;
        let pages = needed.max(GROWTH_PAGES);
        let Ok(memory) = crate::memory_create(pages) else {
            return core::ptr::null_mut();
        };
        let start = END.load(Ordering::Relaxed);
        if crate::map(memory, start, MAP_WRITE).is_err() {
            let _ = crate::cap_delete(memory);
            return core::ptr::null_mut();
        }
        END.store(start + pages * PAGE, Ordering::Relaxed);
        // SAFETY: the range was just mapped writable and belongs to the
        // heap alone. Neighbouring regions merge in the free list.
        unsafe { heap.add_region(start as *mut u8, (pages * PAGE) as usize) };
        heap.alloc(layout)
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: `GlobalAlloc` callers pass back what `alloc` returned.
        unsafe { HEAP.lock().dealloc(ptr, layout) }
    }
}

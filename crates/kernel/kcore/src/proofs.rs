//! Proofs, checked with Kani (`cargo kani -p jarvis-kcore`): properties
//! that hold for every input up to the stated size, not only for the
//! inputs the tests and the fuzzer happen to try.
//!
//! Two parts are not here, because the model checker does not get through
//! them in reasonable time: the capability store, for its maps, and the
//! ELF parser, for its slices at offsets taken from the image. Both are
//! fuzzed instead (`fuzz/fuzz_targets`).

use core::alloc::Layout;

use jarvis_abi::{AuditKind, ObjectId, TaskId};

use crate::audit::AuditRing;
use crate::frame::{FrameBitmap, FrameError};
use crate::heap::Heap;

/// A frame is handed out only if it was free, and never twice; freeing
/// one twice, or one that does not exist, is refused.
#[kani::proof]
#[kani::unwind(10)]
fn frames_are_handed_out_once() {
    let mut words = [0u64; 2];
    let frames: usize = kani::any();
    kani::assume(frames <= 128);
    let mut bitmap = FrameBitmap::new(&mut words, frames);
    let (start, count): (usize, usize) = (kani::any(), kani::any());
    kani::assume(start <= 128 && count <= 8);
    bitmap.mark_free(start, count);
    let free = bitmap.free_count();
    assert!(free <= count);

    let Some(first) = bitmap.alloc() else {
        assert_eq!(free, 0);
        return;
    };
    assert!(first < frames && start <= first && first < start + count);
    assert_eq!(bitmap.free_count(), free - 1);
    if let Some(second) = bitmap.alloc() {
        assert!(second != first && second < frames);
        assert!(start <= second && second < start + count);
    } else {
        assert_eq!(free, 1);
    }

    assert_eq!(bitmap.free(first), Ok(()));
    assert_eq!(bitmap.free(first), Err(FrameError::DoubleFree));
    let outside: usize = kani::any();
    kani::assume(outside >= frames);
    assert_eq!(bitmap.free(outside), Err(FrameError::OutOfRange));
}

/// The audit stream hands out events in the order recorded, each once,
/// and a reader that fell behind sees the gap in the sequence numbers.
#[kani::proof]
#[kani::unwind(8)]
fn audit_events_come_out_in_order() {
    const CAPACITY: u64 = 3;
    let mut ring = AuditRing::new(CAPACITY as usize);
    let recorded: u64 = kani::any();
    kani::assume(recorded <= 5);
    for n in 0..recorded {
        ring.record(TaskId(1), AuditKind::IpcSend, ObjectId(n), n);
    }
    // The oldest still held: the rest were overwritten.
    let mut expected = recorded.saturating_sub(CAPACITY);
    while let Some(event) = ring.pop() {
        assert_eq!(event.seq, expected);
        assert_eq!(event.detail, expected);
        expected += 1;
    }
    assert_eq!(expected, recorded);
}

#[repr(align(16))]
struct Region([u8; 256]);

/// Two blocks from the heap lie inside its memory, are aligned as asked
/// and do not overlap; given back, in either order, the heap has all its
/// memory again.
#[kani::proof]
#[kani::unwind(6)]
fn heap_blocks_do_not_overlap() {
    let mut region = Region([0; 256]);
    let start = region.0.as_mut_ptr();
    let mut heap = Heap::empty();
    // SAFETY: the region is this function's own and outlives the heap.
    unsafe { heap.add_region(start, 256) };
    let all = heap.free_bytes();

    let (size_a, size_b): (usize, usize) = (kani::any(), kani::any());
    kani::assume(size_a >= 1 && size_a <= 64 && size_b >= 1 && size_b <= 64);
    let align: usize = if kani::any() { 8 } else { 32 };
    let layout_a = Layout::from_size_align(size_a, align).unwrap();
    let layout_b = Layout::from_size_align(size_b, 8).unwrap();
    let a = heap.alloc(layout_a);
    let b = heap.alloc(layout_b);
    let inside = |block: *mut u8, size: usize| {
        let offset = block as usize - start as usize;
        block as usize >= start as usize && offset + size <= 256
    };
    if !a.is_null() {
        assert!(inside(a, size_a) && (a as usize).is_multiple_of(align));
    }
    if !b.is_null() {
        assert!(inside(b, size_b) && (b as usize).is_multiple_of(8));
    }
    if !a.is_null() && !b.is_null() {
        let (a, b) = (a as usize, b as usize);
        assert!(a + size_a <= b || b + size_b <= a);
    }
    // SAFETY: each block came from this heap with this layout.
    unsafe {
        if kani::any() {
            if !a.is_null() {
                heap.dealloc(a, layout_a);
            }
            if !b.is_null() {
                heap.dealloc(b, layout_b);
            }
        } else {
            if !b.is_null() {
                heap.dealloc(b, layout_b);
            }
            if !a.is_null() {
                heap.dealloc(a, layout_a);
            }
        }
    }
    assert_eq!(heap.free_bytes(), all);
}

//! Kernel memory management: physical frames and the kernel heap.

use core::alloc::{GlobalAlloc, Layout};
use core::sync::atomic::{AtomicU64, Ordering};

use jarvis_kcore::frame::FrameBitmap;
use jarvis_kcore::heap::Heap;
use jarvis_kcore::sync::SpinLock;

use crate::arch::{self, BootInfo, MapFlags, PAGE_SIZE};

/// Fixed for now; the heap does not grow.
pub const HEAP_SIZE: u64 = 1024 * 1024;

// These locks are not interrupt-safe, so interrupt handlers must not
// allocate frames or heap memory.
static DIRECT_MAP_OFFSET: AtomicU64 = AtomicU64::new(0);
static FRAMES: SpinLock<Option<FrameBitmap<'static>>> = SpinLock::new(None);
static HEAP: SpinLock<Heap> = SpinLock::new(Heap::empty());

struct KernelAllocator;

#[global_allocator]
static ALLOCATOR: KernelAllocator = KernelAllocator;

// SAFETY: `Heap` hands out non-overlapping blocks that satisfy the layout,
// and the lock serialises access.
unsafe impl GlobalAlloc for KernelAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        HEAP.lock().alloc(layout)
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: `GlobalAlloc` callers pass back what `alloc` returned.
        unsafe { HEAP.lock().dealloc(ptr, layout) }
    }
}

/// Where the direct map exposes physical address `phys`. Only usable RAM and
/// page tables are guaranteed to be mapped there.
pub fn phys_to_virt(phys: u64) -> *mut u8 {
    (DIRECT_MAP_OFFSET.load(Ordering::Relaxed) + phys) as *mut u8
}

/// Takes a free frame and returns its physical address. The contents are
/// whatever was there before.
pub fn alloc_frame() -> Option<u64> {
    let frame = FRAMES
        .lock()
        .as_mut()
        .expect("frame allocator not initialised")
        .alloc()?;
    Some(frame as u64 * PAGE_SIZE)
}

/// Returns a frame from [`alloc_frame`].
///
/// # Panics
/// If the frame is not currently allocated; that is a kernel bug.
pub fn free_frame(phys: u64) {
    let frame = (phys / PAGE_SIZE) as usize;
    let result = FRAMES
        .lock()
        .as_mut()
        .expect("frame allocator not initialised")
        .free(frame);
    if let Err(error) = result {
        panic!("freeing frame {phys:#x}: {error:?}");
    }
}

pub fn free_frames() -> usize {
    FRAMES.lock().as_ref().map_or(0, FrameBitmap::free_count)
}

pub fn heap_free_bytes() -> usize {
    HEAP.lock().free_bytes()
}

/// Sets up the frame allocator and the heap. Call once, before anything
/// allocates.
pub fn init(boot: &BootInfo) {
    DIRECT_MAP_OFFSET.store(boot.direct_map_offset, Ordering::Relaxed);
    init_frames(boot);
    init_heap();
}

fn init_frames(boot: &BootInfo) {
    let end = boot
        .usable()
        .iter()
        .map(|r| r.base + r.length)
        .max()
        .expect("no usable memory");
    let frames = (end / PAGE_SIZE) as usize;
    let words = FrameBitmap::words_for(frames);
    let bitmap_bytes = (words * size_of::<u64>()) as u64;
    let bitmap_pages = bitmap_bytes.div_ceil(PAGE_SIZE);

    // The bitmap lives at the start of the first region that can hold it.
    let home = boot
        .usable()
        .iter()
        .find(|r| r.length >= bitmap_pages * PAGE_SIZE)
        .expect("no room for the frame bitmap");
    // SAFETY: the region is usable RAM in the direct map that nothing else
    // refers to, page-aligned and large enough, and it is marked used below
    // so it is never handed out.
    let storage =
        unsafe { core::slice::from_raw_parts_mut(phys_to_virt(home.base).cast::<u64>(), words) };

    let mut bitmap = FrameBitmap::new(storage, frames);
    for region in boot.usable() {
        bitmap.mark_free(
            (region.base / PAGE_SIZE) as usize,
            (region.length / PAGE_SIZE) as usize,
        );
    }
    bitmap.mark_used((home.base / PAGE_SIZE) as usize, bitmap_pages as usize);
    // Keep physical address 0 out of circulation so it can mean "none".
    bitmap.mark_used(0, 1);
    *FRAMES.lock() = Some(bitmap);
}

fn init_heap() {
    let flags = MapFlags {
        writable: true,
        executable: false,
    };
    for offset in (0..HEAP_SIZE).step_by(PAGE_SIZE as usize) {
        let frame = alloc_frame().expect("out of memory mapping the kernel heap");
        // SAFETY: the frame is freshly allocated and the heap range is
        // reserved for this purpose, so the mapping aliases nothing.
        let mapped = unsafe {
            arch::paging::map_page(
                arch::KERNEL_HEAP_BASE + offset,
                frame,
                flags,
                &mut alloc_frame,
            )
        };
        if let Err(error) = mapped {
            panic!("mapping the kernel heap: {error:?}");
        }
    }
    // SAFETY: the range was just mapped writable and belongs to the heap alone.
    unsafe {
        HEAP.lock()
            .add_region(arch::KERNEL_HEAP_BASE as *mut u8, HEAP_SIZE as usize)
    };
}

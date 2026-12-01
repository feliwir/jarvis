//! Kernel memory management: physical frames and the kernel heap.

#[cfg(not(target_os = "none"))]
use alloc::vec::Vec;
use core::alloc::{GlobalAlloc, Layout};
use core::sync::atomic::{AtomicU64, Ordering};

use jarvis_kcore::frame::FrameBitmap;
use jarvis_kcore::heap::Heap;
use jarvis_kcore::sync::SpinLock;

use crate::arch::paging::AddressSpace;
use crate::arch::{self, BootInfo, MapFlags, PAGE_SIZE};

/// What the heap starts with. It grows as the kernel needs more, by
/// [`HEAP_STEP`] or the size of the request, and never shrinks.
pub const HEAP_SIZE: u64 = 16 * 1024 * 1024;
const HEAP_STEP: u64 = 1024 * 1024;
/// More than the kernel could use for its records on any machine it runs
/// on; well inside the part of the address space set aside for the heap.
const HEAP_LIMIT: u64 = 64 * 1024 * 1024 * 1024;

// These locks are not interrupt-safe, so interrupt handlers must not
// allocate frames or heap memory.
static DIRECT_MAP_OFFSET: AtomicU64 = AtomicU64::new(0);
static FRAMES: SpinLock<Option<FrameBitmap<'static>>> = SpinLock::new(None);
#[cfg(target_os = "none")]
static HEAP: SpinLock<Heap> = SpinLock::new(Heap::empty());
#[cfg(target_os = "none")]
/// Bytes of the heap's range that are mapped. Changed under the heap's lock.
static HEAP_MAPPED: AtomicU64 = AtomicU64::new(0);

#[cfg(target_os = "none")]
struct KernelAllocator;

#[cfg(target_os = "none")]
#[global_allocator]
static ALLOCATOR: KernelAllocator = KernelAllocator;

#[cfg(target_os = "none")]
// SAFETY: `Heap` hands out non-overlapping blocks that satisfy the layout,
// and the lock serialises access.
unsafe impl GlobalAlloc for KernelAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let mut heap = HEAP.lock();
        let block = heap.alloc(layout);
        if !block.is_null() {
            return block;
        }
        // Enough for the request even after aligning it.
        let needed = (layout.size() as u64).saturating_add(layout.align() as u64 + 64);
        if !grow_heap(&mut heap, needed.max(HEAP_STEP)) {
            return core::ptr::null_mut();
        }
        heap.alloc(layout)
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

#[cfg(target_os = "none")]
pub fn heap_free_bytes() -> usize {
    HEAP.lock().free_bytes()
}

#[cfg(target_os = "none")]
/// Sets up the frame allocator and the heap. Call once, before anything
/// allocates.
pub fn init(boot: &BootInfo) {
    DIRECT_MAP_OFFSET.store(boot.direct_map_offset, Ordering::Relaxed);
    init_frames(boot);
    init_heap();
    init_window();
}

/// Takes a free frame and fills it with zeros, so no earlier contents can
/// leak to its next user.
pub fn alloc_zeroed_frame() -> Option<u64> {
    let frame = alloc_frame()?;
    // SAFETY: the frame was just allocated, so nothing else refers to it,
    // and usable RAM is in the direct map.
    unsafe { phys_to_virt(frame).write_bytes(0, PAGE_SIZE as usize) };
    Some(frame)
}

#[cfg(target_os = "none")]
/// Maps `frames` one after another at the kernel window, runs `f` on the
/// first `len` bytes of them, and removes the mapping again. `None` if they
/// do not fit the window or `len` exceeds them.
pub fn with_window<R>(frames: &[u64], len: usize, f: impl FnOnce(&[u8]) -> R) -> Option<R> {
    let size = frames.len() as u64 * PAGE_SIZE;
    if size > arch::KERNEL_WINDOW_SIZE || len as u64 > size {
        return None;
    }
    let space = AddressSpace::active();
    let mut mapped = 0;
    for (index, &frame) in frames.iter().enumerate() {
        let virt = arch::KERNEL_WINDOW + index as u64 * PAGE_SIZE;
        let flags = MapFlags {
            writable: false,
            ..MapFlags::KERNEL_DATA
        };
        // SAFETY: the window is reserved for this function, which leaves it
        // empty on return; the frames are only read.
        if unsafe { space.map_page(virt, frame, flags) }.is_err() {
            break;
        }
        mapped += 1;
    }
    let result = (mapped == frames.len()).then(|| {
        // SAFETY: the range was just mapped and nothing writes to it while
        // the slice lives.
        f(unsafe { core::slice::from_raw_parts(arch::KERNEL_WINDOW as *const u8, len) })
    });
    for index in 0..mapped {
        // SAFETY: the slice given to `f` is gone.
        unsafe { space.unmap_page(arch::KERNEL_WINDOW + index as u64 * PAGE_SIZE) };
    }
    result
}

#[cfg(target_os = "none")]
/// Creates all page tables for the window now. While only the kernel's
/// address space exists, so that every address space created later shares
/// them (they copy the kernel half's top-level entries); and once, so that
/// using the window never allocates.
fn init_window() {
    const TABLE_SPAN: u64 = 512 * PAGE_SIZE;
    let space = AddressSpace::active();
    let frame = alloc_frame().expect("out of memory preparing the kernel window");
    for offset in (0..arch::KERNEL_WINDOW_SIZE).step_by(TABLE_SPAN as usize) {
        let virt = arch::KERNEL_WINDOW + offset;
        // SAFETY: the window is unused, and the mapping is removed right away.
        unsafe {
            space
                .map_page(virt, frame, MapFlags::KERNEL_DATA)
                .expect("map kernel window");
            space.unmap_page(virt);
        }
    }
    free_frame(frame);
}

#[cfg(target_os = "none")]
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

#[cfg(target_os = "none")]
fn init_heap() {
    if !grow_heap(&mut HEAP.lock(), HEAP_SIZE) {
        panic!("out of memory mapping the kernel heap");
    }
}

#[cfg(target_os = "none")]
/// Maps at least `bytes` more at the end of the heap and hands them to it.
/// Returns false, with the heap as it was, if the frames or the room for
/// them are not there.
///
/// Every address space sees the new pages: they share the kernel half's
/// page tables below the root, and the heap's root entry exists from the
/// start (see [`AddressSpace::new_user`]). No other processor can hold a
/// translation for them, as they were never mapped before.
fn grow_heap(heap: &mut Heap, bytes: u64) -> bool {
    let bytes = bytes.next_multiple_of(PAGE_SIZE);
    let mapped = HEAP_MAPPED.load(Ordering::Relaxed);
    if bytes > HEAP_LIMIT - mapped {
        return false;
    }
    let start = arch::KERNEL_HEAP_BASE + mapped;
    let space = AddressSpace::active();
    for offset in (0..bytes).step_by(PAGE_SIZE as usize) {
        // SAFETY: the frame is freshly allocated and the heap's range is
        // reserved for this purpose, so the mapping aliases nothing.
        let page = alloc_frame().filter(|&frame| {
            let mapped = unsafe { space.map_page(start + offset, frame, MapFlags::KERNEL_DATA) };
            if mapped.is_err() {
                free_frame(frame);
            }
            mapped.is_ok()
        });
        if page.is_none() {
            for undo in (0..offset).step_by(PAGE_SIZE as usize) {
                // SAFETY: mapped just above, and not handed to the heap.
                if let Some(frame) = unsafe { space.unmap_page(start + undo) } {
                    free_frame(frame);
                }
            }
            return false;
        }
    }
    HEAP_MAPPED.store(mapped + bytes, Ordering::Relaxed);
    // SAFETY: the range was just mapped writable and belongs to the heap
    // alone. It follows the heap's last region, with which it merges.
    unsafe { heap.add_region(start as *mut u8, bytes as usize) };
    true
}

#[cfg(target_os = "none")]
/// Bytes the heap has mapped: what the kernel's own records take, at most.
pub fn heap_mapped_bytes() -> u64 {
    HEAP_MAPPED.load(Ordering::Relaxed)
}

/// Sets up `frames` frames of simulated memory for the host build: a
/// block of the host's memory, never given back. Frame 0 stays unused, as
/// on a machine, so that address 0 can mean "none".
#[cfg(not(target_os = "none"))]
pub fn init_host(frames: usize) {
    let layout = Layout::from_size_align(frames * PAGE_SIZE as usize, PAGE_SIZE as usize)
        .expect("a layout for the simulated memory");
    // SAFETY: the layout has a size.
    let ram = unsafe { std::alloc::alloc_zeroed(layout) };
    assert!(!ram.is_null(), "no memory for the simulated memory");
    DIRECT_MAP_OFFSET.store(ram as u64, Ordering::Relaxed);
    let words = Vec::leak(vec![0u64; FrameBitmap::words_for(frames)]);
    let mut bitmap = FrameBitmap::new(words, frames);
    bitmap.mark_free(1, frames - 1);
    *FRAMES.lock() = Some(bitmap);
}

/// As on a machine, by copying: the host build has no kernel mappings.
#[cfg(not(target_os = "none"))]
pub fn with_window<R>(frames: &[u64], len: usize, f: impl FnOnce(&[u8]) -> R) -> Option<R> {
    if len as u64 > frames.len() as u64 * PAGE_SIZE {
        return None;
    }
    let mut bytes = Vec::with_capacity(frames.len() * PAGE_SIZE as usize);
    for &frame in frames {
        // SAFETY: a frame of a memory object, in the simulated memory.
        bytes.extend_from_slice(unsafe {
            core::slice::from_raw_parts(phys_to_virt(frame), PAGE_SIZE as usize)
        });
    }
    Some(f(&bytes[..len]))
}

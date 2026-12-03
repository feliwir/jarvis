//! Starting programs: the loader.
//!
//! The kernel makes an empty process, hands out memory for it and starts
//! it; what goes where is decided here, from the program's ELF image. The
//! kernel never looks at an image (but for init's, which nobody else is
//! there to load).

use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use jarvis_abi::elf::{Elf, MACHINE_X86_64, Segment};

use crate::syscall::{MAP_EXECUTE, MAP_WRITE, PROCESS_CODE};
use crate::{
    CapId, Rights, SysError, cap_delete, map, memory_size, process_create_with, process_map,
    process_memory, process_start, unmap, yield_now,
};

const PAGE: u64 = 4096;
/// Where a new process's stack ends. The page above stays unmapped.
pub const STACK_TOP: u64 = 0x0000_7fff_ffff_f000;
/// Size of a new process's stack.
const STACK_PAGES: u64 = 32;
const STACK_BOTTOM: u64 = STACK_TOP - STACK_PAGES * PAGE;

/// Where this process maps an image while it reads it, and a segment of
/// the new process while it fills it in.
const IMAGE_WINDOW: u64 = 0x0000_0060_0000_0000;
const SEGMENT_WINDOW: u64 = 0x0000_0068_0000_0000;
/// One thread at a time uses the windows.
static LOADING: AtomicBool = AtomicBool::new(false);
/// The image left mapped at [`IMAGE_WINDOW`], as its handle: a program
/// started many times, as servers do with theirs, is mapped once. Changed
/// only while `LOADING` is held.
static MAPPED_IMAGE: AtomicU64 = AtomicU64::new(u64::MAX);

/// Starts a program from the ELF image in `image` (`length` bytes of it),
/// giving it `budget` frames out of this process's own and copies of up
/// to two capabilities. Its entry point receives `arg` and the handles of
/// those copies.
pub fn spawn(
    image: CapId,
    length: u64,
    budget: u64,
    arg: u64,
    caps: [Option<(CapId, Rights)>; 2],
) -> Result<CapId, SysError> {
    spawn_with_code(image, length, budget, arg, caps, false)
}

/// [`spawn`], and with `code` the program may make memory executable:
/// load programs and libraries, or compile code (see
/// [`PROCESS_CODE`]). This process must be allowed that itself.
pub fn spawn_with_code(
    image: CapId,
    length: u64,
    budget: u64,
    arg: u64,
    caps: [Option<(CapId, Rights)>; 2],
    code: bool,
) -> Result<CapId, SysError> {
    let flags = if code { PROCESS_CODE } else { 0 };
    let process = process_create_with(budget, flags)?;
    let started = load(process, image, length)
        .and_then(|entry| process_start(process, entry, STACK_TOP, arg, caps));
    match started {
        Ok(()) => Ok(process),
        Err(error) => {
            // A process never started ends with the last capability to
            // it, and what it was given comes back.
            let _ = cap_delete(process);
            Err(error)
        }
    }
}

/// Puts the program in `image` and a stack into `process`. Returns the
/// entry point.
fn load(process: CapId, image: CapId, length: u64) -> Result<u64, SysError> {
    if length > memory_size(image)?.saturating_mul(PAGE) {
        return Err(SysError::InvalidArgument);
    }
    while LOADING
        .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
        .is_err()
    {
        yield_now();
    }
    let loaded = map_image(image).and_then(|()| {
        // SAFETY: the image is mapped there, readable, and is at least
        // `length` bytes; the mapping stays while `LOADING` is held.
        let bytes =
            unsafe { core::slice::from_raw_parts(IMAGE_WINDOW as *const u8, length as usize) };
        load_image(process, bytes)
    });
    LOADING.store(false, Ordering::Release);
    loaded
}

/// Has `image` mapped at [`IMAGE_WINDOW`]. It stays mapped afterwards:
/// mapping a whole image costs far more than loading from it, and the
/// next program started is often the same. The mapping lives no longer
/// than the capability, which the caller's `memory_size` call just showed
/// to be good: if it is the one mapped, the mapping is still there.
fn map_image(image: CapId) -> Result<(), SysError> {
    let mapped = MAPPED_IMAGE.load(Ordering::Relaxed);
    if mapped == image.to_raw() {
        return Ok(());
    }
    if mapped != u64::MAX {
        // Gone already if its capability is.
        let _ = unmap(IMAGE_WINDOW);
        MAPPED_IMAGE.store(u64::MAX, Ordering::Relaxed);
    }
    map(image, IMAGE_WINDOW, 0)?;
    MAPPED_IMAGE.store(image.to_raw(), Ordering::Relaxed);
    Ok(())
}

fn load_image(process: CapId, image: &[u8]) -> Result<u64, SysError> {
    // The image is whatever the caller was given: nothing in it is taken
    // on trust. The parser checks every offset; the kernel checks what is
    // asked of it for the new process.
    let elf = Elf::parse(image, MACHINE_X86_64).map_err(|_| SysError::InvalidArgument)?;
    for segment in elf.segments() {
        let segment = segment.map_err(|_| SysError::InvalidArgument)?;
        load_segment(process, &segment)?;
    }
    let stack = process_memory(process, STACK_PAGES)?;
    let mapped = process_map(process, stack, STACK_BOTTOM, MAP_WRITE);
    let _ = cap_delete(stack);
    mapped?;
    Ok(elf.entry())
}

fn load_segment(process: CapId, segment: &Segment) -> Result<(), SysError> {
    // The parser guarantees `address + size` does not overflow.
    let end = segment.address + segment.size;
    let first = segment.address - segment.address % PAGE;
    let last = end
        .checked_next_multiple_of(PAGE)
        .ok_or(SysError::InvalidArgument)?;
    // Keep page 0 unmapped so null pointers fault, and stay below the
    // stack. A page is never both writable and executable.
    if first < PAGE || last > STACK_BOTTOM || (segment.writable && segment.executable) {
        return Err(SysError::InvalidArgument);
    }
    let pages = (last - first) / PAGE;
    if pages == 0 {
        return Ok(());
    }
    let memory = process_memory(process, pages)?;
    let flags = match (segment.writable, segment.executable) {
        (true, _) => MAP_WRITE,
        (false, true) => MAP_EXECUTE,
        (false, false) => 0,
    };
    let placed = fill(memory, (segment.address - first) as usize, segment.data)
        .and_then(|()| process_map(process, memory, first, flags));
    // The new process's mapping keeps the memory.
    let _ = cap_delete(memory);
    placed
}

/// Copies `data` into `memory` from byte `offset` on.
fn fill(memory: CapId, offset: usize, data: &[u8]) -> Result<(), SysError> {
    if data.is_empty() {
        return Ok(());
    }
    map(memory, SEGMENT_WINDOW, MAP_WRITE)?;
    // SAFETY: the memory was just mapped there, writable; the loader
    // asked for enough pages to hold `offset + data.len()` bytes, and the
    // image it copies from is mapped elsewhere.
    unsafe {
        core::ptr::copy_nonoverlapping(
            data.as_ptr(),
            (SEGMENT_WINDOW as *mut u8).add(offset),
            data.len(),
        );
    }
    unmap(SEGMENT_WINDOW)
}

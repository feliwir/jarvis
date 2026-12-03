//! Starting programs: the loader.
//!
//! The kernel makes an empty process, hands out memory for it and starts
//! it; what goes where is decided here, from the program's ELF image. The
//! kernel never looks at an image (but for init's, which nobody else is
//! there to load).
//!
//! A dynamically linked program names an interpreter, the dynamic
//! linker: both are loaded, and the process starts in the interpreter
//! with a Unix initial stack (no arguments, the auxiliary vector) that
//! tells it where the program is. It then loads the libraries and runs
//! the program.

use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use jarvis_abi::elf::{Elf, MACHINE_X86_64, PROGRAM_HEADER_SIZE, Segment};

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
/// Where a position-independent program is loaded, and its interpreter:
/// clear of statically linked programs (from 4 MiB), the native heap
/// (from 64 GiB), and what the C library maps (from 32 TiB).
const PROGRAM_BASE: u64 = 0x0000_1000_0000_0000;
const INTERPRETER_BASE: u64 = 0x0000_1800_0000_0000;
/// Most a position-independent image may span.
const IMAGE_SPAN: u64 = 0x0000_0800_0000_0000;

/// Auxiliary vector entries (as on Linux).
const AT_NULL: u64 = 0;
const AT_PHDR: u64 = 3;
const AT_PHENT: u64 = 4;
const AT_PHNUM: u64 = 5;
const AT_PAGESZ: u64 = 6;
const AT_BASE: u64 = 7;
const AT_ENTRY: u64 = 9;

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
    spawn_linked(image, length, None, &[], budget, arg, caps, code)
}

/// [`spawn_with_code`] for a program that may be linked dynamically:
/// `interpreter` is the image of the interpreter it names, if any (see
/// [`interpreter`]), and `path` the program's path, its first argument
/// there (the interpreter reads the program from it).
#[allow(clippy::too_many_arguments)]
pub fn spawn_linked(
    image: CapId,
    length: u64,
    interpreter: Option<(CapId, u64)>,
    path: &[u8],
    budget: u64,
    arg: u64,
    caps: [Option<(CapId, Rights)>; 2],
    code: bool,
) -> Result<CapId, SysError> {
    let flags = if code { PROCESS_CODE } else { 0 };
    let process = process_create_with(budget, flags)?;
    let started = load(process, image, length, interpreter, path)
        .and_then(|(entry, stack)| process_start(process, entry, stack, arg, caps));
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

/// The interpreter the program in `image` (`length` bytes) names, as a
/// path of at most 255 bytes: its length in `path`, or 0 for a program
/// linked statically.
pub fn interpreter(image: CapId, length: u64, path: &mut [u8; 256]) -> Result<usize, SysError> {
    with_image(image, length, |bytes| {
        let elf = Elf::parse(bytes, MACHINE_X86_64).map_err(|_| SysError::InvalidArgument)?;
        match elf.interpreter() {
            Ok(Some(found)) => {
                path[..found.len()].copy_from_slice(found);
                Ok(found.len())
            }
            Ok(None) => Ok(0),
            Err(_) => Err(SysError::InvalidArgument),
        }
    })
}

/// Runs `f` on the image, mapped, while holding the loader.
fn with_image<T>(
    image: CapId,
    length: u64,
    f: impl FnOnce(&[u8]) -> Result<T, SysError>,
) -> Result<T, SysError> {
    if length > memory_size(image)?.saturating_mul(PAGE) {
        return Err(SysError::InvalidArgument);
    }
    while LOADING
        .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
        .is_err()
    {
        yield_now();
    }
    let result = map_image(image).and_then(|()| {
        // SAFETY: the image is mapped there, readable, and is at least
        // `length` bytes; the mapping stays while `LOADING` is held.
        let bytes =
            unsafe { core::slice::from_raw_parts(IMAGE_WINDOW as *const u8, length as usize) };
        f(bytes)
    });
    LOADING.store(false, Ordering::Release);
    result
}

/// What the program needs to know of where it was loaded.
struct Placed {
    entry: u64,
    base: u64,
    program_headers: u64,
    program_header_count: u64,
}

/// Puts the program in `image`, its interpreter if any, and a stack into
/// `process`. Returns the entry point and the top of the stack.
fn load(
    process: CapId,
    image: CapId,
    length: u64,
    interpreter: Option<(CapId, u64)>,
    path: &[u8],
) -> Result<(u64, u64), SysError> {
    let (program, dynamic) = with_image(image, length, |bytes| {
        let elf = Elf::parse(bytes, MACHINE_X86_64).map_err(|_| SysError::InvalidArgument)?;
        let named = elf.interpreter().map_err(|_| SysError::InvalidArgument)?;
        // An interpreter exactly when the program names one.
        if named.is_some() != interpreter.is_some() {
            return Err(SysError::InvalidArgument);
        }
        let dynamic = named.is_some() || elf.position_independent();
        Ok((load_image(process, &elf, PROGRAM_BASE)?, dynamic))
    })?;
    let linker = match interpreter {
        Some((image, length)) => Some(with_image(image, length, |bytes| {
            let elf = Elf::parse(bytes, MACHINE_X86_64).map_err(|_| SysError::InvalidArgument)?;
            // The interpreter itself is position-independent and needs none.
            if !elf.position_independent() || !matches!(elf.interpreter(), Ok(None)) {
                return Err(SysError::InvalidArgument);
            }
            load_image(process, &elf, INTERPRETER_BASE)
        })?),
        None => None,
    };
    let stack = process_memory(process, STACK_PAGES)?;
    let top = if dynamic {
        start_stack(stack, &program, linker.as_ref(), path)
    } else {
        Ok(STACK_TOP)
    };
    let mapped = top.and_then(|_| process_map(process, stack, STACK_BOTTOM, MAP_WRITE));
    let _ = cap_delete(stack);
    mapped?;
    let entry = linker.as_ref().unwrap_or(&program).entry;
    Ok((entry, top?))
}

/// Longest path given as the first argument.
const PATH_MAX: usize = 1024;

/// Writes a Unix initial stack at the top of `stack`: `path` as the only
/// argument (none if empty), no environment (a Jarvis program gets its
/// arguments and environment from the process manager), then the
/// auxiliary vector. Returns where the stack pointer starts.
fn start_stack(
    stack: CapId,
    program: &Placed,
    linker: Option<&Placed>,
    path: &[u8],
) -> Result<u64, SysError> {
    if path.len() > PATH_MAX || path.contains(&0) {
        return Err(SysError::InvalidArgument);
    }
    // The path, zero-terminated, at the very top; the words below it.
    let strings = (path.len() + 1).next_multiple_of(16) as u64;
    let path_at = STACK_TOP - strings;
    let argc = !path.is_empty() as u64;
    let words = [
        argc,
        if argc == 1 { path_at } else { 0 },
        0, // end of argv
        0, // end of envp
        AT_PHDR,
        program.program_headers,
        AT_PHENT,
        PROGRAM_HEADER_SIZE as u64,
        AT_PHNUM,
        program.program_header_count,
        AT_PAGESZ,
        PAGE,
        AT_BASE,
        linker.map_or(0, |linker| linker.base),
        AT_ENTRY,
        program.entry,
        AT_NULL,
        0,
    ];
    let mut bytes = [0u8; 18 * 8 + PATH_MAX + 16];
    for (chunk, word) in bytes.as_chunks_mut::<8>().0.iter_mut().zip(words) {
        chunk.copy_from_slice(&word.to_le_bytes());
    }
    // 18 words keep the stack pointer 16-byte aligned.
    let vector = 18 * 8;
    bytes[vector..vector + path.len()].copy_from_slice(path);
    let length = vector + strings as usize;
    let offset = (STACK_PAGES * PAGE) as usize - length;
    fill(stack, offset, &bytes[..length])?;
    Ok(STACK_TOP - length as u64)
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

/// Loads the segments of `elf` into `process`, a position-independent
/// image at `base`.
fn load_image(process: CapId, elf: &Elf, base: u64) -> Result<Placed, SysError> {
    // The image is whatever the caller was given: nothing in it is taken
    // on trust. The parser checks every offset; the kernel checks what is
    // asked of it for the new process.
    let base = if elf.position_independent() { base } else { 0 };
    let span = if base == 0 { u64::MAX } else { IMAGE_SPAN };
    for segment in elf.segments() {
        let segment = segment.map_err(|_| SysError::InvalidArgument)?;
        if segment.address.saturating_add(segment.size) > span {
            return Err(SysError::InvalidArgument);
        }
        load_segment(process, &segment, base)?;
    }
    Ok(Placed {
        entry: base.wrapping_add(elf.entry()),
        base,
        program_headers: elf
            .program_headers_address()
            .map_or(0, |address| base + address),
        program_header_count: elf.program_header_count() as u64,
    })
}

fn load_segment(process: CapId, segment: &Segment, base: u64) -> Result<(), SysError> {
    // The parser guarantees `address + size` does not overflow; `base`
    // leaves room for any image of a span the caller checked.
    let segment = &Segment {
        address: segment.address + base,
        ..*segment
    };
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

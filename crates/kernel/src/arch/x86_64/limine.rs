//! The part of the Limine boot protocol the kernel uses.
//!
//! Written out by hand rather than pulled from a crate: it is a few fixed
//! structs, and the kernel stays free of third-party code.
//! Spec: <https://github.com/limine-bootloader/limine/blob/trunk/PROTOCOL.md>

use core::cell::UnsafeCell;
use core::ptr::null_mut;

pub const BASE_REVISION: u64 = 3;
pub const MEMMAP_USABLE: u64 = 0;

#[repr(C)]
pub struct MemmapEntry {
    pub base: u64,
    pub length: u64,
    pub kind: u64,
}

#[repr(C)]
struct MemmapResponse {
    revision: u64,
    entry_count: u64,
    entries: *const *const MemmapEntry,
}

#[repr(C)]
struct MemmapRequest {
    id: [u64; 4],
    revision: u64,
    response: *mut MemmapResponse,
}

/// Everything the bootloader scans for, in the order the protocol wants.
#[repr(C)]
struct Requests {
    start_marker: [u64; 4],
    /// The bootloader zeroes the last word if it supports the revision.
    base_revision: [u64; 3],
    memmap: MemmapRequest,
    end_marker: [u64; 2],
}

/// The bootloader writes into this before the kernel runs, so the compiler
/// must not assume the initial values.
struct BootloaderWritten(UnsafeCell<Requests>);

// SAFETY: written only by the bootloader, before any kernel code runs.
unsafe impl Sync for BootloaderWritten {}

#[used]
#[unsafe(link_section = ".requests")]
static REQUESTS: BootloaderWritten = BootloaderWritten(UnsafeCell::new(Requests {
    start_marker: [
        0xf6b8f4b39de7d1ae,
        0xfab91a6940fcb9cf,
        0x785c6ed015d3e316,
        0x181e920a7852b9d9,
    ],
    base_revision: [0xf9562b2d5c95a6c8, 0x6a7b384944536bdc, BASE_REVISION],
    memmap: MemmapRequest {
        id: [
            0xc7b1dd30df4c8b88,
            0x0a82e883a194f07b,
            0x67cf3d9d378a806f,
            0xe304acdfc50c3c62,
        ],
        revision: 0,
        response: null_mut(),
    },
    end_marker: [0xadc0e0531bb10d03, 0x9572709f31764c62],
}));

/// The physical memory map, or `None` if the bootloader did not honour the
/// base revision or the request.
pub fn memory_map() -> Option<&'static [&'static MemmapEntry]> {
    let requests = REQUESTS.0.get();
    // SAFETY: the bootloader finished writing before the kernel started, and
    // nothing writes afterwards. Volatile reads stop the compiler from folding
    // in the initial values. The response and the entries it points to live in
    // bootloader-reclaimable memory, which the kernel does not reuse yet.
    unsafe {
        if (&raw const (*requests).base_revision[2]).read_volatile() != 0 {
            return None;
        }
        let response = (&raw const (*requests).memmap.response)
            .read_volatile()
            .as_ref()?;
        // `*const MemmapEntry` and `&MemmapEntry` have the same layout, and
        // the protocol guarantees the pointers are valid.
        Some(core::slice::from_raw_parts(
            response.entries.cast(),
            response.entry_count as usize,
        ))
    }
}

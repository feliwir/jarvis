//! The part of the Limine boot protocol the kernel uses.
//!
//! Written out by hand rather than pulled from a crate: it is a few fixed
//! structs, and the kernel stays free of third-party code.
//! Spec: <https://github.com/limine-bootloader/limine/blob/trunk/PROTOCOL.md>

use core::cell::UnsafeCell;
use core::ptr::null_mut;
use core::sync::atomic::{AtomicPtr, AtomicU64, Ordering};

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
struct HhdmResponse {
    revision: u64,
    offset: u64,
}

/// A file the bootloader loaded alongside the kernel. More fields follow in
/// the protocol; these are the ones the kernel reads.
#[repr(C)]
struct File {
    revision: u64,
    address: *const u8,
    size: u64,
    /// Where the file was loaded from, as a C string.
    path: *const core::ffi::c_char,
    /// The command line given for the file in the boot configuration.
    string: *const core::ffi::c_char,
}

#[repr(C)]
struct ExecutableFileResponse {
    revision: u64,
    file: *const File,
}

#[repr(C)]
struct ModuleResponse {
    revision: u64,
    module_count: u64,
    modules: *const *const File,
}

/// One processor, as the bootloader describes it. The bootloader parks
/// every processor but the first until its entry point is stored here.
#[repr(C)]
pub struct MpInfo {
    processor_id: u32,
    pub lapic_id: u32,
    reserved: u64,
    goto_address: AtomicPtr<()>,
    extra_argument: AtomicU64,
}

impl MpInfo {
    /// Starts the processor at `entry` with `argument` for it to read.
    pub fn start(&self, entry: extern "C" fn(*const MpInfo) -> !, argument: u64) {
        self.extra_argument.store(argument, Ordering::Relaxed);
        // The protocol wants a release store or stronger, after everything
        // the processor must see.
        self.goto_address.store(entry as *mut (), Ordering::SeqCst);
    }

    /// The argument given to [`start`](Self::start).
    pub fn argument(&self) -> u64 {
        self.extra_argument.load(Ordering::Relaxed)
    }
}

#[repr(C)]
struct MpResponse {
    revision: u64,
    flags: u32,
    bsp_lapic_id: u32,
    cpu_count: u64,
    cpus: *const *const MpInfo,
}

/// Asks the bootloader to start the other processors (and park them).
#[repr(C)]
struct MpRequest {
    id: [u64; 4],
    revision: u64,
    response: *mut MpResponse,
    flags: u64,
}

/// Put every processor in x2APIC mode where possible.
const MP_X2APIC: u64 = 1 << 0;

/// The processors, as [`multiprocessor`] reports them.
pub struct Multiprocessor {
    /// Whether the bootloader put every processor in x2APIC mode.
    pub x2apic: bool,
    pub bsp_lapic_id: u32,
    /// All processors, the first one included.
    pub cpus: &'static [&'static MpInfo],
}

/// One screen, as the bootloader describes it.
#[repr(C)]
struct LimineFramebuffer {
    /// In the direct map.
    address: u64,
    width: u64,
    height: u64,
    pitch: u64,
    bpp: u16,
    memory_model: u8,
    red_mask_size: u8,
    red_mask_shift: u8,
    green_mask_size: u8,
    green_mask_shift: u8,
    blue_mask_size: u8,
    blue_mask_shift: u8,
}

#[repr(C)]
struct FramebufferResponse {
    revision: u64,
    count: u64,
    framebuffers: *const *const LimineFramebuffer,
}

/// The only memory model the protocol defines: RGB pixels.
const MEMORY_MODEL_RGB: u8 = 1;

/// Layout shared by every request; only the response type differs.
#[repr(C)]
struct Request<Response> {
    id: [u64; 4],
    revision: u64,
    response: *mut Response,
}

impl<Response> Request<Response> {
    const fn new(id: [u64; 2]) -> Self {
        Self {
            id: [0xc7b1dd30df4c8b88, 0x0a82e883a194f07b, id[0], id[1]],
            revision: 0,
            response: null_mut(),
        }
    }
}

/// Asks for a bigger stack than the 64 KiB the bootloader gives by default.
#[repr(C)]
struct StackSizeRequest {
    id: [u64; 4],
    revision: u64,
    response: *mut u64,
    size: u64,
}

/// Size of the stack the kernel boots on.
pub const BOOT_STACK_SIZE: u64 = 256 * 1024;

/// Everything the bootloader scans for, in the order the protocol wants.
#[repr(C)]
struct Requests {
    start_marker: [u64; 4],
    /// The bootloader zeroes the last word if it supports the revision.
    base_revision: [u64; 3],
    memmap: Request<MemmapResponse>,
    hhdm: Request<HhdmResponse>,
    modules: Request<ModuleResponse>,
    /// Count and list of modules the kernel names itself; part of the
    /// module request. Unused: modules come from the boot configuration.
    internal_modules: [u64; 2],
    stack_size: StackSizeRequest,
    executable_file: Request<ExecutableFileResponse>,
    multiprocessor: MpRequest,
    framebuffer: Request<FramebufferResponse>,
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
    memmap: Request::new([0x67cf3d9d378a806f, 0xe304acdfc50c3c62]),
    hhdm: Request::new([0x48dcf1cb8ad2b852, 0x63984e959a98244b]),
    modules: Request::new([0x3e7e279702be32af, 0xca1c4f3bd1280cee]),
    internal_modules: [0; 2],
    stack_size: StackSizeRequest {
        id: [
            0xc7b1dd30df4c8b88,
            0x0a82e883a194f07b,
            0x224ef0460a8e8926,
            0xe1cb0fc25f46ea3d,
        ],
        revision: 0,
        response: null_mut(),
        size: BOOT_STACK_SIZE,
    },
    executable_file: Request::new([0xad97e90e83f1ed67, 0x31eb5d1c5ff23b69]),
    multiprocessor: MpRequest {
        id: [
            0xc7b1dd30df4c8b88,
            0x0a82e883a194f07b,
            0x95a67b819a1b857e,
            0xa0b61b723b6a73e0,
        ],
        revision: 0,
        response: null_mut(),
        flags: MP_X2APIC,
    },
    framebuffer: Request::new([0x9d5827dcd881dd75, 0xa3148604f6fab11b]),
    end_marker: [0xadc0e0531bb10d03, 0x9572709f31764c62],
}));

/// Whether the bootloader honoured [`BASE_REVISION`]. If not, no response
/// can be trusted.
pub fn supported() -> bool {
    // SAFETY: as in `memory_map`.
    unsafe { (&raw const (*REQUESTS.0.get()).base_revision[2]).read_volatile() == 0 }
}

/// Virtual address at which the bootloader mapped physical address 0. All
/// usable RAM is mapped from there, in order.
pub fn direct_map_offset() -> Option<u64> {
    // SAFETY: as in `memory_map`.
    unsafe {
        Some(
            (&raw const (*REQUESTS.0.get()).hhdm.response)
                .read_volatile()
                .as_ref()?
                .offset,
        )
    }
}

/// Contents of the files the boot configuration lists as modules, in order.
/// Each item is the file name (without directories) and the contents.
pub fn modules() -> impl Iterator<Item = (&'static str, &'static [u8])> {
    // SAFETY: as in `memory_map`. Module contents are in memory the
    // bootloader reserved for them, mapped in the direct map and never
    // handed to the frame allocator.
    unsafe {
        let response = (&raw const (*REQUESTS.0.get()).modules.response)
            .read_volatile()
            .as_ref();
        let files: &[&File] = match response {
            Some(r) => core::slice::from_raw_parts(r.modules.cast(), r.module_count as usize),
            None => &[],
        };
        files.iter().map(|file| {
            let path = core::ffi::CStr::from_ptr(file.path).to_str().unwrap_or("");
            let name = path.rsplit('/').next().unwrap_or(path);
            (
                name,
                core::slice::from_raw_parts(file.address, file.size as usize),
            )
        })
    }
}

/// The kernel's command line from the boot configuration, or "".
pub fn command_line() -> &'static str {
    // SAFETY: as in `memory_map`; the string lives in bootloader memory the
    // kernel does not reuse.
    unsafe {
        let response = (&raw const (*REQUESTS.0.get()).executable_file.response)
            .read_volatile()
            .as_ref();
        match response.and_then(|r| r.file.as_ref()) {
            Some(file) if !file.string.is_null() => core::ffi::CStr::from_ptr(file.string)
                .to_str()
                .unwrap_or(""),
            _ => "",
        }
    }
}

/// The first screen the firmware set up, with its physical address (the
/// bootloader gives it in the direct map, at `direct_map_offset` + the
/// physical address).
pub fn framebuffer(direct_map_offset: u64) -> Option<jarvis_abi::boot::Framebuffer> {
    // SAFETY: as in `memory_map`; the response lives in bootloader memory
    // the kernel does not reuse.
    unsafe {
        let response = (&raw const (*REQUESTS.0.get()).framebuffer.response)
            .read_volatile()
            .as_ref()?;
        if response.count == 0 || response.framebuffers.is_null() {
            return None;
        }
        let screen = (*response.framebuffers).as_ref()?;
        if screen.memory_model != MEMORY_MODEL_RGB {
            return None;
        }
        Some(jarvis_abi::boot::Framebuffer {
            address: screen.address.checked_sub(direct_map_offset)?,
            width: screen.width as u32,
            height: screen.height as u32,
            pitch: screen.pitch as u32,
            bits_per_pixel: screen.bpp,
            red_size: screen.red_mask_size,
            red_shift: screen.red_mask_shift,
            green_size: screen.green_mask_size,
            green_shift: screen.green_mask_shift,
            blue_size: screen.blue_mask_size,
            blue_shift: screen.blue_mask_shift,
        })
    }
}

/// The processors the bootloader found, if it answered.
pub fn multiprocessor() -> Option<Multiprocessor> {
    // SAFETY: as in `memory_map`; the entries live in bootloader memory the
    // kernel does not reuse, and `*const MpInfo` has the layout of
    // `&MpInfo`.
    unsafe {
        let response = (&raw const (*REQUESTS.0.get()).multiprocessor.response)
            .read_volatile()
            .as_ref()?;
        Some(Multiprocessor {
            x2apic: response.flags & 1 != 0,
            bsp_lapic_id: response.bsp_lapic_id,
            cpus: core::slice::from_raw_parts(response.cpus.cast(), response.cpu_count as usize),
        })
    }
}

/// Whether the bootloader gave the kernel a stack of [`BOOT_STACK_SIZE`].
pub fn stack_size_granted() -> bool {
    // SAFETY: as in `memory_map`.
    unsafe {
        !(&raw const (*REQUESTS.0.get()).stack_size.response)
            .read_volatile()
            .is_null()
    }
}

/// The physical memory map, or `None` if the bootloader did not answer.
pub fn memory_map() -> Option<&'static [&'static MemmapEntry]> {
    let requests = REQUESTS.0.get();
    // SAFETY: the bootloader finished writing before the kernel started, and
    // nothing writes afterwards. Volatile reads stop the compiler from folding
    // in the initial values. The response and the entries it points to live in
    // bootloader-reclaimable memory, which the kernel does not reuse yet.
    unsafe {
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

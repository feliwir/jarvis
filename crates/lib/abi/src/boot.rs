//! What the kernel hands the first process.
//!
//! The kernel starts one process, init, and gives it every capability the
//! system starts with. Init's entry point receives the address of a
//! read-only [`BootTable`] listing them by name.

use crate::{CapId, ObjectKind};

/// Where the table is mapped in init.
pub const TABLE_ADDRESS: u64 = 0x0000_7fff_ffe0_0000;
pub const MAX_ENTRIES: usize = 48;
pub const NAME_LEN: usize = 24;

/// Names of the capabilities that are always there. Each boot program is
/// listed under its file name.
pub const CONSOLE: &str = "console";
pub const AUDIT: &str = "audit";
/// Every I/O port the kernel does not use itself.
pub const IO_PORTS: &str = "io-ports";
/// Creates interrupt capabilities for single lines.
/// Authority over device memory and DMA.
pub const DEVICES: &str = "devices";
pub const IRQ_CONTROL: &str = "irq-control";
/// Sets the wall-clock time.
pub const CLOCK: &str = "clock";

#[repr(C)]
#[derive(Clone, Copy)]
pub struct BootEntry {
    /// UTF-8, padded with zeros.
    pub name: [u8; NAME_LEN],
    pub kind: ObjectKind,
    pub handle: u64,
    /// For a boot program, its length in bytes.
    pub size: u64,
}

impl BootEntry {
    pub const EMPTY: Self = Self {
        name: [0; NAME_LEN],
        kind: ObjectKind::Endpoint,
        handle: u64::MAX,
        size: 0,
    };

    pub fn new(name: &str, kind: ObjectKind, handle: CapId, size: u64) -> Self {
        let mut entry = Self {
            kind,
            handle: handle.to_raw(),
            size,
            ..Self::EMPTY
        };
        let len = name.len().min(NAME_LEN);
        entry.name[..len].copy_from_slice(&name.as_bytes()[..len]);
        entry
    }

    pub fn name(&self) -> &str {
        let len = self.name.iter().position(|&b| b == 0).unwrap_or(NAME_LEN);
        core::str::from_utf8(&self.name[..len]).unwrap_or("")
    }

    pub fn cap(&self) -> Option<CapId> {
        CapId::from_raw(self.handle)
    }
}

/// The screen the firmware set up, as the bootloader reports it: a linear
/// framebuffer in device memory. Init maps it with the device authority
/// (`device_memory`, the range is accepted as a device's) and hands it to
/// the display server. All zero when there is none.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Framebuffer {
    /// Physical address of the first pixel; 0 for no framebuffer.
    pub address: u64,
    pub width: u32,
    pub height: u32,
    /// Bytes from one line to the next.
    pub pitch: u32,
    pub bits_per_pixel: u16,
    /// Size and position, in bits, of each colour's field in a pixel.
    pub red_size: u8,
    pub red_shift: u8,
    pub green_size: u8,
    pub green_shift: u8,
    pub blue_size: u8,
    pub blue_shift: u8,
}

impl Framebuffer {
    pub fn is_present(&self) -> bool {
        self.address != 0 && self.width != 0 && self.height != 0
    }

    /// Bytes it spans: whole lines.
    pub fn size(&self) -> u64 {
        self.pitch as u64 * self.height as u64
    }
}

/// Longest kernel command line passed on to init.
pub const COMMAND_LINE_MAX: usize = 256;

#[repr(C)]
pub struct BootTable {
    pub count: u64,
    pub entries: [BootEntry; MAX_ENTRIES],
    /// The kernel command line from the boot configuration, cut to
    /// [`COMMAND_LINE_MAX`] bytes.
    pub command_line: [u8; COMMAND_LINE_MAX],
    pub command_line_len: u64,
    /// The screen, if the firmware set one up.
    pub framebuffer: Framebuffer,
}

impl BootTable {
    /// The kernel command line, or "" if it is not text.
    pub fn command_line(&self) -> &str {
        let len = (self.command_line_len as usize).min(COMMAND_LINE_MAX);
        core::str::from_utf8(&self.command_line[..len]).unwrap_or("")
    }

    /// The framebuffer, if there is one.
    pub fn framebuffer(&self) -> Option<Framebuffer> {
        self.framebuffer.is_present().then_some(self.framebuffer)
    }

    pub fn entries(&self) -> &[BootEntry] {
        &self.entries[..(self.count as usize).min(MAX_ENTRIES)]
    }

    pub fn find(&self, name: &str) -> Option<&BootEntry> {
        self.entries().iter().find(|entry| entry.name() == name)
    }
}

const _: () = assert!(size_of::<BootTable>() <= 4096);

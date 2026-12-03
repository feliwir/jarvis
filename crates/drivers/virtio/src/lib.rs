//! Modern (virtio 1.x) devices over PCI, for the drivers: bringing a
//! device up ([`Transport`]) and split virtqueues ([`Queue`]).
//!
//! A driver gets the register layout from init (see [`Layout`]), maps the
//! BAR, negotiates features, sets up its queues in DMA pages and then
//! hands buffers to the device as descriptor chains.
#![no_std]

use core::sync::atomic::{Ordering, fence};

use jarvis_user::syscall::MAP_WRITE;
use jarvis_user::{CapId, device_memory, map, memory_create, memory_physical, yield_now};

/// Feature bit every modern device and driver must agree on.
pub const VERSION_1: u64 = 1 << 32;

// Device status bits.
const ACKNOWLEDGE: u8 = 1;
const DRIVER: u8 = 2;
const DRIVER_OK: u8 = 4;
const FEATURES_OK: u8 = 8;

// Common configuration registers.
const DEVICE_FEATURE_SELECT: u64 = 0x00;
const DEVICE_FEATURE: u64 = 0x04;
const DRIVER_FEATURE_SELECT: u64 = 0x08;
const DRIVER_FEATURE: u64 = 0x0c;
const DEVICE_STATUS: u64 = 0x14;
const QUEUE_SELECT: u64 = 0x16;
const QUEUE_SIZE: u64 = 0x18;
const QUEUE_ENABLE: u64 = 0x1c;
const QUEUE_NOTIFY_OFF: u64 = 0x1e;
const QUEUE_DESC: u64 = 0x20;
const QUEUE_DRIVER: u64 = 0x28;
const QUEUE_DEVICE: u64 = 0x30;

/// Available ring flag: do not interrupt when using buffers.
const AVAIL_NO_INTERRUPT: u16 = 1;
// Descriptor flags.
const NEXT: u16 = 1;
const WRITE: u16 = 2;

const PAGE: u64 = 4096;

/// Volatile access to device registers and shared rings.
///
/// # Safety
/// `address` must be mapped and aligned for `T`.
pub unsafe fn read<T: Copy>(address: u64) -> T {
    // SAFETY: forwarded.
    unsafe { (address as *const T).read_volatile() }
}

/// # Safety
/// As for [`read`].
pub unsafe fn write<T: Copy>(address: u64, value: T) {
    // SAFETY: forwarded.
    unsafe { (address as *mut T).write_volatile(value) }
}

/// Where a device's registers are, as init finds them in its PCI
/// capabilities: the BAR's physical address and size, and the offsets in
/// it of the common configuration, the notify area, the device
/// configuration and the interrupt status, with the notify offset
/// multiplier.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Layout {
    pub bar: u64,
    pub size: u64,
    pub common: u16,
    pub notify: u16,
    pub device: u16,
    pub isr: u16,
    pub multiplier: u16,
}

impl Layout {
    /// The offsets in one word: common (bits 0-15), notify (16-31), device
    /// configuration (32-47), multiplier (48-63). The interrupt status
    /// travels apart.
    pub fn packed(&self) -> u64 {
        self.common as u64
            | (self.notify as u64) << 16
            | (self.device as u64) << 32
            | (self.multiplier as u64) << 48
    }

    pub fn unpack(bar: u64, size: u64, packed: u64, isr: u16) -> Self {
        Self {
            bar,
            size,
            common: packed as u16,
            notify: (packed >> 16) as u16,
            device: (packed >> 32) as u16,
            isr,
            multiplier: (packed >> 48) as u16,
        }
    }
}

/// A page for the device to read or write: mapped at `address`, with its
/// physical address. It stays for the life of the driver.
pub fn dma_page(authority: CapId, address: u64) -> Option<u64> {
    let page = memory_create(1).ok()?;
    map(page, address, MAP_WRITE).ok()?;
    memory_physical(authority, page, 0).ok()
}

/// A device's registers, mapped.
pub struct Transport {
    common: u64,
    notify: u64,
    multiplier: u64,
    device: u64,
    isr: u64,
}

impl Transport {
    /// Maps the device's BAR at `address`.
    pub fn map(authority: CapId, layout: &Layout, address: u64) -> Option<Self> {
        let registers = device_memory(authority, layout.bar, layout.size.div_ceil(PAGE)).ok()?;
        map(registers, address, MAP_WRITE).ok()?;
        Some(Self {
            common: address + layout.common as u64,
            notify: address + layout.notify as u64,
            multiplier: layout.multiplier as u64,
            device: address + layout.device as u64,
            isr: address + layout.isr as u64,
        })
    }

    /// Resets the device and agrees on features: those of `wanted` it
    /// offers, and always [`VERSION_1`]. Returns them, or `None` if the
    /// device does not take them.
    pub fn negotiate(&self, wanted: u64) -> Option<u64> {
        // SAFETY: the common configuration is mapped (see `map`).
        unsafe {
            write::<u8>(self.common + DEVICE_STATUS, 0);
            while read::<u8>(self.common + DEVICE_STATUS) != 0 {
                yield_now();
            }
            write::<u8>(self.common + DEVICE_STATUS, ACKNOWLEDGE | DRIVER);
            let mut offered = 0u64;
            for half in 0..2u32 {
                write::<u32>(self.common + DEVICE_FEATURE_SELECT, half);
                offered |= (read::<u32>(self.common + DEVICE_FEATURE) as u64) << (32 * half);
            }
            let agreed = (wanted | VERSION_1) & offered;
            if agreed & VERSION_1 == 0 {
                return None;
            }
            for half in 0..2u32 {
                write::<u32>(self.common + DRIVER_FEATURE_SELECT, half);
                write::<u32>(self.common + DRIVER_FEATURE, (agreed >> (32 * half)) as u32);
            }
            write::<u8>(
                self.common + DEVICE_STATUS,
                ACKNOWLEDGE | DRIVER | FEATURES_OK,
            );
            if read::<u8>(self.common + DEVICE_STATUS) & FEATURES_OK == 0 {
                return None;
            }
            Some(agreed)
        }
    }

    /// Tells the device the driver is ready; after the queues are set up.
    pub fn ready(&self) {
        // SAFETY: as in `negotiate`.
        unsafe {
            write::<u8>(
                self.common + DEVICE_STATUS,
                ACKNOWLEDGE | DRIVER | FEATURES_OK | DRIVER_OK,
            )
        };
    }

    /// Reads the device configuration at `offset`.
    pub fn config<T: Copy>(&self, offset: u64) -> T {
        // SAFETY: the device configuration is mapped; callers read fields
        // the device type defines, at their alignment.
        unsafe { read::<T>(self.device + offset) }
    }

    /// Writes the device configuration at `offset`.
    pub fn set_config<T: Copy>(&self, offset: u64, value: T) {
        // SAFETY: as in `config`.
        unsafe { write::<T>(self.device + offset, value) }
    }

    /// Where the interrupt status register is mapped.
    pub fn interrupt_status_address(&self) -> u64 {
        self.isr
    }

    /// Reads, and so clears, the interrupt status: bit 0 for queue
    /// activity, bit 1 for a configuration change.
    pub fn interrupt_status(&self) -> u8 {
        // SAFETY: the status register is mapped.
        unsafe { read::<u8>(self.isr) }
    }
}

/// A split virtqueue in three DMA pages: descriptors and the available
/// ring share one, the used ring has one, and a third is free for the
/// driver (headers, say).
pub struct Queue {
    size: u16,
    descriptors: u64,
    available: u64,
    used: u64,
    notify: u64,
    index: u16,
    /// Free descriptors, as a stack.
    free: [u16; Queue::MAX as usize],
    free_count: u16,
    /// Next index in the available ring, and the last used entry taken.
    avail_index: u16,
    used_seen: u16,
}

impl Queue {
    /// Most entries a queue has; its rings then fit the pages.
    pub const MAX: u16 = 128;

    /// Sets up queue `index` of the device with at most `wanted` entries,
    /// its rings mapped at `address` (two pages). Call between
    /// [`Transport::negotiate`] and [`Transport::ready`].
    pub fn new(
        transport: &Transport,
        authority: CapId,
        index: u16,
        wanted: u16,
        address: u64,
    ) -> Option<Self> {
        let ring = dma_page(authority, address)?;
        let used = dma_page(authority, address + PAGE)?;
        let common = transport.common;
        // SAFETY: the common configuration is mapped.
        unsafe {
            write::<u16>(common + QUEUE_SELECT, index);
            let max = read::<u16>(common + QUEUE_SIZE);
            if max == 0 {
                return None;
            }
            let size = wanted.min(max).min(Self::MAX);
            write::<u16>(common + QUEUE_SIZE, size);
            write::<u64>(common + QUEUE_DESC, ring);
            write::<u64>(common + QUEUE_DRIVER, ring + 16 * size as u64);
            write::<u64>(common + QUEUE_DEVICE, used);
            let notify_offset = read::<u16>(common + QUEUE_NOTIFY_OFF) as u64;
            write::<u16>(common + QUEUE_ENABLE, 1);
            let mut free = [0; Self::MAX as usize];
            for (slot, value) in free.iter_mut().zip(0..size) {
                *slot = value;
            }
            Some(Self {
                size,
                descriptors: address,
                available: address + 16 * size as u64,
                used: address + PAGE,
                notify: transport.notify + notify_offset * transport.multiplier,
                index,
                free,
                free_count: size,
                avail_index: 0,
                used_seen: 0,
            })
        }
    }

    pub fn size(&self) -> u16 {
        self.size
    }

    /// Asks the device not to interrupt when it uses buffers, for a driver
    /// that polls the used ring. Its interrupt line is often shared: a
    /// raised interrupt nobody clears (by reading the status) would keep
    /// the line raised for every device on it.
    pub fn quiet(&self) {
        // SAFETY: the available ring is mapped; its first field is flags.
        unsafe { write::<u16>(self.available, AVAIL_NO_INTERRUPT) };
    }

    /// Asks the device to interrupt when it uses buffers, or not to (as
    /// [`Self::quiet`]): for a driver that polls most answers but must
    /// hear of some that come late.
    pub fn interrupts(&self, on: bool) {
        let flags = if on { 0 } else { AVAIL_NO_INTERRUPT };
        // SAFETY: as in `quiet`.
        unsafe { write::<u16>(self.available, flags) };
        fence(Ordering::SeqCst);
    }

    /// Free descriptors.
    pub fn free(&self) -> u16 {
        self.free_count
    }

    /// Offers the device a chain of buffers: physical address, length, and
    /// whether the device writes it. Returns the chain's head, by which
    /// [`Self::take_used`] reports it, or `None` without enough free
    /// descriptors. The device learns of it at [`Self::notify`].
    pub fn submit(&mut self, chain: &[(u64, u32, bool)]) -> Option<u16> {
        if chain.is_empty() || chain.len() > self.free_count as usize {
            return None;
        }
        // The chain takes descriptors from the top of the free stack.
        let top = self.free_count as usize;
        let free = self.free;
        let id = |i: usize| free[top - 1 - i];
        self.free_count -= chain.len() as u16;
        // SAFETY: the rings are mapped and the descriptors free: the device
        // reads them only once they are in the available ring.
        unsafe {
            for (i, &(address, length, writable)) in chain.iter().enumerate() {
                let at = self.descriptors + id(i) as u64 * 16;
                let mut flags = if writable { WRITE } else { 0 };
                let next = if i + 1 < chain.len() {
                    flags |= NEXT;
                    id(i + 1)
                } else {
                    0
                };
                write::<u64>(at, address);
                write::<u32>(at + 8, length);
                write::<u16>(at + 12, flags);
                write::<u16>(at + 14, next);
            }
            let slot = (self.avail_index % self.size) as u64;
            write::<u16>(self.available + 4 + slot * 2, id(0));
            fence(Ordering::SeqCst);
            self.avail_index = self.avail_index.wrapping_add(1);
            write::<u16>(self.available + 2, self.avail_index);
        }
        Some(id(0))
    }

    /// Tells the device to look at the available ring.
    pub fn notify(&self) {
        fence(Ordering::SeqCst);
        // SAFETY: the notify area is mapped.
        unsafe { write::<u16>(self.notify, self.index) };
    }

    /// The next chain the device is done with: its head and how many bytes
    /// the device wrote. Its descriptors are free again.
    pub fn take_used(&mut self) -> Option<(u16, u32)> {
        // SAFETY: the used ring is mapped; the device writes an entry
        // before it moves the index.
        unsafe {
            if read::<u16>(self.used + 2) == self.used_seen {
                return None;
            }
            fence(Ordering::SeqCst);
            let slot = (self.used_seen % self.size) as u64;
            let head = read::<u32>(self.used + 4 + slot * 8) as u16;
            let length = read::<u32>(self.used + 8 + slot * 8);
            self.used_seen = self.used_seen.wrapping_add(1);
            // Free the chain.
            let mut id = head;
            loop {
                self.free[self.free_count as usize] = id;
                self.free_count += 1;
                let at = self.descriptors + id as u64 * 16;
                if read::<u16>(at + 12) & NEXT == 0 {
                    break;
                }
                id = read::<u16>(at + 14);
            }
            Some((head, length))
        }
    }

    /// Submits `chain`, notifies, and waits for the device to finish it.
    /// For drivers with one request at a time.
    pub fn run(&mut self, chain: &[(u64, u32, bool)]) -> Option<u32> {
        let head = self.submit(chain)?;
        self.notify();
        loop {
            match self.take_used() {
                Some((done, length)) if done == head => return Some(length),
                Some(_) => {}
                None => yield_now(),
            }
        }
    }
}

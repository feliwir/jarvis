//! PCI configuration space: finding devices, their memory ranges (BARs)
//! and their capability lists.
//!
//! Plain logic over a [`ConfigSpace`], which the caller implements with
//! whatever access it has (I/O ports, memory-mapped configuration).
#![no_std]

/// Where a function sits on the bus.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Address {
    pub bus: u8,
    pub device: u8,
    pub function: u8,
}

impl core::fmt::Display for Address {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "{:02x}:{:02x}.{}", self.bus, self.device, self.function)
    }
}

/// Access to the 256 bytes of configuration space of each function.
/// Offsets are 4-aligned.
pub trait ConfigSpace {
    fn read32(&mut self, address: Address, offset: u8) -> u32;
    fn write32(&mut self, address: Address, offset: u8, value: u32);

    fn read16(&mut self, address: Address, offset: u8) -> u16 {
        (self.read32(address, offset & !3) >> ((offset & 2) * 8)) as u16
    }

    fn read8(&mut self, address: Address, offset: u8) -> u8 {
        (self.read32(address, offset & !3) >> ((offset & 3) * 8)) as u8
    }
}

/// The parts of a function's header that identify it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Function {
    pub address: Address,
    pub vendor: u16,
    pub device: u16,
    pub class: u8,
    pub subclass: u8,
    pub interface: u8,
    pub revision: u8,
    /// Bits 0-6 of the header type: 0 for devices, 1 for bridges.
    pub header_type: u8,
    /// The legacy interrupt line the firmware routed, or 0xff.
    pub interrupt_line: u8,
}

const VENDOR_NONE: u16 = 0xffff;
const COMMAND: u8 = 0x04;
const STATUS: u8 = 0x06;
const BAR0: u8 = 0x10;
const CAPABILITIES: u8 = 0x34;
const STATUS_CAPABILITIES: u16 = 1 << 4;
const SECONDARY_BUS: u8 = 0x19;

/// Command register bits.
pub const COMMAND_IO: u16 = 1 << 0;
pub const COMMAND_MEMORY: u16 = 1 << 1;
pub const COMMAND_BUS_MASTER: u16 = 1 << 2;
pub const COMMAND_INTX_DISABLE: u16 = 1 << 10;

fn read_function<C: ConfigSpace>(config: &mut C, address: Address) -> Option<Function> {
    let id = config.read32(address, 0);
    let vendor = id as u16;
    if vendor == VENDOR_NONE {
        return None;
    }
    let class = config.read32(address, 0x08);
    let header = config.read32(address, 0x0c);
    let interrupt = config.read32(address, 0x3c);
    Some(Function {
        address,
        vendor,
        device: (id >> 16) as u16,
        class: (class >> 24) as u8,
        subclass: (class >> 16) as u8,
        interface: (class >> 8) as u8,
        revision: class as u8,
        header_type: (header >> 16) as u8 & 0x7f,
        interrupt_line: interrupt as u8,
    })
}

/// Calls `found` for every function on every bus reachable from bus 0,
/// following bridges.
pub fn enumerate<C: ConfigSpace>(config: &mut C, mut found: impl FnMut(&mut C, Function)) {
    let mut buses = [false; 256];
    let mut pending = [0u8; 256];
    let mut queued = 1;
    let mut next = 0;
    buses[0] = true;
    while next < queued {
        let bus = pending[next];
        next += 1;
        for device in 0..32 {
            let first = Address {
                bus,
                device,
                function: 0,
            };
            let Some(function) = read_function(config, first) else {
                continue;
            };
            let multi = config.read8(first, 0x0e) & 0x80 != 0;
            let count = if multi { 8 } else { 1 };
            let mut current = Some(function);
            for number in 0..count {
                let address = Address {
                    function: number,
                    ..first
                };
                if number > 0 {
                    current = read_function(config, address);
                }
                let Some(function) = current else { continue };
                if function.header_type == 1 {
                    let secondary = config.read8(address, SECONDARY_BUS);
                    if !buses[secondary as usize] && queued < pending.len() {
                        buses[secondary as usize] = true;
                        pending[queued] = secondary;
                        queued += 1;
                    }
                }
                found(config, function);
            }
        }
    }
}

/// A memory or I/O range a device decodes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bar {
    Memory {
        base: u64,
        size: u64,
        prefetchable: bool,
    },
    Io {
        base: u32,
        size: u32,
    },
}

/// Reads BAR `index` (0-5) of a device and measures its size. Decoding is
/// turned off while sizing, so the device does not answer at a bogus
/// address. `None` for an unused BAR, or the upper half of a 64-bit one.
pub fn bar<C: ConfigSpace>(config: &mut C, address: Address, index: u8) -> Option<Bar> {
    if index > 5 {
        return None;
    }
    let offset = BAR0 + index * 4;
    let command = config.read16(address, COMMAND);
    let command_word = config.read32(address, COMMAND);
    config.write32(
        address,
        COMMAND,
        command_word & !((COMMAND_IO | COMMAND_MEMORY) as u32),
    );
    let low = config.read32(address, offset);
    let result = if low & 1 == 1 {
        config.write32(address, offset, u32::MAX);
        let mask = config.read32(address, offset) & !3;
        config.write32(address, offset, low);
        let size = (!mask).wrapping_add(1) & 0xffff;
        (size != 0).then_some(Bar::Io {
            base: low & !3,
            size,
        })
    } else {
        let wide = (low >> 1) & 3 == 2;
        let high = if wide && index < 5 {
            config.read32(address, offset + 4)
        } else {
            0
        };
        config.write32(address, offset, u32::MAX);
        let mask_low = config.read32(address, offset) & !0xf;
        config.write32(address, offset, low);
        let mask_high = if wide && index < 5 {
            config.write32(address, offset + 4, u32::MAX);
            let mask = config.read32(address, offset + 4);
            config.write32(address, offset + 4, high);
            mask
        } else {
            u32::MAX
        };
        let mask = (mask_high as u64) << 32 | mask_low as u64;
        let size = (!mask).wrapping_add(1);
        let base = (high as u64) << 32 | (low & !0xf) as u64;
        // A 64-bit BAR of 4 GiB or more has all its size bits in the high
        // half.
        let present = if wide { mask != 0 } else { mask_low != 0 };
        (present && size != 0).then_some(Bar::Memory {
            base,
            size,
            prefetchable: low & 8 != 0,
        })
    };
    config.write32(address, COMMAND, (command_word & !0xffff) | command as u32);
    result
}

/// Sets bits in the command register (`COMMAND_*`).
pub fn enable<C: ConfigSpace>(config: &mut C, address: Address, bits: u16) {
    let word = config.read32(address, COMMAND);
    // The status half is write-one-to-clear; writing zeros leaves it.
    config.write32(address, COMMAND, (word & 0xffff) | bits as u32);
}

/// Calls `found` with the offset and id of each capability.
pub fn capabilities<C: ConfigSpace>(
    config: &mut C,
    address: Address,
    mut found: impl FnMut(&mut C, u8, u8),
) {
    if config.read16(address, STATUS) & STATUS_CAPABILITIES == 0 {
        return;
    }
    let mut offset = config.read8(address, CAPABILITIES) & !3;
    // A broken list could loop; there is room for at most 48 entries.
    for _ in 0..48 {
        if offset < 0x40 {
            break;
        }
        let id = config.read8(address, offset);
        let next = config.read8(address, offset + 1) & !3;
        found(config, offset, id);
        offset = next;
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::collections::BTreeMap;
    use std::vec::Vec;

    /// Configuration space of made-up functions; BARs answer sizing.
    #[derive(Default)]
    struct Fake {
        space: BTreeMap<(Address, u8), u32>,
        /// Size masks of BARs, by (function, offset).
        bar_masks: BTreeMap<(Address, u8), u32>,
    }

    impl ConfigSpace for Fake {
        fn read32(&mut self, address: Address, offset: u8) -> u32 {
            match self.space.get(&(address, offset)) {
                Some(&value) => value,
                None if offset == 0 => u32::MAX,
                None => 0,
            }
        }

        fn write32(&mut self, address: Address, offset: u8, value: u32) {
            let value = match self.bar_masks.get(&(address, offset)) {
                Some(&mask) if value == u32::MAX => {
                    let old = self.space.get(&(address, offset)).copied().unwrap_or(0);
                    mask | (old & 0xf)
                }
                // Unused BARs are hardwired to zero.
                None if (BAR0..BAR0 + 24).contains(&offset) => 0,
                _ => value,
            };
            self.space.insert((address, offset), value);
        }
    }

    fn at(bus: u8, device: u8, function: u8) -> Address {
        Address {
            bus,
            device,
            function,
        }
    }

    #[test]
    fn enumerates_through_bridges_and_functions() {
        let mut fake = Fake::default();
        // A host bridge, a multi-function device, and a PCI bridge to bus 1.
        fake.space.insert((at(0, 0, 0), 0), 0x29c0_8086);
        fake.space.insert((at(0, 3, 0), 0), 0x1042_1af4);
        fake.space.insert((at(0, 3, 0), 0x0c), 0x0080_0000);
        fake.space.insert((at(0, 3, 1), 0), 0x1041_1af4);
        fake.space.insert((at(0, 4, 0), 0), 0x0001_1b36);
        fake.space.insert((at(0, 4, 0), 0x0c), 0x0001_0000);
        fake.space.insert((at(0, 4, 0), 0x18), 0x0000_0100);
        fake.space.insert((at(1, 0, 0), 0), 0x1000_1af4);
        fake.space.insert((at(1, 0, 0), 0x08), 0x0200_0001);
        let mut found = Vec::new();
        enumerate(&mut fake, |_, function| found.push(function));
        let addresses: Vec<_> = found.iter().map(|f| f.address).collect();
        assert_eq!(
            addresses,
            [
                at(0, 0, 0),
                at(0, 3, 0),
                at(0, 3, 1),
                at(0, 4, 0),
                at(1, 0, 0)
            ]
        );
        assert_eq!((found[4].class, found[4].revision), (2, 1));
        assert_eq!(found[2].device, 0x1041);
    }

    #[test]
    fn sizes_bars() {
        let mut fake = Fake::default();
        let device = at(0, 1, 0);
        fake.space.insert((device, 0), 0x1042_1af4);
        fake.space.insert((device, COMMAND), 0x0010_0003);
        // BAR0: I/O, 32 ports. BAR1: 32-bit memory, 4 KiB. BAR4/5: 64-bit
        // prefetchable memory, 16 KiB above 4 GiB.
        fake.space.insert((device, 0x10), 0xc041);
        fake.bar_masks.insert((device, 0x10), 0xffff_ffe0);
        fake.space.insert((device, 0x14), 0xfebd_0000);
        fake.bar_masks.insert((device, 0x14), 0xffff_f000);
        fake.space.insert((device, 0x20), 0x0000_400c);
        fake.bar_masks.insert((device, 0x20), 0xffff_c000);
        fake.space.insert((device, 0x24), 0x0000_0008);
        fake.bar_masks.insert((device, 0x24), 0xffff_ffff);
        assert_eq!(
            bar(&mut fake, device, 0),
            Some(Bar::Io {
                base: 0xc040,
                size: 32
            })
        );
        assert_eq!(
            bar(&mut fake, device, 1),
            Some(Bar::Memory {
                base: 0xfebd_0000,
                size: 4096,
                prefetchable: false
            })
        );
        assert_eq!(bar(&mut fake, device, 2), None);
        assert_eq!(
            bar(&mut fake, device, 4),
            Some(Bar::Memory {
                base: 0x8_0000_4000,
                size: 16 * 1024,
                prefetchable: true
            })
        );
        // The original values are back, and decoding is on again.
        assert_eq!(fake.read32(device, 0x14), 0xfebd_0000);
        assert_eq!(fake.read16(device, COMMAND), 0x0003);
    }

    #[test]
    fn walks_capabilities() {
        let mut fake = Fake::default();
        let device = at(0, 2, 0);
        fake.space.insert((device, 0), 0x1042_1af4);
        fake.space
            .insert((device, STATUS & !3), (STATUS_CAPABILITIES as u32) << 16);
        fake.space.insert((device, CAPABILITIES), 0x40);
        fake.space.insert((device, 0x40), 0x0000_5009);
        fake.space.insert((device, 0x50), 0x0000_0011);
        let mut seen = Vec::new();
        capabilities(&mut fake, device, |_, offset, id| seen.push((offset, id)));
        assert_eq!(seen, [(0x40, 0x09), (0x50, 0x11)]);
    }
}

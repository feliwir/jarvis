//! Input devices: the virtio input driver's protocol.
//!
//! Each device is a file (`crate::file`). READ gives whole [`Event`]
//! records ([`Event::SIZE`] bytes each), waiting until there is one;
//! WATCH reports when one is there. [`INFO`] says what the device is.
//! Codes are Linux's evdev codes (`linux/input-event-codes.h`): keys and
//! buttons as `KEY_*`/`BTN_*`, pointer axes as `REL_*`/`ABS_*`, and an
//! [`EV_SYN`] event ends each group that belongs together.

/// → data: an [`Info`].
pub const INFO: u64 = 120;

pub const EV_SYN: u16 = 0;
pub const EV_KEY: u16 = 1;
pub const EV_REL: u16 = 2;
pub const EV_ABS: u16 = 3;
pub const ABS_X: u16 = 0;
pub const ABS_Y: u16 = 1;
pub const REL_X: u16 = 0;
pub const REL_Y: u16 = 1;
pub const REL_WHEEL: u16 = 8;
pub const BTN_LEFT: u16 = 0x110;
pub const BTN_RIGHT: u16 = 0x111;
pub const BTN_MIDDLE: u16 = 0x112;

/// What a device is.
pub const KEYBOARD: u8 = 1;
/// Relative motion (a mouse).
pub const MOUSE: u8 = 2;
/// Absolute positions (a tablet, or QEMU's pointer).
pub const TABLET: u8 = 3;

/// One input event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Event {
    pub kind: u16,
    pub code: u16,
    pub value: i32,
}

impl Event {
    pub const SIZE: usize = 8;

    pub fn to_bytes(self) -> [u8; Self::SIZE] {
        let mut bytes = [0; Self::SIZE];
        bytes[..2].copy_from_slice(&self.kind.to_le_bytes());
        bytes[2..4].copy_from_slice(&self.code.to_le_bytes());
        bytes[4..].copy_from_slice(&self.value.to_le_bytes());
        bytes
    }

    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        let bytes = bytes.get(..Self::SIZE)?;
        Some(Self {
            kind: u16::from_le_bytes([bytes[0], bytes[1]]),
            code: u16::from_le_bytes([bytes[2], bytes[3]]),
            value: i32::from_le_bytes(bytes[4..8].try_into().ok()?),
        })
    }
}

/// What [`INFO`] reports.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Info {
    /// [`KEYBOARD`], [`MOUSE`] or [`TABLET`].
    pub kind: u8,
    /// For a tablet, the largest X and Y it reports (from 0).
    pub max_x: u32,
    pub max_y: u32,
    name: [u8; Info::NAME_MAX],
    name_len: u8,
}

impl Info {
    pub const NAME_MAX: usize = 64;
    pub const SIZE: usize = 1 + 4 + 4 + 1 + Self::NAME_MAX;

    pub fn new(kind: u8, max_x: u32, max_y: u32, name: &[u8]) -> Self {
        let len = name.len().min(Self::NAME_MAX);
        let mut stored = [0; Self::NAME_MAX];
        stored[..len].copy_from_slice(&name[..len]);
        Self {
            kind,
            max_x,
            max_y,
            name: stored,
            name_len: len as u8,
        }
    }

    pub fn name(&self) -> &[u8] {
        &self.name[..self.name_len as usize]
    }

    pub fn to_bytes(&self) -> [u8; Self::SIZE] {
        let mut bytes = [0; Self::SIZE];
        bytes[0] = self.kind;
        bytes[1..5].copy_from_slice(&self.max_x.to_le_bytes());
        bytes[5..9].copy_from_slice(&self.max_y.to_le_bytes());
        bytes[9] = self.name_len;
        bytes[10..].copy_from_slice(&self.name);
        bytes
    }

    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        let bytes = bytes.get(..Self::SIZE)?;
        let name_len = bytes[9].min(Self::NAME_MAX as u8);
        Some(Self {
            kind: bytes[0],
            max_x: u32::from_le_bytes(bytes[1..5].try_into().ok()?),
            max_y: u32::from_le_bytes(bytes[5..9].try_into().ok()?),
            name: bytes[10..].try_into().ok()?,
            name_len,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_round_trip() {
        let event = Event {
            kind: EV_ABS,
            code: ABS_Y,
            value: -5,
        };
        assert_eq!(Event::from_bytes(&event.to_bytes()), Some(event));
        let info = Info::new(TABLET, 32767, 32767, b"QEMU Virtio Tablet");
        let back = Info::from_bytes(&info.to_bytes()).unwrap();
        assert_eq!(back, info);
        assert_eq!(back.name(), b"QEMU Virtio Tablet");
    }
}

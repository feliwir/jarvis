//! Input: the input drivers' event files, read without waiting.
//!
//! Init passes each device as a descriptor and says what they are in
//! `JARVIS_INPUT`: `fd:kind[:max_x:max_y]` entries separated by commas,
//! kind `keyboard`, `mouse` or `tablet`. Each read gives 8-byte records:
//! Linux evdev type, code and value.

use std::fs::File;
use std::io::Read;
use std::os::fd::{AsFd, BorrowedFd, FromRawFd};

use gfx::Point;
use ui::keys::Modifiers;

use crate::Desktop;

const EV_SYN: u16 = 0;
const EV_KEY: u16 = 1;
const EV_REL: u16 = 2;
const EV_ABS: u16 = 3;
const REL_X: u16 = 0;
const REL_Y: u16 = 1;
const REL_WHEEL: u16 = 8;
const ABS_X: u16 = 0;
const ABS_Y: u16 = 1;
/// Mouse buttons start here; keys are below.
const BTN_MISC: u16 = 0x100;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Keyboard,
    Mouse,
    Tablet { max_x: u32, max_y: u32 },
}

struct Device {
    file: File,
    kind: Kind,
}

/// Something that happened, gathered up to its device's sync event.
#[derive(Clone, Copy, Debug)]
pub enum Happened {
    /// To a fraction of the screen (0..1), from a tablet.
    MoveTo(f64, f64),
    MoveBy(f64, f64),
    Button(u32, bool),
    Key(u32, bool),
    Wheel(i32),
}

pub struct Input {
    devices: Vec<Device>,
    pub modifiers: Modifiers,
    /// A tablet position half reported (x without y, say).
    pending: (Option<f64>, Option<f64>),
}

impl Input {
    pub fn open() -> Self {
        let mut devices = Vec::new();
        for entry in std::env::var("JARVIS_INPUT").unwrap_or_default().split(',') {
            let parts: Vec<&str> = entry.split(':').collect();
            let Some(fd) = parts.first().and_then(|fd| fd.parse::<i32>().ok()) else {
                continue;
            };
            let kind = match parts.get(1).copied() {
                Some("keyboard") => Kind::Keyboard,
                Some("mouse") => Kind::Mouse,
                Some("tablet") => Kind::Tablet {
                    max_x: parts.get(2).and_then(|n| n.parse().ok()).unwrap_or(32767),
                    max_y: parts.get(3).and_then(|n| n.parse().ok()).unwrap_or(32767),
                },
                _ => continue,
            };
            // SAFETY: init handed this descriptor over for this; nothing
            // else here owns it.
            let file = unsafe { File::from_raw_fd(fd) };
            let _ = rustix::fs::fcntl_setfl(&file, rustix::fs::OFlags::NONBLOCK);
            devices.push(Device { file, kind });
        }
        Self {
            devices,
            modifiers: Modifiers::default(),
            pending: (None, None),
        }
    }

    pub fn devices(&self) -> usize {
        self.devices.len()
    }

    pub fn fds(&self) -> Vec<BorrowedFd<'_>> {
        self.devices.iter().map(|d| d.file.as_fd()).collect()
    }

    /// Everything the devices have to say now.
    pub fn read(&mut self) -> Vec<Happened> {
        let mut out = Vec::new();
        let mut buffer = [0u8; 512];
        for index in 0..self.devices.len() {
            loop {
                let n = match self.devices[index].file.read(&mut buffer) {
                    Ok(n) if n >= 8 => n,
                    _ => break,
                };
                let kind = self.devices[index].kind;
                for record in buffer[..n].as_chunks::<8>().0 {
                    let kind_code = u16::from_le_bytes([record[0], record[1]]);
                    let code = u16::from_le_bytes([record[2], record[3]]);
                    let value = i32::from_le_bytes([record[4], record[5], record[6], record[7]]);
                    self.record(kind, kind_code, code, value, &mut out);
                }
            }
        }
        out
    }

    fn record(&mut self, kind: Kind, event: u16, code: u16, value: i32, out: &mut Vec<Happened>) {
        match (event, kind) {
            (EV_KEY, _) if code >= BTN_MISC => out.push(Happened::Button(code as u32, value != 0)),
            (EV_KEY, _) => {
                // 2 is a repeat: the client repeats keys itself.
                if value == 2 {
                    return;
                }
                self.modifiers.update(code as u32, value != 0);
                out.push(Happened::Key(code as u32, value != 0));
            }
            (EV_REL, _) if code == REL_X => out.push(Happened::MoveBy(value as f64, 0.0)),
            (EV_REL, _) if code == REL_Y => out.push(Happened::MoveBy(0.0, value as f64)),
            (EV_REL, _) if code == REL_WHEEL => out.push(Happened::Wheel(-value)),
            (EV_ABS, Kind::Tablet { max_x, .. }) if code == ABS_X => {
                self.pending.0 = Some(value as f64 / max_x.max(1) as f64);
            }
            (EV_ABS, Kind::Tablet { max_y, .. }) if code == ABS_Y => {
                self.pending.1 = Some(value as f64 / max_y.max(1) as f64);
            }
            (EV_SYN, Kind::Tablet { .. })
                if self.pending.0.is_some() || self.pending.1.is_some() =>
            {
                out.push(Happened::MoveTo(
                    self.pending.0.take().unwrap_or(f64::NAN),
                    self.pending.1.take().unwrap_or(f64::NAN),
                ));
            }
            _ => {}
        }
    }

    /// The modifiers as xkb's mask for the US keymap: shift 1, caps lock
    /// 2, control 4, alt (mod1) 8, logo (mod4) 64.
    pub fn modifier_mask(&self) -> u32 {
        let m = &self.modifiers;
        (m.shift as u32)
            | (m.caps_lock as u32) << 1
            | (m.control as u32) << 2
            | (m.alt as u32) << 3
            | (m.logo as u32) << 6
    }
}

/// Applies what an input device reported.
pub fn apply(desktop: &mut Desktop, happened: Happened) {
    let gfx::Size { width, height } = desktop.units();
    match happened {
        Happened::MoveTo(x, y) => {
            let x = if x.is_nan() {
                desktop.pointer.x
            } else {
                x * width
            };
            let y = if y.is_nan() {
                desktop.pointer.y
            } else {
                y * height
            };
            desktop.pointer_moved(Point::new(x, y));
        }
        Happened::MoveBy(dx, dy) => {
            // A mouse moves the pointer as many pixels as ever, whatever
            // a unit is.
            let scale = desktop.screen.scale;
            let at = Point::new(
                desktop.pointer.x + dx / scale,
                desktop.pointer.y + dy / scale,
            );
            desktop.pointer_moved(at);
        }
        Happened::Button(code, pressed) => desktop.button(code, pressed),
        Happened::Key(code, pressed) => desktop.key(code, pressed),
        Happened::Wheel(steps) => desktop.scroll(steps),
    }
}

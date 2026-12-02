//! The screen: the display driver's protocol.
//!
//! The driver (virtio-gpu) shows one frame: memory it makes and shares
//! with the display server, which draws into it and says which part to
//! show. The pointer's picture is apart, so moving it draws nothing.
//!
//! Pixels are BGRA, 8 bits each, a line after the other without gaps.
//! Replies carry a status first: [`OK`], or an error of the file protocol
//! (`crate::file::Error`).

pub const OK: u64 = 0;

/// → `[OK, width, height, shown]`: the size the screen would like, in
/// pixels, and how many times a part of a frame was shown so far.
pub const INFO: u64 = 130;
/// `[width, height]` → `[OK, bytes per line]`, capability: the frame's
/// memory (read and write), zeroed. It is on the screen from now on; a
/// frame made before is gone, and its memory with it.
pub const CREATE: u64 = 131;
/// `[x | y << 32, width | height << 32]`: shows that part of the frame as
/// it is now. Answered once it is shown.
pub const PRESENT: u64 = 132;
/// → `[OK]`, capability: the memory of the pointer's picture
/// ([`CURSOR_SIZE`] pixels each way, alpha not premultiplied).
pub const CURSOR_CREATE: u64 = 133;
/// `[hot x, hot y, x | y << 32]`: takes the picture as it is now, its tip
/// at `hot` in it, and shows it with its top left corner at `x, y`
/// (`i32`s, as they may lie off the screen).
pub const CURSOR_SET: u64 = 134;
/// `[x | y << 32]`: moves the picture's top left corner there.
pub const CURSOR_MOVE: u64 = 135;

/// The pointer's picture is this many pixels wide and high.
pub const CURSOR_SIZE: u32 = 64;
/// The largest frame, each way.
pub const MAX_WIDTH: u32 = 3840;
pub const MAX_HEIGHT: u32 = 2160;

/// Two 32-bit values in a word.
pub const fn pack(low: u32, high: u32) -> u64 {
    low as u64 | (high as u64) << 32
}

pub const fn unpack(word: u64) -> (u32, u32) {
    (word as u32, (word >> 32) as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_carry_two_values() {
        assert_eq!(unpack(pack(7, u32::MAX)), (7, u32::MAX));
        assert_eq!(unpack(pack(-3i32 as u32, 5)), (-3i32 as u32, 5));
    }
}

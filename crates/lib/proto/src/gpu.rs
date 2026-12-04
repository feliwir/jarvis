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

// ---- rendering: the host's Vulkan ----
//
// Where the device offers it (Venus: Vulkan commands encoded by the
// program's Vulkan driver, run by the host's GPU), a second capability
// to the driver, the render capability, opens contexts. A context is a
// program's own connection to the host's renderer: its commands, the
// memory the host shares with it (blobs), and its sync points.

/// On the screen's capability → `[OK]`, capability: the render
/// capability, to hand to programs. Fails with `NotSupported` where the
/// device has no Vulkan.
pub const RENDER: u64 = 139;
/// On the render capability → `[OK]`, capability: a new context. It ends
/// when its capability is deleted. On the screen's capability, the same,
/// for a context that may also show its memory on the screen
/// ([`RENDER_SCREEN`], [`RENDER_SCANOUT`]): the display server's.
pub const RENDER_OPEN: u64 = 140;
/// → `[OK, window]`, data: what the host's renderer can do (the Venus
/// capability set, as the device gives it). `window` is how many bytes of
/// host memory can be mapped at once.
pub const RENDER_INFO: u64 = 141;
/// `[ring, sync points, flags]`, data: the sync points ([`SYNC_POINT`]
/// bytes each: sync as `u32`, four bytes unused, value as `u64`), then
/// commands. Hands the commands to the host's renderer; each sync is set
/// to its value once the host has run everything submitted on `ring` so
/// far (ring 0: once it has decoded the commands). With [`SUBMIT_MORE`]
/// the data is all commands, kept and put before those of the context's
/// next [`RENDER_SUBMIT`] or [`RENDER_BLOB`]: for commands larger than a
/// message.
pub const RENDER_SUBMIT: u64 = 142;
/// `[size, blob id, flags]`, data: commands to run first → `[OK,
/// resource, caching]`, with [`BLOB_MAPPABLE`] a capability: the memory.
/// Makes host memory a resource of the context: the memory object `blob
/// id` names in the commands, or with id 0 fresh memory shared with the
/// host's renderer. The memory is device memory, to be mapped cached
/// (`MAP_CACHED`); it is gone with [`RENDER_UNREF`].
pub const RENDER_BLOB: u64 = 143;
/// `[resource]`: the context lets go of the resource; its memory is
/// unmapped everywhere.
pub const RENDER_UNREF: u64 = 144;
/// `[value]` → `[OK, sync]`: a new sync, a counter the host moves.
pub const SYNC_CREATE: u64 = 145;
/// `[sync]`
pub const SYNC_DESTROY: u64 = 146;
/// `[sync]` → `[OK, value]`
pub const SYNC_READ: u64 = 147;
/// `[sync, value]`
pub const SYNC_WRITE: u64 = 148;
/// `[flags]`, data: sync points. Answered with `OK` once every sync (with
/// [`WAIT_ANY`]: one of them) has reached its value; with [`WAIT_POLL`]
/// at once, with `WouldBlock` if they have not.
pub const SYNC_WAIT: u64 = 149;

/// On a context opened on the screen's capability → `[OK, width,
/// height]`: the screen's size, that of the frame on it ([`CREATE`]) or,
/// without one, the size it would like.
pub const RENDER_SCREEN: u64 = 150;
/// On a context opened on the screen's capability: `[resource, width |
/// height << 32, bytes per line | format << 32]`. Shows the context's
/// blob `resource` on the screen (a picture of that size, its lines one
/// after the other from the start of the blob, in a pixel format as the
/// device numbers them: [`FORMAT_BGRX`] and so on). Answered once the host
/// has shown it. It stays until another is shown, a frame is made, or the
/// blob or the context is gone; the frame comes back then.
pub const RENDER_SCANOUT: u64 = 151;
/// As [`RENDER_SCANOUT`], for a blob the host's display cannot show
/// as it is (NVIDIA's driver takes no linear buffers): the blob must be
/// mappable ([`BLOB_MAPPABLE`]), `bytes per line` a multiple of 4. The
/// driver copies it into a picture of the host's own each time, so it is
/// meant for blobs in the host's main memory.
pub const RENDER_SCANOUT_COPY: u64 = 152;

/// Pixel formats of [`RENDER_SCANOUT`], as the device numbers them: the
/// byte order in memory, `X` unused.
pub const FORMAT_BGRA: u64 = 1;
pub const FORMAT_BGRX: u64 = 2;
pub const FORMAT_ARGB: u64 = 3;
pub const FORMAT_XRGB: u64 = 4;
pub const FORMAT_RGBA: u64 = 67;
pub const FORMAT_XBGR: u64 = 68;
pub const FORMAT_ABGR: u64 = 121;
pub const FORMAT_RGBX: u64 = 134;

/// [`RENDER_SUBMIT`] flag: more commands follow.
pub const SUBMIT_MORE: u64 = 1;
/// A sync point in message data, in bytes.
pub const SYNC_POINT: usize = 16;
/// Most sync points in one message.
pub const SYNC_POINTS_MAX: usize = 256;
/// Most bytes of commands in one submission, [`SUBMIT_MORE`] included.
pub const COMMANDS_MAX: usize = 256 * 1024;
/// [`RENDER_BLOB`] flags, as the device names them.
pub const BLOB_MAPPABLE: u64 = 1;
pub const BLOB_SHAREABLE: u64 = 2;
/// [`SYNC_WAIT`] flags.
pub const WAIT_ANY: u64 = 1;
pub const WAIT_POLL: u64 = 2;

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

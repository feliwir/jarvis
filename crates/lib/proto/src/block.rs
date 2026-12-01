//! Block transfers between a disk driver and its file system server.
//!
//! On top of the file protocol, a disk driver offers bulk transfers
//! through memory shared with its client: the client attaches a memory
//! object once, and the driver has the device read into or write from it
//! directly, many pages per request.

/// Capability: a memory object of at most [`SHARED_PAGES`] pages, to be
/// shared from now on.
pub const ATTACH: u64 = 101;
/// `[first sector, sectors]`: from the disk into the shared memory, from
/// its start.
pub const READ_BLOCKS: u64 = 102;
/// `[first sector, sectors]`: from the start of the shared memory to the
/// disk.
pub const WRITE_BLOCKS: u64 = 103;
/// Most pages of shared memory, and so of one transfer.
pub const SHARED_PAGES: u64 = 64;
pub const SECTOR: u64 = 512;

//! The local socket server's protocol: Unix domain stream sockets.
//!
//! The local capability (badge [`LOCAL_BADGE`]; processes inherit it in
//! `process::SLOT_LOCAL`) makes sockets (`net::SOCKET` with
//! `net::TCP`, standing for a stream). A socket is a file (`crate::file`):
//! READ and WRITE carry the stream, WATCH reports readiness, and releasing
//! the last capability closes it. Binding, listening, accepting and
//! connecting use the network protocol's calls (`crate::net`), with the
//! socket's name (a path, or an abstract name starting with a NUL byte) as
//! the call's data instead of an address:
//!
//! - `net::BIND`, data: the name.
//! - `net::LISTEN` `[backlog]`.
//! - `net::ACCEPT` → the connection as a new socket capability. Waits.
//! - `net::CONNECT`, data: the name. Fails with `ConnectionRefused`
//!   when nothing listens there or its backlog is full.
//! - `net::LOCAL_NAME`, `net::PEER_NAME` → data: the name (empty if none).
//!
//! **Passing capabilities** (`SCM_RIGHTS`): [`PASS`] puts a capability into
//! the stream at the current end of the data written so far; it arrives
//! with the next byte written after it. A READ that would cross the
//! position of passed capabilities stops there; the READ that starts at
//! that position answers, as its third word, how many arrive with it, and
//! [`TAKE`] then fetches them, one per call. Capabilities not taken before
//! the next READ are let go.

/// `[kind, a, b]`, capability → `[]`. The kind and two numbers travel with
/// the capability and come back with it from [`TAKE`] (the C library uses
/// them for what kind of descriptor it was, and a memory file's size and
/// capacity).
pub const PASS: u64 = 90;
/// → `[kind, a, b]`, capability: the next capability that arrived with the
/// data last read. `NotFound` when there is none.
pub const TAKE: u64 = 91;

/// `file::GET_FLAGS` on a local socket answers this as its third result
/// (a network socket answers 0), so the C library can tell them apart.
pub const LOCAL_FLAGS_MARK: u64 = 1;

/// Kinds of passed capability, as the C library sends them with [`PASS`]:
/// a server's file, or a memory file (with its size and capacity).
pub const PASSED_FILE: u64 = 1;
pub const PASSED_MEMORY: u64 = 2;

/// Badge of the local capability.
pub const LOCAL_BADGE: u64 = 1;

/// Longest socket name, as in `sockaddr_un`.
pub const NAME_MAX: usize = 108;

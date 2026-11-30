//! The assistant's protocol: how programs talk to the AI daemon.
//!
//! The first word of a call is the operation; data is UTF-8 text both
//! ways. The reply's first word is [`OK`] or an error code.

/// Data: a question → data: the answer.
pub const ASK: u64 = 1;
/// → data: what the daemon knows about the system right now, as it would
/// tell the model.
pub const STATUS: u64 = 2;

pub const OK: u64 = 0;
/// The question is not text, or empty.
pub const BAD_REQUEST: u64 = 1;
/// The model could not answer.
pub const FAILED: u64 = 2;

//! The assistant's protocol: how programs talk to the AI daemon.
//!
//! The first word of a call is the operation; data is UTF-8 text both
//! ways. The reply's first word is [`OK`] or an error code.
//!
//! Questions belong to a conversation, named by a number the asker
//! chooses (the `jarvis` command uses its shell's process id): the daemon
//! remembers the conversation, in memory only, until [`RESET`] or until it
//! grows too long.

/// `[conversation, flags]`, data: a question → `[OK, trace length]`, data: the
/// tools the assistant used, one per line (trace length bytes), then the
/// answer.
///
/// With a capability, a file to write to (the write end of a pipe), the
/// daemon also writes the answer there while it is made: each tool it
/// calls as a line starting with [`TRACE_MARK`], and the answer's text as
/// it comes. It lets go of the file before it replies. A tool line of
/// [`FAILED_MARK`] and the reason, right after a call's line, says that
/// call failed.
///
/// Flags: [`SHOWS_PROGRAMS`].
pub const ASK: u64 = 1;
/// A flag of [`ASK`]: the asker shows the programs that tools name (see
/// the skill protocol's `shows`) with the answer, so the answer need not
/// repeat what they show.
pub const SHOWS_PROGRAMS: u64 = 1;
/// Starts a line of a tool call in a streamed answer (see [`ASK`]).
pub const TRACE_MARK: u8 = 0x1e;
/// Starts a tool line (after [`TRACE_MARK`]) that says the call before it
/// failed, followed by why.
pub const FAILED_MARK: char = '!';
/// → data: what the daemon knows about itself and its skills.
pub const STATUS: u64 = 2;
/// `[conversation]`: forget the conversation.
pub const RESET: u64 = 3;
/// Only with the registry capability (badge [`REGISTRY_BADGE`]):
/// capability: a skill's endpoint (see [`crate::skill`]). The daemon asks
/// it for its tools and offers them to the model from now on.
pub const REGISTER: u64 = 4;

/// Badge of the capability that may register skills; init keeps it.
pub const REGISTRY_BADGE: u64 = 2;

pub const OK: u64 = 0;
/// The question is not text, or empty, or the operation is unknown.
pub const BAD_REQUEST: u64 = 1;
/// The model could not answer.
pub const FAILED: u64 = 2;
/// The caller may not do this.
pub const DENIED: u64 = 3;

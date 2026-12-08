//! The skill protocol: what a skill service answers.
//!
//! A skill is a process offering tools to the assistant: it holds the
//! capabilities its tools need and nothing else, and the assistant reaches
//! it only through its endpoint. Data is UTF-8 JSON.

/// `[offset]` → data: the description's bytes from `offset` on, as many as
/// fit a message; a reply shorter than a full message is the last part.
/// The description is a JSON array of tool descriptions, each
/// `{"name": ..., "description": ..., "parameters": <JSON Schema>}`, and
/// `"shows": <program name>` for a tool after which a window asking shows
/// that program with the answer (see `assistant::SHOWS_PROGRAMS`), and
/// `"changes": false` for a tool that changes nothing (it reads, or shows
/// something): any other tool runs only with the user's consent (see
/// `assistant::WAITING`).
pub const DESCRIBE: u64 = 1;
/// Data: `{"name": ..., "arguments": {...}}` → `[OK or FAILED]`, data: the
/// result as text for the model to read.
pub const INVOKE: u64 = 2;

pub const OK: u64 = 0;
pub const FAILED: u64 = 1;

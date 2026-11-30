//! The skill protocol: what a skill service answers.
//!
//! A skill is a process offering tools to the assistant: it holds the
//! capabilities its tools need and nothing else, and the assistant reaches
//! it only through its endpoint. Data is UTF-8 JSON.

/// → data: a JSON array of tool descriptions, each
/// `{"name": ..., "description": ..., "parameters": <JSON Schema>}`.
pub const DESCRIBE: u64 = 1;
/// Data: `{"name": ..., "arguments": {...}}` → `[OK or FAILED]`, data: the
/// result as text for the model to read.
pub const INVOKE: u64 = 2;

pub const OK: u64 = 0;
pub const FAILED: u64 = 1;

// The command line of `bench`. Only clap here: build.rs includes this
// file to write the manual page.

use clap::Parser;

/// Measure how fast the system does common things, on one processor and
/// on many.
///
/// Each test runs for SECONDS with 1, 2, 4, ... threads and prints its
/// rate and how it scales against one thread: compute (independent
/// arithmetic; should scale linearly), memory (each thread sums its own
/// buffer; levels off at the memory bandwidth), ping-pong (two threads
/// waking each other), barrier, mutex, spawn (start and join a thread),
/// stat, and files (write and read 1 MiB, in /tmp and on the data disk).
/// Only std, so the same program runs on Jarvis and on Linux and the
/// numbers compare.
#[derive(Parser, Debug)]
#[command(name = "bench", version)]
pub struct Cli {
    /// How long each test runs, in seconds.
    #[arg(default_value_t = 1.0)]
    pub seconds: f64,
    /// Run only this test (compute, memory, ping-pong, barrier, mutex,
    /// spawn, stat, files), or "parts" to time the steps of opening and
    /// reading a file.
    pub test: Option<String>,
}

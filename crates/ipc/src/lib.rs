//! Queues in shared memory.
//!
//! Two processes that map the same memory object can exchange data through
//! these without entering the kernel, as long as neither has to wait. Only
//! when one side finds the queue empty (or full) does it go to sleep, and
//! only then does the other side need a system call to wake it. Under load,
//! requests flow with no system calls at all.
//!
//! Both queues have one producer and one consumer. How a side sleeps and
//! how it is woken is left to a [`Waker`]: futexes when the two sides are
//! single threads, a notification when a server watches many queues.
//!
//! Nothing here trusts the other side. A misbehaving peer can garble the
//! data it sends or stall, but cannot make the reader access memory outside
//! the queue: every index is masked to the queue's size.
#![no_std]

mod pipe;
mod ring;

pub use pipe::Pipe;
pub use ring::Ring;

use core::sync::atomic::AtomicU32;

/// How a side of a queue sleeps and how it wakes the other.
pub trait Waker {
    /// Sleeps while `word` holds `value`. May return early; callers recheck.
    fn wait(&self, word: &AtomicU32, value: u32);
    /// Wakes whoever sleeps on `word`.
    fn wake(&self, word: &AtomicU32);
}

/// The other side has closed its end.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Closed;

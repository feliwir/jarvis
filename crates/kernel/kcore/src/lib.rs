//! Architecture-independent kernel logic.
//!
//! Nothing in here touches hardware, so it is unit-tested on the host with
//! plain `cargo test`. The `jarvis-kernel` binary supplies the arch glue.
#![no_std]

extern crate alloc;

pub mod audit;
pub mod cspace;
pub mod elf;
pub mod frame;
pub mod heap;
pub mod sync;

#[cfg(kani)]
mod proofs;

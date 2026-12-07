//! Protocols between programs and the system servers.
//!
//! Definitions only, shared by servers and the client side in
//! `jarvis-user`.
#![no_std]

#[cfg(feature = "locks")]
extern crate alloc;

pub mod file;

/// The advisory locks a file server keeps ([`file::LOCK`]).
#[cfg(feature = "locks")]
pub mod locks;

pub mod process;

pub mod assistant;

pub mod block;

pub mod skill;

pub mod net;

pub mod local;

pub mod input;

pub mod gpu;

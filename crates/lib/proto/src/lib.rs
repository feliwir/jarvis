//! Protocols between programs and the system servers.
//!
//! Definitions only, shared by servers and the client side in
//! `jarvis-user`.
#![no_std]

pub mod file;

pub mod process;

pub mod assistant;

pub mod block;

pub mod skill;

pub mod net;

pub mod local;

pub mod input;

pub mod gpu;

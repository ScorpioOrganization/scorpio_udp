//! ScorpioUdp protocol logic without sockets, clocks or threads.
//!
//! Everything here is a plain function of its input. The async layer owns the socket and the clock and calls
//! into this crate. Code inside `verus!` is proven: `requires` is what a caller must guarantee, `ensures` is what
//! holds afterwards for every input. Public functions require at most `wf()`, which `new` gives and every method
//! keeps, so no input can make them panic.
//!
//! Comments marked `SPEC-GUESS` point to values that the v2 spec draft calls a guess or leaves open.
#![no_std]

extern crate alloc;

pub mod acks;
pub mod congestion;
#[cfg(verus_only)]
mod delivery_check;
pub mod fragment;
pub mod history;
pub mod reassembly;
#[cfg(verus_only)]
mod reassembly_check;
pub mod receive;
pub mod rtt;
pub mod scheduler;
#[cfg(verus_only)]
mod scheduler_check;
pub mod send;
pub mod seq;
mod waiting;
pub mod wire;

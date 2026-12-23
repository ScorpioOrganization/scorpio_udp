//! The same names as in `scorpio_udp_ffi/src/sync.rs`, but Loom decides who runs when.

pub(crate) use loom::sync::atomic::{AtomicBool, Ordering};
pub(crate) use loom::sync::{Mutex, MutexGuard};

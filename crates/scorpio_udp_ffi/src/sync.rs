//! What the wait for events is built from. `loom/` puts its own versions here, to try every order of the threads.

pub(crate) use std::sync::atomic::{AtomicBool, Ordering};
pub(crate) use std::sync::{Mutex, MutexGuard};

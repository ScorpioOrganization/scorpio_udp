//! The eventfd of `scorpio_udp_ffi/src/signal.rs` as Loom can see it.

use std::sync::Arc;
use std::task::Wake;
use std::time::Instant;

use loom::sync::{Condvar, Mutex};

pub(crate) struct Signal {
    is_set: Mutex<bool>,
    changed: Condvar,
}

impl Signal {
    /// It is set at first.
    pub(crate) fn new() -> Self {
        Signal { is_set: Mutex::new(true), changed: Condvar::new() }
    }

    pub(crate) fn set(&self) {
        *self.is_set.lock().unwrap() = true;
        self.changed.notify_all();
    }

    pub(crate) fn clear(&self) {
        *self.is_set.lock().unwrap() = false;
    }

    /// Time stands still here, so there must be no deadline.
    pub(crate) fn wait(&self, deadline: Option<Instant>) -> bool {
        assert!(deadline.is_none());
        let mut is_set = self.is_set.lock().unwrap();
        while !*is_set {
            is_set = self.changed.wait(is_set).unwrap();
        }
        true
    }
}

impl Wake for Signal {
    fn wake(self: Arc<Self>) {
        self.set();
    }
}

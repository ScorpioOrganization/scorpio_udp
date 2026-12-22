//! The only way from C into Rust code that can panic.

use std::panic::{catch_unwind, AssertUnwindSafe};

#[cfg(panic = "abort")]
compile_error!("a panic would end the program of the user, build with panic = \"unwind\"");

/// Runs `f`, and gives `on_panic` if it panics.
pub(crate) fn guard<R>(on_panic: R, f: impl FnOnce() -> R) -> R {
    // Nobody sees half changed values afterwards: the caller marks the endpoint as broken.
    let result = catch_unwind(AssertUnwindSafe(|| {
        #[cfg(test)]
        injected_panic(Place::Call);
        f()
    }));
    result.unwrap_or_else(|payload| {
        // Its destructor could panic too.
        std::mem::forget(payload);
        on_panic
    })
}

/// Where a test wants a panic.
#[cfg(test)]
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Place {
    /// At the start of a call.
    Call,
    /// While the queue of events is locked.
    Events,
}

#[cfg(test)]
thread_local!(static PANIC: std::cell::Cell<Option<Place>> = const { std::cell::Cell::new(None) });

/// Lets this thread panic when it is there the next time.
#[cfg(test)]
pub(crate) fn panic_at(place: Place) {
    PANIC.set(Some(place));
}

#[cfg(test)]
pub(crate) fn injected_panic(place: Place) {
    if PANIC.get() == Some(place) {
        PANIC.set(None);
        panic!("a panic for a test");
    }
}

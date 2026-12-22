//! A descriptor that is readable while there may be events, and what else needs the system.

use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::sync::Arc;
use std::task::Wake;
use std::time::Instant;

/// Starts a thread in `f` that takes no signals, so that they go to the threads of the program. A thread has the mask of
/// the one that starts it.
pub(crate) fn without_signals<R>(f: impl FnOnce() -> R) -> R {
    // SAFETY: a set of plain numbers, for which 0 is a value.
    let (mut all, mut before): (libc::sigset_t, libc::sigset_t) = unsafe { (std::mem::zeroed(), std::mem::zeroed()) };
    // SAFETY: both sets are valid for the calls. These functions fail only for wrong numbers.
    unsafe {
        libc::sigfillset(&mut all);
        // Those come from an error of the thread itself, and a handler of the program can print them.
        for own in [libc::SIGSEGV, libc::SIGBUS, libc::SIGFPE, libc::SIGILL, libc::SIGTRAP] {
            libc::sigdelset(&mut all, own);
        }
        libc::pthread_sigmask(libc::SIG_SETMASK, &all, &mut before);
    }
    let result = f();
    // SAFETY: as above.
    unsafe { libc::pthread_sigmask(libc::SIG_SETMASK, &before, std::ptr::null_mut()) };
    result
}

/// An eventfd.
pub(crate) struct Signal(File);

impl Signal {
    /// It is set at first.
    pub(crate) fn new() -> io::Result<Self> {
        // SAFETY: no pointers are involved.
        let fd = unsafe { libc::eventfd(1, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the descriptor is new, so nothing else owns it.
        Ok(Signal(unsafe { OwnedFd::from_raw_fd(fd) }.into()))
    }

    pub(crate) fn fd(&self) -> RawFd {
        self.0.as_raw_fd()
    }

    pub(crate) fn set(&self) {
        // It fails only when it was set 2^64 - 2 times, and then it is set.
        let _ = (&self.0).write(&1u64.to_ne_bytes());
    }

    pub(crate) fn clear(&self) {
        // It fails only when it was not set.
        let _ = (&self.0).read(&mut [0; 8]);
    }

    /// Sleeps until it is set. `false` when `deadline` came first.
    pub(crate) fn wait(&self, deadline: Option<Instant>) -> bool {
        loop {
            let timeout = match deadline.map(|d| d.saturating_duration_since(Instant::now())) {
                None => -1,
                // Rounded up, or the last part of a millisecond would be a busy loop.
                Some(left) => left.as_nanos().div_ceil(1_000_000).try_into().unwrap_or(libc::c_int::MAX),
            };
            let mut fd = libc::pollfd { fd: self.fd(), events: libc::POLLIN, revents: 0 };
            // SAFETY: `fd` is one valid entry for the length of the call.
            match unsafe { libc::poll(&mut fd, 1, timeout) } {
                1 => return true,
                // Time is over, or a signal came.
                _ if deadline.is_some_and(|d| d <= Instant::now()) => return false,
                _ => {}
            }
        }
    }
}

impl Wake for Signal {
    fn wake(self: Arc<Self>) {
        self.set();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        self.set();
    }
}

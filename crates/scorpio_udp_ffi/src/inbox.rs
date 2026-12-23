//! The wait of a C program for events, in a call or on the descriptor of the [`Signal`].

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, PoisonError};
use std::task::{Context, Poll, Waker};
use std::time::Instant;

use crate::signal::Signal;
use crate::sync::{AtomicBool, Mutex, MutexGuard, Ordering};

/// Where the events come from.
pub(crate) trait Source: Send + Sized + 'static {
    type Event;

    /// `None` when nothing can come any more.
    fn next(&mut self) -> impl Future<Output = Option<Self::Event>> + Send;
}

/// Gives the source back together with the next event.
type Next<S> = Pin<Box<dyn Future<Output = (S, Option<<S as Source>::Event>)> + Send>>;

/// The answer of [`Inbox::next`].
pub(crate) enum Answer<E> {
    Event(E),
    /// Nothing in time.
    Empty,
    /// Nothing can come any more.
    Ended,
    Broken,
}

/// Whether the endpoint can still be used, and how a waiting thread learns about it.
pub(crate) struct Health {
    /// Something panicked, so the state can be half changed.
    broken: AtomicBool,
    signal: Arc<Signal>,
}

impl Health {
    pub(crate) fn new(signal: Arc<Signal>) -> Self {
        Health { broken: AtomicBool::new(false), signal }
    }

    pub(crate) fn is_broken(&self) -> bool {
        self.broken.load(Ordering::SeqCst)
    }

    pub(crate) fn set_broken(&self) {
        self.broken.store(true, Ordering::SeqCst);
        self.signal.set();
    }
}

pub(crate) struct Inbox<S: Source> {
    /// The wait for the next event. It is kept between the calls, because dropping it would forget the waker.
    next: Mutex<Next<S>>,
    signal: Arc<Signal>,
    /// Sets the signal.
    waker: Waker,
    health: Arc<Health>,
}

pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn next_of<S: Source>(mut source: S) -> Next<S> {
    Box::pin(async move {
        let event = source.next().await;
        (source, event)
    })
}

impl<S: Source> Inbox<S> {
    /// `health` has the same signal.
    pub(crate) fn new(source: S, health: Arc<Health>) -> Self {
        let signal = Arc::clone(&health.signal);
        Inbox { next: Mutex::new(next_of(source)), waker: Waker::from(Arc::clone(&signal)), signal, health }
    }

    pub(crate) fn signal(&self) -> &Signal {
        &self.signal
    }

    /// Without `deadline` it waits as long as it takes.
    pub(crate) fn next(&self, deadline: Option<Instant>) -> Answer<S::Event> {
        loop {
            let answer = self.try_next();
            // After `try_next`, because that may have cleared the signal of `set_broken`.
            if self.health.is_broken() {
                self.signal.set();
                return Answer::Broken;
            }
            if !matches!(answer, Answer::Empty) {
                return answer;
            }
            if deadline.is_some_and(|d| d <= Instant::now()) || !self.signal.wait(deadline) {
                return Answer::Empty;
            }
        }
    }

    /// Clears the signal only if there is nothing.
    fn try_next(&self) -> Answer<S::Event> {
        let mut next = lock(&self.next);
        #[cfg(test)]
        crate::guard::injected_panic(crate::guard::Place::Events);
        let mut context = Context::from_waker(&self.waker);
        for cleared in [false, true] {
            if let Poll::Ready((source, event)) = next.as_mut().poll(&mut context) {
                *next = next_of(source);
                if cleared {
                    // There can be more events than this one.
                    self.signal.set();
                }
                return event.map_or(Answer::Ended, Answer::Event);
            }
            if !cleared {
                self.signal.clear();
                // What came before the signal was cleared is found by the second look. What comes later sets it again.
            }
        }
        Answer::Empty
    }
}

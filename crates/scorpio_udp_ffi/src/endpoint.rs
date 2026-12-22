//! What is behind a `sudp_endpoint`.

use std::future::Future;
use std::io;
use std::net::SocketAddr;
use std::os::fd::RawFd;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll, Waker};
use std::thread::JoinHandle;
use std::time::Instant;

use scorpio_udp::endpoint::{start, Config, Endpoint, Event, Events};
use scorpio_udp::udp::{UdpConfig, UdpTransport};
use tokio::sync::Notify;

use crate::signal::{without_signals, Signal};
use crate::watched::Watched;

/// Gives the events back together with the next one.
type Next = Pin<Box<dyn Future<Output = (Events, Option<Event>)> + Send>>;

/// The answer of [`sudp_endpoint::next`].
pub(crate) enum Answer {
    Event(Event),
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
    pub(crate) fn is_broken(&self) -> bool {
        self.broken.load(Ordering::SeqCst)
    }

    pub(crate) fn set_broken(&self) {
        self.broken.store(true, Ordering::SeqCst);
        self.signal.set();
    }
}

/// An endpoint with the thread that runs it.
#[allow(non_camel_case_types)]
pub struct sudp_endpoint {
    pub(crate) endpoint: Endpoint,
    pub(crate) address: SocketAddr,
    /// The wait for the next event. It is kept between the calls, because dropping it would forget the waker.
    next: Mutex<Next>,
    signal: Arc<Signal>,
    /// Sets the signal.
    waker: Waker,
    pub(crate) health: Arc<Health>,
    stop: Arc<Notify>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

// C calls from any thread.
const _: () = {
    const fn shared<T: Send + Sync>() {}
    shared::<sudp_endpoint>();
};

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn next_of(mut events: Events) -> Next {
    Box::pin(async move {
        let event = events.next().await;
        (events, event)
    })
}

impl sudp_endpoint {
    pub(crate) fn start(address: SocketAddr, config: &Config, udp: UdpConfig) -> io::Result<Self> {
        let signal = Arc::new(Signal::new()?);
        let health = Arc::new(Health { broken: AtomicBool::new(false), signal: Arc::clone(&signal) });
        let runtime = tokio::runtime::Builder::new_current_thread().enable_io().enable_time().build()?;
        let (endpoint, events, address) = {
            let _inside = runtime.enter();
            let transport = UdpTransport::bind(address, udp)?;
            let address = transport.local_addr();
            let (endpoint, events) = start(Watched { transport, health: Arc::clone(&health) }, config)?;
            (endpoint, events, address)
        };
        let stop = Arc::<Notify>::default();
        let (stopped, served) = (Arc::clone(&stop), endpoint.clone());
        let thread = without_signals(|| {
            std::thread::Builder::new().name("scorpio_udp".into()).spawn(move || {
                // The task of the endpoint runs inside of this.
                runtime.block_on(async {
                    stopped.notified().await;
                    served.shutdown().await;
                });
            })
        })?;
        Ok(sudp_endpoint {
            endpoint,
            address,
            next: Mutex::new(next_of(events)),
            waker: Waker::from(Arc::clone(&signal)),
            signal,
            health,
            stop,
            thread: Mutex::new(Some(thread)),
        })
    }

    /// Ends the thread and waits for it. It works on a broken endpoint too.
    pub(crate) fn shutdown(&self) {
        self.stop.notify_one();
        // Behind the lock, so that a second caller waits as well.
        let mut thread = lock(&self.thread);
        if thread.take().is_some_and(|t| t.join().is_err()) {
            self.health.set_broken();
        }
    }

    pub(crate) fn fd(&self) -> RawFd {
        self.signal.fd()
    }

    /// Without `deadline` it waits as long as it takes.
    pub(crate) fn next(&self, deadline: Option<Instant>) -> Answer {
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
    fn try_next(&self) -> Answer {
        let mut next = lock(&self.next);
        #[cfg(test)]
        crate::guard::injected_panic(crate::guard::Place::Events);
        let mut context = Context::from_waker(&self.waker);
        for cleared in [false, true] {
            if let Poll::Ready((events, event)) = next.as_mut().poll(&mut context) {
                *next = next_of(events);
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

impl Drop for sudp_endpoint {
    fn drop(&mut self) {
        self.shutdown();
    }
}

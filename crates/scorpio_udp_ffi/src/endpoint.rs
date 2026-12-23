//! What is behind a `sudp_endpoint`.

use std::future::Future;
use std::io;
use std::net::SocketAddr;
use std::os::fd::RawFd;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Instant;

use scorpio_udp::endpoint::{start, Config, Endpoint, Event, Events};
use scorpio_udp::udp::{UdpConfig, UdpTransport};
use tokio::sync::Notify;

use crate::inbox::{lock, Answer, Health, Inbox, Source};
use crate::signal::{without_signals, Signal};
use crate::watched::Watched;

impl Source for Events {
    type Event = Event;

    fn next(&mut self) -> impl Future<Output = Option<Event>> + Send {
        Events::next(self)
    }
}

/// An endpoint with the thread that runs it.
#[allow(non_camel_case_types)]
pub struct sudp_endpoint {
    pub(crate) endpoint: Endpoint,
    pub(crate) address: SocketAddr,
    inbox: Inbox<Events>,
    pub(crate) health: Arc<Health>,
    stop: Arc<Notify>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

// C calls from any thread.
const _: () = {
    const fn shared<T: Send + Sync>() {}
    shared::<sudp_endpoint>();
};

impl sudp_endpoint {
    pub(crate) fn start(address: SocketAddr, config: &Config, udp: UdpConfig) -> io::Result<Self> {
        let health = Arc::new(Health::new(Arc::new(Signal::new()?)));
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
            inbox: Inbox::new(events, Arc::clone(&health)),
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
        self.inbox.signal().fd()
    }

    /// Without `deadline` it waits as long as it takes.
    pub(crate) fn next(&self, deadline: Option<Instant>) -> Answer<Event> {
        self.inbox.next(deadline)
    }
}

impl Drop for sudp_endpoint {
    fn drop(&mut self) {
        self.shutdown();
    }
}

//! Notices a panic in the thread of an endpoint.

use std::future::Future;
use std::io;
use std::sync::Arc;

use scorpio_udp::transport::{RecvBatch, Transmit, Transport};

use crate::endpoint::Health;

/// A transport that tells when a panic drops it. The driver owns it and drops it before anybody hears about the end, so
/// nobody takes a bug for an error of the socket.
pub(crate) struct Watched<T> {
    pub(crate) transport: T,
    pub(crate) health: Arc<Health>,
}

/// A test sends this to make the thread panic.
#[cfg(test)]
pub(crate) const PANIC: &[u8] = b"a panic for a test";

impl<T> Drop for Watched<T> {
    fn drop(&mut self) {
        if std::thread::panicking() {
            self.health.set_broken();
        }
    }
}

impl<T: Transport> Transport for Watched<T> {
    fn max_datagram_size(&self) -> usize {
        self.transport.max_datagram_size()
    }

    fn max_segments(&self) -> usize {
        self.transport.max_segments()
    }

    fn datagram_overhead(&self) -> usize {
        self.transport.datagram_overhead()
    }

    fn writable(&self) -> impl Future<Output = io::Result<()>> + Send {
        self.transport.writable()
    }

    fn flush(&self) -> impl Future<Output = io::Result<()>> + Send {
        self.transport.flush()
    }

    fn send(&self, transmit: Transmit<'_>) -> impl Future<Output = io::Result<()>> + Send {
        self.transport.send(transmit)
    }

    async fn recv(&self, batch: &mut RecvBatch) -> io::Result<()> {
        let result = self.transport.recv(batch).await;
        #[cfg(test)]
        assert!(batch.datagrams().all(|(_, datagram)| datagram != PANIC), "a panic for a test");
        result
    }
}

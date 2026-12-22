//! What the protocol needs from a network: datagrams that arrive whole or not at all.

use std::future::Future;
use std::io;
use std::net::SocketAddr;
use std::ops::Range;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use tokio::time::{sleep, Instant};

/// The most bytes one datagram given to a [`RecvBatch`] by a UDP socket can have.
pub(crate) const SLOT_SIZE: usize = 65_536;
/// How many datagrams of the largest size fit into a [`RecvBatch`].
pub(crate) const SLOTS: usize = 16;

/// Datagrams to one destination, handed to the transport in one call.
#[derive(Debug, Clone, Copy)]
pub struct Transmit<'a> {
    /// Where they go.
    pub destination: SocketAddr,
    /// The datagrams, one after another.
    pub contents: &'a [u8],
    /// The length of each datagram. Only the last one may be shorter. 0 means that `contents` is one datagram.
    pub segment_size: usize,
}

impl<'a> Transmit<'a> {
    /// A single datagram.
    pub fn single(destination: SocketAddr, datagram: &'a [u8]) -> Self {
        Self { destination, contents: datagram, segment_size: datagram.len() }
    }

    /// The datagrams, none when `contents` is empty.
    pub fn segments(&self) -> impl Iterator<Item = &'a [u8]> {
        let size = if self.segment_size == 0 { self.contents.len() } else { self.segment_size };
        self.contents.chunks(size.max(1))
    }
}

/// Room for the datagrams of one [`Transport::recv`]. Allocate it once and use it again.
pub struct RecvBatch {
    pub(crate) buffer: Box<[u8]>,
    pub(crate) entries: Vec<(SocketAddr, Range<usize>)>,
}

impl RecvBatch {
    /// An empty batch. It takes 1 MiB of address space, of which only the used part takes memory.
    pub fn new() -> Self {
        Self { buffer: vec![0; SLOT_SIZE * SLOTS].into_boxed_slice(), entries: Vec::new() }
    }

    /// Removes all datagrams.
    pub fn clear(&mut self) {
        self.entries.clear();
    }

    /// Adds a copy of a datagram. Returns false, and adds nothing, when there is no room for it.
    pub fn push(&mut self, from: SocketAddr, datagram: &[u8]) -> bool {
        let start = self.entries.last().map_or(0, |(_, range)| range.end);
        let Some(target) = self.buffer.get_mut(start..start + datagram.len()) else {
            return false;
        };
        target.copy_from_slice(datagram);
        self.entries.push((from, start..start + datagram.len()));
        true
    }

    /// The datagrams, in the order in which they arrived, each with its sender.
    pub fn datagrams(&self) -> impl Iterator<Item = (SocketAddr, &[u8])> {
        self.entries.iter().map(|(from, range)| (*from, &self.buffer[range.clone()]))
    }

    /// How many datagrams there are.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether there is none.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

impl Default for RecvBatch {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for RecvBatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list().entries(self.datagrams()).finish()
    }
}

/// A network that carries datagrams.
///
/// Every method takes `&self`, so one task can wait for datagrams while it sends. An error of any method is final:
/// losing a datagram, or a passing problem of the network, is not an error.
pub trait Transport: Send + Sync + 'static {
    /// The largest datagram this transport carries.
    fn max_datagram_size(&self) -> usize;

    /// How many datagrams one [`Transport::send`] can hand over in one system call. Longer ones are split.
    fn max_segments(&self) -> usize {
        1
    }

    /// Bytes the link adds to each datagram, for a sender that limits its rate.
    fn datagram_overhead(&self) -> usize {
        0
    }

    /// Waits until the link has room for another datagram, so that a sender can choose what to send as late as
    /// possible. Only one that is slower than the computer ever waits.
    fn writable(&self) -> impl Future<Output = io::Result<()>> + Send {
        std::future::ready(Ok(()))
    }

    /// Waits until what was sent has left this computer, at most a moment. Call it before dropping the transport,
    /// or the last datagrams may be thrown away.
    fn flush(&self) -> impl Future<Output = io::Result<()>> + Send {
        std::future::ready(Ok(()))
    }

    /// Sends datagrams. A slow link may drop them instead of waiting, see [`Transport::writable`]. When the future
    /// is dropped early, some of them may be sent and others not.
    fn send(&self, transmit: Transmit<'_>) -> impl Future<Output = io::Result<()>> + Send;

    /// Waits for datagrams and replaces the content of `batch` with them, at least one. Dropping the future early
    /// loses nothing.
    fn recv(&self, batch: &mut RecvBatch) -> impl Future<Output = io::Result<()>> + Send;
}

/// How long a socket may give nothing but errors.
const PATIENCE: Duration = Duration::from_secs(5);

/// The time between two attempts then.
const PAUSE: Duration = Duration::from_millis(10);

/// Tells a passing problem of a socket, such as too little memory for a moment, from one that stays. What the
/// system reports does not say which it is.
#[derive(Debug, Default)]
pub(crate) struct Patience {
    /// Since when there are only errors.
    since: Mutex<Option<Instant>>,
}

impl Patience {
    /// The socket works.
    pub(crate) fn restore(&self) {
        *self.since.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }

    /// The last thing was an error.
    #[cfg(test)]
    pub(crate) fn is_worried(&self) -> bool {
        self.since.lock().unwrap().is_some()
    }

    /// Gives the error back when there was nothing else for a while. Waits a moment otherwise, and then it is worth to
    /// try again. Dropping the future early does no harm.
    pub(crate) async fn endure(&self, error: io::Error) -> io::Result<()> {
        let since = *self.since.lock().unwrap_or_else(PoisonError::into_inner).get_or_insert_with(Instant::now);
        if since.elapsed() >= PATIENCE {
            return Err(error);
        }
        sleep(PAUSE).await;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn only_an_error_that_stays_is_final() {
        let patience = Patience::default();
        let start = Instant::now();
        while start.elapsed() < 3 * PATIENCE {
            patience.endure(io::ErrorKind::OutOfMemory.into()).await.unwrap();
            sleep(PATIENCE / 2).await;
            patience.restore();
        }
        let start = Instant::now();
        while patience.endure(io::ErrorKind::OutOfMemory.into()).await.is_ok() {}
        let time = start.elapsed();
        assert!((PATIENCE..PATIENCE + 2 * PAUSE).contains(&time), "{time:?}");
    }
}

//! A network inside the process, for tests: it loses, repeats, delays, reorders and damages datagrams.
//!
//! What happens to a datagram depends only on the seed, its two addresses and how many datagrams went that way
//! before it. So a run that failed can be repeated with its seed. Time is the one of tokio, and tests can pause it.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BinaryHeap};
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use tokio::sync::Notify;
use tokio::time::Instant;

use crate::transport::{RecvBatch, Transmit, Transport, SLOT_SIZE};

/// What a link does to datagrams.
#[derive(Debug, Clone, Copy, Default)]
pub struct Faults {
    /// The share of datagrams that is lost, 0 to 1.
    pub loss: f64,
    /// The share that arrives twice.
    pub duplicate: f64,
    /// How long every datagram takes.
    pub delay: Duration,
    /// Up to this much is added to the delay of each, so that they pass each other.
    pub jitter: Duration,
    /// The share that arrives damaged: up to 16 bytes cut off or appended, or one bit changed. No network should do it,
    /// but the driver of a network card did.
    pub damage: f64,
}

/// A datagram on its way. The order of the fields is the order of arrival.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Arrival {
    at: Instant,
    number: u64,
    from: SocketAddr,
    datagram: Vec<u8>,
}

#[derive(Debug, Default)]
struct Inbox {
    queue: Mutex<BinaryHeap<Reverse<Arrival>>>,
    changed: Notify,
}

#[derive(Debug, Default)]
struct Network {
    seed: u64,
    faults: Faults,
    link_faults: BTreeMap<(SocketAddr, SocketAddr), Faults>,
    // The state of the random numbers of each direction
    random: BTreeMap<(SocketAddr, SocketAddr), u64>,
    inboxes: BTreeMap<SocketAddr, Arc<Inbox>>,
    sent: u64,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// SplitMix64, so that a seed means the same run with every version of Rust.
fn next_random(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

/// A number from 0 to below 1.
fn next_share(state: &mut u64) -> f64 {
    (next_random(state) >> 11) as f64 / (1u64 << 53) as f64
}

fn link_seed(seed: u64, from: SocketAddr, to: SocketAddr) -> u64 {
    let mut state = seed;
    for address in [from, to] {
        let ip = match address.ip() {
            IpAddr::V4(ip) => u128::from(ip.to_bits()),
            IpAddr::V6(ip) => ip.to_bits(),
        };
        for part in [(ip >> 64) as u64, ip as u64, u64::from(address.port())] {
            state = next_random(&mut state) ^ part;
        }
    }
    state
}

impl Network {
    fn send(&mut self, from: SocketAddr, to: SocketAddr, datagram: &[u8]) {
        let faults = *self.link_faults.get(&(from, to)).unwrap_or(&self.faults);
        let seed = self.seed;
        let random = self.random.entry((from, to)).or_insert_with(|| link_seed(seed, from, to));
        // Always the same number of draws, so that changing the faults does not shift what follows. Damage has draws of
        // its own, which start from this state.
        let mut own = !*random;
        let [lost, twice, first, second] = [(); 4].map(|()| next_share(random));
        let Some(inbox) = self.inboxes.get(&to) else {
            return;
        };
        if lost < faults.loss {
            return;
        }
        let mut datagram = datagram.to_vec();
        if next_share(&mut own) < faults.damage {
            damage(&mut datagram, &mut own);
        }
        let copies = if twice < faults.duplicate { 2 } else { 1 };
        let now = Instant::now();
        for jitter in [first, second].into_iter().take(copies) {
            self.sent += 1;
            let at = now + faults.delay + faults.jitter.mul_f64(jitter);
            let arrival = Arrival { at, number: self.sent, from, datagram: datagram.clone() };
            lock(&inbox.queue).push(Reverse(arrival));
        }
        inbox.changed.notify_one();
    }
}

fn damage(datagram: &mut Vec<u8>, random: &mut u64) {
    let n = 1 + (next_random(random) % 16) as usize;
    match next_random(random) % 3 {
        0 => datagram.truncate(datagram.len().saturating_sub(n)),
        1 if !datagram.is_empty() => {
            let at = next_random(random) as usize % datagram.len();
            datagram[at] ^= 1 << (next_random(random) % 8);
        }
        _ => datagram.resize((datagram.len() + n).min(SLOT_SIZE), next_random(random) as u8),
    }
}

/// A network inside the process. Clones are the same network.
#[derive(Debug, Clone)]
pub struct MemoryNetwork {
    network: Arc<Mutex<Network>>,
}

impl MemoryNetwork {
    /// An empty network without faults.
    pub fn new(seed: u64) -> Self {
        Self { network: Arc::new(Mutex::new(Network { seed, ..Network::default() })) }
    }

    /// Sets the faults of all links, also of the ones set with [`MemoryNetwork::set_link_faults`]. Datagrams that are
    /// on their way are not changed.
    pub fn set_faults(&self, faults: Faults) {
        let mut network = lock(&self.network);
        network.faults = faults;
        network.link_faults.clear();
    }

    /// Sets the faults of one direction.
    pub fn set_link_faults(&self, from: SocketAddr, to: SocketAddr, faults: Faults) {
        lock(&self.network).link_faults.insert((from, to), faults);
    }

    /// An endpoint at `address`. It replaces one that is there already, like a program that was started again.
    pub fn endpoint(&self, address: SocketAddr) -> MemoryTransport {
        let inbox = Arc::new(Inbox::default());
        lock(&self.network).inboxes.insert(address, Arc::clone(&inbox));
        MemoryTransport { network: self.clone(), address, inbox, max_datagram_size: 1200 }
    }
}

/// One endpoint of a [`MemoryNetwork`].
#[derive(Debug)]
pub struct MemoryTransport {
    network: MemoryNetwork,
    address: SocketAddr,
    inbox: Arc<Inbox>,
    max_datagram_size: usize,
}

impl MemoryTransport {
    /// The largest datagram this endpoint sends, for example the 114 bytes of the radio. Larger ones are lost.
    /// 1200 at first.
    pub fn with_max_datagram_size(mut self, size: usize) -> Self {
        // What a `RecvBatch` cannot hold, no real network carries either
        self.max_datagram_size = size.min(SLOT_SIZE);
        self
    }
}

impl Drop for MemoryTransport {
    fn drop(&mut self) {
        let mut network = lock(&self.network.network);
        if network.inboxes.get(&self.address).is_some_and(|inbox| Arc::ptr_eq(inbox, &self.inbox)) {
            network.inboxes.remove(&self.address);
        }
    }
}

impl Transport for MemoryTransport {
    fn max_datagram_size(&self) -> usize {
        self.max_datagram_size
    }

    fn max_segments(&self) -> usize {
        // Like UDP, so that tests take the path of the sender that batches
        64
    }

    async fn send(&self, transmit: Transmit<'_>) -> io::Result<()> {
        let mut network = lock(&self.network.network);
        for datagram in transmit.segments() {
            if datagram.len() <= self.max_datagram_size {
                network.send(self.address, transmit.destination, datagram);
            }
        }
        Ok(())
    }

    async fn recv(&self, batch: &mut RecvBatch) -> io::Result<()> {
        loop {
            batch.clear();
            let next = {
                let mut queue = lock(&self.inbox.queue);
                let now = Instant::now();
                while let Some(Reverse(arrival)) = queue.peek() {
                    if arrival.at > now || !batch.push(arrival.from, &arrival.datagram) {
                        break;
                    }
                    queue.pop();
                }
                queue.peek().map(|Reverse(arrival)| arrival.at)
            };
            if !batch.is_empty() {
                return Ok(());
            }
            // A permit is kept when nobody waits yet, so no send is missed
            let changed = self.inbox.changed.notified();
            match next {
                Some(at) => tokio::select! {
                    () = changed => {}
                    () = tokio::time::sleep_until(at) => {}
                },
                None => changed.await,
            }
        }
    }
}

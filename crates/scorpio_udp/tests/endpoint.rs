//! The driver: real tasks and timers over the network inside the process, a real UDP socket and transports that fail.

use std::io;
use std::net::SocketAddr;
use std::num::NonZeroU64;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use scorpio_udp::endpoint::{
    start, Cause, Config, ConnectionId, End, Ended, Endpoint, Event, Events, Level, Params, Payload, Qos, Reason,
    SendError, StreamConfig, StreamEvent,
};
use scorpio_udp::memory::{Faults, MemoryNetwork, MemoryTransport};
use scorpio_udp::transport::{RecvBatch, Transmit, Transport};
use scorpio_udp::udp::{UdpConfig, UdpTransport};
use tokio::time::{sleep, timeout, Instant};

const MINUTE: Duration = Duration::from_secs(60);
const MS: Duration = Duration::from_millis(1);
const SECOND: Duration = Duration::from_secs(1);

fn addr(n: u16) -> SocketAddr {
    SocketAddr::from(([10, 0, 0, 1], n))
}

fn message(n: usize, size: usize) -> Vec<u8> {
    (0..size).map(|i| (i * 7 + n) as u8).collect()
}

struct Side {
    endpoint: Endpoint,
    events: Events,
    connection: ConnectionId,
}

impl Side {
    async fn next(&mut self) -> Event {
        timeout(MINUTE, self.events.next()).await.expect("an event comes").expect("the endpoint lives")
    }

    /// The next event has to be one of stream 1.
    async fn stream(&mut self) -> StreamEvent {
        match self.next().await {
            Event::Stream { connection, stream: 1, event } if connection == self.connection => event,
            e => panic!("{e:?}"),
        }
    }

    fn send(&self, message: Vec<u8>) -> Result<(), SendError> {
        self.endpoint.send(self.connection, 1, message).map_err(|e| e.0)
    }

    async fn recv(&mut self) -> Vec<u8> {
        loop {
            if let Some(m) = self.endpoint.recv(self.connection, 1) {
                return m;
            }
            assert_eq!(self.stream().await, StreamEvent::Readable);
        }
    }
}

async fn connect(a: (Endpoint, Events), b: (Endpoint, Events), to: SocketAddr) -> (Side, Side) {
    let mut a = Side { endpoint: a.0, events: a.1, connection: ConnectionId(0) };
    let mut b = Side { endpoint: b.0, events: b.1, connection: ConnectionId(0) };
    a.endpoint.connect(to);
    for (side, by_us) in [(&mut a, true), (&mut b, false)] {
        match side.next().await {
            Event::Connected { connection, awaited, .. } if awaited == by_us => side.connection = connection,
            e => panic!("{e:?}"),
        }
    }
    (a, b)
}

/// Two sides with stream 1 open.
async fn open(a: &mut Side, b: &mut Side, qos: Qos, config: &StreamConfig) {
    a.endpoint.open(a.connection, 1, qos, config).unwrap();
    assert_eq!(b.stream().await, StreamEvent::Asked { qos });
    b.endpoint.accept(b.connection, 1, config).unwrap();
    assert_eq!(a.stream().await, StreamEvent::Opened);
}

async fn pair(net: &MemoryNetwork, config: &Config) -> (Side, Side) {
    let a = start(net.endpoint(addr(1)), config).unwrap();
    let b = start(net.endpoint(addr(2)), config).unwrap();
    connect(a, b, addr(2)).await
}

#[tokio::test(start_paused = true)]
async fn messages_of_every_size_arrive_over_a_bad_network() {
    let net = MemoryNetwork::new(1);
    let (mut a, mut b) = pair(&net, &Config::default()).await;
    open(&mut a, &mut b, Qos::ReliableOrdered, &StreamConfig::default()).await;
    net.set_faults(Faults { loss: 0.2, duplicate: 0.1, delay: 5 * MS, jitter: 20 * MS, ..Faults::default() });
    let sizes = [0, 1, 1183, 1184, 2368, 5000, 200_000, 3];
    for (n, size) in sizes.into_iter().enumerate() {
        a.send(message(n, size)).unwrap();
        b.send(message(n + 1, size)).unwrap();
    }
    for (n, size) in sizes.into_iter().enumerate() {
        assert_eq!(b.recv().await, message(n, size));
        assert_eq!(a.recv().await, message(n + 1, size));
    }
}

#[tokio::test(start_paused = true)]
async fn full_is_followed_by_writable() {
    let net = MemoryNetwork::new(2);
    let (mut a, mut b) = pair(&net, &Config::default()).await;
    let config = StreamConfig { window: 8, buffer: 8, ..StreamConfig::default() };
    open(&mut a, &mut b, Qos::ReliableOrdered, &config).await;
    let mut sent = 0;
    while a.send(message(sent, 10)).is_ok() {
        sent += 1;
    }
    // Nobody reads, so the window closes and everything stands still.
    sleep(MINUTE).await;
    while a.send(message(sent, 10)).is_ok() {
        sent += 1;
    }
    assert!((8..=20).contains(&sent), "{sent}");
    while a.events.try_next().is_some() {}
    assert_eq!(a.send(message(sent, 10)), Err(SendError::Full));
    for n in 0..sent {
        assert_eq!(b.recv().await, message(n, 10));
    }
    assert_eq!(a.stream().await, StreamEvent::Writable);
    a.send(message(sent, 10)).unwrap();
    assert_eq!(b.recv().await, message(sent, 10));
}

#[tokio::test(start_paused = true)]
async fn writable_comes_once_when_the_smallest_refused_message_fits() {
    let net = MemoryNetwork::new(15);
    net.set_faults(Faults { delay: 50 * MS, ..Faults::default() });
    let (mut a, mut b) = pair(&net, &Config::default()).await;
    let config = StreamConfig { unsent: 1, ..StreamConfig::default() };
    open(&mut a, &mut b, Qos::ReliableOrdered, &config).await;
    let large = 3_000_000;
    let reader = tokio::spawn(async move {
        for n in 0..4 {
            assert_eq!(b.recv().await, message(n, large));
        }
        assert_eq!(b.recv().await, message(4, 1));
    });
    a.send(message(0, large)).unwrap();
    for n in 1..4 {
        assert_eq!(a.send(message(n, large)), Err(SendError::Full));
        // One event for one message, although thousands of fragments leave and are acknowledged meanwhile.
        assert_eq!(a.stream().await, StreamEvent::Writable);
        a.send(message(n, large)).unwrap();
    }
    // A small one fits as soon as the last fragment has left, and does not wait for the large one.
    assert_eq!(a.send(message(4, 1)), Err(SendError::Full));
    assert_eq!(a.send(message(4, large)), Err(SendError::Full));
    assert_eq!(a.stream().await, StreamEvent::Writable);
    a.send(message(4, 1)).unwrap();
    assert_eq!(a.send(message(5, large)), Err(SendError::Full));
    reader.await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn close_delivers_what_is_queued_and_release_frees() {
    let net = MemoryNetwork::new(3);
    let (mut a, mut b) = pair(&net, &Config::default()).await;
    open(&mut a, &mut b, Qos::ReliableOrdered, &StreamConfig::default()).await;
    for n in 0..50 {
        a.send(message(n, 3000)).unwrap();
    }
    a.endpoint.close(a.connection);
    assert_eq!(a.stream().await, StreamEvent::Ended { end: Ended::Stream(End::Closed), unconfirmed: 0 });
    assert_eq!(a.next().await, Event::Ended { connection: a.connection, cause: Cause::Closed });
    for n in 0..50 {
        assert_eq!(b.endpoint.recv(b.connection, 1).unwrap(), message(n, 3000));
    }
    a.endpoint.release(a.connection);
    b.endpoint.release(b.connection);
    sleep(MINUTE).await;
    assert_eq!((a.endpoint.connections(), b.endpoint.connections()), (0, 0));
}

#[tokio::test(start_paused = true)]
async fn dropping_everything_tells_the_peer() {
    let net = MemoryNetwork::new(4);
    let (a, mut b) = pair(&net, &Config::default()).await;
    let start = Instant::now();
    drop(a);
    assert!(matches!(b.next().await, Event::Ended { cause: Cause::ClosedByPeer(_), .. }));
    assert!(start.elapsed() < 100 * MS);
}

#[tokio::test(start_paused = true)]
async fn shutdown_ends_the_events_and_frees_the_address() {
    let net = MemoryNetwork::new(5);
    let (mut a, mut b) = pair(&net, &Config::default()).await;
    let other = a.endpoint.clone();
    tokio::join!(a.endpoint.shutdown(), other.shutdown());
    a.endpoint.shutdown().await;
    assert_eq!(a.next().await, Event::Ended { connection: a.connection, cause: Cause::Closed });
    assert_eq!(timeout(MS, a.events.next()).await, Ok(None));
    assert!(a.endpoint.error().is_none());
    a.endpoint.connect(addr(2));
    assert_eq!(a.next().await, Event::ConnectFailed { address: addr(2), reason: None });
    assert!(matches!(b.next().await, Event::Ended { cause: Cause::ClosedByPeer(_), .. }));
}

/// A transport that can fail or stop to take datagrams, and counts.
#[derive(Clone)]
struct Moody {
    inner: Arc<MemoryTransport>,
    broken: Arc<AtomicBool>,
    stuck: Arc<AtomicBool>,
    calls: Arc<AtomicU64>,
    flushed: Arc<AtomicBool>,
}

impl Moody {
    fn new(inner: MemoryTransport) -> Self {
        Moody {
            inner: Arc::new(inner),
            broken: Arc::default(),
            stuck: Arc::default(),
            calls: Arc::default(),
            flushed: Arc::default(),
        }
    }
}

impl Transport for Moody {
    fn max_datagram_size(&self) -> usize {
        self.inner.max_datagram_size()
    }

    fn max_segments(&self) -> usize {
        self.inner.max_segments()
    }

    async fn flush(&self) -> io::Result<()> {
        self.flushed.store(true, Ordering::Relaxed);
        Ok(())
    }

    async fn send(&self, transmit: Transmit<'_>) -> io::Result<()> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        if self.broken.load(Ordering::Relaxed) {
            return Err(io::Error::other("the port is gone"));
        }
        while self.stuck.load(Ordering::Relaxed) {
            sleep(MS).await;
        }
        self.inner.send(transmit).await
    }

    async fn recv(&self, batch: &mut RecvBatch) -> io::Result<()> {
        self.inner.recv(batch).await
    }
}

async fn moody_pair(net: &MemoryNetwork) -> (Moody, Side, Side) {
    let transport = Moody::new(net.endpoint(addr(1)));
    let a = start(transport.clone(), &Config::default()).unwrap();
    let b = start(net.endpoint(addr(2)), &Config::default()).unwrap();
    let (a, b) = connect(a, b, addr(2)).await;
    (transport, a, b)
}

#[tokio::test(start_paused = true)]
async fn an_error_of_the_transport_ends_everything() {
    let net = MemoryNetwork::new(6);
    let (transport, mut a, _b) = moody_pair(&net).await;
    transport.broken.store(true, Ordering::Relaxed);
    assert_eq!(a.next().await, Event::Ended { connection: a.connection, cause: Cause::SocketError });
    assert_eq!(timeout(MS, a.events.next()).await, Ok(None));
    assert_eq!(a.endpoint.error().unwrap().to_string(), "the port is gone");
}

#[tokio::test(start_paused = true)]
async fn a_link_that_takes_nothing_does_not_stop_the_rest() {
    let net = MemoryNetwork::new(7);
    let (transport, mut a, mut b) = moody_pair(&net).await;
    open(&mut a, &mut b, Qos::Unreliable, &StreamConfig::default()).await;
    sleep(MINUTE).await;
    transport.stuck.store(true, Ordering::Relaxed);
    a.send(message(0, 10)).unwrap();
    sleep(MS).await;
    // It still receives, and knows when the peer is gone.
    b.send(message(1, 10)).unwrap();
    assert_eq!(a.recv().await, message(1, 10));
    net.set_faults(Faults { loss: 1.0, ..Faults::default() });
    let start = Instant::now();
    assert!(matches!(a.stream().await, StreamEvent::Ended { .. }));
    assert_eq!(a.next().await, Event::Ended { connection: a.connection, cause: Cause::IdleTimeout });
    assert!(start.elapsed() < Duration::from_secs(6), "{:?}", start.elapsed());
    // And the end of the program does not wait for it.
    a.endpoint.connect(addr(3));
    timeout(Duration::from_secs(2), a.endpoint.shutdown()).await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn timers_run_while_a_link_takes_nothing_and_datagrams_keep_coming() {
    let net = MemoryNetwork::new(17);
    let (transport, mut a, _b) = moody_pair(&net).await;
    transport.stuck.store(true, Ordering::Relaxed);
    let start = Instant::now();
    a.endpoint.connect(addr(9));
    // More often than the pause between the timers.
    let stranger = net.endpoint(addr(7));
    tokio::spawn(async move {
        loop {
            stranger.send(Transmit::single(addr(1), &[1, 2, 3])).await.unwrap();
            sleep(3 * MS).await;
        }
    });
    while !matches!(a.next().await, Event::ConnectFailed { .. }) {}
    let time = start.elapsed();
    assert!((4900 * MS..5100 * MS).contains(&time), "{time:?}");
}

#[tokio::test(start_paused = true)]
async fn nobody_new_gets_in_while_the_endpoint_ends() {
    let net = MemoryNetwork::new(18);
    let (a, events) = start(Slow { inner: net.endpoint(addr(1)), in_send: true }, &Config::default()).unwrap();
    let mut others = Vec::new();
    for n in 2..42 {
        let mut other = start(net.endpoint(addr(n)), &Config::default()).unwrap();
        other.0.connect(addr(1));
        let event = timeout(MINUTE, other.1.next()).await.unwrap();
        assert!(matches!(event, Some(Event::Connected { .. })), "{event:?}");
        others.push(other);
    }
    // It has to tell 40 peers, which takes 160 ms.
    let end = tokio::spawn(async move { a.shutdown().await });
    sleep(20 * MS).await;
    let (late, mut late_events) = start(net.endpoint(addr(50)), &Config::default()).unwrap();
    late.connect(addr(1));
    let event = timeout(MINUTE, late_events.next()).await.unwrap();
    assert_eq!(event, Some(Event::ConnectFailed { address: addr(1), reason: Some(Reason::NotAccepting) }));
    end.await.unwrap();
    drop(events);
}

/// A program that connects again after each end must not get a connection that nobody ends.
#[tokio::test(start_paused = true)]
async fn a_connect_while_the_endpoint_ends_fails() {
    let net = MemoryNetwork::new(21);
    let (a, mut events) = start(Slow { inner: net.endpoint(addr(1)), in_send: true }, &Config::default()).unwrap();
    let mut others = Vec::new();
    for n in 2..42 {
        let mut other = start(net.endpoint(addr(n)), &Config::default()).unwrap();
        other.0.connect(addr(1));
        let event = timeout(MINUTE, other.1.next()).await.unwrap();
        assert!(matches!(event, Some(Event::Connected { .. })), "{event:?}");
        others.push(other);
    }
    let (_server, mut server_events) = start(net.endpoint(addr(50)), &Config::default()).unwrap();
    let ending = a.clone();
    let end = tokio::spawn(async move { ending.shutdown().await });
    sleep(20 * MS).await;
    a.connect(addr(50));
    let mut answer = None;
    while let Some(event) = timeout(MINUTE, events.next()).await.unwrap() {
        match event {
            Event::ConnectFailed { address, reason } => answer = Some((address, reason)),
            Event::Connected { address, .. } => assert_ne!(address, addr(50)),
            _ => {}
        }
    }
    assert_eq!(answer, Some((addr(50), None)));
    end.await.unwrap();
    assert!(timeout(MINUTE, server_events.next()).await.is_err(), "the other side hears nothing");
}

#[tokio::test(start_paused = true)]
async fn an_idle_connection_is_almost_silent() {
    let net = MemoryNetwork::new(8);
    let (transport, a, _b) = moody_pair(&net).await;
    let before = transport.calls.load(Ordering::Relaxed);
    sleep(MINUTE).await;
    let calls = transport.calls.load(Ordering::Relaxed) - before;
    // One PING or its answer each second.
    assert!((50..130).contains(&calls), "{calls}");
    assert!(!transport.flushed.load(Ordering::Relaxed));
    a.endpoint.shutdown().await;
    assert!(transport.flushed.load(Ordering::Relaxed));
}

#[tokio::test(start_paused = true)]
async fn the_size_of_a_datagram_fits_the_transport() {
    let net = MemoryNetwork::new(9);
    let a = start(net.endpoint(addr(1)).with_max_datagram_size(114), &Config::default()).unwrap();
    let b = start(net.endpoint(addr(2)), &Config::default()).unwrap();
    let (mut a, mut b) = connect(a, b, addr(2)).await;
    open(&mut a, &mut b, Qos::ReliableOrdered, &StreamConfig::default()).await;
    a.send(message(0, 5000)).unwrap();
    assert_eq!(b.recv().await, message(0, 5000));
    b.send(message(1, 5000)).unwrap();
    assert_eq!(a.recv().await, message(1, 5000));
}

#[test]
fn wrong_settings_and_no_runtime_are_errors() {
    let net = MemoryNetwork::new(10);
    let mut config = Config::default();
    assert!(start(net.endpoint(addr(1)), &config).is_err());
    config.params.idle_timeout_ms = 0;
    assert_eq!(start(net.endpoint(addr(1)), &config).unwrap_err().kind(), io::ErrorKind::InvalidInput);
}

fn udp() -> (UdpTransport, SocketAddr) {
    let udp = UdpTransport::bind(SocketAddr::from(([127, 0, 0, 1], 0)), UdpConfig::default()).unwrap();
    let address = udp.local_addr();
    (udp, address)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn large_messages_and_many_peers_over_udp() {
    let config = Config::default();
    let (server, address) = udp();
    let (server, mut events) = start(server, &config).unwrap();
    let shared: Payload = Arc::new(message(0, 3_000_000));
    let peers = 4;
    let mut clients = tokio::task::JoinSet::new();
    for _ in 0..peers {
        let shared = Arc::clone(&shared);
        clients.spawn(async move {
            let (endpoint, mut events) = start(udp().0, &config).unwrap();
            endpoint.connect(address);
            while let Some(event) = timeout(MINUTE, events.next()).await.unwrap() {
                match event {
                    Event::Connected { connection, .. } => {
                        endpoint.open(connection, 1, Qos::ReliableOrdered, &StreamConfig::default()).unwrap();
                    }
                    Event::Stream { connection, stream, event: StreamEvent::Readable } => {
                        assert!(endpoint.recv(connection, stream).unwrap() == *shared);
                        endpoint.close(connection);
                    }
                    Event::Ended { cause, .. } => {
                        assert_eq!(cause, Cause::Closed);
                        return;
                    }
                    _ => {}
                }
            }
            panic!("no end");
        });
    }
    let mut ended = 0;
    while ended < peers {
        match timeout(MINUTE, events.next()).await.unwrap().unwrap() {
            Event::Stream { connection, stream, event: StreamEvent::Asked { .. } } => {
                server.accept(connection, stream, &StreamConfig::default()).unwrap();
                server.send(connection, stream, Arc::clone(&shared)).unwrap();
            }
            Event::Ended { .. } => ended += 1,
            _ => {}
        }
    }
    clients.join_all().await;
}

/// Accepts every stream and reads everything.
fn swallow((endpoint, mut events): (Endpoint, Events)) {
    tokio::spawn(async move {
        while let Some(event) = events.next().await {
            if let Event::Stream { connection, stream, event } = event {
                match event {
                    StreamEvent::Asked { .. } => {
                        endpoint.accept(connection, stream, &StreamConfig::default()).unwrap();
                    }
                    StreamEvent::Readable => while endpoint.recv(connection, stream).is_some() {},
                    _ => {}
                }
            }
        }
    });
}

/// A link that takes some time for each datagram.
struct Slow {
    inner: MemoryTransport,
    /// `send` waits instead of `writable`.
    in_send: bool,
}

impl Transport for Slow {
    fn max_datagram_size(&self) -> usize {
        1200
    }

    async fn writable(&self) -> io::Result<()> {
        if !self.in_send {
            sleep(4 * MS).await;
        }
        Ok(())
    }

    async fn send(&self, transmit: Transmit<'_>) -> io::Result<()> {
        if self.in_send {
            sleep(4 * MS).await;
        }
        self.inner.send(transmit).await
    }

    async fn recv(&self, batch: &mut RecvBatch) -> io::Result<()> {
        self.inner.recv(batch).await
    }
}

#[tokio::test(start_paused = true)]
async fn timers_run_while_there_is_always_something_to_send() {
    for in_send in [false, true] {
        let net = MemoryNetwork::new(11);
        let (a, mut events) = start(Slow { inner: net.endpoint(addr(1)), in_send }, &Config::default()).unwrap();
        swallow(start(net.endpoint(addr(2)), &Config::default()).unwrap());
        a.connect(addr(2));
        let mut begin = None;
        let m: Payload = Arc::new(message(0, 100_000));
        loop {
            match timeout(MINUTE, events.next()).await.unwrap().unwrap() {
                Event::Connected { connection, .. } => {
                    a.open(connection, 1, Qos::ReliableOrdered, &StreamConfig::default()).unwrap();
                }
                Event::Stream { connection, event: StreamEvent::Opened | StreamEvent::Writable, .. } => {
                    while a.send(connection, 1, Arc::clone(&m)).is_ok() {}
                    if begin.is_none() {
                        begin = Some(Instant::now());
                        a.connect(addr(9));
                    }
                }
                Event::ConnectFailed { .. } => break,
                e => panic!("{e:?}"),
            }
        }
        let time = begin.unwrap().elapsed();
        assert!((4900 * MS..5100 * MS).contains(&time), "{time:?}");
    }
}

struct Panics(MemoryTransport);

impl Transport for Panics {
    fn max_datagram_size(&self) -> usize {
        1200
    }

    async fn send(&self, _: Transmit<'_>) -> io::Result<()> {
        panic!("a bug, this message belongs to the test");
    }

    async fn recv(&self, batch: &mut RecvBatch) -> io::Result<()> {
        self.0.recv(batch).await
    }
}

#[test]
fn a_dead_driver_is_noticed() {
    let net = MemoryNetwork::new(12);
    let runtime = || tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    // The runtime is gone before the driver could run at all, after it ran, and the driver panics.
    for case in 0..3 {
        let first = runtime();
        let (endpoint, mut events) = first.block_on(async {
            if case < 2 {
                start(net.endpoint(addr(1)), &Config::default()).unwrap()
            } else {
                start(Panics(net.endpoint(addr(1))), &Config::default()).unwrap()
            }
        });
        endpoint.connect(addr(2));
        if case > 0 {
            first.block_on(async { sleep(10 * MS).await });
        }
        drop(first);
        runtime().block_on(async {
            let failed = Event::ConnectFailed { address: addr(2), reason: None };
            assert_eq!(timeout(Duration::from_secs(5), events.next()).await.unwrap(), Some(failed));
            assert_eq!(timeout(Duration::from_secs(5), events.next()).await.unwrap(), None);
            timeout(Duration::from_secs(5), endpoint.shutdown()).await.unwrap();
        });
        assert!(endpoint.error().is_some());
    }
}

#[tokio::test(start_paused = true)]
async fn many_connections_one_after_another() {
    let net = MemoryNetwork::new(13);
    let config = Config { max_waiting_connections: 3, ..Config::default() };
    let (_server, mut events) = start(net.endpoint(addr(1)), &config).unwrap();
    let mut clients = Vec::new();
    for n in 2..12 {
        let mut client = start(net.endpoint(addr(n)), &config).unwrap();
        client.0.connect(addr(1));
        assert!(matches!(client.1.next().await, Some(Event::Connected { .. })), "client {n}");
        assert!(matches!(events.next().await, Some(Event::Connected { .. })));
        clients.push(client);
    }
}

/// Datagrams of different sizes to different peers in one go, and nothing is lost on the way out.
#[tokio::test(start_paused = true)]
async fn batches_lose_nothing() {
    let net = MemoryNetwork::new(14);
    let transport = Moody::new(net.endpoint(addr(1)));
    let (a, mut events) = start(transport.clone(), &Config::default()).unwrap();
    let mut peers = Vec::new();
    for n in 2..6 {
        let peer = start(net.endpoint(addr(n)), &Config::default()).unwrap();
        a.connect(addr(n));
        let Some(Event::Connected { connection, .. }) = events.next().await else { panic!() };
        // Without a repetition, so that every loss shows.
        a.open(connection, 1, Qos::Unreliable, &StreamConfig::default()).unwrap();
        peers.push((connection, peer));
    }
    let mut opened = 0;
    for (_, (endpoint, events)) in &mut peers {
        loop {
            match events.next().await.unwrap() {
                Event::Stream { connection, stream, event: StreamEvent::Asked { .. } } => {
                    endpoint.accept(connection, stream, &StreamConfig::default()).unwrap();
                    break;
                }
                e => assert!(matches!(e, Event::Connected { .. })),
            }
        }
    }
    while opened < 4 {
        opened += usize::from(matches!(events.next().await.unwrap(), Event::Stream { event: StreamEvent::Opened, .. }));
    }
    let sizes = [100, 5000, 1183, 20, 1184, 3000, 1];
    for (connection, _) in &peers {
        for size in sizes {
            a.send(*connection, 1, message(size, size)).unwrap();
        }
    }
    sleep(Duration::from_secs(1)).await;
    for (_, (endpoint, events)) in &mut peers {
        let connection = loop {
            if let Event::Stream { connection, event: StreamEvent::Readable, .. } = events.next().await.unwrap() {
                break connection;
            }
        };
        for size in sizes {
            assert_eq!(endpoint.recv(connection, 1).unwrap(), message(size, size));
        }
    }
}

/// The link adds 100 bytes to each datagram.
struct Heavy(MemoryTransport);

impl Transport for Heavy {
    fn max_datagram_size(&self) -> usize {
        100
    }

    fn datagram_overhead(&self) -> usize {
        100
    }

    async fn send(&self, transmit: Transmit<'_>) -> io::Result<()> {
        self.0.send(transmit).await
    }

    async fn recv(&self, batch: &mut RecvBatch) -> io::Result<()> {
        self.0.recv(batch).await
    }
}

#[tokio::test(start_paused = true)]
async fn max_rate_counts_what_the_transport_adds() {
    let net = MemoryNetwork::new(15);
    let config = Config { max_rate: std::num::NonZeroU64::new(20_000), ..Config::default() };
    let a = start(Heavy(net.endpoint(addr(1))), &config).unwrap();
    let b = start(net.endpoint(addr(2)), &Config::default()).unwrap();
    let (mut a, mut b) = connect(a, b, addr(2)).await;
    open(&mut a, &mut b, Qos::ReliableOrdered, &StreamConfig::default()).await;
    let begin = Instant::now();
    a.send(message(0, 42_000)).unwrap();
    assert_eq!(b.recv().await, message(0, 42_000));
    // 84 bytes of the message in each datagram, which costs 200: 100 kB.
    let time = begin.elapsed().as_secs_f64();
    assert!((4.7..5.8).contains(&time), "{time}");
}

#[tokio::test(start_paused = true)]
async fn every_way_to_end_something_reaches_both_sides() {
    let net = MemoryNetwork::new(19);
    let (mut a, mut b) = pair(&net, &Config::default()).await;
    let config = StreamConfig::default();
    let qos = Qos::ReliableOrdered;

    a.endpoint.open(a.connection, 1, qos, &config).unwrap();
    assert_eq!(b.stream().await, StreamEvent::Asked { qos });
    b.endpoint.refuse(b.connection, 1, Reason::Busy);
    let end = |end| StreamEvent::Ended { end: Ended::Stream(end), unconfirmed: 0 };
    assert_eq!(a.stream().await, end(End::Refused(Reason::Busy)));
    sleep(MINUTE).await;

    open(&mut a, &mut b, qos, &config).await;
    a.send(message(1, 10)).unwrap();
    a.endpoint.close_stream(a.connection, 1);
    while b.stream().await != StreamEvent::PeerCloses {}
    assert_eq!(b.recv().await, message(1, 10));
    b.endpoint.close_stream(b.connection, 1);
    assert_eq!(a.stream().await, end(End::Closed));
    while b.stream().await != end(End::Closed) {}
    sleep(MINUTE).await;

    open(&mut a, &mut b, qos, &config).await;
    a.endpoint.reset_stream(a.connection, 1);
    assert_eq!(a.stream().await, end(End::Reset));
    assert!(matches!(b.stream().await, StreamEvent::Ended { end: Ended::Stream(End::PeerReset(_)), .. }));

    assert_eq!((a.endpoint.connections(), b.endpoint.connections()), (1, 1));
    a.endpoint.abort(a.connection);
    assert_eq!(a.next().await, Event::Ended { connection: a.connection, cause: Cause::Closed });
    assert!(matches!(b.next().await, Event::Ended { cause: Cause::ClosedByPeer(_), .. }));
}

#[tokio::test(start_paused = true)]
async fn a_cancelled_connect_says_nothing() {
    let net = MemoryNetwork::new(20);
    let (a, mut events) = start(net.endpoint(addr(1)), &Config::default()).unwrap();
    a.connect(addr(9));
    sleep(SECOND).await;
    a.cancel(addr(9));
    assert!(timeout(MINUTE, events.next()).await.is_err());
}

#[tokio::test(start_paused = true)]
async fn nonsense_is_dropped_and_counted() {
    let net = MemoryNetwork::new(21);
    let (a, _events) = start(net.endpoint(addr(1)), &Config::default()).unwrap();
    assert_eq!(a.dropped(), 0);
    let stranger = net.endpoint(addr(7));
    for _ in 0..3 {
        stranger.send(Transmit::single(addr(1), &[1, 2, 3])).await.unwrap();
    }
    sleep(MS).await;
    assert_eq!(a.dropped(), 3);
}

#[tokio::test(start_paused = true)]
async fn level_and_rate_can_change_while_a_stream_lives() {
    let net = MemoryNetwork::new(22);
    let a = start(Slow { inner: net.endpoint(addr(1)), in_send: false }, &Config::default()).unwrap();
    let b = start(net.endpoint(addr(2)), &Config::default()).unwrap();
    let (mut a, mut b) = connect(a, b, addr(2)).await;
    let config = StreamConfig::default();
    open(&mut a, &mut b, Qos::ReliableOrdered, &config).await;
    a.endpoint.open(a.connection, 2, Qos::ReliableOrdered, &config).unwrap();
    while !matches!(b.next().await, Event::Stream { stream: 2, event: StreamEvent::Asked { .. }, .. }) {}
    b.endpoint.accept(b.connection, 2, &config).unwrap();
    while !matches!(a.next().await, Event::Stream { stream: 2, event: StreamEvent::Opened, .. }) {}

    // 100 kB before it take 350 ms, but a more urgent message does not wait for them.
    a.endpoint.set_level(a.connection, 2, Level::High);
    for n in 0..100 {
        a.send(message(n, 1000)).unwrap();
    }
    a.endpoint.send(a.connection, 2, message(7, 10)).unwrap();
    let begin = Instant::now();
    while b.endpoint.recv(b.connection, 2).is_none() {
        b.next().await;
    }
    assert!(begin.elapsed() < 100 * MS, "{:?}", begin.elapsed());
    for n in 0..100 {
        assert_eq!(b.recv().await, message(n, 1000));
    }

    a.endpoint.set_rate(a.connection, 1, NonZeroU64::new(10_000));
    let begin = Instant::now();
    for n in 0..41 {
        a.send(message(n, 1000)).unwrap();
    }
    for n in 0..41 {
        assert_eq!(b.recv().await, message(n, 1000));
    }
    let time = begin.elapsed().as_secs_f64();
    assert!((3.5..4.5).contains(&time), "{time}");
}

/// Notes how many datagrams and bytes each call hands over.
struct Counting {
    inner: MemoryTransport,
    calls: Arc<Mutex<Vec<(usize, usize)>>>,
    segments: usize,
    datagram: usize,
}

impl Transport for Counting {
    fn max_datagram_size(&self) -> usize {
        self.datagram
    }

    fn max_segments(&self) -> usize {
        self.segments
    }

    async fn send(&self, transmit: Transmit<'_>) -> io::Result<()> {
        let sizes: Vec<_> = transmit.segments().map(<[u8]>::len).collect();
        let (last, others) = sizes.split_last().unwrap();
        assert!(others.iter().all(|size| *size == transmit.segment_size) && *last <= transmit.segment_size);
        self.calls.lock().unwrap().push((sizes.len(), transmit.contents.len()));
        self.inner.send(transmit).await
    }

    async fn recv(&self, batch: &mut RecvBatch) -> io::Result<()> {
        self.inner.recv(batch).await
    }
}

/// One call for many datagrams is what makes large messages fast.
#[tokio::test(start_paused = true)]
async fn batches_are_as_large_as_the_transport_allows_and_not_larger() {
    // Limited by the number of datagrams, and by the bytes that one call takes.
    for (segments, datagram, full) in [(8, 1200, 8), (64, 1472, 44)] {
        let net = MemoryNetwork::new(23);
        let config = Config {
            params: Params { max_datagram: datagram as u16, ..Config::default().params },
            ..Config::default()
        };
        let calls = Arc::<Mutex<Vec<(usize, usize)>>>::default();
        let inner = net.endpoint(addr(1)).with_max_datagram_size(datagram);
        let a = start(Counting { inner, calls: Arc::clone(&calls), segments, datagram }, &config).unwrap();
        let b = start(net.endpoint(addr(2)).with_max_datagram_size(datagram), &config).unwrap();
        let (mut a, mut b) = connect(a, b, addr(2)).await;
        open(&mut a, &mut b, Qos::ReliableOrdered, &StreamConfig::default()).await;
        a.send(message(1, 4_000_000)).unwrap();
        assert_eq!(b.recv().await, message(1, 4_000_000));
        let calls = calls.lock().unwrap();
        assert!(calls.iter().all(|(count, bytes)| *count <= segments && *bytes <= 65_507));
        let packets: usize = calls.iter().map(|call| call.0).sum();
        let in_full = calls.iter().filter(|call| call.0 == full).count() * full;
        assert!(in_full * 10 > packets * 8, "{in_full} of {packets}");
    }
}

#[tokio::test(start_paused = true)]
async fn statistics_follow_the_connection() {
    let net = MemoryNetwork::new(40);
    net.set_faults(Faults { delay: 10 * MS, ..Faults::default() });
    let (mut a, mut b) = pair(&net, &Config::default()).await;
    open(&mut a, &mut b, Qos::ReliableOrdered, &StreamConfig::default()).await;
    a.send(message(0, 100_000)).unwrap();
    assert_eq!(b.recv().await, message(0, 100_000));
    sleep(SECOND).await;
    let (x, y) = (a.endpoint.statistics(a.connection).unwrap(), b.endpoint.statistics(b.connection).unwrap());
    assert!(x.sent_bytes > 100_000 && x.sent_bytes == y.received_bytes, "{x:?} {y:?}");
    assert_eq!((x.sent, x.lost, y.missing), (y.received, 0, 0));
    assert!((20_000..30_000).contains(&x.round_trip.unwrap()), "{x:?}");
    a.endpoint.release(a.connection);
    sleep(MINUTE).await;
    assert_eq!(a.endpoint.statistics(a.connection), None);
}

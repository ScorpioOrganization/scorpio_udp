//! Programs that connect, talk, leave and crash at random, while the network gets worse and better.
//!
//! `STRESS_SEEDS=500 cargo test --release -p scorpio_udp --test stress` runs more of them. A seed picks what the programs
//! and the network do, but the numbers of the connections are always new, so that a run repeats only roughly.

use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::io;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use scorpio_udp::endpoint::{Cause, Config, End, Ended, Qos, Reason, SendError, StreamConfig};
use scorpio_udp::memory::{Faults, MemoryNetwork};
use scorpio_udp::socket::{Connection, Socket, Stream};
use scorpio_udp::transport::{RecvBatch, Transmit, Transport};
use scorpio_udp::udp::{UdpConfig, UdpTransport};

use tokio::task::JoinSet;
use tokio::time::{sleep, timeout, Instant};

const MS: Duration = Duration::from_millis(1);
const SECOND: Duration = Duration::from_secs(1);
const CLOSED: Ended = Ended::Stream(End::Closed);
const MODES: [Qos; 5] =
    [Qos::Unreliable, Qos::LatestOnly, Qos::ReliableUnordered, Qos::ReliableOrdered, Qos::ReliableLatestOnly];

fn addr(n: u64) -> SocketAddr {
    SocketAddr::from(([10, 0, 0, 1], n as u16))
}

struct Dice(u64);

impl Dice {
    /// 0 to `n` - 1.
    fn roll(&mut self, n: u64) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        (z ^ (z >> 31)) % n
    }

    fn one_in(&mut self, n: u64) -> bool {
        self.roll(n) == 0
    }

    fn time(&mut self, most: Duration) -> Duration {
        Duration::from_micros(self.roll(most.as_micros() as u64 + 1))
    }

    fn split(&mut self) -> Dice {
        Dice(self.roll(u64::MAX))
    }
}

/// A transport with a plug. Once it is pulled nothing leaves any more, as when a program is killed.
struct Plug<T> {
    inner: T,
    pulled: Arc<AtomicBool>,
    /// Loses one of this many datagrams, 0 for none.
    loss: u64,
    dice: Mutex<Dice>,
}

impl<T> Plug<T> {
    fn new(inner: T, loss: u64) -> Self {
        Plug { inner, pulled: Arc::default(), loss, dice: Mutex::new(Dice(1)) }
    }
}

impl<T: Transport> Transport for Plug<T> {
    fn max_datagram_size(&self) -> usize {
        self.inner.max_datagram_size()
    }

    async fn send(&self, transmit: Transmit<'_>) -> io::Result<()> {
        if self.pulled.load(Ordering::Relaxed) || self.loss != 0 && self.dice.lock().unwrap().one_in(self.loss) {
            return Ok(());
        }
        self.inner.send(transmit).await
    }

    async fn recv(&self, batch: &mut RecvBatch) -> io::Result<()> {
        self.inner.recv(batch).await
    }
}

/// What happened to the messages that one side sent on one stream.
#[derive(Default)]
struct Flow {
    /// The number and the mode of the stream.
    kind: Option<(u16, Qos)>,
    /// The name of the flow in the other direction.
    reader: Option<u64>,
    sent: Vec<u32>,
    /// The last of them waits in `send`. If that is dropped, nothing is sent.
    waits: bool,
    /// The sender called `reset`, and the receiver was told so.
    reset: (bool, bool),
    /// The sender was told that everything arrived.
    confirmed: bool,
    got: Vec<u32>,
    /// The receiver read up to the end.
    read_to_the_end: bool,
    /// It was told that both sides had finished.
    finished: bool,
}

/// Knows what everybody did.
#[derive(Default)]
struct Judge {
    flows: Mutex<HashMap<u64, Flow>>,
    names: AtomicU64,
    /// Nobody gives up an `open`. If one does and the peer accepts meanwhile, the answer of the peer looks like a new
    /// request, and the stream that comes of it is reset.
    patient: bool,
    /// Nobody crashes, resets a stream or stops to read, so that what was confirmed must have been read.
    calm: bool,
    seen: Mutex<BTreeMap<String, u32>>,
}

impl Judge {
    fn note(&self, what: impl Into<String>) {
        *self.seen.lock().unwrap().entry(what.into()).or_default() += 1;
    }

    fn flow<R>(&self, name: u64, f: impl FnOnce(&mut Flow) -> R) -> R {
        f(self.flows.lock().unwrap().entry(name).or_default())
    }

    /// Checks one message that came to the stream whose own flow is `reader`. Returns the name of its flow.
    fn message(&self, m: &[u8], reader: u64, expected: Option<u64>) -> u64 {
        let name = u64::from_ne_bytes(m[..8].try_into().unwrap());
        let n = u32::from_ne_bytes(m[8..12].try_into().unwrap());
        assert_eq!(m, message(name, n, m.len()), "a message is damaged");
        assert_eq!(name, expected.unwrap_or(name), "a message of another stream");
        let kind = self.flow(reader, |flow| flow.kind);
        self.flow(name, |flow| {
            assert_eq!(flow.kind, kind, "a message of another stream");
            assert_eq!(*flow.reader.get_or_insert(reader), reader, "two streams get the same messages");
            match flow.kind.unwrap().1 {
                Qos::Unreliable | Qos::ReliableUnordered => assert!(!flow.got.contains(&n), "{n} came twice"),
                Qos::LatestOnly | Qos::ReliableLatestOnly => assert!(flow.got.last().is_none_or(|last| *last < n)),
                Qos::ReliableOrdered => assert_eq!(flow.sent.get(flow.got.len()), Some(&n), "a gap or a wrong order"),
            }
            flow.got.push(n);
        });
        name
    }

    fn verdict(&self) {
        for flow in self.flows.lock().unwrap().values_mut() {
            let (_, qos) = flow.kind.unwrap();
            if flow.waits {
                flow.sent.pop();
            }
            // Dropping a stream is no reset.
            assert!(!self.patient || flow.reset != (false, true), "a reset that nobody asked for");
            assert!(flow.got.iter().all(|n| flow.sent.contains(n)));
            let reliable = !matches!(qos, Qos::Unreliable | Qos::LatestOnly);
            if self.calm && reliable && flow.confirmed && !flow.sent.is_empty() {
                assert!(flow.read_to_the_end, "confirmed, but nobody got it");
                self.note("confirmed and read");
            }
            if !flow.read_to_the_end || !(flow.finished || flow.confirmed) {
                continue;
            }
            self.note(format!("complete {qos:?}"));
            match qos {
                Qos::ReliableOrdered => assert_eq!(flow.got, flow.sent),
                Qos::ReliableUnordered => {
                    flow.got.sort_unstable();
                    assert_eq!(flow.got, flow.sent);
                }
                Qos::ReliableLatestOnly => assert_eq!(flow.got.last(), flow.sent.last()),
                Qos::Unreliable | Qos::LatestOnly => {}
            }
        }
    }
}

fn message(name: u64, n: u32, size: usize) -> Vec<u8> {
    let mut m = Vec::with_capacity(size.max(12));
    m.extend_from_slice(&name.to_ne_bytes());
    m.extend_from_slice(&n.to_ne_bytes());
    m.extend((12..size).map(|i| (i as u64 ^ name ^ u64::from(n)) as u8));
    m
}

/// The tasks of a program. They start more of them.
#[derive(Clone, Default)]
struct Crew(Arc<Mutex<JoinSet<()>>>);

impl Crew {
    fn add(&self, task: impl Future<Output = ()> + Send + 'static) {
        self.0.lock().unwrap().spawn(task);
    }

    /// Waits until all have ended by themselves.
    async fn finish(&self) {
        loop {
            // The lock is not held while waiting, because the tasks need it.
            let mut tasks = std::mem::take(&mut *self.0.lock().unwrap());
            if tasks.is_empty() {
                return;
            }
            while let Some(r) = tasks.join_next().await {
                r.unwrap();
            }
        }
    }

    async fn kill(&self) {
        loop {
            let mut tasks = std::mem::take(&mut *self.0.lock().unwrap());
            if tasks.is_empty() {
                return;
            }
            tasks.abort_all();
            while let Some(r) = tasks.join_next().await {
                assert!(r.is_ok() || r.unwrap_err().is_cancelled(), "a task panicked");
            }
        }
    }
}

fn random_stream(dice: &mut Dice) -> StreamConfig {
    StreamConfig {
        window: 1 + dice.roll(40) as u16,
        depth: 1 + dice.roll(10) as u16,
        buffer: 1 + dice.roll(40) as u32,
        unsent: if dice.one_in(2) { u32::MAX } else { 1 + dice.roll(10) as u32 },
        ..StreamConfig::default()
    }
}

/// Sends and receives on a stream until it ends in one way or another.
async fn talk(judge: Arc<Judge>, stream: Stream, qos: Qos, mut dice: Dice) {
    let name = judge.names.fetch_add(1, Ordering::Relaxed);
    judge.flow(name, |flow| flow.kind = Some((stream.number(), qos)));
    let (mut a, mut b) = (dice.split(), dice.split());
    let patient = judge.calm || !dice.one_in(6);
    let send = async {
        for n in 0..a.roll(60) as u32 {
            // It must be there before it can arrive.
            judge.flow(name, |flow| {
                flow.sent.push(n);
                flow.waits = true;
            });
            let size = if a.one_in(4) { a.roll(30_000) } else { a.roll(300) };
            let r = stream.send(message(name, n, size as usize)).await;
            judge.flow(name, |flow| {
                flow.waits = false;
                if r.is_err() {
                    flow.sent.pop();
                }
            });
            if matches!(r, Err((SendError::Closed, _))) {
                break;
            }
            if a.one_in(3) {
                sleep(a.time(200 * MS)).await;
            }
        }
        if !judge.calm && a.one_in(10) {
            judge.flow(name, |flow| flow.reset.0 = true);
            stream.reset();
        }
        let end = stream.close().await;
        judge.note(match end {
            Ended::Stream(end) => format!("{end:?}"),
            Ended::Connection(cause) => format!("connection {cause:?}"),
        });
        assert!(!matches!(end, Ended::Stream(End::ProtocolError) | Ended::Connection(Cause::ProtocolError)));
        assert!(!matches!(end, Ended::Connection(Cause::ClosedByPeer(Reason::ProtocolError))));
        let (_, left) = stream.closed().await;
        judge.flow(name, |flow| flow.confirmed = end == CLOSED && left == 0);
    };
    let receive = async {
        let mut from = None;
        while let Some(m) = stream.recv().await {
            from = Some(judge.message(&m, name, from));
            if b.one_in(5) {
                sleep(b.time(100 * MS)).await;
            }
        }
        let end = stream.closed().await.0;
        if let Some(from) = from {
            judge.flow(from, |flow| {
                flow.read_to_the_end = true;
                flow.finished = end == CLOSED;
                flow.reset.1 = end == Ended::Stream(End::PeerReset(Reason::Reset));
            });
        }
    };
    if patient {
        tokio::join!(send, receive);
    } else {
        // Leaves in the middle.
        let _ = timeout(dice.time(3 * SECOND), async { tokio::join!(send, receive) }).await;
        judge.note("left early");
    }
}

/// Both sides of a connection open and accept streams. Ends with the connection.
async fn use_connection(judge: Arc<Judge>, crew: Crew, connection: Connection, mut dice: Dice, side: u16) {
    let mut a = dice.split();
    let open = async {
        for n in 0..dice.roll(8) as u16 {
            sleep(dice.time(SECOND)).await;
            let qos = MODES[dice.roll(5) as usize];
            // Even numbers are for one side and odd ones for the other, and sometimes both use the same.
            let number = if dice.one_in(8) { 1000 } else { n * 2 + side };
            let wait = if !judge.patient && dice.one_in(6) { dice.time(100 * MS) } else { 1000 * SECOND };
            match timeout(wait, connection.open(number, qos, &random_stream(&mut dice))).await {
                Ok(Ok(stream)) => crew.add(talk(Arc::clone(&judge), stream, qos, dice.split())),
                Ok(Err(_)) => judge.note("not opened"),
                Err(_) => judge.note("open given up"),
            }
        }
        match dice.roll(4) {
            0 => drop(connection.close().await),
            1 => connection.abort(),
            _ => {}
        }
    };
    let accept = async {
        loop {
            let request = match timeout(20 * SECOND, connection.accept()).await {
                Ok(Some(request)) => request,
                Ok(None) => return,
                Err(_) => {
                    let ended = timeout(Duration::ZERO, connection.closed()).await.is_ok();
                    assert!(!ended || timeout(Duration::ZERO, connection.accept()).await.is_ok(), "accept hangs");
                    return;
                }
            };
            let qos = request.qos();
            match a.roll(12) {
                0 => request.refuse(Reason::Refused),
                1 => drop(request),
                _ => {
                    sleep(a.time(20 * MS)).await;
                    match request.accept(&random_stream(&mut a)) {
                        Ok(stream) => crew.add(talk(Arc::clone(&judge), stream, qos, a.split())),
                        Err(_) => judge.note("accepted too late"),
                    }
                }
            }
        }
    };
    tokio::join!(open, accept);
}

/// One program that is started again and again at the same address.
async fn program(judge: Arc<Judge>, net: MemoryNetwork, me: u64, all: u64, mut dice: Dice) {
    for _ in 0..4 {
        let transport = Plug::new(net.endpoint(addr(me)), 0);
        let plug = Arc::clone(&transport.pulled);
        let mut config = Config::default();
        config.params.idle_timeout_ms = 1000 + dice.roll(4000) as u32;
        let socket = Socket::start(transport, &config).unwrap();
        let crew = Crew::default();
        crew.add({
            let (judge, crew, socket, mut dice) = (Arc::clone(&judge), crew.clone(), socket.clone(), dice.split());
            async move {
                while let Some(connection) = socket.accept().await {
                    crew.add(use_connection(Arc::clone(&judge), crew.clone(), connection, dice.split(), 0));
                }
            }
        });
        let ends = Instant::now() + 3 * SECOND + dice.time(15 * SECOND);
        for _ in 0..2 {
            let (judge, crew2, socket, mut dice) = (Arc::clone(&judge), crew.clone(), socket.clone(), dice.split());
            crew.add(async move {
                while Instant::now() < ends {
                    let peer = 1 + (me + dice.roll(all - 1)) % all;
                    let wait = if dice.one_in(4) { dice.time(200 * MS) } else { 1000 * SECOND };
                    match timeout(wait, socket.connect(addr(peer))).await {
                        Ok(Ok(connection)) => {
                            use_connection(Arc::clone(&judge), crew2.clone(), connection, dice.split(), 1).await;
                        }
                        Ok(Err(_)) => judge.note("not connected"),
                        Err(_) => judge.note("connect given up"),
                    }
                    sleep(dice.time(2 * SECOND)).await;
                }
            });
        }
        sleep(ends - Instant::now()).await;
        match dice.roll(3) {
            0 if !judge.calm => {
                judge.note("crash");
                plug.store(true, Ordering::Relaxed);
                crew.kill().await;
            }
            1 => {
                judge.note("shutdown");
                timeout(2 * SECOND, socket.shutdown()).await.expect("shutdown hangs");
            }
            _ => {
                judge.note("close");
                timeout(120 * SECOND, socket.close()).await.expect("close hangs");
            }
        }
        timeout(120 * SECOND, crew.finish()).await.expect("a call hangs after the end of the socket");
        assert!(socket.error().is_none());
        drop(socket);
        sleep(MS).await;
        assert_eq!(Arc::strong_count(&plug), 1, "the transport is still there");
        sleep(dice.time(3 * SECOND)).await;
    }
}

async fn weather(net: MemoryNetwork, all: u64, mut dice: Dice) {
    loop {
        let good = Faults { delay: dice.time(20 * MS), ..Faults::default() };
        let bad = Faults {
            loss: dice.roll(30) as f64 / 100.0,
            duplicate: dice.roll(20) as f64 / 100.0,
            delay: dice.time(100 * MS),
            jitter: dice.time(50 * MS),
            ..Faults::default()
        };
        net.set_faults(if dice.one_in(2) { bad } else { good });
        let cut = Faults { loss: 1.0, ..Faults::default() };
        match dice.roll(6) {
            0 => net.set_faults(cut),
            1 => net.set_link_faults(addr(1 + dice.roll(all)), addr(1 + dice.roll(all)), cut),
            _ => {}
        }
        sleep(dice.time(6 * SECOND)).await;
    }
}

fn run(seed: u64) -> Arc<Judge> {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().start_paused(true).build().unwrap();
    let judge = Arc::new(Judge { patient: seed.is_multiple_of(2), calm: seed.is_multiple_of(4), ..Judge::default() });
    runtime.block_on(async {
        let mut dice = Dice(seed);
        let net = MemoryNetwork::new(seed);
        let all = 2 + dice.roll(3);
        let sky = tokio::spawn(weather(net.clone(), all, dice.split()));
        let mut programs = JoinSet::new();
        for me in 1..=all {
            programs.spawn(program(Arc::clone(&judge), net.clone(), me, all, dice.split()));
        }
        while let Some(r) = programs.join_next().await {
            r.unwrap();
        }
        sky.abort();
    });
    judge.verdict();
    judge
}

#[test]
fn random_programs_on_a_random_network() {
    let seeds = std::env::var("STRESS_SEEDS").map_or(12, |s| s.parse().unwrap());
    let first = std::env::var("STRESS_FIRST").map_or(0, |s| s.parse().unwrap());
    let next = AtomicU64::new(first);
    let seen = Mutex::new(BTreeMap::<String, u32>::new());
    std::thread::scope(|threads| {
        for _ in 0..4 {
            threads.spawn(|| loop {
                let seed = next.fetch_add(1, Ordering::Relaxed);
                if seed >= first + seeds {
                    return;
                }
                let judge = std::panic::catch_unwind(|| run(seed)).unwrap_or_else(|_| panic!("seed {seed}"));
                for (what, n) in &*judge.seen.lock().unwrap() {
                    *seen.lock().unwrap().entry(what.clone()).or_default() += n;
                }
            });
        }
    });
    let seen = seen.into_inner().unwrap();
    println!("{seen:#?}");
    // The runs are only worth something if all of this happens.
    for what in [
        "confirmed and read",
        "crash",
        "shutdown",
        "close",
        "Closed",
        "Reset",
        "connection IdleTimeout",
        "connection PeerRestarted",
    ] {
        assert!(seen.contains_key(what), "never: {what}");
    }
    for qos in MODES {
        assert!(seen.contains_key(&format!("complete {qos:?}")), "never complete: {qos:?}");
    }
}

/// Real sockets and threads. The server is killed twice and comes back at the same address.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_server_that_crashes_and_returns_over_udp() {
    let judge = Arc::new(Judge::default());
    let mut config = Config::default();
    config.params.idle_timeout_ms = 1000;
    let bind = |port| UdpTransport::bind(SocketAddr::from(([127, 0, 0, 1], port)), UdpConfig::default()).unwrap();
    let mut transport = bind(0);
    let address = transport.local_addr();
    let client = Socket::start(Plug::new(bind(0), 30), &config).unwrap();
    let clients = Crew::default();
    let stop = Arc::new(AtomicBool::new(false));
    clients.add({
        let (judge, clients, client, stop) = (Arc::clone(&judge), clients.clone(), client.clone(), Arc::clone(&stop));
        async move {
            let mut dice = Dice(5);
            while !stop.load(Ordering::Relaxed) {
                let Ok(connection) = client.connect(address).await else { continue };
                judge.note("connected");
                for number in 0..100 {
                    let qos = MODES[usize::from(number % 5)];
                    if let Ok(stream) = connection.open(number, qos, &random_stream(&mut dice)).await {
                        clients.add(talk(Arc::clone(&judge), stream, qos, dice.split()));
                    }
                }
                judge.note(format!("lost by {:?}", connection.closed().await));
            }
        }
    });
    for life in 0..3 {
        let plugged = Plug::new(transport, 30);
        let plug = Arc::clone(&plugged.pulled);
        let server = Socket::start(plugged, &config).unwrap();
        let crew = Crew::default();
        crew.add({
            let (judge, crew, server) = (Arc::clone(&judge), crew.clone(), server.clone());
            async move {
                let mut dice = Dice(life);
                while let Some(connection) = server.accept().await {
                    let (judge, crew2, mut dice) = (Arc::clone(&judge), crew.clone(), dice.split());
                    crew.add(async move {
                        while let Some(request) = connection.accept().await {
                            let qos = request.qos();
                            if let Ok(stream) = request.accept(&random_stream(&mut dice)) {
                                crew2.add(talk(Arc::clone(&judge), stream, qos, dice.split()));
                            }
                        }
                    });
                }
            }
        });
        sleep(1500 * MS).await;
        if life == 2 {
            stop.store(true, Ordering::Relaxed);
            timeout(20 * SECOND, server.close()).await.expect("close hangs");
            timeout(20 * SECOND, crew.finish()).await.expect("a call of the server hangs");
            break;
        }
        plug.store(true, Ordering::Relaxed);
        crew.kill().await;
        timeout(20 * SECOND, server.shutdown()).await.expect("shutdown hangs");
        // The port is free as soon as the shutdown is over.
        transport = bind(address.port());
    }
    client.close().await;
    timeout(20 * SECOND, clients.finish()).await.expect("a call of the client hangs");
    judge.verdict();
    let seen = judge.seen.lock().unwrap();
    println!("{seen:#?}");
    assert!(seen["connected"] >= 3);
    assert!(seen["complete ReliableOrdered"] > 10);
}

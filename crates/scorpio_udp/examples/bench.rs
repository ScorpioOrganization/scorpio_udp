//! CPU, throughput and latency of the crate over loopback.
//!
//! It has the scenarios, the measurements and the JSON fields of the benchmark for the C++ version, so that both can be
//! compared. Two processes talk to each other, the parent sends and the child receives. The task of the crate runs on a
//! thread named "sudp", the program on a thread named "app", and only the first one counts.
//!
//! usage: bench SCENARIO [SECONDS]      bench list

use std::collections::BTreeMap;
use std::io::{self, BufRead, BufReader, Write};
use std::net::SocketAddr;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use scorpio_udp::endpoint::{
    start, Config, ConnectionId, Endpoint, Event, Events, Qos, SendError, StreamConfig, StreamEvent,
};
use scorpio_udp::transport::{RecvBatch, Transmit, Transport};
use scorpio_udp::udp::{UdpConfig, UdpTransport};

struct Scenario {
    name: &'static str,
    streams: u16,
    bytes: usize,
    /// Messages per second over all streams, 0 for none, negative for as many as the crate takes.
    rate: f64,
    reliable: bool,
    /// The share of datagrams that is lost in both directions.
    loss: f64,
}

const fn scenario(name: &'static str, streams: u16, bytes: usize, rate: f64, reliable: bool, loss: f64) -> Scenario {
    Scenario { name, streams, bytes, rate, reliable, loss }
}

const SCENARIOS: [Scenario; 14] = [
    scenario("idle_1_stream", 1, 0, 0.0, true, 0.0),
    scenario("idle_349_streams", 349, 0, 0.0, true, 0.0),
    scenario("small_100", 1, 64, 100.0, true, 0.0),
    scenario("small_1000", 1, 64, 1000.0, true, 0.0),
    scenario("small_10000", 1, 64, 10000.0, true, 0.0),
    scenario("small_10000_best_effort", 1, 64, 10000.0, false, 0.0),
    scenario("small_5000_349_streams", 349, 64, 5000.0, true, 0.0),
    scenario("large_100kB_20", 1, 100_000, 20.0, true, 0.0),
    scenario("large_1MB_10", 1, 1_000_000, 10.0, true, 0.0),
    scenario("small_1000_loss_1pct", 1, 64, 1000.0, true, 0.01),
    scenario("small_10000_loss_1pct", 1, 64, 10000.0, true, 0.01),
    scenario("large_100kB_20_loss_1pct", 1, 100_000, 20.0, true, 0.01),
    scenario("small_max", 1, 64, -1.0, true, 0.0),
    scenario("large_100kB_max", 1, 100_000, -1.0, true, 0.0),
];

/// Counts datagrams and loses a repeatable share of them.
struct Counting {
    udp: UdpTransport,
    loss: f64,
    random: AtomicU64,
    sent: Arc<AtomicU64>,
}

impl Counting {
    fn is_lost(&self) -> bool {
        let x = self.random.fetch_add(0x9e37_79b9_7f4a_7c15, Ordering::Relaxed);
        let x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        let x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        ((x ^ (x >> 31)) >> 11) as f64 / (1u64 << 53) as f64 <= self.loss
    }
}

impl Transport for Counting {
    fn max_datagram_size(&self) -> usize {
        self.udp.max_datagram_size()
    }

    fn max_segments(&self) -> usize {
        self.udp.max_segments()
    }

    async fn send(&self, transmit: Transmit<'_>) -> io::Result<()> {
        self.sent.fetch_add(transmit.segments().count() as u64, Ordering::Relaxed);
        if self.loss == 0.0 {
            return self.udp.send(transmit).await;
        }
        for datagram in transmit.segments() {
            if !self.is_lost() {
                self.udp.send(Transmit::single(transmit.destination, datagram)).await?;
            }
        }
        Ok(())
    }

    async fn recv(&self, batch: &mut RecvBatch) -> io::Result<()> {
        self.udp.recv(batch).await
    }
}

fn now_ns() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos() as u64
}

/// The endpoint on a thread of its own, its address and the count of datagrams.
fn endpoint(s: &Scenario, seed: u64) -> (Endpoint, Events, SocketAddr, Arc<AtomicU64>) {
    let sent = Arc::new(AtomicU64::new(0));
    let (tell, told) = mpsc::channel();
    let (counter, loss) = (Arc::clone(&sent), s.loss);
    let thread = std::thread::Builder::new().name("sudp".into());
    thread
        .spawn(move || {
            tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
                let udp = UdpTransport::bind(SocketAddr::from(([127, 0, 0, 1], 0)), UdpConfig::default()).unwrap();
                let address = udp.local_addr();
                let transport = Counting { udp, loss, random: AtomicU64::new(seed), sent: counter };
                let (endpoint, events) = start(transport, &Config::default()).unwrap();
                tell.send((endpoint, events, address)).unwrap();
                std::future::pending::<()>().await;
            });
        })
        .unwrap();
    let (endpoint, events, address) = told.recv().unwrap();
    (endpoint, events, address, sent)
}

/// Runs on the thread that is named "app".
fn app(f: impl FnOnce(&tokio::runtime::Runtime) + Send + 'static) {
    let thread = std::thread::Builder::new().name("app".into());
    thread.spawn(|| f(&tokio::runtime::Builder::new_current_thread().build().unwrap())).unwrap().join().unwrap();
}

/// The child: prints its address, "ready" when all streams are there, and after the line "stop" what it got.
fn receive(s: &'static Scenario) {
    app(|runtime| {
        let (endpoint, mut events, address, _) = endpoint(s, 2);
        println!("{address}");
        let (tell, mut told) = tokio::sync::mpsc::unbounded_channel();
        let input = std::thread::Builder::new().name("input".into());
        input
            .spawn(move || {
                for line in io::stdin().lines() {
                    if tell.send((line.unwrap(), now_ns())).is_err() {
                        return;
                    }
                }
                std::process::exit(0);
            })
            .unwrap();
        let mut streams = 0;
        let mut received: Vec<(u64, u64)> = Vec::new();
        let mut from = 0;
        runtime.block_on(async {
            loop {
                let event = tokio::select! {
                    event = events.next() => event.expect("the endpoint lives"),
                    line = told.recv() => {
                        let (line, at) = line.expect("the parent lives");
                        if line == "start" {
                            from = at;
                            received.clear();
                        } else {
                            println!("{}", summary(&received, from, at));
                        }
                        continue;
                    }
                };
                let Event::Stream { connection, stream, event } = event else { continue };
                match event {
                    StreamEvent::Asked { .. } => {
                        endpoint.accept(connection, stream, &StreamConfig::default()).unwrap();
                        streams += 1;
                        if streams == s.streams {
                            println!("ready");
                        }
                    }
                    StreamEvent::Readable => {
                        while let Some(m) = endpoint.recv(connection, stream) {
                            received.push((u64::from_ne_bytes(m[..8].try_into().unwrap()), now_ns()));
                        }
                    }
                    _ => {}
                }
            }
        });
    });
}

/// How many messages came in this time, and the median, the 99th percentile and the maximum of their latency in us.
fn summary(received: &[(u64, u64)], from: u64, to: u64) -> String {
    let in_time = received.iter().filter(|(_, at)| (from..=to).contains(at));
    let mut times: Vec<u64> = in_time.map(|(sent, at)| at.saturating_sub(*sent) / 1000).collect();
    times.sort_unstable();
    let n = times.len();
    let part = |p: usize| if n == 0 { 0 } else { times[(n * p / 100).min(n - 1)] };
    format!("{n} {} {} {}", part(50), part(99), part(100))
}

/// CPU seconds and voluntary context switches of a process by the name of its threads.
fn usage(pid: u32) -> BTreeMap<String, (f64, u64)> {
    let mut all = BTreeMap::new();
    for task in std::fs::read_dir(format!("/proc/{pid}/task")).unwrap() {
        let path = task.unwrap().path();
        let read = |name: &str| std::fs::read_to_string(path.join(name)).unwrap_or_default();
        let time: f64 = read("schedstat").split(' ').next().and_then(|t| t.parse().ok()).unwrap_or(0.0);
        let switches = read("status")
            .lines()
            .find_map(|l| l.strip_prefix("voluntary_ctxt_switches:").and_then(|n| n.trim().parse().ok()))
            .unwrap_or(0u64);
        let entry: &mut (f64, u64) = all.entry(read("comm").trim().to_string()).or_default();
        entry.0 += time / 1e9;
        entry.1 += switches;
    }
    all
}

struct Run {
    child: Child,
    lines: io::Lines<BufReader<std::process::ChildStdout>>,
}

impl Run {
    fn line(&mut self) -> String {
        self.lines.next().expect("the receiver lives").unwrap()
    }

    fn tell(&mut self, line: &str) {
        writeln!(self.child.stdin.as_mut().unwrap(), "{line}").unwrap();
    }
}

fn connect(
    s: &Scenario,
    runtime: &tokio::runtime::Runtime,
    address: SocketAddr,
) -> (Endpoint, Events, ConnectionId, Arc<AtomicU64>) {
    let (endpoint, mut events, _, datagrams) = endpoint(s, 1);
    endpoint.connect(address);
    let mut connection = ConnectionId(0);
    let mut opened = 0;
    while opened < s.streams {
        match runtime.block_on(events.next()).unwrap() {
            Event::Connected { connection: c, .. } => {
                connection = c;
                let qos = if s.reliable { Qos::ReliableOrdered } else { Qos::Unreliable };
                for n in 0..s.streams {
                    endpoint.open(c, n, qos, &StreamConfig::default()).unwrap();
                }
            }
            Event::Stream { event: StreamEvent::Opened, .. } => opened += 1,
            e => panic!("{e:?}"),
        }
    }
    (endpoint, events, connection, datagrams)
}

fn send(s: &'static Scenario, seconds: f64) {
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["receive", s.name])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let mut run = Run { child, lines };
    app(move |runtime| {
        let address = run.line().parse().unwrap();
        let (endpoint, mut events, connection, datagrams) = connect(s, runtime, address);
        assert_eq!(run.line(), "ready");

        let (mut sent, mut refused) = (0u64, 0u64);
        let mut next = Instant::now();
        let mut run_until = |end: Instant, sent: &mut u64| {
            if s.rate == 0.0 {
                std::thread::sleep(end - Instant::now());
                return;
            }
            while Instant::now() < end {
                let mut message = vec![7; s.bytes.max(8)];
                message[..8].copy_from_slice(&now_ns().to_ne_bytes());
                let stream = (*sent % u64::from(s.streams)) as u16;
                match endpoint.send(connection, stream, message) {
                    Ok(()) => *sent += 1,
                    Err((SendError::Full, _)) => {
                        refused += 1;
                        while !matches!(
                            runtime.block_on(events.next()).unwrap(),
                            Event::Stream { event: StreamEvent::Writable, .. }
                        ) {}
                        continue;
                    }
                    Err(e) => panic!("{:?}", e.0),
                }
                if s.rate > 0.0 {
                    next += Duration::from_secs_f64(1.0 / s.rate);
                    std::thread::sleep(next.saturating_duration_since(Instant::now()));
                }
            }
        };
        run_until(Instant::now() + Duration::from_secs(1), &mut sent);
        let (sent_before, datagrams_before) = (sent, datagrams.load(Ordering::Relaxed));
        let before = [usage(std::process::id()), usage(run.child.id())];
        let start = Instant::now();
        run.tell("start");
        run_until(start + Duration::from_secs_f64(seconds), &mut sent);
        run.tell("stop");
        let time = start.elapsed().as_secs_f64();
        let after = [usage(std::process::id()), usage(run.child.id())];
        let datagrams = (datagrams.load(Ordering::Relaxed) - datagrams_before) as f64 / time;

        let use_of = |side: usize, name: &str| {
            let a = before[side].get(name).copied().unwrap_or_default();
            let b = after[side].get(name).copied().unwrap_or_default();
            (100.0 * (b.0 - a.0) / time, (b.1 - a.1) as f64 / time)
        };
        let (tx, rx) = (use_of(0, "sudp").0, use_of(1, "sudp").0);
        print!(
            "{{\"scenario\":\"{}\",\"streams\":{},\"bytes\":{},\"rate\":{},\"reliable\":{},\"loss\":{},\"seconds\":{time:.2}",
            s.name, s.streams, s.bytes, s.rate, s.reliable, s.loss
        );
        let got: Vec<f64> =
            if s.rate == 0.0 { vec![0.0; 4] } else { run.line().split(' ').map(|n| n.parse().unwrap()).collect() };
        print!(",\"sent_per_s\":{:.0},\"received_per_s\":{:.0}", (sent - sent_before) as f64 / time, got[0] / time);
        print!(",\"refused\":{refused},\"datagrams_per_s\":{datagrams:.0}");
        print!(",\"tx_cpu_pct\":{tx:.2},\"rx_cpu_pct\":{rx:.2}");
        if got[0] > 0.0 {
            print!(",\"cpu_us_per_message\":{:.2}", (tx + rx) * 1e4 * time / got[0]);
            print!(",\"cpu_us_per_datagram\":{:.2}", (tx + rx) * 1e4 / datagrams);
            print!(",\"latency_us\":{{\"p50\":{},\"p99\":{},\"max\":{}}}", got[1], got[2], got[3]);
        }
        for (side, name) in ["tx", "rx"].into_iter().enumerate() {
            print!(",\"{name}_threads\":{{");
            for (i, thread) in ["app", "sudp"].into_iter().enumerate() {
                let (cpu, wakeups) = use_of(side, thread);
                let comma = if i == 0 { "" } else { "," };
                print!("{comma}\"{thread}\":{{\"cpu_pct\":{cpu:.2},\"wakeups_per_s\":{wakeups:.0}}}");
            }
            print!("}}");
        }
        println!("}}");
        run.child.kill().unwrap();
        run.child.wait().unwrap();
    });
}

fn main() {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let find = |name: &str| SCENARIOS.iter().find(|s| s.name == name).expect("a scenario, see `bench list`");
    match arguments.first().map_or("list", |a| a.as_str()) {
        "list" => SCENARIOS.iter().for_each(|s| println!("{}", s.name)),
        "receive" => receive(find(&arguments[1])),
        name => send(find(name), arguments.get(1).map_or(3.0, |s| s.parse().unwrap())),
    }
}

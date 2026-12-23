//! Calls that meet each other on real threads. Every test is small, because `scripts/threads.sh` runs each many times in
//! Miri, every time with another order of the threads. It also finds data races and undefined behaviour in the packages
//! that this crate uses.

use std::net::SocketAddr;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use scorpio_udp::endpoint::{start, Cause, Config, Endpoint, Event, Events, Params, Qos, StreamConfig, StreamEvent};
use scorpio_udp::memory::{MemoryNetwork, MemoryTransport};
use scorpio_udp::socket::{ConnectError, Connection, Socket, Stream};
use tokio::runtime::{Builder, Runtime};
use tokio::time::timeout;

const HOUR: Duration = Duration::from_secs(3600);

fn addr(n: u16) -> SocketAddr {
    SocketAddr::from(([10, 0, 0, 1], n))
}

/// Miri is so slow that a normal timeout is over before the peer had its turn.
fn patient() -> Config {
    let long = HOUR.as_micros() as u64;
    let normal = Config::default();
    Config {
        params: Params { idle_timeout_ms: 600_000, ..normal.params },
        connect_timeout: Some(long),
        half_open_timeout: long,
        open_timeout: long,
        close_timeout: long,
        ..normal
    }
}

fn threads() -> Runtime {
    Builder::new_multi_thread().worker_threads(2).enable_time().build().unwrap()
}

/// Something that never comes is a failure and not a test that hangs.
async fn soon<T>(work: impl std::future::Future<Output = T>) -> T {
    timeout(HOUR, work).await.expect("it waits for ever")
}

fn sockets(net: &MemoryNetwork) -> [Socket; 2] {
    [1, 2].map(|n| Socket::start(net.endpoint(addr(n)), &patient()).unwrap())
}

async fn connected(a: &Socket, b: &Socket) -> (Connection, Connection) {
    let (x, y) = tokio::join!(a.connect(addr(2)), b.accept());
    (x.unwrap(), y.unwrap())
}

async fn streams(x: &Connection, y: &Connection) -> (Stream, Stream) {
    // Room for one message, so that every `send` after it has to wait.
    let config = StreamConfig { buffer: 1, window: 1, ..StreamConfig::default() };
    let (s, t) = tokio::join!(x.open(1, Qos::ReliableOrdered, &config), async {
        y.accept().await.unwrap().accept(&config).unwrap()
    });
    (s.unwrap(), t)
}

/// A wake-up that got lost would stop them for ever.
#[test]
fn a_sender_and_a_receiver_wait_for_each_other() {
    threads().block_on(soon(async {
        let [a, b] = sockets(&MemoryNetwork::new(1));
        let (x, y) = connected(&a, &b).await;
        let (s, t) = streams(&x, &y).await;
        let sender = tokio::spawn(async move {
            for n in 0..4u8 {
                s.send(vec![n]).await.unwrap();
            }
            s.close().await
        });
        for n in 0..4u8 {
            assert_eq!(t.recv().await, Some(vec![n]));
        }
        assert_eq!(t.recv().await, None);
        sender.await.unwrap();
    }));
}

/// One of them starts it, and all of them get it.
#[test]
fn many_connect_at_once() {
    threads().block_on(soon(async {
        let [a, b] = sockets(&MemoryNetwork::new(2));
        let tasks = [(); 3].map(|()| {
            let a = a.clone();
            tokio::spawn(async move { a.connect(addr(2)).await.unwrap().id() })
        });
        let y = b.accept().await.unwrap();
        let [p, q, r] = tasks;
        // Each value may be dropped before the next task asks, and then that one gets a new connection.
        let (_, _, _) = (p.await.unwrap(), q.await.unwrap(), r.await.unwrap());
        drop(y);
        a.shutdown().await;
        b.shutdown().await;
    }));
}

/// The result can come before, while and after the future is dropped.
#[test]
fn a_connect_is_given_up_while_the_answer_comes() {
    threads().block_on(soon(async {
        let [a, b] = sockets(&MemoryNetwork::new(3));
        let task = tokio::spawn({
            let a = a.clone();
            async move { a.connect(addr(2)).await.map(|c| c.id()) }
        });
        while b.connections() == 0 {
            tokio::task::yield_now().await;
        }
        task.abort();
        let _ = task.await;
        tokio::spawn({
            let b = b.clone();
            async move { while b.accept().await.is_some() {} }
        });
        // It is still possible to connect, and everything ends.
        drop(a.connect(addr(2)).await.unwrap());
        a.close().await;
        b.close().await;
    }));
}

/// Everybody that waits hears about the end, no matter when they began to wait.
#[test]
fn a_shutdown_meets_every_call_that_waits() {
    threads().block_on(soon(async {
        let [a, b] = sockets(&MemoryNetwork::new(4));
        let (x, y) = connected(&a, &b).await;
        let (s, t) = streams(&x, &y).await;
        let receives = tokio::spawn(async move { s.recv().await });
        let sends = tokio::spawn(async move { while t.send(vec![0; 10]).await.is_ok() {} });
        let accepts = tokio::spawn(async move { x.accept().await.is_none() });
        let connects = tokio::spawn({
            let a = a.clone();
            async move { a.connect(addr(3)).await.err() }
        });
        let ends = [(); 2].map(|()| {
            let a = a.clone();
            tokio::spawn(async move { a.shutdown().await })
        });
        for end in ends {
            end.await.unwrap();
        }
        receives.await.unwrap();
        sends.await.unwrap();
        assert!(accepts.await.unwrap());
        assert_eq!(connects.await.unwrap(), Some(ConnectError::NoAnswer));
        assert!(matches!(y.closed().await, Cause::ClosedByPeer(_)));
        assert!(a.accept().await.is_none());
    }));
}

/// The last values go on several threads, and each could be the one that ends the endpoint.
#[test]
fn the_last_values_are_dropped_at_once() {
    threads().block_on(soon(async {
        let [a, b] = sockets(&MemoryNetwork::new(5));
        let (x, y) = connected(&a, &b).await;
        let (s, t) = streams(&x, &y).await;
        s.send(vec![1]).await.unwrap();
        let drops = [thread::spawn(move || drop(s)), thread::spawn(move || drop(x)), thread::spawn(move || drop(a))];
        // The message counts only if the stream had time for it.
        while t.recv().await.is_some() {}
        y.closed().await;
        for d in drops {
            d.join().unwrap();
        }
    }));
}

type Side = (Endpoint, Events);

fn sides(net: &MemoryNetwork) -> [Side; 2] {
    [1, 2].map(|n| start::<MemoryTransport>(net.endpoint(addr(n)), &patient()).unwrap())
}

/// The driver sleeps in one thread while others call. A call that does not wake it would wait for ever here, because
/// nothing else happens.
#[test]
fn calls_from_other_threads_wake_the_driver() {
    let runtime = Builder::new_current_thread().enable_time().build().unwrap();
    let net = MemoryNetwork::new(6);
    let [(a, mut heard_a), (b, mut heard_b)] = runtime.block_on(async { sides(&net) });
    let (c, d) = (a.clone(), b.clone());
    let caller = thread::spawn(move || a.connect(addr(2)));
    runtime.block_on(soon(async {
        let mut opened = 0;
        let mut messages = 0;
        while messages < 3 {
            tokio::select! {
                e = heard_a.next() => match e.unwrap() {
                    Event::Connected { connection, .. } => {
                        let c = c.clone();
                        thread::spawn(move || {
                            c.open(connection, 7, Qos::ReliableOrdered, &StreamConfig::default()).unwrap();
                        });
                    }
                    Event::Stream { connection, event: StreamEvent::Opened, .. } => {
                        opened += 1;
                        for n in 0..3u8 {
                            let c = c.clone();
                            thread::spawn(move || c.send(connection, 7, vec![n]).unwrap());
                        }
                    }
                    _ => {}
                },
                e = heard_b.next() => match e.unwrap() {
                    Event::Stream { connection, stream, event: StreamEvent::Asked { .. } } => {
                        let d = d.clone();
                        thread::spawn(move || d.accept(connection, stream, &StreamConfig::default()).unwrap());
                    }
                    Event::Stream { connection, stream, event: StreamEvent::Readable } => {
                        while d.recv(connection, stream).is_some() {
                            messages += 1;
                        }
                    }
                    _ => {}
                },
            }
        }
        assert_eq!(opened, 1);
    }));
    caller.join().unwrap();
}

/// The runtime ends in one thread while others use the endpoint and wait for its events.
#[test]
fn the_runtime_ends_while_others_call() {
    let net = MemoryNetwork::new(7);
    let runtime = threads();
    let (endpoint, mut events) = runtime.block_on(async { start(net.endpoint(addr(1)), &patient()).unwrap() });
    let endpoint = Arc::new(endpoint);
    let calls = [2, 3].map(|n| {
        let endpoint = Arc::clone(&endpoint);
        thread::spawn(move || endpoint.connect(addr(n)))
    });
    let ends = thread::spawn(move || drop(runtime));
    let waits = Builder::new_current_thread().enable_time().build().unwrap();
    waits.block_on(soon(async {
        // Each attempt gets exactly one answer, whether it came before or after the end.
        let mut failed = 0;
        while failed < 2 {
            if let Some(event) = events.next().await {
                assert!(matches!(event, Event::ConnectFailed { .. }), "{event:?}");
                failed += 1;
            }
            tokio::task::yield_now().await;
        }
        endpoint.shutdown().await;
        assert_eq!(events.next().await, None);
    }));
    ends.join().unwrap();
    for call in calls {
        call.join().unwrap();
    }
}

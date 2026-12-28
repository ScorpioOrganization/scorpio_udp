//! Connections and streams with `async` calls.

use std::io;
use std::net::SocketAddr;
use std::num::NonZeroU64;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use scorpio_udp::endpoint::{
    start, Cause, Config, End, Ended, Event, Level, Params, Payload, Qos, Reason, SendError, StreamConfig, StreamError,
};
use scorpio_udp::memory::{Faults, MemoryNetwork};
use scorpio_udp::socket::{ConnectError, Connection, OpenError, Socket, Stream};
use scorpio_udp::transport::{RecvBatch, Transmit, Transport};
use tokio::time::{sleep, timeout, Instant};

const MS: Duration = Duration::from_millis(1);
const SECOND: Duration = Duration::from_secs(1);
const CLOSED: Ended = Ended::Stream(End::Closed);

fn addr(n: u16) -> SocketAddr {
    SocketAddr::from(([10, 0, 0, 1], n))
}

fn socket(net: &MemoryNetwork, n: u16) -> Socket {
    Socket::start(net.endpoint(addr(n)), &Config::default()).unwrap()
}

async fn pair(net: &MemoryNetwork) -> (Connection, Connection) {
    let (a, b) = (socket(net, 1), socket(net, 2));
    let (x, y) = tokio::join!(a.connect(addr(2)), b.accept());
    (x.unwrap(), y.unwrap())
}

async fn streams(a: &Connection, b: &Connection, number: u16, config: &StreamConfig) -> (Stream, Stream) {
    let (x, y) = tokio::join!(a.open(number, Qos::ReliableOrdered, config), async {
        let request = b.accept().await.unwrap();
        assert_eq!((request.number(), request.qos()), (number, Qos::ReliableOrdered));
        request.accept(config).unwrap()
    });
    (x.unwrap(), y)
}

#[tokio::test(start_paused = true)]
async fn send_waits_for_room_and_close_delivers() {
    let net = MemoryNetwork::new(1);
    net.set_faults(Faults { loss: 0.1, delay: 5 * MS, ..Faults::default() });
    let (a, b) = pair(&net).await;
    let config = StreamConfig { window: 8, buffer: 8, ..StreamConfig::default() };
    let (tx, rx) = streams(&a, &b, 5, &config).await;
    let sender = tokio::spawn(async move {
        for n in 0..300u32 {
            tx.send(n.to_ne_bytes().to_vec()).await.unwrap();
        }
        assert_eq!(tx.close().await, CLOSED);
        assert_eq!(tx.closed().await, (CLOSED, 0));
        assert!(matches!(tx.send(vec![1]).await, Err((SendError::Closed, _))));
    });
    for n in 0..300u32 {
        assert_eq!(rx.recv().await.unwrap(), n.to_ne_bytes());
    }
    assert_eq!(rx.recv().await, None);
    sender.await.unwrap();
    assert_eq!(a.close().await, Cause::Closed);
    assert_eq!(b.closed().await, Cause::ClosedByPeer(Reason::Closed));
    assert!(b.accept().await.is_none());
}

#[tokio::test(start_paused = true)]
async fn dropped_values_still_deliver_and_leave_nothing() {
    let net = MemoryNetwork::new(2);
    let (a, b) = (socket(&net, 1), socket(&net, 2));
    for _ in 0..3 {
        let (x, y) = tokio::join!(a.connect(addr(2)), b.accept());
        let (x, y) = (x.unwrap(), y.unwrap());
        let (tx, rx) = streams(&x, &y, 1, &StreamConfig::default()).await;
        for n in 0..100 {
            tx.send(vec![n; 5000]).await.unwrap();
            rx.send(vec![n; 5000]).await.unwrap();
        }
        // This side does not read what the other one sent.
        drop((tx, x));
        for n in 0..100 {
            assert_eq!(rx.recv().await.unwrap(), vec![n; 5000]);
        }
        assert_eq!(rx.recv().await, None);
        assert_eq!(rx.closed().await, (CLOSED, 0));
        y.closed().await;
    }
    // The number is free again after each round, and both sockets can still connect.
    let (x, y) = tokio::join!(b.connect(addr(1)), a.accept());
    assert_eq!((x.unwrap().address(), y.unwrap().address()), (addr(1), addr(2)));
}

#[tokio::test(start_paused = true)]
async fn numbers_are_used_again() {
    let net = MemoryNetwork::new(3);
    let (a, b) = pair(&net).await;
    let config = StreamConfig::default();
    let (tx, rx) = streams(&a, &b, 1, &config).await;
    let busy = a.open(1, Qos::ReliableOrdered, &config).await;
    assert_eq!(busy.unwrap_err(), OpenError::Rejected(StreamError::NumberBusy));
    tokio::join!(tx.close(), rx.close());
    // The old value on the other side is still there.
    drop(tx);
    let (x, y) = tokio::join!(a.open(1, Qos::ReliableOrdered, &config), async {
        b.accept().await.unwrap().accept(&config).unwrap_err()
    });
    assert_eq!(y, StreamError::NumberBusy);
    assert_eq!(x.unwrap_err(), OpenError::Ended(Ended::Stream(End::Refused(Reason::Busy))));
    drop(rx);
    let (tx, rx) = streams(&a, &b, 1, &config).await;
    tx.send(vec![1]).await.unwrap();
    assert_eq!(rx.recv().await.unwrap(), [1]);
}

#[tokio::test(start_paused = true)]
async fn both_open_the_same_number_or_one_is_refused() {
    let net = MemoryNetwork::new(4);
    let (a, b) = pair(&net).await;
    let config = StreamConfig::default();
    for wait in [Duration::ZERO, 50 * MS] {
        let (x, y) = tokio::join!(a.open(1, Qos::Unreliable, &config), async {
            sleep(wait).await;
            b.open(1, Qos::Unreliable, &config).await
        });
        let (x, y) = (x.unwrap(), y.unwrap());
        y.send(vec![7]).await.unwrap();
        assert_eq!(x.recv().await.unwrap(), [7]);
        tokio::join!(x.close(), y.close());
    }
    assert!(timeout(SECOND, b.accept()).await.is_err(), "the request was answered by open");

    let (x, ()) = tokio::join!(a.open(2, Qos::Unreliable, &config), async { drop(b.accept().await.unwrap()) });
    assert_eq!(x.unwrap_err(), OpenError::Ended(Ended::Stream(End::Refused(Reason::Refused))));
    // Giving up the open takes the request back.
    assert!(timeout(50 * MS, a.open(3, Qos::Unreliable, &config)).await.is_err());
    sleep(SECOND).await;
    assert!(timeout(SECOND, b.accept()).await.is_err());
}

#[tokio::test(start_paused = true)]
async fn connect_reports_every_failure() {
    let net = MemoryNetwork::new(5);
    let a = socket(&net, 1);
    let start = Instant::now();
    assert_eq!(a.connect(addr(9)).await.unwrap_err(), ConnectError::NoAnswer);
    assert!((5 * SECOND..6 * SECOND).contains(&start.elapsed()));

    let closed = Config { accept: false, ..Config::default() };
    let b = Socket::start(net.endpoint(addr(2)), &closed).unwrap();
    assert_eq!(a.connect(addr(2)).await.unwrap_err(), ConnectError::Refused(Reason::NotAccepting));

    // Giving up one of two waits does not disturb the other.
    let c = socket(&net, 3);
    let (first, second) = tokio::join!(timeout(MS / 1000, a.connect(addr(3))), a.connect(addr(3)));
    assert!(first.is_err() || first.unwrap().is_ok());
    let first = second.unwrap();
    // Another call gives the same connection.
    let again = a.connect(addr(3)).await.unwrap();
    assert_eq!(first.id(), again.id());
    drop(first);
    let there = c.accept().await.unwrap();
    assert!(timeout(10 * SECOND, there.closed()).await.is_err());
    drop(again);
    timeout(SECOND, there.closed()).await.unwrap();

    a.shutdown().await;
    assert_eq!(a.connect(addr(3)).await.unwrap_err(), ConnectError::NoAnswer);
    assert!(a.accept().await.is_none());
    drop(b);
}

#[tokio::test(start_paused = true)]
async fn a_connect_that_is_given_up_leaves_nothing() {
    let net = MemoryNetwork::new(6);
    net.set_faults(Faults { delay: 50 * MS, ..Faults::default() });
    let (a, b) = (socket(&net, 1), socket(&net, 2));
    for time in [10, 90, 110, 150] {
        let _ = timeout(time * MS, a.connect(addr(2))).await;
        // If the peer has a connection already, it ends soon.
        if let Ok(Some(there)) = timeout(SECOND, b.accept()).await {
            timeout(10 * SECOND, there.closed()).await.unwrap();
        }
        sleep(10 * SECOND).await;
    }
    let (x, y) = tokio::join!(a.connect(addr(2)), b.accept());
    assert_eq!((x.unwrap().address(), y.unwrap().address()), (addr(2), addr(1)));
}

#[tokio::test(start_paused = true)]
async fn closing_the_socket_delivers_everything() {
    let net = MemoryNetwork::new(7);
    net.set_faults(Faults { loss: 0.1, delay: 10 * MS, ..Faults::default() });
    let (a, b) = (socket(&net, 1), socket(&net, 2));
    let (x, y) = tokio::join!(a.connect(addr(2)), b.accept());
    let (x, y) = (x.unwrap(), y.unwrap());
    let (tx, rx) = streams(&x, &y, 1, &StreamConfig::default()).await;
    let shared: Payload = Arc::new(vec![9; 1_000_000]);
    tx.send(Arc::clone(&shared)).await.unwrap();
    let ((), got) = tokio::join!(a.close(), rx.recv());
    assert!(got.unwrap() == *shared);
    assert_eq!(x.closed().await, Cause::Closed);
    assert!(a.accept().await.is_none());
    assert_eq!(rx.recv().await, None);
}

/// Messages may arrive with wrong bytes here. But no call hangs or panics, and all works once the damage is over.
#[tokio::test(start_paused = true)]
async fn damaged_datagrams_do_no_lasting_harm() {
    let net = MemoryNetwork::new(9);
    let (a, b) = (socket(&net, 1), socket(&net, 2));
    tokio::spawn({
        let b = b.clone();
        async move {
            while let Some(connection) = b.accept().await {
                tokio::spawn(async move {
                    while let Some(request) = connection.accept().await {
                        // It may have ended since
                        let Ok(stream) = request.accept(&StreamConfig::default()) else { continue };
                        tokio::spawn(async move {
                            while let Some(m) = stream.recv().await {
                                if stream.send(m).await.is_err() {
                                    return;
                                }
                            }
                        });
                    }
                });
            }
        }
    });
    let mut causes = Vec::new();
    let mut rounds = 0;
    for round in 0..200 {
        net.set_faults(Faults { damage: [0.001, 0.01, 0.1, 0.5][round % 4], delay: 5 * MS, ..Faults::default() });
        let Ok(Ok(connection)) = timeout(10 * SECOND, a.connect(addr(2))).await else { continue };
        let echo = async {
            let stream = connection.open(1, Qos::ReliableOrdered, &StreamConfig::default()).await.ok()?;
            for n in 0..50 {
                stream.send(vec![n; 3000]).await.ok()?;
                stream.recv().await?;
            }
            Some(())
        };
        // A message can wait for ever: a fragment with a damaged stream number is acknowledged and not sent again.
        if let Ok(Some(())) = timeout(20 * SECOND, echo).await {
            rounds += 1;
        }
        connection.abort();
        causes.push(timeout(SECOND, connection.closed()).await.expect("no end after abort()"));
    }
    assert!((30..180).contains(&rounds), "{rounds}");
    assert!(causes.contains(&Cause::ProtocolError) || causes.contains(&Cause::ClosedByPeer(Reason::ProtocolError)));
    assert!(a.error().is_none() && b.error().is_none());

    net.set_faults(Faults { delay: 5 * MS, ..Faults::default() });
    let connection = a.connect(addr(2)).await.unwrap();
    let stream = connection.open(1, Qos::ReliableOrdered, &StreamConfig::default()).await.unwrap();
    for n in 0..100 {
        stream.send(vec![n; 3000]).await.unwrap();
        assert_eq!(stream.recv().await.unwrap(), vec![n; 3000]);
    }
    timeout(10 * SECOND, async { tokio::join!(a.close(), b.close()) }).await.expect("close hangs");
}

/// Many tasks on real threads, with streams that come and go.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn many_tasks_at_once() {
    let net = MemoryNetwork::new(8);
    net.set_faults(Faults { loss: 0.05, duplicate: 0.05, delay: MS, jitter: 3 * MS, ..Faults::default() });
    let mut config = Config::default();
    config.params = Params { max_ack_delay_ms: 5, ..config.params };
    let server = Socket::start(net.endpoint(addr(1)), &config).unwrap();
    let clients: Vec<_> = (2..6).map(|n| Socket::start(net.endpoint(addr(n)), &config).unwrap()).collect();
    tokio::spawn({
        let server = server.clone();
        async move {
            while let Some(connection) = server.accept().await {
                tokio::spawn(async move {
                    while let Some(request) = connection.accept().await {
                        let stream = request.accept(&StreamConfig::default()).unwrap();
                        tokio::spawn(async move {
                            while let Some(m) = stream.recv().await {
                                if stream.send(m).await.is_err() {
                                    return;
                                }
                            }
                        });
                    }
                });
            }
        }
    });
    let mut tasks = tokio::task::JoinSet::new();
    for client in &clients {
        for task in 0..8u16 {
            let client = client.clone();
            tasks.spawn(async move {
                let connection = client.connect(addr(1)).await.unwrap();
                for round in 0..5u16 {
                    // The other side may still hold the value of an older stream with the same number.
                    let number = task * 100 + round;
                    let stream = connection.open(number, Qos::ReliableOrdered, &StreamConfig::default()).await.unwrap();
                    for n in 0..20u16 {
                        stream.send(vec![n as u8; usize::from(n) * 300]).await.unwrap();
                    }
                    for n in 0..20u16 {
                        assert_eq!(stream.recv().await.unwrap(), vec![n as u8; usize::from(n) * 300]);
                    }
                }
            });
        }
    }
    let all = async {
        while let Some(r) = tasks.join_next().await {
            r.unwrap()
        }
    };
    timeout(60 * SECOND, all).await.unwrap();
    for client in &clients {
        client.close().await;
    }
    server.close().await;
}

#[tokio::test(start_paused = true)]
async fn every_waiting_connect_gets_a_connection_that_lives() {
    let net = MemoryNetwork::new(9);
    let (a, b) = (socket(&net, 1), socket(&net, 2));
    let first = tokio::spawn({
        let a = a.clone();
        async move { drop(a.connect(addr(2)).await.unwrap()) }
    });
    let second = tokio::spawn({
        let a = a.clone();
        async move { a.connect(addr(2)).await.unwrap() }
    });
    first.await.unwrap();
    let connection = second.await.unwrap();
    let there = b.accept().await.unwrap();
    let (x, _y) = streams(&connection, &there, 1, &StreamConfig::default()).await;
    x.send(vec![1]).await.unwrap();
    drop((x, connection));
    timeout(10 * SECOND, there.closed()).await.unwrap();

    // The connection has come and gone before the task looks.
    let mut late = std::pin::pin!(a.connect(addr(2)));
    assert!(timeout(Duration::ZERO, &mut late).await.is_err());
    b.accept().await.unwrap().abort();
    sleep(SECOND).await;
    assert_eq!(late.await.unwrap().closed().await, Cause::ClosedByPeer(Reason::Closed));
}

#[tokio::test(start_paused = true)]
async fn an_old_request_does_not_answer_a_newer_one() {
    let net = MemoryNetwork::new(10);
    let (a, b) = pair(&net).await;
    let config = StreamConfig::default();
    for accepts in [false, true] {
        let (_, old) = tokio::join!(timeout(500 * MS, a.open(1, Qos::Unreliable, &config)), b.accept());
        let old = old.unwrap();
        sleep(SECOND).await;
        let (x, y) = tokio::join!(a.open(1, Qos::ReliableOrdered, &config), async {
            sleep(50 * MS).await;
            if accepts {
                assert_eq!(old.accept(&config).unwrap_err(), StreamError::NothingWaits);
            } else {
                drop(old);
            }
            let new = b.accept().await.unwrap();
            assert_eq!(new.qos(), Qos::ReliableOrdered);
            new.accept(&config).unwrap()
        });
        let x = x.unwrap();
        tokio::join!(x.close(), y.close());
    }
}

#[tokio::test(start_paused = true)]
async fn a_long_life_leaves_nothing_behind() {
    let net = MemoryNetwork::new(11);
    let config = Config { max_waiting_connections: 3, ..Config::default() };
    let a = Socket::start(net.endpoint(addr(1)), &config).unwrap();
    let b = Socket::start(net.endpoint(addr(2)), &config).unwrap();
    let mut kept = Vec::new();
    for n in 3..13 {
        // More than may wait for `accept`, and all of them live.
        let c = Socket::start(net.endpoint(addr(n)), &config).unwrap();
        let (x, y) = tokio::join!(c.connect(addr(1)), a.accept());
        kept.push((c, x.unwrap(), y.unwrap()));
    }
    drop(kept);
    for _ in 0..10 {
        let (x, y) = tokio::join!(a.connect(addr(2)), b.accept());
        let (x, y) = (x.unwrap(), y.unwrap());
        let (tx, rx) = streams(&x, &y, 1, &StreamConfig::default()).await;
        tx.send(vec![1]).await.unwrap();
        drop((tx, rx, x, y));
    }
    sleep(60 * SECOND).await;
    assert_eq!((a.connections(), b.connections()), (0, 0));
}

#[tokio::test(start_paused = true)]
async fn a_dropped_stream_does_not_hold_up_the_peer() {
    let net = MemoryNetwork::new(12);
    let (a, b) = pair(&net).await;
    let config = StreamConfig { window: 4, buffer: 40, ..StreamConfig::default() };
    let (x, y) = streams(&a, &b, 1, &config).await;
    let sender = tokio::spawn(async move {
        // Until the peer closes.
        while y.send(vec![1]).await.is_ok() {}
    });
    sleep(MS).await;
    x.send(vec![1]).await.unwrap();
    // The peer has more than fits into the window, and no message of it is read.
    drop(x);
    let start = Instant::now();
    sender.await.unwrap();
    let (again, _) = tokio::join!(
        async {
            loop {
                match a.open(1, Qos::Unreliable, &config).await {
                    Err(OpenError::Rejected(StreamError::NumberBusy)) => sleep(10 * MS).await,
                    r => return r,
                }
            }
        },
        async { b.accept().await.unwrap().accept(&config).unwrap() }
    );
    again.unwrap();
    assert!(start.elapsed() < SECOND, "{:?}", start.elapsed());
}

#[tokio::test(start_paused = true)]
async fn calls_reach_the_peer_at_once() {
    let net = MemoryNetwork::new(13);
    let (a, b) = (socket(&net, 1), socket(&net, 2));
    let (x, y) = tokio::join!(a.connect(addr(2)), b.accept());
    let (x, y) = (x.unwrap(), y.unwrap());
    let config = StreamConfig { window: 4, buffer: 4, ..StreamConfig::default() };
    let (tx, rx) = streams(&x, &y, 1, &config).await;
    sleep(300 * MS).await;
    let start = Instant::now();
    tx.send(vec![1]).await.unwrap();
    rx.recv().await.unwrap();
    assert!(start.elapsed() < 5 * MS, "{:?}", start.elapsed());

    // Reading makes room again.
    while tx.try_send(vec![2]).is_ok() {}
    sleep(300 * MS).await;
    while tx.try_send(vec![2]).is_ok() {}
    sleep(300 * MS).await;
    let start = Instant::now();
    while rx.try_recv().is_some() {}
    tx.send(vec![3]).await.unwrap();
    while rx.recv().await.unwrap() != [3] {}
    assert!(start.elapsed() < 50 * MS, "{:?}", start.elapsed());

    sleep(300 * MS).await;
    let start = Instant::now();
    a.close().await;
    assert!(start.elapsed() < 5 * MS, "{:?}", start.elapsed());
}

#[tokio::test(start_paused = true)]
async fn a_limit_for_unsent_messages_keeps_them_fresh_on_a_slow_link() {
    for (unsent, fresh) in [(4, true), (u32::MAX, false)] {
        let net = MemoryNetwork::new(14);
        let config = Config { max_rate: NonZeroU64::new(20_000), ..Config::default() };
        let (a, b) = (Socket::start(net.endpoint(addr(1)), &config).unwrap(), socket(&net, 2));
        let (x, y) = tokio::join!(a.connect(addr(2)), b.accept());
        let (x, y) = (x.unwrap(), y.unwrap());
        let config = StreamConfig { unsent, ..StreamConfig::default() };
        let (tx, rx) = streams(&x, &y, 1, &config).await;
        let accepted = Arc::new(Mutex::new(Vec::new()));
        let sender = tokio::spawn({
            let accepted = Arc::clone(&accepted);
            async move {
                while tx.send(vec![0; 100]).await.is_ok() {
                    accepted.lock().unwrap().push(Instant::now());
                }
            }
        });
        let start = Instant::now();
        let (mut n, mut oldest) = (0, Duration::ZERO);
        while start.elapsed() < 10 * SECOND {
            rx.recv().await.unwrap();
            oldest = oldest.max(accepted.lock().unwrap()[n].elapsed());
            n += 1;
        }
        assert_eq!(oldest < 200 * MS, fresh, "{oldest:?}");
        // The link is busy all the time.
        assert!(n * 100 > 150_000, "{n} messages");
        sender.abort();
    }
}

#[tokio::test(start_paused = true)]
async fn what_waits_for_a_broken_link_can_be_dropped() {
    for drop in [false, true] {
        let net = MemoryNetwork::new(17);
        let (x, y) = pair(&net).await;
        let config = StreamConfig { depth: 1, ..StreamConfig::default() };
        let mut open = Vec::new();
        for number in [1, 2] {
            let (tx, rx) = tokio::join!(x.open(number, Qos::Unreliable, &config), async {
                y.accept().await.unwrap().accept(&config).unwrap()
            });
            open.push((tx.unwrap(), rx));
        }
        let [(commands, received), (others, _others)] = <[_; 2]>::try_from(open).unwrap();
        net.set_faults(Faults { loss: 1.0, ..Faults::default() });
        // The other stream fills the congestion window, so the command has to wait.
        for _ in 0..500 {
            others.try_send(vec![0; 100]).unwrap();
            sleep(MS).await;
        }
        commands.try_send(vec![1]).unwrap();
        sleep(500 * MS).await;
        if drop {
            commands.drop_waiting();
        }
        net.set_faults(Faults::default());
        sleep(2 * SECOND).await;
        commands.try_send(vec![2]).unwrap();
        assert_eq!(received.recv().await.unwrap(), [if drop { 2 } else { 1 }]);
    }
}

#[tokio::test(start_paused = true)]
async fn a_mapped_address_is_the_ipv4_address() {
    let net = MemoryNetwork::new(15);
    let (a, b) = (socket(&net, 1), socket(&net, 2));
    let mapped = |n| SocketAddr::new("::ffff:10.0.0.1".parse().unwrap(), n);
    let (x, y) = tokio::join!(a.connect(mapped(2)), timeout(10 * SECOND, b.accept()));
    assert_eq!(x.unwrap().address(), addr(2));
    drop(y);

    let (endpoint, mut events) = start(net.endpoint(addr(3)), &Config::default()).unwrap();
    endpoint.connect(mapped(4));
    endpoint.cancel(mapped(4));
    endpoint.connect(mapped(5));
    assert_eq!(events.next().await, Some(Event::ConnectFailed { address: addr(5), reason: None }));
}

#[tokio::test(start_paused = true)]
async fn every_call_reaches_the_peer() {
    let net = MemoryNetwork::new(16);
    let (one, two) = (socket(&net, 1), socket(&net, 2));
    let (a, b) = tokio::join!(one.connect(addr(2)), two.accept());
    let (a, b) = (a.unwrap(), b.unwrap());
    assert_eq!((one.connections(), two.connections()), (1, 1));
    let config = StreamConfig::default();

    let (x, ()) =
        tokio::join!(a.open(7, Qos::Unreliable, &config), async { b.accept().await.unwrap().refuse(Reason::Busy) });
    assert_eq!(x.unwrap_err(), OpenError::Ended(Ended::Stream(End::Refused(Reason::Busy))));

    let (tx, rx) = streams(&a, &b, 7, &config).await;
    assert_eq!((tx.number(), rx.number()), (7, 7));
    tx.reset();
    assert_eq!(tx.closed().await.0, Ended::Stream(End::Reset));
    assert_eq!(rx.closed().await.0, Ended::Stream(End::PeerReset(Reason::Reset)));

    a.abort();
    assert_eq!(a.closed().await, Cause::Closed);
    assert!(matches!(b.closed().await, Cause::ClosedByPeer(_)));
    drop((a, b, tx, rx));
    sleep(60 * SECOND).await;
    assert_eq!((one.connections(), two.connections()), (0, 0));
}

#[tokio::test(start_paused = true)]
async fn a_connection_lives_until_its_last_copy_is_dropped() {
    let net = MemoryNetwork::new(17);
    let (a, b) = pair(&net).await;
    let (second, third) = (a.clone(), a.clone());
    drop(a);
    drop(second);
    let (tx, rx) = streams(&third, &b, 1, &StreamConfig::default()).await;
    tx.send(vec![1]).await.unwrap();
    assert_eq!(rx.recv().await.unwrap(), [1]);
    drop((tx, rx));
    assert!(timeout(10 * SECOND, b.closed()).await.is_err(), "one copy is left");
    drop(third);
    assert_eq!(b.closed().await, Cause::ClosedByPeer(Reason::Closed));
}

/// Of two that wait for the same connection one gives up at different times, also when the connection is just there.
#[tokio::test(start_paused = true)]
async fn a_connect_that_is_given_up_leaves_the_others_alone() {
    let net = MemoryNetwork::new(18);
    net.set_faults(Faults { delay: 5 * MS, ..Faults::default() });
    let (one, two) = (socket(&net, 1), socket(&net, 2));
    for wait in 0..30 {
        let (quick, patient, b) =
            tokio::join!(timeout(wait * MS, one.connect(addr(2))), one.connect(addr(2)), two.accept());
        let (patient, b) = (patient.unwrap(), b.unwrap());
        drop(quick);
        assert!(timeout(SECOND, b.closed()).await.is_err(), "the other one still has it");
        drop(patient);
        assert_eq!(b.closed().await, Cause::ClosedByPeer(Reason::Closed));
        drop(b);
        sleep(60 * SECOND).await;
        assert_eq!((one.connections(), two.connections()), (0, 0));
    }
}

/// On a slow link the more important stream goes first, and one with a rate stays below it.
#[tokio::test(start_paused = true)]
async fn level_and_rate_can_change_while_a_stream_lives() {
    let net = MemoryNetwork::new(19);
    let config = Config { max_rate: NonZeroU64::new(100_000), ..Config::default() };
    let start = |n| Socket::start(net.endpoint(addr(n)), &config).unwrap();
    let (one, two) = (start(1), start(2));
    let (a, b) = tokio::join!(one.connect(addr(2)), two.accept());
    let (a, b) = (a.unwrap(), b.unwrap());
    let config = StreamConfig { buffer: 1000, ..StreamConfig::default() };
    let (first, first_in) = streams(&a, &b, 1, &config).await;
    let (second, second_in) = streams(&a, &b, 2, &config).await;
    let count = |stream: &Stream| std::iter::from_fn(|| stream.try_recv()).count();
    let mut both = (0, 0);
    second.set_level(Level::High);
    for _ in 0..400 {
        first.try_send(vec![1; 1000]).unwrap();
        second.try_send(vec![2; 1000]).unwrap();
    }
    for _ in 0..200 {
        sleep(10 * MS).await;
        both = (both.0 + count(&first_in), both.1 + count(&second_in));
    }
    assert!(both.1 > 100 && both.0 < both.1 / 4, "{both:?}");
    second.set_rate(NonZeroU64::new(10_000));
    both = (0, 0);
    for _ in 0..200 {
        sleep(10 * MS).await;
        both = (both.0 + count(&first_in), both.1 + count(&second_in));
    }
    assert!(both.0 > 100 && (10..40).contains(&both.1), "{both:?}");
}

/// A network that breaks after a second.
struct Breaks;

impl Transport for Breaks {
    fn max_datagram_size(&self) -> usize {
        1200
    }

    async fn send(&self, _: Transmit<'_>) -> io::Result<()> {
        Ok(())
    }

    async fn recv(&self, _: &mut RecvBatch) -> io::Result<()> {
        sleep(SECOND).await;
        Err(io::ErrorKind::BrokenPipe.into())
    }
}

#[tokio::test(start_paused = true)]
async fn the_error_of_the_transport_ends_everything_and_can_be_read() {
    let a = Socket::start(Breaks, &Config::default()).unwrap();
    assert!(a.error().is_none());
    let (x, y) = tokio::join!(a.connect(addr(2)), a.accept());
    assert!(x.is_err() && y.is_none());
    assert_eq!(a.error().unwrap().kind(), io::ErrorKind::BrokenPipe);
}

#[tokio::test(start_paused = true)]
async fn a_connection_has_statistics() {
    let net = MemoryNetwork::new(30);
    let (a, b) = pair(&net).await;
    let (tx, rx) = streams(&a, &b, 1, &StreamConfig::default()).await;
    tx.send(vec![1; 10_000]).await.unwrap();
    assert_eq!(rx.recv().await.unwrap().len(), 10_000);
    assert!(a.statistics().sent_bytes > 10_000 && b.statistics().received_bytes > 10_000);
}

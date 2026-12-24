//! The network inside the process.

use std::net::SocketAddr;
use std::time::Duration;

use scorpio_udp::memory::{Faults, MemoryNetwork, MemoryTransport};
use scorpio_udp::transport::{RecvBatch, Transmit, Transport};
use tokio::time::{timeout, Instant};

fn addr(port: u16) -> SocketAddr {
    SocketAddr::from(([10, 0, 0, 1], port))
}

async fn send(from: &MemoryTransport, to: u16, data: &[u8]) {
    from.send(Transmit::single(addr(to), data)).await.unwrap();
}

/// Everything that arrives before the network stays quiet for a minute.
async fn drain(at: &MemoryTransport) -> Vec<(SocketAddr, Vec<u8>)> {
    let mut batch = RecvBatch::new();
    let mut got = Vec::new();
    while let Ok(result) = timeout(Duration::from_secs(60), at.recv(&mut batch)).await {
        result.unwrap();
        assert!(!batch.is_empty());
        got.extend(batch.datagrams().map(|(from, data)| (from, data.to_vec())));
    }
    got
}

fn numbers(got: &[(SocketAddr, Vec<u8>)]) -> Vec<u16> {
    got.iter().map(|(_, data)| u16::from_be_bytes([data[0], data[1]])).collect()
}

async fn run(seed: u64, faults: Faults, count: u16) -> Vec<u16> {
    let network = MemoryNetwork::new(seed);
    network.set_faults(faults);
    let (a, b) = (network.endpoint(addr(1)), network.endpoint(addr(2)));
    for i in 0..count {
        send(&a, 2, &i.to_be_bytes()).await;
    }
    numbers(&drain(&b).await)
}

#[tokio::test(start_paused = true)]
async fn delivers_in_order_with_the_address_of_the_sender() {
    let network = MemoryNetwork::new(1);
    let (a, b) = (network.endpoint(addr(1)), network.endpoint(addr(2)));
    send(&a, 2, b"one").await;
    send(&a, 2, b"two").await;
    assert_eq!(drain(&b).await, [(addr(1), b"one".to_vec()), (addr(1), b"two".to_vec())]);
    assert_eq!(drain(&a).await, []);
}

#[tokio::test(start_paused = true)]
async fn splits_a_transmit_into_its_datagrams() {
    let network = MemoryNetwork::new(1);
    let (a, b) = (network.endpoint(addr(1)), network.endpoint(addr(2)));
    a.send(Transmit { destination: addr(2), contents: b"aaabbbc", segment_size: 3 }).await.unwrap();
    let got: Vec<_> = drain(&b).await.into_iter().map(|(_, data)| data).collect();
    assert_eq!(got, [b"aaa".to_vec(), b"bbb".to_vec(), b"c".to_vec()]);
}

#[tokio::test(start_paused = true)]
async fn a_waiting_receiver_is_woken_by_a_send() {
    let network = MemoryNetwork::new(1);
    let (a, b) = (network.endpoint(addr(1)), network.endpoint(addr(2)));
    let receiver = tokio::spawn(async move { drain(&b).await });
    tokio::task::yield_now().await;
    send(&a, 2, b"late").await;
    assert_eq!(receiver.await.unwrap().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn delays_by_the_set_time() {
    let network = MemoryNetwork::new(1);
    network.set_faults(Faults { delay: Duration::from_millis(40), ..Faults::default() });
    let (a, b) = (network.endpoint(addr(1)), network.endpoint(addr(2)));
    let start = Instant::now();
    send(&a, 2, b"x").await;
    b.recv(&mut RecvBatch::new()).await.unwrap();
    assert_eq!(start.elapsed(), Duration::from_millis(40));
}

#[tokio::test(start_paused = true)]
async fn loses_about_as_many_as_set() {
    let got = run(7, Faults { loss: 0.3, ..Faults::default() }, 1000).await;
    assert!((600..800).contains(&got.len()), "{}", got.len());
}

#[tokio::test(start_paused = true)]
async fn repeats_datagrams() {
    let got = run(7, Faults { duplicate: 1.0, ..Faults::default() }, 3).await;
    assert_eq!(got, [0, 0, 1, 1, 2, 2]);
}

#[tokio::test(start_paused = true)]
async fn jitter_reorders_and_loses_nothing() {
    let faults = Faults { jitter: Duration::from_millis(100), ..Faults::default() };
    let mut got = run(7, faults, 100).await;
    assert!(!got.is_sorted());
    got.sort_unstable();
    assert_eq!(got, (0..100).collect::<Vec<_>>());
}

#[tokio::test(start_paused = true)]
async fn damages_as_many_as_set_and_loses_none() {
    let network = MemoryNetwork::new(7);
    network.set_faults(Faults { damage: 0.3, ..Faults::default() });
    let (a, b) = (network.endpoint(addr(1)), network.endpoint(addr(2)));
    let whole = [0x55; 100];
    for _ in 0..1000 {
        send(&a, 2, &whole).await;
    }
    let got: Vec<_> = drain(&b).await.into_iter().map(|(_, data)| data).collect();
    assert_eq!(got.len(), 1000);
    let hurt: Vec<_> = got.iter().filter(|data| **data != whole).collect();
    assert!((200..400).contains(&hurt.len()), "{}", hurt.len());
    assert!(hurt.iter().any(|data| data.len() < 100));
    assert!(hurt.iter().any(|data| data.len() == 100));
    assert!(hurt.iter().any(|data| data.len() > 100));
}

#[tokio::test(start_paused = true)]
async fn damage_does_not_change_what_is_lost() {
    let faults = Faults { loss: 0.3, duplicate: 0.2, ..Faults::default() };
    let whole = run(9, faults, 200).await;
    let network = MemoryNetwork::new(9);
    network.set_faults(Faults { damage: 1.0, ..faults });
    let (a, b) = (network.endpoint(addr(1)), network.endpoint(addr(2)));
    for i in 0..200u16 {
        send(&a, 2, &i.to_be_bytes()).await;
    }
    assert_eq!(drain(&b).await.len(), whole.len());
}

#[tokio::test(start_paused = true)]
async fn the_same_seed_gives_the_same_run() {
    let faults = Faults { loss: 0.2, duplicate: 0.2, jitter: Duration::from_millis(50), ..Faults::default() };
    let first = run(42, faults, 200).await;
    assert_eq!(run(42, faults, 200).await, first);
    assert_ne!(run(43, faults, 200).await, first);
}

#[tokio::test(start_paused = true)]
async fn the_fate_on_one_link_does_not_depend_on_traffic_on_another() {
    let faults = Faults { loss: 0.5, ..Faults::default() };
    let alone = run(5, faults, 100).await;
    let network = MemoryNetwork::new(5);
    network.set_faults(faults);
    let (a, b, c) = (network.endpoint(addr(1)), network.endpoint(addr(2)), network.endpoint(addr(3)));
    for i in 0..100u16 {
        send(&c, 1, b"noise").await;
        send(&a, 2, &i.to_be_bytes()).await;
    }
    assert_eq!(numbers(&drain(&b).await), alone);
}

#[tokio::test(start_paused = true)]
async fn one_direction_can_be_cut_and_restored() {
    let network = MemoryNetwork::new(1);
    let (a, b) = (network.endpoint(addr(1)), network.endpoint(addr(2)));
    network.set_link_faults(addr(1), addr(2), Faults { loss: 1.0, ..Faults::default() });
    send(&a, 2, b"lost").await;
    send(&b, 1, b"back").await;
    assert_eq!(drain(&b).await, []);
    assert_eq!(drain(&a).await.len(), 1);
    network.set_faults(Faults::default());
    send(&a, 2, b"again").await;
    assert_eq!(drain(&b).await.len(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_new_endpoint_at_the_same_address_gets_nothing_old() {
    let network = MemoryNetwork::new(1);
    let (a, old) = (network.endpoint(addr(1)), network.endpoint(addr(2)));
    send(&a, 2, b"old").await;
    drop(old);
    send(&a, 2, b"nobody").await;
    let new = network.endpoint(addr(2));
    send(&a, 2, b"new").await;
    assert_eq!(drain(&new).await, [(addr(1), b"new".to_vec())]);
}

#[tokio::test(start_paused = true)]
async fn keeps_what_does_not_fit_into_one_batch_for_the_next() {
    let network = MemoryNetwork::new(1);
    let (a, b) = (network.endpoint(addr(1)), network.endpoint(addr(2)));
    let a = a.with_max_datagram_size(60_000);
    for i in 0..40u8 {
        send(&a, 2, &vec![i; 60_000]).await;
    }
    let got = drain(&b).await;
    assert_eq!(got.iter().map(|(_, data)| data[0]).collect::<Vec<_>>(), (0..40).collect::<Vec<_>>());
}

#[tokio::test(start_paused = true)]
async fn can_say_that_it_carries_as_little_as_the_radio() {
    let network = MemoryNetwork::new(1);
    assert_eq!(network.endpoint(addr(1)).max_datagram_size(), 1200);
    assert_eq!(network.endpoint(addr(2)).with_max_datagram_size(114).max_datagram_size(), 114);
}

#[tokio::test(start_paused = true)]
async fn drops_what_is_larger_than_it_carries() {
    let network = MemoryNetwork::new(1);
    let (a, b) = (network.endpoint(addr(1)).with_max_datagram_size(114), network.endpoint(addr(2)));
    send(&a, 2, &[1; 115]).await;
    send(&a, 2, &[2; 114]).await;
    assert_eq!(drain(&b).await, [(addr(1), vec![2; 114])]);
    assert!(a.max_segments() > 1);
}

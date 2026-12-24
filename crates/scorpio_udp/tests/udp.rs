//! The UDP transport on real sockets of this computer.

use std::net::SocketAddr;
use std::time::Duration;

use scorpio_udp::transport::{RecvBatch, Transmit, Transport};
use scorpio_udp::udp::{UdpConfig, UdpTransport};
use tokio::time::timeout;

fn bind(addr: &str) -> UdpTransport {
    UdpTransport::bind(addr.parse().unwrap(), UdpConfig::default()).unwrap()
}

fn bind_with_offload(addr: &str) -> UdpTransport {
    let config = UdpConfig { segmentation_offload: true, ..UdpConfig::default() };
    UdpTransport::bind(addr.parse().unwrap(), config).unwrap()
}

/// The datagrams that one call of the system brings, for each entry of it. More than one means that the sender did
/// not cut them.
async fn datagrams_in_each_entry(from: UdpTransport) -> Vec<usize> {
    let to = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let state = quinn_udp::UdpSocketState::new((&to).into()).unwrap();
    let transmit = Transmit { destination: to.local_addr().unwrap(), contents: &[7; 1000], segment_size: 100 };
    from.send(transmit).await.unwrap();
    let mut buffer = [0; 65_536];
    let mut entries = Vec::new();
    while entries.iter().sum::<usize>() < 10 {
        let mut meta = [quinn_udp::RecvMeta::default()];
        // Loopback delivers before the send returns
        state.recv((&to).into(), &mut [std::io::IoSliceMut::new(&mut buffer)], &mut meta).unwrap();
        entries.push(meta[0].len.div_ceil(meta[0].stride));
    }
    entries
}

async fn receive(at: &UdpTransport, count: usize) -> Vec<(SocketAddr, Vec<u8>)> {
    let mut batch = RecvBatch::new();
    let mut got = Vec::new();
    while got.len() < count {
        timeout(Duration::from_secs(5), at.recv(&mut batch)).await.expect("nothing arrived").unwrap();
        got.extend(batch.datagrams().map(|(from, data)| (from, data.to_vec())));
    }
    got
}

#[tokio::test]
async fn sends_and_receives_with_the_address_of_the_sender() {
    let (a, b) = (bind("127.0.0.1:0"), bind("127.0.0.1:0"));
    a.send(Transmit::single(b.local_addr(), b"hello")).await.unwrap();
    assert_eq!(receive(&b, 1).await, [(a.local_addr(), b"hello".to_vec())]);
}

#[tokio::test]
async fn many_datagrams_of_one_transmit_arrive_as_datagrams() {
    many_datagrams_arrive(bind("127.0.0.1:0")).await;
    many_datagrams_arrive(bind_with_offload("127.0.0.1:0")).await;
}

async fn many_datagrams_arrive(a: UdpTransport) {
    let b = bind("127.0.0.1:0");
    // More than the kernel takes in one call: 64 segments, and 65507 bytes.
    for (size, count) in [(100, 200), (1200, 150), (1472, 50)] {
        let mut contents = Vec::new();
        for i in 0..count {
            let length = if i + 1 == count { size / 2 } else { size };
            contents.extend(std::iter::repeat_n(i as u8, length));
        }
        a.send(Transmit { destination: b.local_addr(), contents: &contents, segment_size: size }).await.unwrap();
        let got = receive(&b, count).await;
        assert_eq!(got.len(), count);
        for (i, (_, data)) in got.iter().enumerate() {
            assert_eq!(data.len(), if i + 1 == count { size / 2 } else { size });
            assert!(data.iter().all(|&byte| byte == i as u8));
        }
    }
}

#[tokio::test]
async fn a_datagram_larger_than_allowed_is_not_cut() {
    let (a, b) = (bind("127.0.0.1:0"), bind("127.0.0.1:0"));
    a.send(Transmit::single(b.local_addr(), &[7; 3000])).await.unwrap();
    assert_eq!(receive(&b, 1).await[0].1.len(), 3000);
}

#[tokio::test]
async fn asks_for_a_larger_receive_buffer_than_the_default() {
    let default = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let default =
        quinn_udp::UdpSocketState::new((&default).into()).unwrap().recv_buffer_size((&default).into()).unwrap();
    assert!(bind("127.0.0.1:0").recv_buffer_size().unwrap() > default);
}

#[tokio::test]
async fn a_destination_that_cannot_be_reached_is_not_an_error() {
    let a = bind("127.0.0.1:0");
    for destination in ["8.8.8.8:9", "[::1]:9", "127.0.0.1:0"] {
        a.send(Transmit::single(destination.parse().unwrap(), b"x")).await.unwrap();
    }
    assert_eq!(a.lost_sends(), 3);
}

#[tokio::test]
async fn nothing_listening_at_the_destination_is_not_an_error() {
    let a = bind("127.0.0.1:0");
    let gone = bind("127.0.0.1:0").local_addr();
    let b = bind("127.0.0.1:0");
    for _ in 0..3 {
        a.send(Transmit::single(gone, b"x")).await.unwrap();
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    b.send(Transmit::single(a.local_addr(), b"still here")).await.unwrap();
    assert_eq!(receive(&a, 1).await[0].1, b"still here");
}

#[tokio::test]
async fn a_dual_stack_socket_speaks_plain_ipv4_addresses() {
    let Ok(any) = UdpTransport::bind("[::]:0".parse().unwrap(), UdpConfig::default()) else {
        eprintln!("skipped: this computer has no IPv6");
        return;
    };
    let v4 = bind("127.0.0.1:0");
    let destination = SocketAddr::from(([127, 0, 0, 1], any.local_addr().port()));
    v4.send(Transmit::single(destination, b"ping")).await.unwrap();
    let got = receive(&any, 1).await;
    assert_eq!(got[0].0, v4.local_addr());
    any.send(Transmit::single(got[0].0, b"pong")).await.unwrap();
    assert_eq!(receive(&v4, 1).await[0], (destination, b"pong".to_vec()));
}

#[tokio::test]
async fn a_port_in_use_cannot_be_bound() {
    let a = bind("127.0.0.1:0");
    assert!(UdpTransport::bind(a.local_addr(), UdpConfig::default()).is_err());
}

#[tokio::test]
async fn a_cancelled_receive_loses_nothing() {
    let (a, b) = (bind("127.0.0.1:0"), bind("127.0.0.1:0"));
    let mut batch = RecvBatch::new();
    assert!(timeout(Duration::from_millis(20), b.recv(&mut batch)).await.is_err());
    a.send(Transmit::single(b.local_addr(), b"after")).await.unwrap();
    assert_eq!(receive(&b, 1).await[0].1, b"after");
}

#[tokio::test]
async fn a_batch_holds_only_what_the_last_receive_brought() {
    let (a, b) = (bind("127.0.0.1:0"), bind("127.0.0.1:0"));
    let mut batch = RecvBatch::new();
    for text in [&b"first"[..], b"second"] {
        a.send(Transmit::single(b.local_addr(), text)).await.unwrap();
        timeout(Duration::from_secs(5), b.recv(&mut batch)).await.unwrap().unwrap();
        assert_eq!(batch.datagrams().collect::<Vec<_>>(), [(a.local_addr(), text)]);
    }
}

#[tokio::test]
async fn lost_sends_counts_datagrams_and_port_zero_keeps_the_batching() {
    let a = bind_with_offload("127.0.0.1:0");
    let before = a.max_segments();
    let destination = "127.0.0.1:0".parse().unwrap();
    a.send(Transmit { destination, contents: &[1; 250], segment_size: 100 }).await.unwrap();
    assert_eq!(a.lost_sends(), 3);
    assert_eq!(a.max_segments(), before);
}

#[tokio::test]
async fn a_cancelled_receive_leaves_no_old_datagrams_in_the_batch() {
    let (a, b) = (bind("127.0.0.1:0"), bind("127.0.0.1:0"));
    let mut batch = RecvBatch::new();
    a.send(Transmit::single(b.local_addr(), b"old")).await.unwrap();
    timeout(Duration::from_secs(5), b.recv(&mut batch)).await.unwrap().unwrap();
    assert!(timeout(Duration::from_millis(20), b.recv(&mut batch)).await.is_err());
    assert!(batch.is_empty(), "{batch:?}");
}

/// The network driver of the Jetson cuts them 8 bytes too short, without an error.
#[tokio::test]
async fn the_network_card_does_not_cut_datagrams_unless_asked_to() {
    let from = bind("127.0.0.1:0");
    assert_eq!(datagrams_in_each_entry(from).await, [1; 10]);
    // Shows that the check above can see it
    let from = bind_with_offload("127.0.0.1:0");
    if from.max_segments() > 1 {
        assert_eq!(datagrams_in_each_entry(from).await, [10]);
    }
}

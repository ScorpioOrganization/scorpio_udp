//! Datagrams over a UDP socket.
//!
//! On Linux many datagrams come from the kernel in one call (GRO and `recvmmsg`). They can also go to it in one call
//! (GSO), see [`UdpConfig::segmentation_offload`].
//! The kernel does not cut datagrams into IP fragments: one that is larger than the path allows is lost.

use std::io::{self, IoSliceMut};
use std::net::{IpAddr, SocketAddr, UdpSocket as StdUdpSocket};
use std::sync::atomic::{AtomicU64, Ordering};

use quinn_udp::{RecvMeta, UdpSockRef, UdpSocketState};
use tokio::io::unix::AsyncFd;
use tokio::io::Interest;

use crate::transport::{Patience, RecvBatch, Transmit, Transport, SLOTS, SLOT_SIZE};

/// The most bytes of datagrams one call takes.
const MAX_CALL_BYTES: usize = 65_507;

/// Settings of a UDP socket.
#[derive(Debug, Clone)]
pub struct UdpConfig {
    /// The receive buffer to ask for. The default of Linux, 208 kB, overflows when a large message arrives in one
    /// burst. The system gives at most `net.core.rmem_max`, see [`UdpTransport::recv_buffer_size`].
    pub recv_buffer_size: usize,
    /// The send buffer to ask for, at most `net.core.wmem_max`.
    pub send_buffer_size: usize,
    /// Hands many datagrams to the system in one call, and the network card may cut them apart (GSO). This saves CPU
    /// time with large messages. It is off by default, because some network drivers cut wrongly and report no error:
    /// the one of the Jetson AGX Orin (`nvethernet`) makes each datagram 8 bytes too short.
    pub segmentation_offload: bool,
}

impl Default for UdpConfig {
    fn default() -> Self {
        Self { recv_buffer_size: 4 << 20, send_buffer_size: 4 << 20, segmentation_offload: false }
    }
}

/// A UDP socket.
#[derive(Debug)]
pub struct UdpTransport {
    // Watched for datagrams to read only. Watching for room to send too would wake the program after every datagram.
    socket: AsyncFd<StdUdpSocket>,
    state: UdpSocketState,
    segmentation_offload: bool,
    address: SocketAddr,
    lost_sends: AtomicU64,
    receiving: Patience,
}

impl UdpTransport {
    /// Opens a socket on `address`. Has to be called inside a tokio runtime.
    pub fn bind(address: SocketAddr, config: UdpConfig) -> io::Result<Self> {
        let socket = StdUdpSocket::bind(address)?;
        let state = UdpSocketState::new(UdpSockRef::from(&socket))?;
        // A system that refuses a size keeps its own, which works too
        let _ = state.set_recv_buffer_size(UdpSockRef::from(&socket), config.recv_buffer_size);
        let _ = state.set_send_buffer_size(UdpSockRef::from(&socket), config.send_buffer_size);
        let address = socket.local_addr()?;
        // A socket owns its descriptor for as long as it lives, which is what the deprecation is about. The other
        // constructor needs `unsafe`.
        #[allow(deprecated)]
        let socket = AsyncFd::with_interest(socket, Interest::READABLE)?;
        Ok(Self {
            socket,
            state,
            segmentation_offload: config.segmentation_offload,
            address,
            lost_sends: AtomicU64::new(0),
            receiving: Patience::default(),
        })
    }

    /// The address of the socket, with the port the system chose when 0 was asked for.
    pub fn local_addr(&self) -> SocketAddr {
        self.address
    }

    /// The size of the receive buffer as the system reports it, which on Linux is twice what it can hold of data.
    pub fn recv_buffer_size(&self) -> io::Result<usize> {
        self.state.recv_buffer_size(UdpSockRef::from(self.socket.get_ref()))
    }

    /// Datagrams the system refused to send, for example without a route. To the protocol they are lost.
    pub fn lost_sends(&self) -> u64 {
        self.lost_sends.load(Ordering::Relaxed)
    }
}

/// The address in the family of the socket, or a socket for both IPv4 and IPv6 would not reach IPv4.
fn to_family_of(local: SocketAddr, address: SocketAddr) -> SocketAddr {
    match (local, address.ip()) {
        (SocketAddr::V6(_), IpAddr::V4(ip)) => SocketAddr::new(ip.to_ipv6_mapped().into(), address.port()),
        _ => address,
    }
}

/// Waits for room in the send buffer, through a second descriptor that is watched only while this waits.
async fn wait_for_room(socket: &StdUdpSocket) -> io::Result<()> {
    #[allow(deprecated)] // As in `UdpTransport::bind`
    let watched = AsyncFd::with_interest(socket.try_clone()?, Interest::WRITABLE)?;
    watched.writable().await.map(drop)
}

/// An IPv4 address as such, also when a socket for both families reports it as an IPv6 one.
pub(crate) fn canonical(address: SocketAddr) -> SocketAddr {
    match address.ip() {
        IpAddr::V6(ip) => match ip.to_ipv4_mapped() {
            Some(ip) => SocketAddr::new(ip.into(), address.port()),
            None => address,
        },
        IpAddr::V4(_) => address,
    }
}

impl Transport for UdpTransport {
    fn max_datagram_size(&self) -> usize {
        // What fits into an Ethernet frame
        if self.address.is_ipv4() {
            1472
        } else {
            1452
        }
    }

    fn max_segments(&self) -> usize {
        // Also without the offload: many packets from the core at once cost less, `send` cuts them
        self.state.max_gso_segments()
    }

    async fn send(&self, transmit: Transmit<'_>) -> io::Result<()> {
        let size = match transmit.segment_size {
            0 => transmit.contents.len(),
            size => size.min(transmit.contents.len()),
        }
        .max(1);
        if transmit.contents.is_empty() {
            return Ok(());
        }
        let destination = to_family_of(self.address, transmit.destination);
        let mut rest = transmit.contents;
        'calls: loop {
            let segments = match self.segmentation_offload {
                true => (MAX_CALL_BYTES / size).min(self.state.max_gso_segments()).max(1),
                false => 1,
            };
            let (now, later) = rest.split_at(rest.len().min(segments * size));
            let call = quinn_udp::Transmit {
                destination,
                ecn: None,
                contents: now,
                segment_size: (now.len() > size).then_some(size),
                src_ip: None,
            };
            loop {
                // The system accepts port 0 with an error that turns GSO off for good, so it does not get there
                let sent = if destination.port() == 0 {
                    Err(io::ErrorKind::InvalidInput.into())
                } else {
                    self.state.try_send(UdpSockRef::from(self.socket.get_ref()), &call)
                };
                // GSO was just turned off, for example for a network card without it: the same bytes go again, one by
                // one
                if sent.is_err() && now.len() > size && self.state.max_gso_segments() == 1 {
                    continue 'calls;
                }
                let waited = match sent {
                    Ok(()) => break,
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                        wait_for_room(self.socket.get_ref()).await
                    }
                    Err(error) => Err(error),
                };
                // No route, no such family, a full queue of the network card and the like: they pass, or the
                // connection times out
                if waited.is_err() {
                    self.lost_sends.fetch_add(now.len().div_ceil(size) as u64, Ordering::Relaxed);
                    break;
                }
            }
            rest = later;
            if rest.is_empty() {
                return Ok(());
            }
        }
    }

    async fn recv(&self, batch: &mut RecvBatch) -> io::Result<()> {
        // Before the wait, so that a dropped future leaves no old datagrams
        batch.clear();
        loop {
            let mut ready = self.socket.readable().await?;
            let mut meta = [RecvMeta::default(); SLOTS];
            let received = ready.try_io(|socket| {
                let mut slots = batch.buffer.as_chunks_mut::<SLOT_SIZE>().0.iter_mut();
                let mut buffers: [IoSliceMut<'_>; SLOTS] =
                    std::array::from_fn(|_| IoSliceMut::new(slots.next().map_or(&mut [], |slot| slot)));
                self.state.recv(UdpSockRef::from(socket.get_ref()), &mut buffers, &mut meta)
            });
            // `Err` means that there was nothing to read, and the next wait is for new datagrams
            let Ok(received) = received else {
                self.receiving.restore();
                continue;
            };
            let filled = match received {
                Ok(filled) => filled,
                Err(error) => {
                    self.receiving.endure(error).await?;
                    continue;
                }
            };
            self.receiving.restore();
            // Fewer than asked for: the queue is empty, which saves the call that would only find that out
            if filled < SLOTS {
                ready.clear_ready();
            }
            for (slot, meta) in meta.iter().enumerate().take(filled) {
                let from = canonical(meta.addr);
                let start = slot * SLOT_SIZE;
                let end = start + meta.len.min(SLOT_SIZE);
                let mut at = start;
                loop {
                    let next = end.min(at + meta.stride.max(1));
                    batch.entries.push((from, at..next));
                    at = next;
                    if at >= end {
                        break;
                    }
                }
            }
            if !batch.is_empty() {
                return Ok(());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // A full send buffer cannot be made on loopback, so this checks only the way through a second descriptor
    #[tokio::test]
    async fn waiting_for_room_returns_when_there_is_some() {
        let socket = StdUdpSocket::bind("127.0.0.1:0").unwrap();
        socket.set_nonblocking(true).unwrap();
        for _ in 0..3 {
            tokio::time::timeout(std::time::Duration::from_secs(5), wait_for_room(&socket)).await.unwrap().unwrap();
        }
    }

    // Not every computer that runs the tests has IPv6, so the two directions are also tested without a socket
    #[test]
    fn ipv4_addresses_go_through_a_dual_stack_socket_and_back() {
        let v4: SocketAddr = "10.0.0.1:5".parse().unwrap();
        let mapped: SocketAddr = "[::ffff:10.0.0.1]:5".parse().unwrap();
        let v6: SocketAddr = "[fe80::1%3]:5".parse().unwrap();
        let (any4, any6): (SocketAddr, SocketAddr) = ("0.0.0.0:1".parse().unwrap(), "[::]:1".parse().unwrap());
        assert_eq!(to_family_of(any6, v4), mapped);
        assert_eq!(to_family_of(any4, v4), v4);
        assert_eq!(to_family_of(any6, v6), v6);
        assert_eq!(canonical(mapped), v4);
        assert_eq!(canonical(v4), v4);
        assert_eq!(canonical(v6), v6);
    }

    #[tokio::test]
    async fn an_error_of_the_network_does_not_end_the_receiving() {
        let transport = UdpTransport::bind("127.0.0.1:0".parse().unwrap(), UdpConfig::default()).unwrap();
        let peer = StdUdpSocket::bind("127.0.0.1:0").unwrap();
        let address = peer.local_addr().unwrap();
        // A connected socket hears that nobody listens, which is the easiest error to make.
        transport.socket.get_ref().connect(address).unwrap();
        drop(peer);
        for _ in 0..3 {
            // It can also report the refusal of the one before.
            let _ = transport.socket.get_ref().send(&[1]);
            let mut batch = RecvBatch::new();
            let r = tokio::time::timeout(std::time::Duration::from_millis(50), transport.recv(&mut batch)).await;
            assert!(r.is_err(), "{r:?}");
        }
        let peer = StdUdpSocket::bind(address).unwrap();
        peer.send_to(&[7], transport.local_addr()).unwrap();
        let mut batch = RecvBatch::new();
        transport.recv(&mut batch).await.unwrap();
        assert_eq!(batch.datagrams().next().unwrap(), (address, &[7][..]));
    }

    /// Or two errors with a quiet hour between them would end everything.
    #[tokio::test]
    async fn an_empty_queue_shows_that_the_socket_works() {
        let transport = UdpTransport::bind("127.0.0.1:0".parse().unwrap(), UdpConfig::default()).unwrap();
        let peer = StdUdpSocket::bind("127.0.0.1:0").unwrap();
        // After so many it looks once more.
        for _ in 0..SLOTS {
            peer.send_to(&[1], transport.local_addr()).unwrap();
        }
        let mut batch = RecvBatch::new();
        transport.recv(&mut batch).await.unwrap();
        assert_eq!(batch.len(), SLOTS);
        transport.receiving.endure(io::ErrorKind::OutOfMemory.into()).await.unwrap();
        assert!(transport.receiving.is_worried());
        let r = tokio::time::timeout(std::time::Duration::from_millis(50), transport.recv(&mut batch)).await;
        assert!(r.is_err() && !transport.receiving.is_worried());
    }
}

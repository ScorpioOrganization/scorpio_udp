//! ScorpioUdp on tokio.
//!
//! Linux only.
//!
//! So far this crate has the transports: they move datagrams and know nothing about the protocol, which is in
//! `scorpio_udp_core`.
//!
//! - [`udp::UdpTransport`], a UDP socket
//! - [`radio::RadioTransport`], a pair of RFD radio modems on a serial port or a UART-Ethernet converter
//! - [`memory::MemoryNetwork`], a network inside the process that loses, repeats and delays datagrams, for tests

// The UDP transport relies on `recvmmsg`: it takes a receive of fewer datagrams than asked for to mean that none are
// left. Elsewhere one call returns one datagram.
#[cfg(not(target_os = "linux"))]
compile_error!("scorpio_udp runs on Linux only");

pub mod memory;
pub mod radio;
pub mod transport;
pub mod udp;

//! The two links to a modem: a serial port, here a pseudo terminal, and a converter, here a UDP socket.

mod common;

use std::net::{SocketAddr, UdpSocket};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use common::FakeLink;
use scorpio_udp::radio::link::{ByteLink, ConverterLink, SerialConfig, SerialLink};
use scorpio_udp::radio::{RadioConfig, RadioTransport};
use scorpio_udp::transport::{RecvBatch, Transmit, Transport};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::time::timeout;
use tokio_serial::{FlowControl, SerialPort, SerialStream};

const LIMIT: Duration = Duration::from_secs(10);

/// The modem side of a pseudo terminal and the path of the other side.
fn terminal() -> (SerialStream, String) {
    // Making a pair reads the name of the terminal from memory that all threads share
    static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(PoisonError::into_inner);
    let (modem, port) = SerialStream::pair().unwrap();
    let path = port.name().unwrap();
    (modem, path)
}

fn serial(device: &str) -> SerialConfig {
    SerialConfig { device: device.to_owned(), baud_rate: 115_200, hardware_flow_control: false }
}

async fn read_exactly(link: &impl ByteLink, count: usize) -> Vec<u8> {
    let mut got = Vec::new();
    let mut buffer = [0; 256];
    while got.len() < count {
        let read = timeout(LIMIT, link.read(&mut buffer)).await.expect("nothing to read").unwrap();
        assert_ne!(read, 0);
        got.extend_from_slice(&buffer[..read]);
    }
    got
}

#[tokio::test]
async fn a_serial_port_carries_every_byte_as_it_is() {
    let (mut modem, path) = terminal();
    let link = SerialLink::open(serial(&path)).await.unwrap();
    let bytes: Vec<u8> = (0..=255).collect();
    assert_eq!(link.try_write(&bytes).unwrap(), bytes.len());
    let mut got = vec![0; bytes.len()];
    timeout(LIMIT, modem.read_exact(&mut got)).await.unwrap().unwrap();
    assert_eq!(got, bytes);
    modem.write_all(&bytes).await.unwrap();
    assert_eq!(read_exactly(&link, bytes.len()).await, bytes);
}

#[tokio::test]
async fn a_serial_port_gets_the_speed_and_flow_control_asked_for() {
    for (baud_rate, hardware_flow_control, flow) in
        [(115_200, false, FlowControl::None), (230_400, true, FlowControl::Hardware)]
    {
        let (modem, path) = terminal();
        let config = SerialConfig { baud_rate, hardware_flow_control, ..serial(&path) };
        let _link = SerialLink::open(config).await.unwrap();
        // Both sides of a pseudo terminal share their settings
        assert_eq!((modem.baud_rate().unwrap(), modem.flow_control().unwrap()), (baud_rate, flow));
    }
}

#[tokio::test]
async fn a_serial_port_belongs_to_one_link() {
    let (_modem, path) = terminal();
    let first = SerialLink::open(serial(&path)).await.unwrap();
    assert!(SerialLink::open(serial(&path)).await.is_err());
    drop(first);
    SerialLink::open(serial(&path)).await.unwrap();
}

#[tokio::test]
async fn a_serial_port_that_disappears_ends_the_link() {
    let (modem, path) = terminal();
    let link = SerialLink::open(serial(&path)).await.unwrap();
    drop(modem);
    let read = timeout(LIMIT, link.read(&mut [0; 16])).await.unwrap();
    assert!(matches!(read, Err(_) | Ok(0)), "{read:?}");
}

#[tokio::test]
async fn a_full_serial_port_is_not_waited_for() {
    let (_modem, path) = terminal();
    let link = SerialLink::open(serial(&path)).await.unwrap();
    // Nobody reads the other side, so the buffer of the terminal fills up
    let mut full = false;
    for _ in 0..1000 {
        let written = link.try_write(&[1; 1024]).unwrap();
        full |= written < 1024;
    }
    assert!(full);
}

#[tokio::test]
async fn refuses_what_is_no_serial_port() {
    for device in ["", "/dev/null", "/dev/does-not-exist"] {
        assert!(SerialLink::open(serial(device)).await.is_err(), "{device}");
    }
}

#[test]
fn the_radio_works_over_a_real_serial_port() {
    // A simulated modem behind a pseudo terminal, with real time: about 3 s
    let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    runtime.block_on(async {
        let (mut port, path) = terminal();
        let modem = FakeLink::new();
        let behind = modem.clone();
        tokio::spawn(async move {
            let (mut to_modem, mut from_modem) = ([0; 256], [0; 256]);
            loop {
                tokio::select! {
                    read = port.read(&mut to_modem) => {
                        // An error while the other side is not open, before and after the link
                        match read {
                            Ok(read) => {
                                behind.try_write(&to_modem[..read]).unwrap();
                            },
                            Err(_) => tokio::time::sleep(Duration::from_millis(1)).await,
                        }
                    }
                    read = behind.read(&mut from_modem) => {
                        port.write_all(&from_modem[..read.unwrap()]).await.unwrap();
                    }
                }
            }
        });
        let link = SerialLink::open(serial(&path)).await.unwrap();
        let config = RadioConfig { byte_rate: 5000, ..RadioConfig::default() };
        let peer = config.peer;
        let radio = timeout(LIMIT, RadioTransport::open(link, config)).await.unwrap().unwrap();
        radio.send(Transmit::single(peer, b"out")).await.unwrap();
        modem.arrive(&scorpio_udp::radio::framing::encode_frame(b"in"));
        let mut batch = RecvBatch::new();
        timeout(LIMIT, radio.recv(&mut batch)).await.unwrap().unwrap();
        assert_eq!(batch.datagrams().next(), Some((peer, &b"in"[..])));
        // It crosses the terminal in its own time
        let out = scorpio_udp::radio::framing::encode_frame(b"out");
        timeout(LIMIT, async {
            while !modem.modem().to_air.ends_with(&out) {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .unwrap();
        radio.close().await;
    });
}

fn converter() -> (UdpSocket, SocketAddr) {
    let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
    socket.set_read_timeout(Some(LIMIT)).unwrap();
    let address = socket.local_addr().unwrap();
    (socket, address)
}

fn free_port() -> SocketAddr {
    converter().1
}

#[tokio::test]
async fn a_converter_link_is_a_stream_of_bytes_to_and_from_the_converter_only() {
    let (converter, converter_address) = converter();
    let local = free_port();
    let link = ConverterLink::open(converter_address, local).await.unwrap();
    assert_eq!(link.try_write(b"to the modem").unwrap(), 12);
    let mut buffer = [0; 64];
    let (count, from) = converter.recv_from(&mut buffer).unwrap();
    assert_eq!((&buffer[..count], from), (&b"to the modem"[..], local));
    UdpSocket::bind("127.0.0.1:0").unwrap().send_to(b"stranger", local).unwrap();
    converter.send_to(b"", local).unwrap();
    converter.send_to(b"from the modem", local).unwrap();
    assert_eq!(read_exactly(&link, 14).await, b"from the modem");
}

#[tokio::test]
async fn a_converter_that_is_not_there_is_not_an_error() {
    let link = ConverterLink::open(free_port(), free_port()).await.unwrap();
    for _ in 0..3 {
        assert_eq!(link.try_write(b"x").unwrap(), 1);
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(timeout(Duration::from_millis(50), link.read(&mut [0; 8])).await.is_err());
}

#[tokio::test]
async fn a_converter_link_needs_a_free_local_port_and_an_address() {
    let (_converter, converter_address) = converter();
    let (_holder, taken) = self::converter();
    assert!(ConverterLink::open(converter_address, taken).await.is_err());
    assert!(ConverterLink::open("127.0.0.1:0".parse().unwrap(), free_port()).await.is_err());
    assert!(ConverterLink::open(converter_address, "127.0.0.1:0".parse().unwrap()).await.is_err());
    let other_family = "[::1]:5".parse().unwrap();
    let error = ConverterLink::open(other_family, free_port()).await.unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
}

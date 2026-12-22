//! The two ways to reach a modem: a serial port of this computer, or a UART-Ethernet converter.

use std::future::Future;
use std::io::{self, Read, Write};
use std::net::{SocketAddr, UdpSocket};
use std::os::fd::{AsRawFd, RawFd};
use std::sync::{Mutex, MutexGuard, PoisonError};

use mio_serial::{ClearBuffer, FlowControl, SerialPort, SerialStream};
use tokio::io::unix::AsyncFd;
use tokio::io::Interest;

use crate::transport::Patience;

/// A stream of bytes to and from a modem.
pub trait ByteLink: Send + Sync + 'static {
    /// Waits for bytes and reads what there is, at least one. 0 means that the link is gone. Dropping the future early
    /// loses nothing.
    fn read(&self, buffer: &mut [u8]) -> impl Future<Output = io::Result<usize>> + Send;

    /// Writes without waiting. Returns how many bytes were taken, which is less than all when the link is full.
    /// Losing bytes in a passing problem is no error.
    fn try_write(&self, data: &[u8]) -> io::Result<usize>;

    /// Bytes written that have not left this computer, for links that can tell.
    fn unsent_bytes(&self) -> usize {
        0
    }
}

/// Settings of a serial port.
#[derive(Debug, Clone)]
pub struct SerialConfig {
    /// For example `/dev/ttyTHS1`.
    pub device: String,
    /// `SERIAL_SPEED` of the modem. Not the speed of the radio.
    pub baud_rate: u32,
    /// RTS/CTS, so that the modem can stop this side when its buffer is full. Needs both wires, and `RTSCTS` set to 1
    /// on the modem.
    pub hardware_flow_control: bool,
}

/// The open port. Only the descriptor is kept apart, so that the runtime can watch it while others use the port.
#[derive(Debug)]
struct Port {
    descriptor: RawFd,
    // Held only for single calls, which do not wait
    stream: Mutex<SerialStream>,
}

impl Port {
    fn stream(&self) -> MutexGuard<'_, SerialStream> {
        self.stream.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl AsRawFd for Port {
    fn as_raw_fd(&self) -> RawFd {
        self.descriptor
    }
}

/// Whether the speed the port reports is the one asked for. Some USB adapters report what their clock really gives,
/// such as 57554 for 57600.
fn is_speed(asked: u32, reported: u32) -> bool {
    u64::from(asked.abs_diff(reported)) * 50 <= u64::from(asked)
}

/// A modem on a serial port of this computer.
#[derive(Debug)]
pub struct SerialLink {
    // Watched for bytes to read only. Watching for room to write too would wake the program after every frame.
    port: AsyncFd<Port>,
}

impl SerialLink {
    /// Opens the port for this program alone. Has to be called inside a tokio runtime.
    pub async fn open(config: SerialConfig) -> io::Result<Self> {
        let invalid = |problem: String| io::Error::new(io::ErrorKind::InvalidInput, problem);
        if config.device.is_empty() || config.baud_rate == 0 {
            return Err(invalid("device or baud_rate of the serial port not set".to_owned()));
        }
        let flow_control = if config.hardware_flow_control { FlowControl::Hardware } else { FlowControl::None };
        // 8 bits without parity and raw bytes are the defaults. The port is locked against other programs.
        let builder = mio_serial::new(&config.device, config.baud_rate).flow_control(flow_control);
        let stream = SerialStream::open(&builder)?;
        // Setting them succeeds when it could change anything at all
        if !is_speed(config.baud_rate, stream.baud_rate()?) || stream.flow_control()? != flow_control {
            let asked = if config.hardware_flow_control { " with RTS/CTS" } else { "" };
            return Err(invalid(format!("{} does not support {} baud{asked}", config.device, config.baud_rate)));
        }
        stream.clear(ClearBuffer::All)?;
        let port = Port { descriptor: stream.as_raw_fd(), stream: Mutex::new(stream) };
        // `Port` owns its descriptor for as long as it lives, which is what the deprecation is about. The other
        // constructor needs `unsafe`.
        #[allow(deprecated)]
        let port = AsyncFd::with_interest(port, Interest::READABLE)?;
        Ok(Self { port })
    }
}

impl Drop for SerialLink {
    fn drop(&mut self) {
        let port = self.port.get_ref().stream();
        // A modem that stopped the port would make closing wait 30 s for the bytes to leave
        if port.bytes_to_write().is_ok_and(|unsent| unsent > 0) {
            let _ = port.clear(ClearBuffer::Output);
        }
    }
}

impl ByteLink for SerialLink {
    async fn read(&self, buffer: &mut [u8]) -> io::Result<usize> {
        loop {
            let mut ready = self.port.readable().await?;
            if let Ok(read) = ready.try_io(|port| port.get_ref().stream().read(buffer)) {
                return read;
            }
        }
    }

    fn try_write(&self, data: &[u8]) -> io::Result<usize> {
        match self.port.get_ref().stream().write(data) {
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => Ok(0),
            result => result,
        }
    }

    fn unsent_bytes(&self) -> usize {
        self.port.get_ref().stream().bytes_to_write().map_or(0, |bytes| bytes as usize)
    }
}

/// A modem on a UART-Ethernet converter in UDP client mode, such as the USR-TCP232-E2. A datagram between here and the
/// converter is a piece of the byte stream of its serial port, cut anywhere.
#[derive(Debug)]
pub struct ConverterLink {
    // Watched for datagrams to read only, as the serial port is
    socket: AsyncFd<UdpSocket>,
    converter: SocketAddr,
    receiving: Patience,
}

impl ConverterLink {
    /// `converter` is its address and "local port". `local` is the address to listen on with the "remote port" in its
    /// settings. Has to be called inside a tokio runtime.
    pub async fn open(converter: SocketAddr, local: SocketAddr) -> io::Result<Self> {
        let same_family = converter.is_ipv4() == local.is_ipv4();
        if converter.port() == 0 || converter.ip().is_unspecified() || local.port() == 0 || !same_family {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "address or port of the converter link not set, or of two families",
            ));
        }
        let socket = UdpSocket::bind(local)?;
        socket.set_nonblocking(true)?;
        // As for the serial port
        #[allow(deprecated)]
        let socket = AsyncFd::with_interest(socket, Interest::READABLE)?;
        Ok(Self { socket, converter, receiving: Patience::default() })
    }
}

impl ByteLink for ConverterLink {
    async fn read(&self, buffer: &mut [u8]) -> io::Result<usize> {
        loop {
            let mut ready = self.socket.readable().await?;
            let received = ready.try_io(|socket| socket.get_ref().recv_from(buffer));
            if let Ok(Err(error)) = received {
                self.receiving.endure(error).await?;
                continue;
            }
            self.receiving.restore();
            if let Ok(Ok((count, from))) = received {
                if from == self.converter && count > 0 {
                    return Ok(count);
                }
            }
        }
    }

    fn try_write(&self, data: &[u8]) -> io::Result<usize> {
        match self.socket.get_ref().send_to(data, self.converter) {
            Ok(count) => Ok(count),
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => Ok(0),
            // No route and the like pass, or the connection times out
            Err(_) => Ok(data.len()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_speed_within_two_percent_is_the_one_asked_for() {
        assert!(is_speed(57_600, 57_600) && is_speed(57_600, 57_554) && is_speed(115_200, 117_000));
        assert!(!is_speed(57_600, 38_400) && !is_speed(57_600, 60_000) && !is_speed(115_200, 0));
    }

    #[tokio::test]
    async fn an_error_of_the_network_does_not_end_a_converter_link() {
        let converter = UdpSocket::bind("127.0.0.1:0").unwrap();
        let address = converter.local_addr().unwrap();
        let local = UdpSocket::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
        let link = ConverterLink::open(address, local).await.unwrap();
        // A connected socket hears that nobody listens, which is the easiest error to make.
        link.socket.get_ref().connect(address).unwrap();
        drop(converter);
        link.socket.get_ref().send(&[1]).unwrap();
        let mut buffer = [0; 10];
        let r = tokio::time::timeout(std::time::Duration::from_millis(50), link.read(&mut buffer)).await;
        assert!(r.is_err(), "{r:?}");
        let converter = UdpSocket::bind(address).unwrap();
        converter.send_to(&[7, 8], local).unwrap();
        assert_eq!(link.read(&mut buffer).await.unwrap(), 2);
        assert_eq!(buffer[..2], [7, 8]);
        // The next look finds nothing, which shows that the socket works.
        link.receiving.endure(io::ErrorKind::OutOfMemory.into()).await.unwrap();
        assert!(link.receiving.is_worried());
        let r = tokio::time::timeout(std::time::Duration::from_millis(50), link.read(&mut buffer)).await;
        assert!(r.is_err() && !link.receiving.is_worried());
    }
}

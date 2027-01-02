//! ScorpioUdp over a pair of RFD868x or RFD900x radio modems, see `docs/radio_modems.md`.

pub mod framing;
pub mod link;
mod modem;

use std::collections::BTreeMap;
use std::io;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use tokio::time::{sleep, Instant};

use crate::transport::{RecvBatch, Transmit, Transport};
use crate::udp::canonical;
use framing::{encode_frame, max_datagram_in, max_frame_size, FrameDecoder};
use link::ByteLink;

pub use modem::{read_modem, write_modem, ModemInfo};

/// What the transport needs to know about the radio.
#[derive(Debug, Clone)]
pub struct RadioConfig {
    /// `AIR_FRAMELEN` of the modem, the bytes it sends in one radio packet. A datagram with its framing has to fit
    /// into one, so 120 allows datagrams of 114 bytes.
    pub air_frame_size: usize,
    /// Bytes per second this side may send, framing included: what the radio can send on average, not the baud rate.
    /// Has to be set.
    pub byte_rate: u32,
    /// How long a datagram may take to leave, including the ones before it. One that would take longer is dropped.
    /// An idle link takes any.
    pub max_queue_time: Duration,
    /// The address of the peer. The link has no addresses and one peer, so any will do: it is the sender of everything
    /// received, and the only destination.
    pub peer: SocketAddr,
}

impl Default for RadioConfig {
    fn default() -> Self {
        Self {
            air_frame_size: 120,
            byte_rate: 0,
            max_queue_time: Duration::from_millis(200),
            peer: SocketAddr::from(([10, 0, 0, 1], 1)),
        }
    }
}

/// Why a radio could not be opened.
#[derive(Debug)]
pub enum OpenError {
    /// A value of the [`RadioConfig`] cannot work.
    Config(&'static str),
    /// The link to the modem failed.
    Link(io::Error),
    /// The modem does not answer. Is it powered and connected, and is the baud rate right?
    NoAnswer,
    /// The settings of the modem do not fit.
    Settings(String),
    /// The modem does not take this change.
    Refused(String),
}

impl std::fmt::Display for OpenError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Config(problem) => f.write_str(problem),
            Self::Link(error) => write!(f, "the link to the radio modem failed: {error}"),
            Self::NoAnswer => {
                f.write_str("the radio modem does not answer: is it powered and connected, and is the baud rate right?")
            }
            Self::Settings(problems) => write!(f, "the settings of the radio modem do not fit: {problems}"),
            Self::Refused(what) => write!(f, "the radio modem refuses {what}"),
        }
    }
}

impl std::error::Error for OpenError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Link(error) => Some(error),
            _ => None,
        }
    }
}

/// Counted since the radio was opened, for range tests and diagnostics.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RadioStatistics {
    /// Datagrams handed to the modem.
    pub sent: u64,
    /// Datagrams not sent: the link was busy, or they were too large or for another destination.
    pub dropped: u64,
    /// Datagrams received.
    pub received: u64,
    /// Received frames that were damaged, also anything else that is not a frame.
    pub corrupted: u64,
}

/// The most bytes of a datagram that is received, also when the peer has a larger air frame than this side.
const LARGEST_DATAGRAM: usize = 1472;

#[derive(Debug)]
struct Sending {
    /// When the link is done with everything sent so far
    busy_until: Instant,
    /// The link took only a part of the last frame
    unfinished_frame: bool,
}

#[derive(Debug, Default)]
struct Counts {
    sent: AtomicU64,
    dropped: AtomicU64,
    received: AtomicU64,
    corrupted: AtomicU64,
}

fn count(counter: &AtomicU64) {
    counter.fetch_add(1, Ordering::Relaxed);
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A radio modem as a transport. It sends every datagram as one frame and never splits or joins them.
///
/// The radio is slower than the computer. [`Transport::send`] never waits for it: a datagram that would leave later
/// than [`RadioConfig::max_queue_time`] is dropped. A sender waits with [`Transport::writable`] and only then decides
/// what to send, so that nothing is dropped and urgent data does not queue behind the rest.
#[derive(Debug)]
pub struct RadioTransport<L> {
    link: L,
    config: RadioConfig,
    max_datagram_size: usize,
    settings: BTreeMap<String, u64>,
    sending: Mutex<Sending>,
    decoder: Mutex<FrameDecoder>,
    counts: Counts,
}

impl<L: ByteLink> RadioTransport<L> {
    /// Asks the modem for its settings and checks them. Takes about 3 s, up to 15 s when it does not answer. The
    /// peer drops what reaches it of this.
    pub async fn open(link: L, config: RadioConfig) -> Result<Self, OpenError> {
        Self::check_config(&config)?;
        let info = read_modem(&link, false).await?;
        Self::with_modem(link, config, info)
    }

    fn check_config(config: &RadioConfig) -> Result<usize, OpenError> {
        if config.byte_rate == 0 {
            return Err(OpenError::Config("byte_rate of the radio is not set"));
        }
        if config.max_queue_time.is_zero() {
            return Err(OpenError::Config("max_queue_time of the radio has to be above zero"));
        }
        let max_datagram_size = max_datagram_in(config.air_frame_size).min(LARGEST_DATAGRAM);
        if max_datagram_size == 0 {
            return Err(OpenError::Config("air_frame_size of the radio is not enough for any datagram"));
        }
        Ok(max_datagram_size)
    }

    /// As [`RadioTransport::open`], with what [`read_modem`] just told about the modem.
    pub fn with_modem(link: L, config: RadioConfig, modem: ModemInfo) -> Result<Self, OpenError> {
        let max_datagram_size = Self::check_config(&config)?;
        modem::check(&modem.settings, config.air_frame_size)?;
        // Ends what the peer got of the commands, or it would take them for the start of the first frame
        link.try_write(&[0]).map_err(OpenError::Link)?;
        Ok(Self {
            link,
            // As `connect` writes it.
            config: RadioConfig { peer: canonical(config.peer), ..config },
            max_datagram_size,
            settings: modem.settings,
            sending: Mutex::new(Sending { busy_until: Instant::now(), unfinished_frame: false }),
            decoder: Mutex::new(FrameDecoder::new(LARGEST_DATAGRAM)),
            counts: Counts::default(),
        })
    }

    /// The settings the modem listed, by name.
    pub fn modem_settings(&self) -> &BTreeMap<String, u64> {
        &self.settings
    }

    /// Whether the modem may have encryption off, so that anyone with such a modem can listen and send commands: it
    /// said so, or it did not list the setting.
    pub fn is_unencrypted(&self) -> bool {
        self.settings.get("ENCRYPTION_LEVEL").is_none_or(|&level| level == 0)
    }

    /// The counts.
    pub fn statistics(&self) -> RadioStatistics {
        let read = |counter: &AtomicU64| counter.load(Ordering::Relaxed);
        RadioStatistics {
            sent: read(&self.counts.sent),
            dropped: read(&self.counts.dropped),
            received: read(&self.counts.received),
            corrupted: read(&self.counts.corrupted),
        }
    }

    /// Gives what was sent time to leave this computer, at most 100 ms, and closes the link.
    pub async fn close(self) {
        // Waiting cannot fail
        let _ = self.flush().await;
    }

    fn time_to_send(&self, bytes: usize) -> Duration {
        Duration::from_nanos((bytes as u64).saturating_mul(1_000_000_000) / u64::from(self.config.byte_rate))
    }

    /// How long a frame sent now would wait for the ones before it.
    fn queue_time(&self, sending: &Sending, now: Instant, unsent: usize) -> Duration {
        sending.busy_until.saturating_duration_since(now).max(self.time_to_send(unsent))
    }

    fn send_frame(&self, datagram: &[u8]) -> io::Result<()> {
        let frame = encode_frame(datagram);
        let duration = self.time_to_send(frame.len());
        let mut sending = lock(&self.sending);
        let now = Instant::now();
        let wait = self.queue_time(&sending, now, self.link.unsent_bytes());
        if !wait.is_zero() && wait + duration > self.config.max_queue_time {
            count(&self.counts.dropped);
            return Ok(());
        }
        // The end of an unfinished frame, so that only that one is lost and not this one with it
        if sending.unfinished_frame {
            if self.link.try_write(&[0])? == 0 {
                count(&self.counts.dropped);
                return Ok(());
            }
            sending.unfinished_frame = false;
        }
        let written = self.link.try_write(&frame)?;
        if written > 0 {
            sending.busy_until = now + wait + self.time_to_send(written);
        }
        sending.unfinished_frame = written > 0 && written < frame.len();
        count(if written == frame.len() { &self.counts.sent } else { &self.counts.dropped });
        Ok(())
    }
}

impl<L: ByteLink> Transport for RadioTransport<L> {
    fn max_datagram_size(&self) -> usize {
        self.max_datagram_size
    }

    fn datagram_overhead(&self) -> usize {
        max_frame_size(self.max_datagram_size) - self.max_datagram_size
    }

    async fn writable(&self) -> io::Result<()> {
        let duration = self.time_to_send(max_frame_size(self.max_datagram_size));
        let mut unsent_before = usize::MAX;
        let mut pause = duration;
        loop {
            let unsent = self.link.unsent_bytes();
            let wait = self.queue_time(&lock(&self.sending), Instant::now(), unsent);
            if wait.is_zero() || wait + duration <= self.config.max_queue_time {
                return Ok(());
            }
            // When not even one frame fits into the allowed time, only an idle link takes it
            let room = self.config.max_queue_time.saturating_sub(duration);
            let mut time = wait - room.min(wait);
            // A modem that stopped the port (RTS/CTS): nothing left since the last look, so look less and less often
            if unsent > 0 && unsent >= unsent_before {
                time = time.max(pause);
                pause = (pause * 2).min(Duration::from_secs(1));
            } else {
                pause = duration;
            }
            unsent_before = unsent;
            sleep(time).await;
        }
    }

    async fn flush(&self) -> io::Result<()> {
        let deadline = Instant::now() + Duration::from_millis(100);
        while self.link.unsent_bytes() > 0 && Instant::now() < deadline {
            sleep(Duration::from_millis(1)).await;
        }
        Ok(())
    }

    /// Datagrams that are empty, too large or for another address than the peer are dropped and counted.
    async fn send(&self, transmit: Transmit<'_>) -> io::Result<()> {
        for datagram in transmit.segments() {
            let fits = !datagram.is_empty() && datagram.len() <= self.max_datagram_size;
            if fits && transmit.destination == self.config.peer {
                self.send_frame(datagram)?;
            } else {
                count(&self.counts.dropped);
            }
        }
        Ok(())
    }

    async fn recv(&self, batch: &mut RecvBatch) -> io::Result<()> {
        let mut buffer = [0; 2048];
        batch.clear();
        loop {
            let read = self.link.read(&mut buffer).await?;
            if read == 0 {
                return Err(io::Error::new(io::ErrorKind::BrokenPipe, "the link to the radio modem is gone"));
            }
            let mut decoder = lock(&self.decoder);
            for &byte in &buffer[..read] {
                if let Some(datagram) = decoder.push(byte) {
                    // A batch holds far more than one read
                    if batch.push(self.config.peer, datagram) {
                        count(&self.counts.received);
                    }
                }
            }
            self.counts.corrupted.store(decoder.corrupted(), Ordering::Relaxed);
            if !batch.is_empty() {
                return Ok(());
            }
        }
    }
}

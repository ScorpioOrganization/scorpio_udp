//! The structs and constants of the header, and the way between them and the types of the crate. Every number that comes
//! from C is checked here.

#![allow(non_camel_case_types, missing_docs)] // They are named and explained in the header.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV6};
use std::num::NonZeroU64;

use scorpio_udp::endpoint::{
    Cause, Config, End, Ended, Event, Level, Params, Qos, Reason, SendError, Statistics, StreamConfig, StreamError,
    StreamEvent,
};
use scorpio_udp::udp::UdpConfig;

macro_rules! constants {
    ($($name:ident = $value:literal)*) => {
        $(pub const $name: u32 = $value;)*
        #[cfg(test)]
        pub(crate) const CONSTANTS: &[(&str, u32)] = &[$((stringify!($name), $name)),*];
    };
}

constants! {
    SUDP_OK = 0
    SUDP_INVALID = 1
    SUDP_PANIC = 2
    SUDP_SYSTEM = 3
    SUDP_EMPTY = 4
    SUDP_ENDED = 5
    SUDP_FULL = 6
    SUDP_TOO_LARGE = 7
    SUDP_CLOSED = 8
    SUDP_NOT_CONNECTED = 9
    SUDP_NUMBER_BUSY = 10
    SUDP_NOTHING_WAITS = 11

    SUDP_UNRELIABLE = 0
    SUDP_LATEST_ONLY = 1
    SUDP_RELIABLE_UNORDERED = 2
    SUDP_RELIABLE_ORDERED = 3
    SUDP_RELIABLE_LATEST_ONLY = 4

    SUDP_LEVEL_HIGH = 0
    SUDP_LEVEL_NORMAL = 1
    SUDP_LEVEL_LOW = 2

    SUDP_REASON_CLOSED = 0
    SUDP_REASON_NOT_ACCEPTING = 1
    SUDP_REASON_BUSY = 2
    SUDP_REASON_QOS_MISMATCH = 3
    SUDP_REASON_TIMEOUT = 4
    SUDP_REASON_REPLACED = 5
    SUDP_REASON_PROTOCOL_ERROR = 6
    SUDP_REASON_RESET = 7
    SUDP_REASON_REFUSED = 8
    SUDP_REASON_NONE = 255

    SUDP_CAUSE_CLOSED = 0
    SUDP_CAUSE_CLOSED_BY_PEER = 1
    SUDP_CAUSE_IDLE_TIMEOUT = 2
    SUDP_CAUSE_PEER_RESTARTED = 3
    SUDP_CAUSE_REPLACED = 4
    SUDP_CAUSE_PROTOCOL_ERROR = 5
    SUDP_CAUSE_SOCKET_ERROR = 6

    SUDP_END_CLOSED = 0
    SUDP_END_REFUSED = 1
    SUDP_END_PEER_RESET = 2
    SUDP_END_RESET = 3
    SUDP_END_QOS_MISMATCH = 4
    SUDP_END_TIMEOUT = 5
    SUDP_END_PROTOCOL_ERROR = 6
    SUDP_END_CONNECTION = 7

    SUDP_EVENT_CONNECTED = 0
    SUDP_EVENT_CONNECT_FAILED = 1
    SUDP_EVENT_ENDED = 2
    SUDP_EVENT_STREAM_ASKED = 3
    SUDP_EVENT_STREAM_WITHDRAWN = 4
    SUDP_EVENT_STREAM_OPENED = 5
    SUDP_EVENT_STREAM_PEER_CLOSES = 6
    SUDP_EVENT_STREAM_READABLE = 7
    SUDP_EVENT_STREAM_WRITABLE = 8
    SUDP_EVENT_STREAM_ENDED = 9
}

pub type sudp_status = u32;
pub type sudp_qos = u32;
pub type sudp_level = u32;

/// Enough for every address as text.
pub const SUDP_ADDRESS_TEXT: usize = 64;

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct sudp_address {
    pub ip: [u8; 16],
    pub scope_id: u32,
    pub port: u16,
    pub version: u8,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct sudp_config {
    pub idle_timeout_ms: u32,
    pub max_datagram: u16,
    pub max_ack_delay_ms: u16,
    pub accept_connections: u8,
    pub connect_timeout_us: u64,
    pub half_open_timeout_us: u64,
    pub open_timeout_us: u64,
    pub close_timeout_us: u64,
    pub initial_rtt_us: u64,
    pub max_rate: u64,
    pub max_connections: u32,
    pub max_half_open: u32,
    pub max_waiting_connections: u32,
    pub max_waiting_streams: u32,
    pub socket_recv_buffer: u32,
    pub socket_send_buffer: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct sudp_stream_config {
    pub buffer: u32,
    pub unsent: u32,
    pub window: u16,
    pub depth: u16,
    pub level: sudp_level,
    pub rate: u64,
    pub reassembly_timeout_us: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct sudp_event {
    pub kind: u32,
    pub qos: sudp_qos,
    pub connection: u64,
    pub unconfirmed: u64,
    pub end: u32,
    pub cause: u32,
    pub reason: u32,
    pub address: sudp_address,
    pub stream: u16,
    pub awaited: u8,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct sudp_statistics {
    pub round_trip_us: u64,
    pub variation_us: u64,
    pub sent: u64,
    pub sent_bytes: u64,
    pub acknowledged: u64,
    pub lost: u64,
    pub received: u64,
    pub received_bytes: u64,
    pub missing: u64,
    pub cut: u64,
}

#[repr(C)]
pub struct sudp_message {
    pub data: *mut u8,
    pub size: usize,
    pub capacity: usize,
}

pub(crate) fn statistics_to_c(s: &Statistics) -> sudp_statistics {
    let Statistics {
        round_trip,
        variation,
        sent,
        sent_bytes,
        acknowledged,
        lost,
        received,
        received_bytes,
        missing,
        cut,
    } = *s;
    // One of 0 was measured on a very short way and must not look like none.
    let round_trip_us = round_trip.map_or(0, |r| r.max(1));
    let variation_us = variation;
    sudp_statistics {
        round_trip_us,
        variation_us,
        sent,
        sent_bytes,
        acknowledged,
        lost,
        received,
        received_bytes,
        missing,
        cut,
    }
}

pub(crate) fn address_to_c(address: SocketAddr) -> sudp_address {
    let mut c = sudp_address { port: address.port(), ..sudp_address::default() };
    match address {
        SocketAddr::V4(a) => {
            c.version = 4;
            c.ip[..4].copy_from_slice(&a.ip().octets());
        }
        SocketAddr::V6(a) => {
            c.version = 6;
            c.ip = a.ip().octets();
            c.scope_id = a.scope_id();
        }
    }
    c
}

pub(crate) fn address_from_c(c: &sudp_address) -> Option<SocketAddr> {
    match c.version {
        4 => {
            let [a, b, x, y, ..] = c.ip;
            Some(SocketAddr::new(IpAddr::V4(Ipv4Addr::new(a, b, x, y)), c.port))
        }
        6 => {
            let ip = Ipv6Addr::from(c.ip);
            // The driver names such a peer by its IPv4 address, so the answer to `connect` would never fit.
            Some(match ip.to_ipv4_mapped() {
                Some(ip) => SocketAddr::new(ip.into(), c.port),
                None => SocketAddrV6::new(ip, c.port, 0, c.scope_id).into(),
            })
        }
        _ => None,
    }
}

pub(crate) fn config_to_c(config: &Config, udp: &UdpConfig) -> sudp_config {
    let small = |n: usize| u32::try_from(n).unwrap_or(u32::MAX);
    sudp_config {
        idle_timeout_ms: config.params.idle_timeout_ms,
        max_datagram: config.params.max_datagram,
        max_ack_delay_ms: config.params.max_ack_delay_ms,
        accept_connections: config.accept.into(),
        connect_timeout_us: config.connect_timeout.unwrap_or(0),
        half_open_timeout_us: config.half_open_timeout,
        open_timeout_us: config.open_timeout,
        close_timeout_us: config.close_timeout,
        initial_rtt_us: config.initial_rtt,
        max_rate: config.max_rate.map_or(0, NonZeroU64::get),
        max_connections: small(config.max_connections),
        max_half_open: small(config.max_half_open),
        max_waiting_connections: small(config.max_waiting_connections),
        max_waiting_streams: small(config.max_waiting_streams),
        socket_recv_buffer: small(udp.recv_buffer_size),
        socket_send_buffer: small(udp.send_buffer_size),
    }
}

/// The ranges of [`Params`] are checked by the crate.
pub(crate) fn config_from_c(c: &sudp_config) -> Option<(Config, UdpConfig)> {
    let config = Config {
        params: Params {
            max_datagram: c.max_datagram,
            max_ack_delay_ms: c.max_ack_delay_ms,
            idle_timeout_ms: c.idle_timeout_ms,
        },
        accept: match c.accept_connections {
            0 => false,
            1 => true,
            _ => return None,
        },
        connect_timeout: (c.connect_timeout_us != 0).then_some(c.connect_timeout_us),
        half_open_timeout: c.half_open_timeout_us,
        open_timeout: c.open_timeout_us,
        close_timeout: c.close_timeout_us,
        initial_rtt: c.initial_rtt_us,
        max_rate: NonZeroU64::new(c.max_rate),
        max_connections: c.max_connections as usize,
        max_half_open: c.max_half_open as usize,
        max_waiting_connections: c.max_waiting_connections as usize,
        max_waiting_streams: c.max_waiting_streams as usize,
        ..Config::default()
    };
    let udp = UdpConfig {
        recv_buffer_size: c.socket_recv_buffer as usize,
        send_buffer_size: c.socket_send_buffer as usize,
        ..UdpConfig::default()
    };
    Some((config, udp))
}

pub(crate) fn stream_config_to_c(config: &StreamConfig) -> sudp_stream_config {
    sudp_stream_config {
        buffer: config.buffer,
        unsent: config.unsent,
        window: config.window,
        depth: config.depth,
        level: match config.level {
            Level::High => SUDP_LEVEL_HIGH,
            Level::Normal => SUDP_LEVEL_NORMAL,
            Level::Low => SUDP_LEVEL_LOW,
        },
        rate: config.rate.map_or(0, NonZeroU64::get),
        reassembly_timeout_us: config.reassembly_timeout,
    }
}

/// The other ranges are checked by the crate.
pub(crate) fn stream_config_from_c(c: &sudp_stream_config) -> Option<StreamConfig> {
    Some(StreamConfig {
        window: c.window,
        depth: c.depth,
        buffer: c.buffer,
        unsent: c.unsent,
        level: level_from_c(c.level)?,
        rate: NonZeroU64::new(c.rate),
        reassembly_timeout: c.reassembly_timeout_us,
    })
}

pub(crate) fn level_from_c(level: sudp_level) -> Option<Level> {
    match level {
        SUDP_LEVEL_HIGH => Some(Level::High),
        SUDP_LEVEL_NORMAL => Some(Level::Normal),
        SUDP_LEVEL_LOW => Some(Level::Low),
        _ => None,
    }
}

pub(crate) fn qos_from_c(qos: sudp_qos) -> Option<Qos> {
    match qos {
        SUDP_UNRELIABLE => Some(Qos::Unreliable),
        SUDP_LATEST_ONLY => Some(Qos::LatestOnly),
        SUDP_RELIABLE_UNORDERED => Some(Qos::ReliableUnordered),
        SUDP_RELIABLE_ORDERED => Some(Qos::ReliableOrdered),
        SUDP_RELIABLE_LATEST_ONLY => Some(Qos::ReliableLatestOnly),
        _ => None,
    }
}

pub(crate) fn qos_to_c(qos: Qos) -> u32 {
    match qos {
        Qos::Unreliable => SUDP_UNRELIABLE,
        Qos::LatestOnly => SUDP_LATEST_ONLY,
        Qos::ReliableUnordered => SUDP_RELIABLE_UNORDERED,
        Qos::ReliableOrdered => SUDP_RELIABLE_ORDERED,
        Qos::ReliableLatestOnly => SUDP_RELIABLE_LATEST_ONLY,
    }
}

pub(crate) fn reason_to_c(reason: Reason) -> u32 {
    match reason {
        Reason::Closed => SUDP_REASON_CLOSED,
        Reason::NotAccepting => SUDP_REASON_NOT_ACCEPTING,
        Reason::Busy => SUDP_REASON_BUSY,
        Reason::QosMismatch => SUDP_REASON_QOS_MISMATCH,
        Reason::Timeout => SUDP_REASON_TIMEOUT,
        Reason::Replaced => SUDP_REASON_REPLACED,
        Reason::ProtocolError => SUDP_REASON_PROTOCOL_ERROR,
        Reason::Reset => SUDP_REASON_RESET,
        Reason::Refused => SUDP_REASON_REFUSED,
    }
}

/// The cause and its reason.
pub(crate) fn cause_to_c(cause: Cause) -> (u32, u32) {
    match cause {
        Cause::Closed => (SUDP_CAUSE_CLOSED, SUDP_REASON_NONE),
        Cause::ClosedByPeer(reason) => (SUDP_CAUSE_CLOSED_BY_PEER, reason_to_c(reason)),
        Cause::IdleTimeout => (SUDP_CAUSE_IDLE_TIMEOUT, SUDP_REASON_NONE),
        Cause::PeerRestarted => (SUDP_CAUSE_PEER_RESTARTED, SUDP_REASON_NONE),
        Cause::Replaced => (SUDP_CAUSE_REPLACED, SUDP_REASON_NONE),
        Cause::ProtocolError => (SUDP_CAUSE_PROTOCOL_ERROR, SUDP_REASON_NONE),
        Cause::SocketError => (SUDP_CAUSE_SOCKET_ERROR, SUDP_REASON_NONE),
    }
}

/// The end, the cause of the connection and the reason.
pub(crate) fn end_to_c(end: Ended) -> (u32, u32, u32) {
    match end {
        Ended::Stream(End::Closed) => (SUDP_END_CLOSED, 0, SUDP_REASON_NONE),
        Ended::Stream(End::Refused(reason)) => (SUDP_END_REFUSED, 0, reason_to_c(reason)),
        Ended::Stream(End::PeerReset(reason)) => (SUDP_END_PEER_RESET, 0, reason_to_c(reason)),
        Ended::Stream(End::Reset) => (SUDP_END_RESET, 0, SUDP_REASON_NONE),
        Ended::Stream(End::QosMismatch) => (SUDP_END_QOS_MISMATCH, 0, SUDP_REASON_NONE),
        Ended::Stream(End::Timeout) => (SUDP_END_TIMEOUT, 0, SUDP_REASON_NONE),
        Ended::Stream(End::ProtocolError) => (SUDP_END_PROTOCOL_ERROR, 0, SUDP_REASON_NONE),
        Ended::Connection(cause) => {
            let (cause, reason) = cause_to_c(cause);
            (SUDP_END_CONNECTION, cause, reason)
        }
    }
}

pub(crate) fn send_error_to_c(error: SendError) -> sudp_status {
    match error {
        SendError::Full => SUDP_FULL,
        SendError::TooLarge => SUDP_TOO_LARGE,
        SendError::Closed => SUDP_CLOSED,
    }
}

pub(crate) fn stream_error_to_c(error: StreamError) -> sudp_status {
    match error {
        StreamError::NotConnected => SUDP_NOT_CONNECTED,
        StreamError::BadConfig => SUDP_INVALID,
        StreamError::NumberBusy => SUDP_NUMBER_BUSY,
        StreamError::NothingWaits => SUDP_NOTHING_WAITS,
    }
}

pub(crate) fn event_to_c(event: Event) -> sudp_event {
    let mut c = sudp_event { reason: SUDP_REASON_NONE, ..sudp_event::default() };
    match event {
        Event::Connected { address, connection, awaited } => {
            c.kind = SUDP_EVENT_CONNECTED;
            c.address = address_to_c(address);
            c.connection = connection.0;
            c.awaited = awaited.into();
        }
        Event::ConnectFailed { address, reason } => {
            c.kind = SUDP_EVENT_CONNECT_FAILED;
            c.address = address_to_c(address);
            c.reason = reason.map_or(SUDP_REASON_NONE, reason_to_c);
        }
        Event::Ended { connection, cause } => {
            c.kind = SUDP_EVENT_ENDED;
            c.connection = connection.0;
            (c.cause, c.reason) = cause_to_c(cause);
        }
        Event::Stream { connection, stream, event } => {
            c.connection = connection.0;
            c.stream = stream;
            c.kind = match event {
                StreamEvent::Asked { qos } => {
                    c.qos = qos_to_c(qos);
                    SUDP_EVENT_STREAM_ASKED
                }
                StreamEvent::Withdrawn => SUDP_EVENT_STREAM_WITHDRAWN,
                StreamEvent::Opened => SUDP_EVENT_STREAM_OPENED,
                StreamEvent::PeerCloses => SUDP_EVENT_STREAM_PEER_CLOSES,
                StreamEvent::Readable => SUDP_EVENT_STREAM_READABLE,
                StreamEvent::Writable => SUDP_EVENT_STREAM_WRITABLE,
                StreamEvent::Ended { end, unconfirmed } => {
                    (c.end, c.cause, c.reason) = end_to_c(end);
                    c.unconfirmed = unconfirmed as u64;
                    SUDP_EVENT_STREAM_ENDED
                }
            };
        }
    }
    c
}

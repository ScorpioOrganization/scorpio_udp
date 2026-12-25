//! What can only be checked from inside: the header against the code, and panics. The scenarios are in C++, in
//! `ros/scorpio_udp_ffi_test`.

use std::collections::BTreeMap;
use std::ffi::CStr;
use std::fmt::Debug;
use std::mem::{offset_of, size_of, zeroed};
use std::process::Command;
use std::ptr::{null, null_mut};
use std::time::{Duration, Instant};

use scorpio_udp::endpoint::{Cause, Config, End, Ended, Level, Qos, Reason, SendError, StreamConfig, StreamError};
use scorpio_udp::udp::UdpConfig;

use crate::guard::{panic_at, Place};
use crate::types::*;
use crate::*;

const HEADER: &str = include_str!("../include/scorpio_udp_ffi/scorpio_udp_ffi.h");

fn header_constants() -> BTreeMap<&'static str, u32> {
    HEADER
        .lines()
        .filter_map(|line| line.trim().strip_prefix("SUDP_").map(|_| line.trim()))
        .filter_map(|line| line.split_once(" = "))
        .map(|(name, value)| (name, value.trim_end_matches(',').parse().unwrap()))
        .collect()
}

#[test]
fn the_constants_of_the_header_are_those_of_the_code() {
    assert_eq!(header_constants(), CONSTANTS.iter().copied().collect());
}

/// `ClosedByPeer(..)` with the prefix `SUDP_CAUSE_` is `SUDP_CAUSE_CLOSED_BY_PEER`.
fn check_name(prefix: &str, value: impl Debug, number: u32) {
    let name = format!("{value:?}");
    let mut constant = prefix.to_string();
    for (i, c) in name.split('(').next().unwrap().chars().enumerate() {
        if c.is_uppercase() && i > 0 {
            constant.push('_');
        }
        constant.push(c.to_ascii_uppercase());
    }
    assert_eq!(header_constants().get(constant.as_str()), Some(&number), "{constant}");
}

#[test]
fn every_value_has_the_constant_with_its_name() {
    for qos in [Qos::Unreliable, Qos::LatestOnly, Qos::ReliableUnordered, Qos::ReliableOrdered, Qos::ReliableLatestOnly]
    {
        check_name("SUDP_", qos, qos_to_c(qos));
        assert_eq!(qos_from_c(qos_to_c(qos)), Some(qos));
    }
    for (level, number) in [(Level::High, 0), (Level::Normal, 1), (Level::Low, 2)] {
        check_name("SUDP_LEVEL_", level, number);
        assert_eq!(level_from_c(number), Some(level));
    }
    for reason in [
        Reason::Closed,
        Reason::NotAccepting,
        Reason::Busy,
        Reason::QosMismatch,
        Reason::Timeout,
        Reason::Replaced,
        Reason::ProtocolError,
        Reason::Reset,
        Reason::Refused,
    ] {
        check_name("SUDP_REASON_", reason, reason_to_c(reason));
        assert_eq!(cause_to_c(Cause::ClosedByPeer(reason)).1, reason_to_c(reason));
        assert_eq!(end_to_c(Ended::Stream(End::Refused(reason))).2, reason_to_c(reason));
        assert_eq!(end_to_c(Ended::Stream(End::PeerReset(reason))).2, reason_to_c(reason));
        assert_eq!(end_to_c(Ended::Connection(Cause::ClosedByPeer(reason))).2, reason_to_c(reason));
    }
    for cause in [
        Cause::Closed,
        Cause::ClosedByPeer(Reason::Closed),
        Cause::IdleTimeout,
        Cause::PeerRestarted,
        Cause::Replaced,
        Cause::ProtocolError,
        Cause::SocketError,
    ] {
        check_name("SUDP_CAUSE_", cause, cause_to_c(cause).0);
        let (end, c, _) = end_to_c(Ended::Connection(cause));
        assert_eq!((end, c), (SUDP_END_CONNECTION, cause_to_c(cause).0));
    }
    for end in [
        End::Closed,
        End::Refused(Reason::Busy),
        End::PeerReset(Reason::Reset),
        End::Reset,
        End::QosMismatch,
        End::Timeout,
        End::ProtocolError,
    ] {
        check_name("SUDP_END_", end, end_to_c(Ended::Stream(end)).0);
    }
    for error in [SendError::Full, SendError::TooLarge, SendError::Closed] {
        check_name("SUDP_", error, send_error_to_c(error));
    }
    for error in [StreamError::NotConnected, StreamError::NumberBusy, StreamError::NothingWaits] {
        check_name("SUDP_", error, stream_error_to_c(error));
    }
    assert_eq!(stream_error_to_c(StreamError::BadConfig), SUDP_INVALID);
    assert_eq!((qos_from_c(5), qos_from_c(259), level_from_c(3)), (None, None, None));
}

/// Compiles the header as C and asks where the fields are.
#[test]
fn the_structs_of_the_header_are_those_of_the_code() {
    let mut program =
        String::from("#include <scorpio_udp_ffi/scorpio_udp_ffi.h>\n#include <stdio.h>\nint main(void)\n{\n");
    let mut expected = String::new();
    macro_rules! compare {
        ($($name:ident { $($field:ident),* })*) => {$(
            program += concat!("printf(\"%zu\\n\", sizeof(", stringify!($name), "));\n");
            expected += &format!("{}\n", size_of::<$name>());
            $(
                program += concat!("printf(\"%zu\\n\", offsetof(", stringify!($name), ", ", stringify!($field), "));\n");
                expected += &format!("{}\n", offset_of!($name, $field));
            )*
            // Fails to compile when a field is missing here.
            #[allow(unused_variables)]
            let _ = |s: $name| { let $name { $($field),* } = s; };
        )*};
    }
    compare! {
        sudp_address { ip, scope_id, port, version }
        sudp_config {
            idle_timeout_ms, max_datagram, max_ack_delay_ms, accept_connections, connect_timeout_us,
            half_open_timeout_us, open_timeout_us, close_timeout_us, initial_rtt_us, max_rate, max_connections,
            max_half_open, max_waiting_connections, max_waiting_streams, socket_recv_buffer, socket_send_buffer
        }
        sudp_stream_config { buffer, unsent, window, depth, level, rate, reassembly_timeout_us }
        sudp_event {
            kind, qos, connection, unconfirmed, end, cause, reason, address, stream, awaited
        }
        sudp_statistics {
            round_trip_us, variation_us, sent, sent_bytes, acknowledged, lost, received, received_bytes, missing, cut
        }
        sudp_message { data, size, capacity }
    }
    program += "return 0;\n}\n";

    let dir = std::env::temp_dir().join(format!("sudp-layout-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("layout.c"), program).unwrap();
    let compiled = Command::new("cc")
        .args(["-std=c11", "-Wall", "-Wextra", "-Wpedantic", "-Werror", "-I"])
        .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/include"))
        .arg(dir.join("layout.c"))
        .arg("-o")
        .arg(dir.join("layout"))
        .status()
        .unwrap();
    assert!(compiled.success());
    let output = Command::new(dir.join("layout")).output().unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
    assert_eq!(String::from_utf8(output.stdout).unwrap(), expected);
}

#[test]
fn the_default_settings_are_those_of_the_crate() {
    let (config, stream) = unsafe {
        let (mut config, mut stream) = (zeroed(), zeroed());
        sudp_config_init(&mut config);
        sudp_stream_config_init(&mut stream);
        (config, stream)
    };
    let (ours, udp) = config_from_c(&config).unwrap();
    assert_eq!(format!("{ours:?}"), format!("{:?}", Config::default()));
    assert_eq!(format!("{udp:?}"), format!("{:?}", UdpConfig::default()));
    assert_eq!(stream_config_from_c(&stream), Some(StreamConfig::default()));
}

#[test]
fn every_setting_reaches_the_crate() {
    let mut c: sudp_config = unsafe { zeroed() };
    unsafe { sudp_config_init(&mut c) };
    c.idle_timeout_ms = 201;
    c.max_datagram = 202;
    c.max_ack_delay_ms = 203;
    c.accept_connections = 0;
    c.connect_timeout_us = 0;
    c.half_open_timeout_us = 204;
    c.open_timeout_us = 205;
    c.close_timeout_us = 206;
    c.initial_rtt_us = 207;
    c.max_rate = 208;
    c.max_connections = 209;
    c.max_half_open = 210;
    c.max_waiting_connections = 211;
    c.max_waiting_streams = 212;
    c.socket_recv_buffer = 213;
    c.socket_send_buffer = 214;
    let (ours, udp) = config_from_c(&c).unwrap();
    let text = format!("{ours:?} {udp:?}");
    for part in [
        "idle_timeout_ms: 201",
        "max_datagram: 202",
        "max_ack_delay_ms: 203",
        "accept: false",
        "connect_timeout: None",
        "half_open_timeout: 204",
        "open_timeout: 205",
        "close_timeout: 206",
        "initial_rtt: 207",
        "max_rate: Some(208)",
        "max_connections: 209",
        "max_half_open: 210",
        "max_waiting_connections: 211",
        "max_waiting_streams: 212",
        "recv_buffer_size: 213",
        "send_buffer_size: 214",
    ] {
        assert!(text.contains(part), "{part} in {text}");
    }
    c.accept_connections = 2;
    assert!(config_from_c(&c).is_none());

    let mut s: sudp_stream_config = unsafe { zeroed() };
    unsafe { sudp_stream_config_init(&mut s) };
    s.buffer = 1;
    s.unsent = 2;
    s.window = 3;
    s.depth = 4;
    s.level = SUDP_LEVEL_LOW;
    s.rate = 5;
    s.reassembly_timeout_us = 6;
    let expected = StreamConfig {
        window: 3,
        depth: 4,
        buffer: 1,
        unsent: 2,
        level: Level::Low,
        rate: std::num::NonZeroU64::new(5),
        reassembly_timeout: 6,
    };
    assert_eq!(stream_config_from_c(&s), Some(expected));
    s.level = 3;
    assert_eq!(stream_config_from_c(&s), None);
}

fn local(port: u16) -> sudp_address {
    address_to_c(([127, 0, 0, 1], port).into())
}

fn start() -> *mut sudp_endpoint {
    let mut endpoint = null_mut();
    assert_eq!(unsafe { sudp_start_udp(&local(0), null(), &mut endpoint, null_mut(), 0) }, SUDP_OK);
    assert!(!endpoint.is_null());
    endpoint
}

type Call = (&'static str, Box<dyn Fn(*mut sudp_endpoint) -> u32>);

/// Every function that has an endpoint, with arguments that are right.
fn calls() -> Vec<Call> {
    macro_rules! call {
        ($name:ident $(, $argument:expr)*) => {
            (stringify!($name), Box::new(|e: *mut sudp_endpoint| unsafe { $name(e $(, $argument)*) }) as Box<dyn Fn(_) -> u32>)
        };
    }
    vec![
        call!(sudp_local_address, &mut zeroed()),
        call!(sudp_error, [0; 10].as_mut_ptr(), 10),
        call!(sudp_connection_count, &mut 0),
        call!(sudp_dropped_datagrams, &mut 0),
        call!(sudp_connection_statistics, 1, &mut zeroed()),
        call!(sudp_next_event, 0, &mut zeroed()),
        call!(sudp_connect, &local(9)),
        call!(sudp_cancel, &local(9)),
        call!(sudp_close, 1),
        call!(sudp_abort, 1),
        call!(sudp_release, 1),
        call!(sudp_open, 1, 1, SUDP_RELIABLE_ORDERED, null()),
        call!(sudp_accept, 1, 1, null()),
        call!(sudp_refuse, 1, 1),
        call!(sudp_send, 1, 1, [1].as_ptr(), 1),
        call!(sudp_recv, 1, 1, &mut zeroed()),
        call!(sudp_close_stream, 1, 1),
        call!(sudp_reset_stream, 1, 1),
        call!(sudp_set_level, 1, 1, SUDP_LEVEL_HIGH),
        call!(sudp_set_rate, 1, 1, 1),
        call!(sudp_shutdown),
    ]
}

#[test]
fn the_lists_of_this_test_have_every_function() {
    let known = calls().iter().map(|c| c.0).collect::<Vec<_>>();
    let without_endpoint = [
        "sudp_address_parse",
        "sudp_address_format",
        "sudp_config_init",
        "sudp_stream_config_init",
        "sudp_start_udp",
        "sudp_free",
        "sudp_event_fd",
        "sudp_message_free",
    ];
    let mut in_header = 0;
    for line in HEADER.lines().filter(|l| !l.starts_with([' ', '/', '#', '}'])) {
        let Some((before, _)) = line.split_once('(') else { continue };
        let name = before.rsplit(' ').next().unwrap();
        if name.starts_with("sudp_") {
            in_header += 1;
            assert!(known.contains(&name) || without_endpoint.contains(&name), "{name} is not tested");
        }
    }
    assert_eq!(in_header, known.len() + without_endpoint.len());
}

#[test]
fn a_panic_in_any_call_stays_inside_and_breaks_the_endpoint() {
    for (name, call) in calls() {
        let endpoint = start();
        panic_at(Place::Call);
        assert_eq!(call(endpoint), SUDP_PANIC, "{name}");
        for (other, call) in calls() {
            assert_eq!(call(endpoint), SUDP_PANIC, "{other} after {name}");
        }
        unsafe {
            assert!(sudp_event_fd(endpoint) >= 0);
            sudp_free(endpoint);
        }
    }
}

#[test]
fn a_panic_without_an_endpoint_stays_inside() {
    unsafe {
        let mut endpoint = null_mut();
        let mut address = local(1);
        let mut text = [0; SUDP_ADDRESS_TEXT];
        panic_at(Place::Call);
        assert_eq!(sudp_start_udp(&address, null(), &mut endpoint, null_mut(), 0), SUDP_PANIC);
        assert!(endpoint.is_null());
        panic_at(Place::Call);
        assert_eq!(sudp_address_parse(c"1.2.3.4:5".as_ptr(), &mut address), SUDP_PANIC);
        panic_at(Place::Call);
        assert_eq!(sudp_address_format(&address, text.as_mut_ptr(), text.len()), SUDP_PANIC);
        panic_at(Place::Call);
        sudp_message_free(&mut zeroed());
        panic_at(Place::Call);
        sudp_config_init(&mut zeroed());
        panic_at(Place::Call);
        sudp_stream_config_init(&mut zeroed());
        endpoint = start();
        panic_at(Place::Call);
        assert_eq!(sudp_event_fd(endpoint), -1);
        panic_at(Place::Call);
        sudp_free(endpoint);
    }
}

#[test]
fn a_panic_wakes_a_thread_that_waits_for_events() {
    let endpoint = start();
    let address = endpoint as usize;
    let waiting =
        std::thread::spawn(move || unsafe { sudp_next_event(address as *mut sudp_endpoint, -1, &mut zeroed()) });
    std::thread::sleep(Duration::from_millis(50));
    panic_at(Place::Call);
    assert_eq!(unsafe { sudp_close(endpoint, 1) }, SUDP_PANIC);
    assert_eq!(waiting.join().unwrap(), SUDP_PANIC);
    unsafe { sudp_free(endpoint) };
}

/// `next` holds a lock when it panics.
#[test]
fn a_panic_while_looking_for_events_stays_inside() {
    let endpoint = start();
    let mut event = unsafe { zeroed() };
    panic_at(Place::Events);
    assert_eq!(unsafe { sudp_next_event(endpoint, 0, &mut event) }, SUDP_PANIC);
    assert_eq!(unsafe { sudp_next_event(endpoint, 0, &mut event) }, SUDP_PANIC);
    unsafe { sudp_free(endpoint) };
}

#[test]
fn a_panic_in_the_thread_of_the_endpoint_breaks_it() {
    let endpoint = start();
    let mut address = unsafe { zeroed() };
    unsafe { sudp_local_address(endpoint, &mut address) };
    let place = endpoint as usize;
    let waiting =
        std::thread::spawn(move || unsafe { sudp_next_event(place as *mut sudp_endpoint, 10_000, &mut zeroed()) });
    let sender = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    sender.send_to(crate::watched::PANIC, address_from_c(&address).unwrap()).unwrap();
    assert_eq!(waiting.join().unwrap(), SUDP_PANIC);
    for (name, call) in calls() {
        assert_eq!(call(endpoint), SUDP_PANIC, "{name}");
    }
    unsafe { sudp_free(endpoint) };
}

#[test]
fn a_broken_endpoint_can_still_close_its_socket() {
    let endpoint = start();
    let mut address = unsafe { zeroed() };
    unsafe { sudp_local_address(endpoint, &mut address) };
    panic_at(Place::Call);
    assert_eq!(unsafe { sudp_close(endpoint, 1) }, SUDP_PANIC);
    assert_eq!(unsafe { sudp_shutdown(endpoint) }, SUDP_PANIC);
    std::net::UdpSocket::bind(address_from_c(&address).unwrap()).unwrap();
    unsafe { sudp_free(endpoint) };
}

/// The driver names peers of a socket for both families by their IPv4 address.
#[test]
fn an_ipv4_address_inside_of_ipv6_is_one() {
    let mut address = unsafe { zeroed() };
    assert_eq!(unsafe { sudp_address_parse(c"[::ffff:1.2.3.4]:5".as_ptr(), &mut address) }, SUDP_OK);
    assert_eq!(address_from_c(&address), Some(([1, 2, 3, 4], 5).into()));
    let raw = sudp_address { version: 6, ..address_to_c("[::ffff:1.2.3.4]:5".parse().unwrap()) };
    assert_eq!(address_from_c(&raw), Some(([1, 2, 3, 4], 5).into()));
}

#[test]
fn null_is_refused_everywhere() {
    for (name, call) in calls() {
        assert_eq!(call(null_mut()), SUDP_INVALID, "{name}");
    }
    let e = start();
    unsafe {
        let (mut endpoint, mut address) = (null_mut(), local(0));
        let mut text = [1; 100];
        assert_eq!(sudp_start_udp(null(), null(), &mut endpoint, text.as_mut_ptr(), 100), SUDP_INVALID);
        assert_ne!(text[0], 0);
        assert_eq!(sudp_start_udp(&address, null(), null_mut(), null_mut(), 0), SUDP_INVALID);
        assert_eq!(sudp_address_parse(null(), &mut address), SUDP_INVALID);
        assert_eq!(sudp_address_parse(c"1.2.3.4:5".as_ptr(), null_mut()), SUDP_INVALID);
        assert_eq!(sudp_address_format(null(), text.as_mut_ptr(), 100), SUDP_INVALID);
        assert_eq!(sudp_address_format(&address, null_mut(), 100), SUDP_INVALID);
        sudp_config_init(null_mut());
        sudp_stream_config_init(null_mut());
        sudp_message_free(null_mut());
        sudp_free(null_mut());
        assert_eq!(sudp_event_fd(null()), -1);
        assert_eq!(sudp_local_address(e, null_mut()), SUDP_INVALID);
        assert_eq!(sudp_error(e, null_mut(), 5), SUDP_INVALID);
        assert_eq!(sudp_connection_count(e, null_mut()), SUDP_INVALID);
        assert_eq!(sudp_dropped_datagrams(e, null_mut()), SUDP_INVALID);
        assert_eq!(sudp_connection_statistics(e, 1, null_mut()), SUDP_INVALID);
        assert_eq!(sudp_connection_statistics(e, 1, &mut zeroed()), SUDP_NOT_CONNECTED);
        assert_eq!(sudp_next_event(e, 0, null_mut()), SUDP_INVALID);
        assert_eq!(sudp_connect(e, null()), SUDP_INVALID);
        assert_eq!(sudp_cancel(e, null()), SUDP_INVALID);
        assert_eq!(sudp_send(e, 1, 1, null(), 1), SUDP_INVALID);
        assert_eq!(sudp_recv(e, 1, 1, null_mut()), SUDP_INVALID);
        sudp_free(e);
    }
}

#[test]
fn wrong_numbers_are_refused() {
    let e = start();
    unsafe {
        assert_eq!(sudp_open(e, 1, 1, 5, null()), SUDP_INVALID);
        assert_eq!(sudp_set_level(e, 1, 1, 3), SUDP_INVALID);
        assert_eq!(sudp_send(e, 1, 1, [1].as_ptr(), usize::MAX), SUDP_INVALID);
        let mut stream = zeroed();
        sudp_stream_config_init(&mut stream);
        stream.level = 9;
        assert_eq!(sudp_open(e, 1, 1, 0, &stream), SUDP_INVALID);
        assert_eq!(sudp_accept(e, 1, 1, &stream), SUDP_INVALID);
        let wrong = sudp_address { version: 5, ..local(1) };
        assert_eq!(sudp_connect(e, &wrong), SUDP_INVALID);
        sudp_free(e);

        let mut endpoint = null_mut();
        for change in [
            (|c| c.max_datagram = 63) as fn(&mut sudp_config),
            |c| c.idle_timeout_ms = 199,
            |c| c.max_ack_delay_ms = 1001,
            |c| c.accept_connections = 7,
        ] {
            let mut config = zeroed();
            sudp_config_init(&mut config);
            change(&mut config);
            let mut text = [0; 200];
            let r = sudp_start_udp(&local(0), &config, &mut endpoint, text.as_mut_ptr(), text.len());
            assert_eq!(r, SUDP_INVALID);
            assert_ne!(text[0], 0, "there is a text");
            assert!(endpoint.is_null());
        }
    }
}

#[test]
fn addresses_as_text() {
    unsafe {
        let mut address = zeroed();
        for text in [c"192.168.1.2:5000", c"[::1]:65535", c"[fe80::1%3]:1"] {
            assert_eq!(sudp_address_parse(text.as_ptr(), &mut address), SUDP_OK);
            let mut back = [1; SUDP_ADDRESS_TEXT];
            assert_eq!(sudp_address_format(&address, back.as_mut_ptr(), back.len()), SUDP_OK);
            assert_eq!(CStr::from_ptr(back.as_ptr()), text);
            let length = text.to_bytes().len();
            assert_eq!(sudp_address_format(&address, back.as_mut_ptr(), length + 1), SUDP_OK);
            assert_eq!(sudp_address_format(&address, back.as_mut_ptr(), length), SUDP_INVALID);
            assert_eq!(sudp_address_format(&address, back.as_mut_ptr(), 0), SUDP_INVALID);
        }
        for text in [c"", c"localhost:1", c"1.2.3.4", c"1.2.3.4:65536", c"\xff:1"] {
            assert_eq!(sudp_address_parse(text.as_ptr(), &mut address), SUDP_INVALID);
        }
    }
    let longest = "[ffff:ffff:ffff:ffff:ffff:ffff:ffff:ffff%4294967295]:65535";
    assert!(longest.len() < SUDP_ADDRESS_TEXT);
    assert!(HEADER.contains(&format!("#define SUDP_ADDRESS_TEXT {SUDP_ADDRESS_TEXT}\n")));
}

#[test]
fn texts_are_cut_between_letters_and_always_end() {
    for (size, expected) in [(0, "????"), (1, ""), (2, "a"), (3, "a"), (4, "aż"), (9, "aż")] {
        let mut text = [b'?'; 9];
        text[4..].fill(0);
        unsafe { write_text(text.as_mut_ptr().cast(), size, "aż") };
        assert_eq!(CStr::from_bytes_until_nul(&text).unwrap().to_str().unwrap(), expected);
    }
}

#[test]
fn a_wait_lasts_as_long_as_asked() {
    let e = start();
    let mut event = unsafe { zeroed() };
    for ms in [0, 1, 80] {
        let start = Instant::now();
        assert_eq!(unsafe { sudp_next_event(e, ms, &mut event) }, SUDP_EMPTY);
        let took = start.elapsed();
        // With room for a busy computer.
        assert!(took >= Duration::from_millis(ms as u64) && took < Duration::from_secs(5), "{took:?}");
    }
    unsafe { sudp_free(e) };
}

#[test]
fn every_number_of_the_statistics_gets_to_its_place() {
    let mut s = scorpio_udp::endpoint::Statistics {
        round_trip: Some(1),
        variation: 2,
        sent: 3,
        sent_bytes: 4,
        acknowledged: 5,
        lost: 6,
        received: 7,
        received_bytes: 8,
        missing: 9,
        cut: 10,
    };
    let c = statistics_to_c(&s);
    assert_eq!([c.round_trip_us, c.variation_us, c.sent, c.sent_bytes, c.acknowledged, c.lost], [1, 2, 3, 4, 5, 6]);
    assert_eq!([c.received, c.received_bytes, c.missing, c.cut], [7, 8, 9, 10]);
    s.round_trip = Some(0);
    assert_eq!(statistics_to_c(&s).round_trip_us, 1);
    s.round_trip = None;
    assert_eq!(statistics_to_c(&s).round_trip_us, 0);
}

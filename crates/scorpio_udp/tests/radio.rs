//! The radio transport against a simulated modem. Time is paused, so the waits of the modem take no real time.

mod common;

use std::net::SocketAddr;
use std::time::Duration;

use common::FakeLink;
use scorpio_udp::radio::framing::encode_frame;
use scorpio_udp::radio::link::ByteLink;
use scorpio_udp::radio::{read_modem, write_modem, OpenError, RadioConfig, RadioStatistics, RadioTransport};
use scorpio_udp::transport::{RecvBatch, Transmit, Transport};
use tokio::time::{sleep, timeout, Instant};

type Radio = RadioTransport<FakeLink>;

fn peer() -> SocketAddr {
    RadioConfig::default().peer
}

fn config(byte_rate: u32) -> RadioConfig {
    RadioConfig { byte_rate, ..RadioConfig::default() }
}

async fn open(link: &FakeLink, byte_rate: u32) -> Radio {
    Radio::open(link.clone(), config(byte_rate)).await.unwrap()
}

/// A radio whose modem has sent nothing yet.
async fn radio(byte_rate: u32) -> (Radio, FakeLink) {
    let link = FakeLink::new();
    let radio = open(&link, byte_rate).await;
    link.modem().to_air.clear();
    (radio, link)
}

async fn send(radio: &Radio, datagram: &[u8]) {
    radio.send(Transmit::single(peer(), datagram)).await.unwrap();
}

async fn receive(radio: &Radio) -> Vec<Vec<u8>> {
    let mut batch = RecvBatch::new();
    let mut got = Vec::new();
    while let Ok(result) = timeout(Duration::from_secs(60), radio.recv(&mut batch)).await {
        result.unwrap();
        for (from, datagram) in batch.datagrams() {
            assert_eq!(from, peer());
            got.push(datagram.to_vec());
        }
    }
    got
}

async fn open_error(link: &FakeLink) -> String {
    match Radio::open(link.clone(), config(500)).await {
        Ok(_) => panic!("opened"),
        Err(error) => error.to_string(),
    }
}

#[tokio::test(start_paused = true)]
async fn reads_the_settings_and_returns_to_data() {
    let link = FakeLink::new();
    let start = Instant::now();
    let radio = open(&link, 500).await;
    assert!(start.elapsed() < Duration::from_secs(4), "{:?}", start.elapsed());
    assert_eq!(radio.modem_settings()["AIR_FRAMELEN"], 120);
    assert_eq!(radio.modem_settings()["NETID"], 25);
    assert!(!radio.is_unencrypted());
    assert!(!link.modem().command_mode);
    assert_eq!(radio.max_datagram_size(), 114);
    assert_eq!(radio.datagram_overhead(), 6);
}

#[tokio::test(start_paused = true)]
async fn reads_a_long_list_that_comes_as_one_datagram() {
    let link = FakeLink::new();
    link.modem().datagrams = true;
    let mut settings = vec![("SOME_RATHER_LONG_SETTING_NAME", 1); 30];
    settings.append(&mut link.modem().settings);
    link.modem().settings = settings;
    open(&link, 500).await;
}

#[tokio::test(start_paused = true)]
async fn never_writes_nothing() {
    // To a converter that would be an empty datagram in the pause before "+++"
    let link = FakeLink::new();
    open(&link, 500).await;
    assert_eq!(link.modem().empty_writes, 0);
}

#[tokio::test(start_paused = true)]
async fn waiting_for_a_stopped_modem_wakes_rarely() {
    // RTS/CTS holds the port: what was written stays
    // From 141 bytes on, a full frame more does not fit into the allowed 200 ms
    for unsent in [141, 160, 240, 2000] {
        let link = FakeLink::new();
        let radio = open(&link, 1300).await;
        link.modem().unsent = unsent;
        let before = link.modem().unsent_asked;
        assert!(timeout(Duration::from_secs(10), radio.writable()).await.is_err());
        let wakes = link.modem().unsent_asked - before;
        assert!(wakes <= 25, "{unsent}: {wakes}");
    }
}

#[tokio::test(start_paused = true)]
async fn flush_returns_as_soon_as_the_bytes_have_left() {
    let (radio, link) = radio(500).await;
    link.modem().unsent = 10;
    let start = Instant::now();
    let emptied = link.clone();
    tokio::spawn(async move {
        sleep(Duration::from_millis(20)).await;
        emptied.modem().unsent = 0;
    });
    radio.flush().await.unwrap();
    assert!(start.elapsed() >= Duration::from_millis(20) && start.elapsed() < Duration::from_millis(30));
}

#[tokio::test(start_paused = true)]
async fn a_huge_air_frame_is_no_panic() {
    let link = FakeLink::new();
    link.set("AIR_FRAMELEN", u64::MAX);
    let config = RadioConfig { air_frame_size: usize::MAX, ..config(500) };
    assert_eq!(Radio::open(link, config).await.unwrap().max_datagram_size(), 1472);
}

#[tokio::test(start_paused = true)]
async fn tries_again_when_the_modem_misses_the_escape() {
    let link = FakeLink::new();
    link.modem().missed_escapes = 2;
    open(&link, 500).await;
}

#[tokio::test(start_paused = true)]
async fn works_with_a_modem_that_was_left_in_command_mode() {
    let link = FakeLink::new();
    link.modem().command_mode = true;
    open(&link, 500).await;
    assert!(!link.modem().command_mode);
}

#[tokio::test(start_paused = true)]
async fn gives_up_on_a_modem_that_does_not_answer() {
    let link = FakeLink::new();
    link.modem().connected = false;
    let start = Instant::now();
    assert!(matches!(Radio::open(link, config(500)).await, Err(OpenError::NoAnswer)));
    assert!(start.elapsed() < Duration::from_secs(16), "{:?}", start.elapsed());
}

#[tokio::test(start_paused = true)]
async fn refuses_settings_that_do_not_fit() {
    let link = FakeLink::new();
    link.set("MAVLINK", 1);
    link.set("AIR_FRAMELEN", 100);
    let error = open_error(&link).await;
    assert!(error.contains("MAVLINK is 1") && error.contains("AIR_FRAMELEN is 100"), "{error}");

    let link = FakeLink::new();
    link.modem().settings.retain(|&(name, _)| name != "MAVLINK");
    let error = open_error(&link).await;
    assert!(error.contains("does not tell its MAVLINK"), "{error}");
}

#[tokio::test(start_paused = true)]
async fn says_when_encryption_is_off() {
    let link = FakeLink::new();
    link.set("ENCRYPTION_LEVEL", 0);
    assert!(open(&link, 500).await.is_unencrypted());
}

#[tokio::test(start_paused = true)]
async fn a_modem_that_does_not_tell_about_encryption_may_have_it_off() {
    let link = FakeLink::new();
    link.modem().settings.retain(|&(name, _)| name != "ENCRYPTION_LEVEL");
    assert!(open(&link, 500).await.is_unencrypted());
}

const KEY: &str = "0123456789abcdef0123456789abcdef";

#[tokio::test(start_paused = true)]
async fn reads_who_the_modem_is() {
    let link = FakeLink::new();
    let info = read_modem(&link, true).await.unwrap();
    assert_eq!(info.identity, "RFD SiK 3.64 on RFD900X2");
    assert_eq!(info.settings["NETID"], 25);
    // In any case, because firmware differs in it
    assert!(info.has_key("00112233445566778899aabbccddeeff") && !info.has_key(KEY));
    assert!(!format!("{info:?}").contains("AABB"), "{info:?}");
    assert!(!link.modem().command_mode);

    let info = read_modem(&link, false).await.unwrap();
    assert!(!info.has_key("00112233445566778899aabbccddeeff"), "nobody asked for it");
    link.modem().identity = "";
    assert_eq!(read_modem(&link, false).await.unwrap().identity, "");
}

#[tokio::test(start_paused = true)]
async fn changed_settings_are_there_after_the_restart() {
    let link = FakeLink::new();
    link.modem().missed_escapes = 1;
    write_modem(&link, &[("NETID", 7), ("SERIAL_SPEED", 115)], Some(KEY)).await.unwrap();
    assert_eq!(link.modem().saves, 1);
    assert!(!link.modem().command_mode);
    let info = read_modem(&link, true).await.unwrap();
    assert_eq!((info.settings["NETID"], info.settings["SERIAL_SPEED"]), (7, 115));
    assert!(info.has_key(KEY));
    // Nothing of it went on the air.
    let air = String::from_utf8_lossy(&link.modem().to_air).into_owned();
    assert!(!air.contains("ATS") && !air.contains(KEY), "{air}");
}

#[tokio::test(start_paused = true)]
async fn writes_to_a_modem_that_misses_the_escape() {
    let link = FakeLink::new();
    link.modem().missed_escapes = 1;
    write_modem(&link, &[("NETID", 7)], Some(KEY)).await.unwrap();
    assert_eq!(read_modem(&link, true).await.unwrap().settings["NETID"], 7);
    let air = String::from_utf8_lossy(&link.modem().to_air).into_owned();
    assert!(!air.contains("ATS") && !air.contains(KEY), "{air}");
}

#[tokio::test(start_paused = true)]
async fn the_key_never_goes_to_a_modem_that_sends_it_on() {
    let link = FakeLink::new();
    link.modem().missed_escapes = 100;
    let error = write_modem(&link, &[], Some(KEY)).await.unwrap_err();
    assert!(matches!(error, OpenError::NoAnswer), "{error}");
    assert!(!String::from_utf8_lossy(&link.modem().to_air).contains(KEY));
}

#[tokio::test(start_paused = true)]
async fn a_refused_value_changes_nothing() {
    let link = FakeLink::new();
    link.modem().refuses = vec!["RTSCTS"];
    let error = write_modem(&link, &[("NETID", 7), ("RTSCTS", 1)], None).await.unwrap_err();
    assert!(matches!(&error, OpenError::Refused(what) if what == "RTSCTS=1"), "{error}");
    assert_eq!(link.modem().saves, 0);
    assert_eq!(read_modem(&link, false).await.unwrap().settings["NETID"], 25);

    let error = write_modem(&link, &[("NOT_THERE", 1)], None).await.unwrap_err();
    assert!(matches!(error, OpenError::Refused(_)), "{error}");
}

#[tokio::test(start_paused = true)]
async fn a_modem_that_dies_while_it_is_written_is_an_error() {
    for last in ["ATS2", "AT&E", "AT&W"] {
        let link = FakeLink::new();
        link.modem().dies_at = Some(last);
        let error = write_modem(&link, &[("NETID", 7)], Some(KEY)).await.unwrap_err();
        assert!(matches!(error, OpenError::NoAnswer), "{last}: {error}");
        assert_eq!(read_modem(&link, false).await.unwrap().settings["NETID"], 25);
    }
}

#[tokio::test(start_paused = true)]
async fn changes_without_a_restart_do_not_count() {
    // The program was killed while it wrote, or "ATZ" got lost: the modem lists values that it does not use.
    let link = FakeLink::new();
    link.modem().command_mode = true;
    link.try_write(b"ATS2=7\r\n").unwrap();
    assert_eq!(link.modem().settings[2], ("NETID", 7));
    assert_eq!(read_modem(&link, false).await.unwrap().settings["NETID"], 25);
    assert!(!link.modem().command_mode);
}

#[tokio::test(start_paused = true)]
async fn works_with_a_modem_that_never_says_ok_to_the_escape() {
    let link = FakeLink::new();
    link.modem().says_no_ok = true;
    assert_eq!(read_modem(&link, false).await.unwrap().settings["NETID"], 25);
    assert!(!link.modem().command_mode);
}

#[tokio::test(start_paused = true)]
async fn a_damaged_list_does_not_change_another_setting() {
    // The number of NETID lost its end, with and without the line that has this number.
    for (right, saves) in [("S2:NETID", 1), ("S1:SERIAL_SPEED=57\r\nS2:NETID", 0)] {
        let link = FakeLink::new();
        link.modem().garbles = Some((right, "S1:NETID"));
        assert_eq!(write_modem(&link, &[("NETID", 7)], None).await.is_ok(), saves == 1, "{right}");
        assert_eq!(link.modem().saves, saves);
        let info = read_modem(&link, false).await.unwrap();
        assert_eq!((info.settings["SERIAL_SPEED"], info.settings["NETID"]), (57, if saves == 1 { 7 } else { 25 }));
    }
}

#[tokio::test(start_paused = true)]
async fn asks_again_for_a_key_that_got_lost() {
    let link = FakeLink::new();
    let key = link.modem().key.clone();
    link.modem().garbles = Some(("00112233", "0011223"));
    assert!(read_modem(&link, true).await.unwrap().has_key(&key));
}

#[tokio::test(start_paused = true)]
async fn opens_with_what_was_read_before() {
    let link = FakeLink::new();
    let info = read_modem(&link, false).await.unwrap();
    link.modem().to_air.clear();
    let radio = Radio::with_modem(link.clone(), config(500), info.clone()).unwrap();
    assert_eq!(radio.modem_settings()["NETID"], 25);
    assert_eq!(link.modem().to_air, [0]);

    link.set("MAVLINK", 1);
    let info = read_modem(&link, false).await.unwrap();
    assert!(matches!(Radio::with_modem(link, config(500), info), Err(OpenError::Settings(_))));
}

#[tokio::test(start_paused = true)]
async fn refuses_a_config_that_cannot_work_without_touching_the_modem() {
    for bad in [
        config(0),
        RadioConfig { max_queue_time: Duration::ZERO, ..config(500) },
        RadioConfig { air_frame_size: 6, ..config(500) },
    ] {
        let link = FakeLink::new();
        assert!(matches!(Radio::open(link.clone(), bad).await, Err(OpenError::Config(_))));
        assert!(link.modem().to_air.is_empty());
    }
}

#[tokio::test(start_paused = true)]
async fn carries_datagrams_both_ways() {
    let (a, b) = (FakeLink::new(), FakeLink::new());
    a.sends_to(&b);
    b.sends_to(&a);
    // One after the other: the second hears the commands of neither, the first hears those of the second
    let first = open(&a, 5000).await;
    let second = open(&b, 5000).await;
    send(&first, b"to the rover").await;
    send(&second, &[0; 114]).await;
    assert_eq!(receive(&second).await, [b"to the rover".to_vec()]);
    assert_eq!(receive(&first).await, [vec![0; 114]]);
    assert_eq!(first.statistics().sent, 1);
    assert_eq!(first.statistics().received, 1);
}

#[tokio::test(start_paused = true)]
async fn a_mapped_peer_is_the_ipv4_address() {
    let mapped = SocketAddr::new("::ffff:10.0.0.1".parse().unwrap(), 1);
    let config = RadioConfig { peer: mapped, ..config(5000) };
    let radio = Radio::open(FakeLink::new(), config).await.unwrap();
    radio.send(Transmit::single("10.0.0.1:1".parse().unwrap(), b"1")).await.unwrap();
    assert_eq!(radio.statistics().sent, 1);
}

#[tokio::test(start_paused = true)]
async fn finds_datagrams_however_the_bytes_are_cut() {
    for limit in [1, 3, usize::MAX] {
        let mut link = FakeLink::new();
        link.read_limit = limit;
        let radio = open(&link, 500).await;
        link.arrive(&[encode_frame(b"one"), encode_frame(b"two")].concat());
        link.arrive(b"noise");
        link.arrive(&[vec![0], encode_frame(b"three")].concat());
        assert_eq!(receive(&radio).await, [b"one".to_vec(), b"two".to_vec(), b"three".to_vec()], "limit {limit}");
        assert_eq!(radio.statistics().corrupted, 1);
    }
}

#[tokio::test(start_paused = true)]
async fn a_cancelled_receive_loses_nothing() {
    let (radio, link) = radio(500).await;
    let frame = encode_frame(b"in two parts");
    link.arrive(&frame[..5]);
    let mut batch = RecvBatch::new();
    assert!(timeout(Duration::from_millis(10), radio.recv(&mut batch)).await.is_err());
    link.arrive(&frame[5..]);
    assert_eq!(receive(&radio).await, [b"in two parts".to_vec()]);
}

#[tokio::test(start_paused = true)]
async fn drops_what_would_leave_too_late() {
    // A full frame takes 240 ms
    let link = FakeLink::new();
    let radio = Radio::open(link.clone(), RadioConfig { max_queue_time: Duration::from_millis(500), ..config(500) })
        .await
        .unwrap();
    link.modem().to_air.clear();
    for _ in 0..10 {
        send(&radio, &[1; 114]).await;
    }
    assert_eq!(radio.statistics(), RadioStatistics { sent: 2, dropped: 8, received: 0, corrupted: 0 });
    assert_eq!(link.modem().to_air.len(), 240);
    sleep(Duration::from_millis(480)).await;
    send(&radio, &[1; 114]).await;
    assert_eq!(radio.statistics().sent, 3);
}

#[tokio::test(start_paused = true)]
async fn an_idle_link_takes_a_frame_that_takes_longer_than_allowed() {
    let (radio, _link) = radio(100).await;
    send(&radio, &[1; 114]).await;
    assert_eq!(radio.statistics().sent, 1);
}

#[tokio::test(start_paused = true)]
async fn waits_until_the_link_has_room() {
    // A full frame takes 240 ms. In 500 ms two of them fit, so the next one waits until 260 ms are left of the 480.
    // In 200 ms not even one fits: the second is dropped and the next waits until the link is idle.
    for (max_queue_time, taken, wait) in [(500, 2, 220), (200, 1, 240)] {
        let link = FakeLink::new();
        let config = RadioConfig { max_queue_time: Duration::from_millis(max_queue_time), ..config(500) };
        let radio = Radio::open(link, config).await.unwrap();
        let start = Instant::now();
        radio.writable().await.unwrap();
        assert_eq!(start.elapsed(), Duration::ZERO);
        send(&radio, &[1; 114]).await;
        send(&radio, &[1; 114]).await;
        assert_eq!(radio.statistics().sent, taken);
        radio.writable().await.unwrap();
        assert_eq!(start.elapsed(), Duration::from_millis(wait));
        send(&radio, &[1; 114]).await;
        assert_eq!(radio.statistics().sent, taken + 1);
    }
}

#[tokio::test(start_paused = true)]
async fn counts_what_has_not_left_this_computer() {
    let (radio, link) = radio(500).await;
    link.modem().unsent = 1000;
    send(&radio, &[1; 114]).await;
    assert_eq!(radio.statistics().dropped, 1);
    let start = Instant::now();
    let emptied = link.clone();
    tokio::spawn(async move {
        sleep(Duration::from_secs(1)).await;
        emptied.modem().unsent = 0;
    });
    radio.writable().await.unwrap();
    assert!(start.elapsed() >= Duration::from_secs(1));
}

#[tokio::test(start_paused = true)]
async fn a_cut_frame_does_not_take_the_next_one_with_it() {
    let (radio, link) = radio(5000).await;
    link.modem().write_limit = 4;
    send(&radio, b"cut off").await;
    link.modem().write_limit = usize::MAX;
    send(&radio, b"whole").await;
    let air = std::mem::take(&mut link.modem().to_air);
    link.arrive(&air);
    assert_eq!(receive(&radio).await, [b"whole".to_vec()]);
    assert_eq!(radio.statistics().sent, 1);
    assert_eq!(radio.statistics().dropped, 1);
}

#[tokio::test(start_paused = true)]
async fn drops_what_it_cannot_carry() {
    let (radio, link) = radio(500).await;
    send(&radio, &[1; 115]).await;
    radio.send(Transmit::single("10.9.9.9:9".parse().unwrap(), b"x")).await.unwrap();
    assert_eq!(radio.statistics().dropped, 2);
    assert!(link.modem().to_air.is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_link_that_is_gone_is_an_error() {
    let (radio, link) = radio(500).await;
    link.unplug();
    assert!(radio.recv(&mut RecvBatch::new()).await.is_err());
    assert!(radio.send(Transmit::single(peer(), b"x")).await.is_err());
}

#[tokio::test(start_paused = true)]
async fn close_waits_a_moment_for_what_was_sent() {
    let (radio, link) = radio(500).await;
    link.modem().unsent = 10;
    let start = Instant::now();
    radio.close().await;
    assert_eq!(start.elapsed(), Duration::from_millis(100));
}

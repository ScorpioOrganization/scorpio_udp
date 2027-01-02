//! A simulated radio modem, like `test/network/fake_modem.hpp` of scorpio_utils.

// Each test binary uses a part of it
#![allow(dead_code)]

use std::io;
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::Duration;

use scorpio_udp::radio::link::ByteLink;
use tokio::sync::Notify;
use tokio::time::Instant;

const GUARD_TIME: Duration = Duration::from_secs(1);

/// The serial side of an RFD modem: what comes in goes on the air, "+++" between two pauses of a second switches to
/// commands, "ATI5" lists the settings and "ATO" switches back.
pub struct FakeModem {
    pub settings: Vec<(&'static str, u64)>,
    /// What "ATI" says, nothing when empty
    pub identity: &'static str,
    pub key: String,
    /// Changes of these are an "ERROR"
    pub refuses: Vec<&'static str>,
    /// Changes of these are an "OK" without an effect
    pub ignores: Vec<&'static str>,
    /// Loses its power when it gets this command
    pub dies_at: Option<&'static str>,
    /// Bytes get lost: in the next answer that has the first text, the second one is there instead
    pub garbles: Option<(&'static str, &'static str)>,
    /// How often "AT&W" wrote the settings
    pub saves: u32,
    /// What it has after a restart
    saved: Option<(Vec<(&'static str, u64)>, String)>,
    /// Deaf until then
    starting: Option<Instant>,
    pub command_mode: bool,
    /// Not there at all otherwise
    pub connected: bool,
    /// Takes "+++" without an "OK"
    pub says_no_ok: bool,
    /// Ignores this many "+++"
    pub missed_escapes: u32,
    /// Takes at most this many bytes of one write
    pub write_limit: usize,
    pub unsent: usize,
    /// Every read is one datagram of the converter: what does not fit is lost
    pub datagrams: bool,
    /// How often `unsent` was asked for
    pub unsent_asked: u64,
    /// Writes of nothing
    pub empty_writes: u32,
    /// The cable or the port is gone
    pub gone: bool,
    /// Where the bytes on the air arrive
    peer: Option<Peer>,
    pub to_air: Vec<u8>,
    to_host: Vec<u8>,
    command: String,
    last_byte: Option<Instant>,
    escapes: u32,
}

impl FakeModem {
    fn update(&mut self, now: Instant) {
        if self.escapes == 3 && self.last_byte.is_some_and(|last| now - last >= GUARD_TIME) {
            self.escapes = 0;
            if self.missed_escapes > 0 {
                self.missed_escapes -= 1;
            } else {
                self.command_mode = true;
                self.to_host.extend_from_slice(if self.says_no_ok { b"" } else { b"OK\r\n" });
            }
        }
    }

    /// What was not saved is lost.
    fn restart(&mut self) {
        if let Some((settings, key)) = self.saved.take() {
            (self.settings, self.key) = (settings, key);
        }
        self.command_mode = false;
        self.command.clear();
        self.escapes = 0;
        self.starting = Some(Instant::now() + Duration::from_millis(1500));
    }

    fn run_command(&mut self) {
        let command = std::mem::take(&mut self.command);
        if self.dies_at.is_some_and(|last| command.starts_with(last)) {
            self.dies_at = None;
            self.restart();
            return;
        }
        // Changes are lost at a restart unless they were saved
        if (command.starts_with("ATS") || command.starts_with("AT&E=")) && self.saved.is_none() {
            self.saved = Some((self.settings.clone(), self.key.clone()));
        }
        let said = self.to_host.len();
        match command.as_str() {
            "ATI" if !self.identity.is_empty() => {
                self.to_host.extend_from_slice(format!("{}\r\n", self.identity).as_bytes());
            }
            "AT&E?" => self.to_host.extend_from_slice(format!("{}\r\n", self.key).as_bytes()),
            "AT&W" => {
                self.saved = None;
                self.saves += 1;
                self.to_host.extend_from_slice(b"OK\r\n");
            }
            "ATZ" => self.restart(),
            set if set.starts_with("AT&E=") => {
                self.key = set[5..].to_owned();
                self.to_host.extend_from_slice(b"OK\r\n");
            }
            set if set.starts_with("ATS") && set.contains('=') => {
                let (number, value) = set[3..].split_once('=').unwrap();
                let (name, old) = &mut self.settings[number.parse::<usize>().unwrap()];
                let refused = self.refuses.contains(name);
                if !refused && !self.ignores.contains(name) {
                    *old = value.parse().unwrap();
                }
                self.to_host.extend_from_slice(if refused { b"ERROR\r\n" } else { b"OK\r\n" });
            }
            "ATI5" => {
                for (number, (name, value)) in self.settings.iter().enumerate() {
                    self.to_host.extend_from_slice(format!("S{number}:{name}={value}\r\n").as_bytes());
                }
            }
            "ATO" => self.command_mode = false,
            "" => {}
            _ => self.to_host.extend_from_slice(b"ERROR\r\n"),
        }
        let answer = String::from_utf8_lossy(&self.to_host[said..]).into_owned();
        if let Some((right, wrong)) = self.garbles.filter(|(right, _)| answer.contains(right)) {
            self.garbles = None;
            self.to_host.truncate(said);
            self.to_host.extend_from_slice(answer.replace(right, wrong).as_bytes());
        }
    }

    fn write(&mut self, data: &[u8]) {
        if !self.connected {
            return;
        }
        let now = Instant::now();
        if self.starting.is_some_and(|until| now < until) {
            return;
        }
        self.update(now);
        let mut air = Vec::new();
        for &byte in data {
            if self.command_mode {
                self.to_host.push(byte);
                if byte == b'\r' {
                    self.run_command();
                } else if byte != b'\n' {
                    self.command.push(char::from(byte));
                }
            } else {
                air.push(byte);
                let quiet_before = self.last_byte.is_none_or(|last| now - last >= GUARD_TIME);
                let escape = byte == b'+' && (self.escapes != 0 || quiet_before);
                self.escapes = if escape && self.escapes < 3 { self.escapes + 1 } else { 0 };
            }
            self.last_byte = Some(now);
        }
        self.to_air.extend_from_slice(&air);
        if let Some(peer) = self.peer.as_ref().and_then(Peer::link) {
            peer.arrive(&air);
        }
    }
}

/// A [`FakeLink`] that does not keep it alive, because two modems that know each other would never be freed.
struct Peer {
    modem: Weak<Mutex<FakeModem>>,
    changed: Weak<Notify>,
}

impl Peer {
    fn link(&self) -> Option<FakeLink> {
        Some(FakeLink { modem: self.modem.upgrade()?, changed: self.changed.upgrade()?, read_limit: usize::MAX })
    }
}

/// The link of the computer to a [`FakeModem`].
#[derive(Clone)]
pub struct FakeLink {
    modem: Arc<Mutex<FakeModem>>,
    changed: Arc<Notify>,
    /// At most this many bytes per read
    pub read_limit: usize,
}

impl FakeLink {
    pub fn new() -> Self {
        let modem = FakeModem {
            settings: vec![
                ("FORMAT", 47),
                ("SERIAL_SPEED", 57),
                ("NETID", 25),
                ("MAVLINK", 0),
                ("RTSCTS", 0),
                ("ENCRYPTION_LEVEL", 1),
                ("AIR_FRAMELEN", 120),
            ],
            identity: "RFD SiK 3.64 on RFD900X2",
            key: "00112233445566778899AABBCCDDEEFF".to_owned(),
            refuses: Vec::new(),
            ignores: Vec::new(),
            dies_at: None,
            garbles: None,
            saves: 0,
            saved: None,
            starting: None,
            command_mode: false,
            connected: true,
            says_no_ok: false,
            missed_escapes: 0,
            write_limit: usize::MAX,
            unsent: 0,
            datagrams: false,
            unsent_asked: 0,
            empty_writes: 0,
            gone: false,
            peer: None,
            to_air: Vec::new(),
            to_host: Vec::new(),
            command: String::new(),
            last_byte: None,
            escapes: 0,
        };
        Self { modem: Arc::new(Mutex::new(modem)), changed: Arc::new(Notify::new()), read_limit: usize::MAX }
    }

    pub fn modem(&self) -> MutexGuard<'_, FakeModem> {
        self.modem.lock().unwrap()
    }

    /// What this modem sends arrives at `peer`, as long as somebody else holds that one.
    pub fn sends_to(&self, peer: &FakeLink) {
        self.modem().peer = Some(Peer { modem: Arc::downgrade(&peer.modem), changed: Arc::downgrade(&peer.changed) });
    }

    pub fn set(&self, name: &str, value: u64) {
        for setting in &mut self.modem().settings {
            if setting.0 == name {
                setting.1 = value;
            }
        }
    }

    /// Bytes from the radio
    pub fn arrive(&self, bytes: &[u8]) {
        let mut modem = self.modem();
        if modem.connected && !modem.command_mode {
            modem.to_host.extend_from_slice(bytes);
        }
        drop(modem);
        self.changed.notify_one();
    }

    pub fn unplug(&self) {
        self.modem().gone = true;
        self.changed.notify_one();
    }
}

impl ByteLink for FakeLink {
    async fn read(&self, buffer: &mut [u8]) -> io::Result<usize> {
        loop {
            let escape_due = {
                let mut modem = self.modem();
                if modem.gone {
                    return Ok(0);
                }
                modem.update(Instant::now());
                let count = modem.to_host.len().min(buffer.len()).min(self.read_limit);
                if count > 0 {
                    buffer[..count].copy_from_slice(&modem.to_host[..count]);
                    let taken = if modem.datagrams { modem.to_host.len() } else { count };
                    modem.to_host.drain(..taken);
                    return Ok(count);
                }
                (modem.escapes == 3).then(|| modem.last_byte.map(|last| last + GUARD_TIME)).flatten()
            };
            match escape_due {
                Some(at) => tokio::select! {
                    () = self.changed.notified() => {}
                    () = tokio::time::sleep_until(at) => {}
                },
                None => self.changed.notified().await,
            }
        }
    }

    fn try_write(&self, data: &[u8]) -> io::Result<usize> {
        let mut modem = self.modem();
        if modem.gone {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        let count = data.len().min(modem.write_limit);
        modem.empty_writes += u32::from(data.is_empty());
        modem.write(&data[..count]);
        drop(modem);
        self.changed.notify_one();
        Ok(count)
    }

    fn unsent_bytes(&self) -> usize {
        let mut modem = self.modem();
        modem.unsent_asked += 1;
        modem.unsent
    }
}

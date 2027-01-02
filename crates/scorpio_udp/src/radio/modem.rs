//! The command mode of an RFD modem, in which it tells and changes its settings.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::time::Duration;

use tokio::time::{timeout_at, Instant};

use super::link::ByteLink;
use super::OpenError;

/// The names and values that the modem lists.
pub(super) type Settings = BTreeMap<String, u64>;

const MS: Duration = Duration::from_millis(1);
/// The modem takes "+++" for a command only when nothing is sent to it for a second before and after.
const GUARD_TIME: Duration = Duration::from_millis(1100);
/// For an answer of one line.
const SHORT: Duration = Duration::from_millis(100);
/// The manual says that "+++" can get missed.
const ATTEMPTS: u32 = 3;

/// What a modem tells about itself, see [`read_modem`].
#[derive(Clone)]
pub struct ModemInfo {
    /// The line with its firmware and its type, for example "RFD SiK 3.64 on RFD900X2". Empty when it does not say.
    pub identity: String,
    /// All settings by name, for example `MAX_FREQ`. The numbers differ between firmware versions.
    pub settings: BTreeMap<String, u64>,
    key: Option<String>,
}

impl ModemInfo {
    /// As if a modem had told this, for tests of programs that look at it.
    pub fn new(identity: String, settings: BTreeMap<String, u64>, key: Option<String>) -> Self {
        Self { identity, settings, key }
    }

    /// Whether this is the encryption key of the modem. `false` when [`read_modem`] did not ask for it.
    pub fn has_key(&self, key: &str) -> bool {
        self.key.as_ref().is_some_and(|own| own.eq_ignore_ascii_case(key))
    }
}

impl std::fmt::Debug for ModemInfo {
    /// Without the key.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Self { identity, settings, .. } = self;
        f.debug_struct("ModemInfo").field("identity", identity).field("settings", settings).finish_non_exhaustive()
    }
}

/// Reads until `duration` passed, the text is `complete`, or nothing came for `silence` after something did.
async fn read_text(
    link: &impl ByteLink,
    duration: Duration,
    complete: fn(&str) -> bool,
    silence: Duration,
) -> io::Result<String> {
    let mut text = Vec::new();
    // A converter sends what it has in one datagram, and what does not fit into the buffer is lost
    let mut buffer = [0; 2048];
    let deadline = Instant::now() + duration;
    let mut give_up = deadline;
    while Instant::now() < give_up {
        let Ok(count) = timeout_at(give_up, link.read(&mut buffer)).await else {
            break;
        };
        let count = count?;
        if count == 0 {
            return Err(io::Error::new(io::ErrorKind::BrokenPipe, "the link to the radio modem is gone"));
        }
        text.extend_from_slice(&buffer[..count]);
        if complete(&String::from_utf8_lossy(&text)) {
            break;
        }
        give_up = deadline.min(Instant::now() + silence);
    }
    Ok(String::from_utf8_lossy(&text).into_owned())
}

/// Sends a command and waits for its text, which has no end that all commands share.
async fn ask(link: &impl ByteLink, command: &str, duration: Duration, silence: Duration) -> io::Result<String> {
    link.try_write(format!("{command}\r\n").as_bytes())?;
    read_text(link, duration, |_| false, silence).await
}

/// Switches the modem to commands. Returns its settings, empty when it does not answer, and whether it was in data mode
/// before.
async fn enter(link: &impl ByteLink) -> io::Result<(Listed, bool)> {
    let between = 50 * MS;
    read_text(link, GUARD_TIME, |_| false, GUARD_TIME).await?;
    for _ in 0..2 {
        link.try_write(b"+")?;
        read_text(link, between, |_| false, between).await?;
    }
    link.try_write(b"+")?;
    let is_ok = |text: &str| text.contains("OK\r\n");
    let switched = is_ok(&read_text(link, GUARD_TIME + SHORT, is_ok, GUARD_TIME + SHORT).await?);
    // It can still be in command mode, when this program was killed there. "+++" is a wrong command then, and this
    // ends it, so the rest works without an "OK" too.
    ask(link, "", SHORT, SHORT).await?;
    Ok((list(link).await?, switched))
}

/// All settings, empty when the answer is damaged or missing.
async fn list(link: &impl ByteLink) -> io::Result<Listed> {
    // It takes 0.1 s at 57600 baud
    let settings = parse(&ask(link, "ATI5", 1500 * MS, 300 * MS).await?);
    let numbers: BTreeSet<u32> = settings.values().map(|(number, _)| *number).collect();
    // A number that lost a digit belongs to another setting
    Ok(if numbers.len() == settings.len() { settings } else { Listed::new() })
}

/// What was not saved is gone afterwards.
async fn restart(link: &impl ByteLink) -> io::Result<()> {
    ask(link, "ATZ", SHORT, SHORT).await?;
    read_text(link, 2000 * MS, |_| false, 2000 * MS).await.map(drop)
}

/// Switches back to data.
async fn leave(link: &impl ByteLink) -> io::Result<()> {
    ask(link, "ATO", SHORT, SHORT).await.map(drop)
}

/// The number and the value of each setting.
type Listed = BTreeMap<String, (u32, u64)>;

/// The settings in the answer to `ATI5`, lines like `S6:MAVLINK=0`. By name, because the numbers differ between
/// firmware versions. Whatever else is in the text (the echo of the command, data of the peer) is skipped.
fn parse(text: &str) -> Listed {
    text.split_inclusive('\r')
        // Without the end of the line the rest of the number may be missing
        .filter_map(|line| line.strip_suffix('\r'))
        .filter_map(|line| {
            let (before, value) = line.split_once('=')?;
            let (register, name) = before.rsplit_once(':')?;
            let number = &register[register.trim_end_matches(|c: char| c.is_ascii_digit()).len()..];
            let is_register = !number.is_empty() && register[..register.len() - number.len()].ends_with('S');
            let is_name = !name.is_empty()
                && name.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b"_/".contains(&b));
            (is_register && is_name).then(|| Some((name.to_owned(), (number.parse().ok()?, value.parse().ok()?))))?
        })
        .collect()
}

/// The line with the type of the modem in the answer to `ATI`, which also has the echo of the command.
fn find_identity(text: &str) -> String {
    let line = text.split(['\r', '\n']).map(str::trim).find(|line| line.contains("RFD") && line.contains(" on "));
    line.unwrap_or_default().to_owned()
}

/// The key in the answer to `AT&E?`, 32 or 64 digits.
fn find_key(text: &str) -> Option<String> {
    let is_key = |word: &&str| [32, 64].contains(&word.len()) && word.bytes().all(|b| b.is_ascii_hexdigit());
    text.split(|c: char| !c.is_ascii_alphanumeric()).find(is_key).map(str::to_owned)
}

/// Asks a modem for its type, its settings and, with `ask_key`, its encryption key. It is back in data mode
/// afterwards, and was restarted if it was in command mode before. Takes about 3 s, up to 15 s when it does not
/// answer. The peer gets some of this as data.
pub async fn read_modem(link: &impl ByteLink, ask_key: bool) -> Result<ModemInfo, OpenError> {
    let mut best = None;
    for attempt in 1..=ATTEMPTS {
        let info = async {
            let (listed, switched) = enter(link).await?;
            if !listed.is_empty() && !switched && attempt < ATTEMPTS {
                // Somebody was stopped there. The list may have changes that only count after a restart.
                // The last attempt takes a modem that never says "OK" as it is.
                restart(link).await?;
                return Ok(None);
            }
            let settings: Settings = listed.into_iter().map(|(name, (_, value))| (name, value)).collect();
            let (mut identity, mut key) = (String::new(), None);
            if !settings.is_empty() {
                identity = find_identity(&ask(link, "ATI", 1000 * MS, 200 * MS).await?);
                if ask_key {
                    key = find_key(&ask(link, "AT&E?", 1000 * MS, 200 * MS).await?);
                }
            }
            leave(link).await?;
            Ok(Some(ModemInfo { identity, settings, key }))
        };
        let Some(info) = info.await.map_err(OpenError::Link)? else {
            continue;
        };
        let has_key = !ask_key || info.key.is_some();
        let has_all = has_key && NEEDED.iter().all(|&name| info.settings.contains_key(name));
        if !info.settings.is_empty() {
            best = Some(info);
        }
        if has_all {
            break;
        }
    }
    best.ok_or(OpenError::NoAnswer)
}

/// Changes settings, by name, and the encryption key, saves them and restarts the modem. It is usable again after
/// about 2 s, and then [`read_modem`] tells whether it took everything.
///
/// A value that the modem does not take is [`OpenError::Refused`]. Then, and when the modem stops to answer, nothing is
/// saved. `SERIAL_SPEED` and `RTSCTS` change how this side has to talk to the modem.
pub async fn write_modem(link: &impl ByteLink, changes: &[(&str, u64)], key: Option<&str>) -> Result<(), OpenError> {
    let mut numbers = BTreeMap::new();
    for _ in 0..ATTEMPTS {
        // The answer also shows that the next commands do not go on the air as data. One of them has the key.
        (numbers, _) = enter(link).await.map_err(OpenError::Link)?;
        if !numbers.is_empty() {
            break;
        }
        leave(link).await.map_err(OpenError::Link)?;
    }
    if numbers.is_empty() {
        return Err(OpenError::NoAnswer);
    }
    let result = async {
        for &(name, value) in changes {
            let what = format!("{name}={value}");
            let Some((number, _)) = numbers.get(name) else {
                return Err(OpenError::Refused(what));
            };
            order(link, &format!("ATS{number}={value}"), &what).await?;
        }
        if let Some(key) = key {
            order(link, &format!("AT&E={key}"), "the encryption key").await?;
        }
        // One damaged list must not change how this side talks to the modem, or which peer it hears.
        let now = list(link).await.map_err(OpenError::Link)?;
        let value = |list: &Listed, name: &str| list.get(name).map(|(_, value)| *value);
        for &(name, wanted) in changes {
            if value(&now, name) != Some(wanted) {
                return Err(OpenError::Refused(format!("{name}={wanted}")));
            }
        }
        for name in KEPT.iter().filter(|name| changes.iter().all(|(changed, _)| changed != *name)) {
            if value(&now, name) != value(&numbers, name) {
                return Err(OpenError::Refused(format!("to keep its {name}")));
            }
        }
        order(link, "AT&W", "to save its settings").await
    };
    let result = result.await;
    // Also after an error: what was not saved is gone then
    restart(link).await.map_err(OpenError::Link)?;
    result
}

/// A command that the modem answers with "OK" or "ERROR". `what` is for the error.
async fn order(link: &impl ByteLink, command: &str, what: &str) -> Result<(), OpenError> {
    link.try_write(format!("{command}\r\n").as_bytes()).map_err(OpenError::Link)?;
    let is_answer = |text: &str| text.contains("OK\r\n") || text.contains("ERROR");
    // Writing the flash takes a moment
    let answer = read_text(link, 1500 * MS, is_answer, 1500 * MS).await.map_err(OpenError::Link)?;
    if answer.contains("ERROR") {
        Err(OpenError::Refused(what.to_owned()))
    } else if answer.contains("OK\r\n") {
        Ok(())
    } else {
        Err(OpenError::NoAnswer)
    }
}

/// Without the right ones nobody reaches the modem or its peer.
const KEPT: [&str; 3] = ["SERIAL_SPEED", "RTSCTS", "NETID"];

/// Settings that the transport cannot work without.
const NEEDED: [&str; 2] = ["AIR_FRAMELEN", "MAVLINK"];

/// Checks that the modem can be used with `air_frame_size`.
pub(super) fn check(settings: &Settings, air_frame_size: usize) -> Result<(), OpenError> {
    let mut problems = Vec::new();
    for name in NEEDED {
        if !settings.contains_key(name) {
            problems.push(format!("it does not tell its {name}"));
        }
    }
    if let Some(&length) = settings.get("AIR_FRAMELEN") {
        if length < air_frame_size as u64 {
            problems.push(format!("AIR_FRAMELEN is {length}, but air_frame_size of this side is {air_frame_size}"));
        }
    }
    if let Some(&mavlink) = settings.get("MAVLINK") {
        if mavlink != 0 {
            problems.push(format!("MAVLINK is {mavlink}, but it has to be 0 (raw data)"));
        }
    }
    if problems.is_empty() {
        Ok(())
    } else {
        Err(OpenError::Settings(problems.join("; ")))
    }
}

#[cfg(test)]
mod tests {
    use super::parse;

    #[test]
    fn takes_whole_settings_lines_only() {
        let text = "noise=5\r\nATI5\r\nS1:SERIAL_SPEED=57\r\n[2] S12:DUTY_CYCLE=100\r\n\x00\u{fffd}S3:MIN_FREQ=1\r\n\
                    S4:BAD=x\r\nX5:OTHER=1\r\nS:NONE=1\r\nS9:RTSCTS/X=0\r\nS13:CUT=12";
        let got: Vec<_> = parse(text).into_iter().collect();
        let expected =
            [("DUTY_CYCLE", (12, 100)), ("MIN_FREQ", (3, 1)), ("RTSCTS/X", (9, 0)), ("SERIAL_SPEED", (1, 57))];
        assert_eq!(got, expected.map(|(name, value)| (name.to_owned(), value)));
    }
}

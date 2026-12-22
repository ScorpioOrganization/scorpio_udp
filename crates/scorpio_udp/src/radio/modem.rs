//! The command mode of an RFD modem, in which it tells its settings.

use std::collections::BTreeMap;
use std::io;
use std::time::Duration;

use tokio::time::{timeout_at, Instant};

use super::link::ByteLink;
use super::OpenError;

/// The names and values that the modem lists.
pub(super) type Settings = BTreeMap<String, u64>;

/// Reads until `duration` passed, the text holds `end`, or nothing came for `silence` after something did.
async fn read_text(
    link: &impl ByteLink,
    duration: Duration,
    end: Option<&str>,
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
        if end.is_some_and(|end| String::from_utf8_lossy(&text).contains(end)) {
            break;
        }
        give_up = deadline.min(Instant::now() + silence);
    }
    Ok(String::from_utf8_lossy(&text).into_owned())
}

/// Asks the modem for its settings, empty when it does not answer. It is back in data mode afterwards.
async fn ask(link: &impl ByteLink) -> io::Result<Settings> {
    const MS: Duration = Duration::from_millis(1);
    // The modem takes "+++" for a command only when nothing is sent to it for a second before and after
    let pause = 1100 * MS;
    // Between the characters, and after a command that answers at once
    let (between, short) = (50 * MS, 100 * MS);
    // What to send, how long to read after that, what ends it earlier, and the silence that does
    let steps = [
        ("", pause, None, pause),
        ("+", between, None, between),
        ("+", between, None, between),
        ("+", pause + short, Some("OK\r\n"), pause + short),
        // It can still be in command mode, when this program was killed there. "+++" is a wrong command then, and this
        // ends it, so the rest works without an "OK" too.
        ("\r\n", short, None, short),
        // The list takes 0.1 s at 57600 baud
        ("ATI5\r\n", 1500 * MS, None, 300 * MS),
    ];
    let mut answer = String::new();
    for (send, wait, end, silence) in steps {
        if !send.is_empty() {
            link.try_write(send.as_bytes())?;
        }
        answer = read_text(link, wait, end, silence).await?;
    }
    link.try_write(b"ATO\r\n")?;
    read_text(link, short, None, short).await?;
    Ok(parse(&answer))
}

/// The settings in the answer to `ATI5`, lines like `S6:MAVLINK=0`. By name, because the numbers differ between
/// firmware versions. Whatever else is in the text (the echo of the command, data of the peer) is skipped.
fn parse(text: &str) -> Settings {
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
            (is_register && is_name).then(|| Some((name.to_owned(), value.parse().ok()?)))?
        })
        .collect()
}

/// Reads the settings and checks that the modem can be used with `air_frame_size`.
pub(super) async fn check(link: &impl ByteLink, air_frame_size: usize) -> Result<Settings, OpenError> {
    let mut settings = Settings::new();
    // The manual says that "+++" can get missed
    for _ in 0..3 {
        let answer = ask(link).await.map_err(OpenError::Link)?;
        if !answer.is_empty() {
            settings = answer;
        }
        if settings.contains_key("AIR_FRAMELEN") && settings.contains_key("MAVLINK") {
            break;
        }
    }
    if settings.is_empty() {
        return Err(OpenError::NoAnswer);
    }
    let mut problems = Vec::new();
    for name in ["AIR_FRAMELEN", "MAVLINK"] {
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
        Ok(settings)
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
        let expected = [("DUTY_CYCLE", 100), ("MIN_FREQ", 1), ("RTSCTS/X", 0), ("SERIAL_SPEED", 57)];
        assert_eq!(got, expected.map(|(name, value)| (name.to_owned(), value)));
    }
}

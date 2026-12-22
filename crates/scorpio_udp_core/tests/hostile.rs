//! Random games of an endpoint against hostile peers. `fuzz/` looks for worse ones.

#[path = "hostile/mod.rs"]
mod game;
use game::Reached;

/// Random bytes, and between them what a correct peer would do, or it would never get as far as a stream with messages.
/// `hostile/mod.rs` says what the bytes mean.
fn bytes(seed: u64) -> Vec<u8> {
    let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    let mut next = |below: u64| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        ((state.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 32) % below) as u8
    };
    // The start of a packet with one frame of this kind for a stream with this number and epoch.
    let frame = |kind: u8, stream: u8, epoch: u8| [4, 0, 0, kind, stream, epoch, 255, 0];
    // The application with a window of 100, 10 messages that wait and a buffer of 200.
    let act = |number: u8, which: u8, what: u8| [13, number, which, 100, 10, 200, 16, what];
    let mut out = vec![next(256) & !1];
    // The next message of each stream that is open
    let mut seqs = [None::<u8>; 4];
    // How many there were before the last one
    let mut connection = 255u8;
    let noise = next(20);
    while out.len() < 1500 {
        let stream = next(4);
        if next(100) < noise {
            out.extend((0..next(30)).map(|_| next(256)));
        }
        match if connection == 255 { 0 } else { next(60) } {
            // INIT and a PING, so that the connection stands
            0 => {
                out.extend([1, 0, 0]);
                out.extend(frame(0, 0, 0));
                seqs = [None; 4];
                connection = connection.wrapping_add(1);
            }
            1..=30 => match &mut seqs[usize::from(stream)] {
                new @ None => {
                    // Either side opens it first.
                    let (own, qos) = (next(2) == 0, next(5));
                    if own {
                        out.extend(act(stream, connection, 0));
                        out.push(qos);
                    }
                    out.extend(frame(4, stream, 0));
                    out.extend([qos, 100]);
                    if !own {
                        out.extend(act(stream, connection, 4));
                    }
                    *new = Some(0);
                }
                Some(seq) => {
                    out.extend(frame(15, stream, 0));
                    // A whole message of a few bytes
                    out.extend([if *seq == 8 { 3 } else { seq.wrapping_sub(8).wrapping_mul(4) }, 0x10, 20]);
                    *seq = (*seq + 1) % 40;
                }
            },
            // Everything arrived up to the last packet
            31..=40 => {
                out.extend(frame(1, 0, 0));
                out.extend([0, 3, 0, 1]);
            }
            41..=46 => out.extend(act(stream, connection, 14)),
            47..=52 => out.extend(act(stream, connection, 9)),
            53..=56 => out.extend([10, next(5)]),
            57 => out.extend(frame(6 + next(6), stream, 0)),
            _ => out.extend((0..next(12)).map(|_| next(256))),
        }
    }
    out
}

fn games(from: u64, count: u64) -> Reached {
    let mut all = Reached::default();
    for seed in from..from + count {
        let one = std::panic::catch_unwind(|| game::play(&bytes(seed))).unwrap_or_else(|_| panic!("seed {seed}"));
        all.opened += one.opened;
        all.readable += one.readable;
        all.received += one.received;
    }
    all
}

#[test]
fn some_games() {
    let r = games(1, 500);
    // Otherwise the games say little.
    assert!(r.opened > 500 && r.readable > 500 && r.received > 500, "{r:?}");
}

#[test]
#[ignore = "many games, for release mode"]
fn many_games() {
    let games_per_thread = std::env::var("RUNS").map_or(10_000, |n| n.parse().unwrap());
    std::thread::scope(|s| {
        for t in 0..4 {
            s.spawn(move || games(1 + t * 1_000_000_000, games_per_thread));
        }
    });
}

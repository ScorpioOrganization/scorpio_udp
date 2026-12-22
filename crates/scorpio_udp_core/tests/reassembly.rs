//! The receive window: order, joining, duplicates, errors of the peer.

use proptest::collection::vec;
use proptest::prelude::*;
use scorpio_udp_core::fragment::Fragmentation;
use scorpio_udp_core::reassembly::{Insert, Reassembly};

fn buffer(window: u16) -> Reassembly {
    Reassembly::new(window).unwrap()
}

/// Inserts a fragment given as flags and payload: `<` first, `>` last.
fn put(b: &mut Reassembly, seq: u64, text: &str) -> Insert {
    let payload = text.trim_matches(['<', '>']);
    b.insert(0, seq, text.starts_with('<'), text.ends_with('>'), payload.as_bytes())
}

fn take(b: &mut Reassembly, start: u64) -> Option<String> {
    b.take(start).map(|m| String::from_utf8(m.payload).unwrap())
}

#[test]
fn window_of_zero_is_refused() {
    assert!(Reassembly::new(0).is_none());
    assert_eq!(buffer(7).window(), 7);
    assert_eq!(buffer(7).base(), 0);
}

#[test]
fn joins_in_order() {
    let mut b = buffer(8);
    assert_eq!(put(&mut b, 0, "<ab"), Insert::Stored);
    assert_eq!(put(&mut b, 1, "cd"), Insert::Stored);
    assert_eq!(take(&mut b, 0), None);
    assert_eq!(put(&mut b, 2, "e>"), Insert::Complete(0));
    assert_eq!(b.base(), 0);
    assert_eq!(take(&mut b, 0).unwrap(), "abcde");
    assert_eq!(b.base(), 3);
    assert_eq!(take(&mut b, 0), None);
}

#[test]
fn joins_in_every_order() {
    let parts = ["<a", "b", "c", "d>"];
    for code in 0..256 {
        let order: Vec<usize> = (0..4).map(|i| code >> (2 * i) & 3).collect();
        if (0..4).any(|i| !order.contains(&i)) {
            continue;
        }
        let mut b = buffer(4);
        for (n, &i) in order.iter().enumerate() {
            let expected = if n == 3 { Insert::Complete(0) } else { Insert::Stored };
            assert_eq!(put(&mut b, i as u64, parts[i]), expected, "{order:?}");
        }
        assert_eq!(take(&mut b, 0).unwrap(), "abcd");
    }
}

#[test]
fn duplicates_change_nothing() {
    let mut b = buffer(8);
    put(&mut b, 1, "b>");
    assert_eq!(put(&mut b, 1, "x>"), Insert::Duplicate);
    // Finding F20: the same number with other flags.
    assert_eq!(put(&mut b, 1, "<x"), Insert::Duplicate);
    put(&mut b, 0, "<a");
    assert_eq!(take(&mut b, 0).unwrap(), "ab");
    assert_eq!(put(&mut b, 0, "<a"), Insert::Duplicate);
    assert_eq!(put(&mut b, 1, "b>"), Insert::Duplicate);
}

/// Finding F19: the C++ version joined the start of one message with the end of the next.
#[test]
fn two_messages_are_never_joined() {
    let mut b = buffer(8);
    assert_eq!(put(&mut b, 0, "<a"), Insert::Stored);
    assert_eq!(put(&mut b, 3, "d>"), Insert::Stored);
    assert_eq!(put(&mut b, 2, "<c"), Insert::Complete(2));
    assert_eq!(take(&mut b, 0), None);
    assert_eq!(take(&mut b, 2).unwrap(), "cd");
    assert_eq!(b.base(), 0);
    assert_eq!(put(&mut b, 3, "d>"), Insert::Duplicate);
    assert_eq!(put(&mut b, 1, "b>"), Insert::Complete(0));
    assert_eq!(take(&mut b, 0).unwrap(), "ab");
    assert_eq!(b.base(), 4);
}

#[test]
fn empty_message() {
    let mut b = buffer(2);
    assert_eq!(b.insert(0, 0, true, true, b""), Insert::Complete(0));
    assert_eq!(b.take(0).unwrap().payload, []);
    for (first, last) in [(false, false), (true, false), (false, true)] {
        assert_eq!(buffer(2).insert(0, 0, first, last, b""), Insert::Invalid);
    }
}

#[test]
fn edge_of_the_window() {
    let mut b = buffer(3);
    assert_eq!(put(&mut b, 3, "<x"), Insert::Ahead);
    assert_eq!(put(&mut b, u64::MAX, "<x"), Insert::Ahead);
    assert_eq!(put(&mut b, 2, "<x"), Insert::Stored);
    b.insert(0, 0, true, true, b"a");
    b.take(0);
    assert_eq!(put(&mut b, 3, "y>"), Insert::Complete(2));
}

#[test]
fn flags_that_do_not_fit() {
    // The first fragment of a stream starts a message.
    assert_eq!(put(&mut buffer(8), 0, "a"), Insert::Invalid);
    for (seq, text, ok) in
        [(1, "<x", false), (1, "x", true), (1, "x>", true), (3, "<x", false), (3, "x", false), (3, "x>", true)]
    {
        let mut b = buffer(8);
        put(&mut b, 0, "<a");
        b.insert(0, 4, true, true, b"b");
        assert_eq!(put(&mut b, seq, text) != Insert::Invalid, ok, "{seq} {text}");
        assert_eq!(b.take(4).unwrap().payload, b"b");
    }
    // A last fragment is not followed by the middle of a message.
    let mut b = buffer(8);
    put(&mut b, 3, "d>");
    assert_eq!(put(&mut b, 2, "c>"), Insert::Invalid);
    assert_eq!(put(&mut b, 2, "<c>"), Insert::Invalid);
    // After and before a delivered message.
    let mut b = buffer(8);
    b.insert(0, 2, true, true, b"m");
    b.take(2);
    assert_eq!(put(&mut b, 3, "x"), Insert::Invalid);
    assert_eq!(put(&mut b, 1, "x"), Insert::Invalid);
    assert_eq!(put(&mut b, 3, "<x"), Insert::Stored);
    assert_eq!(put(&mut b, 1, "x>"), Insert::Stored);
    // Directly at base after a delivered message.
    let mut b = buffer(8);
    b.insert(0, 0, true, true, b"m");
    b.take(0);
    assert_eq!(put(&mut b, 1, "x"), Insert::Invalid);
    assert_eq!(put(&mut b, 1, "<x"), Insert::Stored);
}

#[test]
fn skipping_gives_up_messages() {
    let mut b = buffer(8);
    put(&mut b, 0, "<a");
    put(&mut b, 3, "<d");
    put(&mut b, 4, "e>");
    b.skip_to(2);
    assert_eq!(b.base(), 2);
    assert_eq!(put(&mut b, 1, "b>"), Insert::Duplicate);
    b.skip_to(1);
    assert_eq!(b.base(), 2);
    // What comes at the new base can be the end of a lost message.
    assert_eq!(put(&mut b, 2, "c>"), Insert::Dropped);
    assert_eq!(b.base(), 3);
    assert_eq!(take(&mut b, 3).unwrap(), "de");
}

/// The rest of a cut message must not hold up the window, no matter when it comes.
#[test]
fn rest_of_a_cut_message_comes_later() {
    let mut b = buffer(8);
    put(&mut b, 0, "<a");
    b.skip_to(1);
    assert_eq!(put(&mut b, 3, "d>"), Insert::Stored);
    assert_eq!(put(&mut b, 2, "c"), Insert::Stored);
    assert_eq!(put(&mut b, 1, "b"), Insert::Dropped);
    assert_eq!(b.base(), 4);
    // The end of that message is known now.
    assert_eq!(put(&mut b, 4, "x"), Insert::Invalid);
    // One at a time, up to a gap.
    b.skip_to(5);
    assert_eq!(put(&mut b, 5, "x"), Insert::Dropped);
    assert_eq!(b.base(), 6);
    assert_eq!(put(&mut b, 6, "y>"), Insert::Dropped);
    assert_eq!(put(&mut b, 7, "y"), Insert::Invalid);
}

#[test]
fn end_of_a_message_is_remembered_after_a_skip() {
    let mut b = buffer(8);
    b.insert(0, 0, true, true, b"a");
    b.skip_to(1);
    assert_eq!(put(&mut b, 1, "x"), Insert::Invalid);
}

/// What reassembly_timeout needs.
#[test]
fn front_message_and_its_newest_fragment() {
    let front = |fragments: &[(u64, u64, &str)]| {
        let mut b = buffer(16);
        for (now, seq, text) in fragments {
            b.insert(*now, *seq, text.starts_with('<'), text.ends_with('>'), text.trim_matches(['<', '>']).as_bytes());
        }
        b.front()
    };
    assert_eq!(front(&[]), None);
    assert_eq!(front(&[(5, 0, "<a")]), Some((1, 5)));
    assert_eq!(front(&[(9, 0, "<a"), (7, 2, "c>"), (20, 3, "<d")]), Some((3, 9)));
    // The end of the front message is lost. The next message tells since when.
    assert_eq!(front(&[(5, 0, "<a"), (8, 3, "<d"), (9, 4, "e>")]), Some((3, 8)));
    let mut b = buffer(16);
    b.insert(5, 0, true, false, b"a");
    b.insert(6, 3, true, true, b"d");
    b.take(3);
    assert_eq!(b.front(), Some((3, 6)));
    b.skip_to(3);
    assert_eq!((b.base(), b.front()), (4, None));
}

#[test]
fn skipping_into_a_message_drops_the_rest_of_it() {
    let mut b = buffer(8);
    for (seq, text) in [(0, "<a"), (1, "b"), (2, "c"), (3, "d>"), (4, "<e")] {
        put(&mut b, seq, text);
    }
    b.skip_to(2);
    assert_eq!(b.base(), 4);
    assert_eq!(put(&mut b, 5, "f>"), Insert::Complete(4));
    assert_eq!(take(&mut b, 4).unwrap(), "ef");
}

#[test]
fn skipping_past_everything() {
    let mut b = buffer(4);
    put(&mut b, 2, "<c");
    b.skip_to(1 << 40);
    assert_eq!(b.base(), 1 << 40);
    assert_eq!(put(&mut b, (1 << 40) + 4, "<x"), Insert::Ahead);
    assert_eq!(put(&mut b, (1 << 40) + 3, "<x"), Insert::Stored);
    b.skip_to(u64::MAX);
    assert_eq!(b.base(), u64::MAX);
    assert_eq!(put(&mut b, u64::MAX, "<x"), Insert::Ahead);
}

/// A window larger than 65535 fragments does not exist, but one message may fill it.
#[test]
fn message_as_large_as_the_window() {
    let mut b = buffer(u16::MAX);
    let n = u64::from(u16::MAX);
    for seq in (0..n).rev() {
        let done = b.insert(0, seq, seq == 0, seq == n - 1, &[seq as u8, 1]);
        assert_eq!(done, if seq == 0 { Insert::Complete(0) } else { Insert::Stored });
    }
    let m = b.take(0).unwrap().payload;
    assert_eq!(m.len(), 2 * n as usize);
    assert!(m.chunks(2).enumerate().all(|(i, c)| c == [i as u8, 1]));
    assert_eq!(b.base(), n);
}

/// A slow and obvious version of the buffer.
struct Model {
    window: u64,
    base: u64,
    held: std::collections::BTreeMap<u64, (bool, bool, Vec<u8>)>,
    finished: std::collections::BTreeSet<u64>,
}

impl Model {
    fn message(&self, start: u64) -> Option<(u64, Vec<u8>)> {
        let mut all = Vec::new();
        for q in start.. {
            let (first, last, payload) = self.held.get(&q)?;
            if *first != (q == start) {
                return None;
            }
            all.extend(payload);
            if *last {
                return Some((q, all));
            }
        }
        None
    }

    fn insert(&mut self, q: u64, f: &(bool, bool, Vec<u8>)) -> Insert {
        if q < self.base || self.held.contains_key(&q) || self.finished.contains(&q) {
            return Insert::Duplicate;
        }
        if q >= self.base + self.window {
            return Insert::Ahead;
        }
        self.held.insert(q, f.clone());
        if q == self.base && !f.0 {
            self.pass();
            return Insert::Dropped;
        }
        match (self.base..=q).find(|&s| self.message(s).is_some_and(|(end, _)| end >= q)) {
            Some(start) => Insert::Complete(start),
            None => Insert::Stored,
        }
    }

    fn take(&mut self, start: u64) -> Option<Vec<u8>> {
        let (end, m) = self.message(start)?;
        for q in start..=end {
            self.held.remove(&q);
            self.finished.insert(q);
        }
        self.advance();
        Some(m)
    }

    fn advance(&mut self) {
        while self.finished.contains(&self.base) {
            self.base += 1;
        }
    }

    fn skip_to(&mut self, to: u64) {
        if to <= self.base {
            return;
        }
        self.base = to;
        self.held.retain(|q, _| *q >= to);
        self.pass();
    }

    fn pass(&mut self) {
        while self.held.get(&self.base).is_some_and(|f| !f.0) || self.finished.contains(&self.base) {
            self.held.remove(&self.base);
            self.base += 1;
        }
    }
}

proptest! {
    /// A correct sender behind a network that loses, repeats and reorders: same answers as the model, and what comes
    /// out is what was sent.
    #[test]
    fn same_as_the_model(
        lens in vec(0usize..14, 1..12),
        window in 1u16..24,
        steps in vec((0u8..12, any::<prop::sample::Index>()), 0..200),
    ) {
        let mut sent = Vec::new();
        let mut messages = std::collections::BTreeMap::new();
        for (n, len) in lens.iter().enumerate() {
            let m: Vec<u8> = (0..*len).map(|i| (n * 16 + i) as u8).collect();
            messages.insert(sent.len() as u64, m.clone());
            let cut = Fragmentation::new(*len, 3).unwrap();
            sent.extend((0..).map_while(|i| cut.get(i)).map(|f| (f.first, f.last, m[f.start..f.end].to_vec())));
        }
        let mut b = buffer(window);
        let mut model = Model { window: window.into(), base: 0, held: Default::default(), finished: Default::default() };
        for (what, at) in steps {
            if what == 0 {
                let q = b.base() + at.index(4) as u64;
                b.skip_to(q);
                model.skip_to(q);
                prop_assert_eq!(b.base(), model.base);
                continue;
            }
            // Mostly near base, as in a real network, so that messages do complete.
            let q = if what < 3 { at.index(sent.len()) } else { b.base() as usize + at.index(5) };
            let Some(f) = sent.get(q) else { continue };
            let result = b.insert(0, q as u64, f.0, f.1, &f.2);
            prop_assert_eq!(result, model.insert(q as u64, f));
            prop_assert_ne!(result, Insert::Invalid);
            let start = if let Insert::Complete(start) = result { start } else { q as u64 };
            if what < 11 {
                let got = b.take(start).map(|m| m.payload);
                prop_assert_eq!(&got, &model.take(start));
                prop_assert!(got.is_some() || !matches!(result, Insert::Complete(_)));
                if let Some(m) = got {
                    prop_assert_eq!(Some(m), messages.remove(&start), "sent once, delivered once");
                }
            }
            prop_assert_eq!(b.base(), model.base);
        }
    }

    /// A broken or hostile peer cannot make it panic or stop the window.
    #[test]
    fn any_input(steps in vec((0u8..8, 0u64..20, any::<bool>(), any::<bool>(), 0usize..3), 0..200), window in 1u16..16) {
        let mut b = buffer(window);
        for (what, q, first, last, len) in steps {
            let base = b.base();
            match what {
                0 => drop(b.take(q)),
                1 => b.skip_to(q),
                _ => {
                    if let Insert::Complete(start) = b.insert(0, q, first, last, &[7, 7][..len]) {
                        prop_assert!(b.take(start).is_some());
                        prop_assert!(b.take(start).is_none());
                    }
                }
            }
            prop_assert!(b.base() >= base);
        }
    }
}

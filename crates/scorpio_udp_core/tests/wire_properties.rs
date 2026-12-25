//! Random packets. The proofs cover more, but these also check the compiled code and the assumptions of the prover.

use proptest::collection::vec;
use proptest::prelude::*;
use scorpio_udp_core::seq::Epoch;
use scorpio_udp_core::wire::{AckPairs, DataWriter, Frame, Packet, Qos, Reason, StreamFrame};

#[derive(Clone, Debug)]
enum Owned {
    Fixed(Frame<'static>),
    Ack(u32, u16, u16, Vec<(u16, u16)>),
    Stream(u16, u8, u32, bool, bool, Vec<u8>),
}

fn frame() -> impl Strategy<Value = Owned> {
    let head = || (any::<u16>(), any::<u8>().prop_map(Epoch));
    let reason = || (0u8..9).prop_map(Reason::from_byte);
    prop_oneof![
        Just(Owned::Fixed(Frame::Ping)),
        (head(), 0u8..5, 1u16..).prop_map(|((stream, epoch), q, window)| {
            let qos = Qos::from_byte(q).unwrap();
            Owned::Fixed(Frame::Open { stream, epoch, qos, window })
        }),
        (head(), reason()).prop_map(|((stream, epoch), reason)| Owned::Fixed(Frame::Refuse { stream, epoch, reason })),
        (head(), any::<u32>()).prop_map(|((stream, epoch), limit)| Owned::Fixed(Frame::Window {
            stream,
            epoch,
            limit
        })),
        (head(), any::<u32>()).prop_map(|((stream, epoch), end)| Owned::Fixed(Frame::Fin { stream, epoch, end })),
        head().prop_map(|(stream, epoch)| Owned::Fixed(Frame::Done { stream, epoch })),
        (head(), reason()).prop_map(|((stream, epoch), reason)| Owned::Fixed(Frame::Reset { stream, epoch, reason })),
        reason().prop_map(|reason| Owned::Fixed(Frame::Close { reason })),
        (any::<u32>(), any::<u16>(), 1u16.., vec((1u16.., 1u16..), 0..32))
            .prop_map(|(l, d, f, p)| Owned::Ack(l, d, f, p)),
        (any::<u16>(), any::<u8>(), any::<u32>(), any::<bool>(), any::<bool>(), vec(any::<u8>(), 0..200))
            .prop_map(|(s, e, q, f, l, p)| Owned::Stream(s, e, q, f, l, p)),
    ]
}

/// Runs `f` with the borrowed form of the frame.
fn with<R>(o: &Owned, f: impl FnOnce(Frame<'_>) -> R) -> R {
    match o {
        Owned::Fixed(x) => f(*x),
        Owned::Ack(largest, delay, first, pairs) => {
            let b: Vec<u8> = pairs.iter().flat_map(|p| [p.0.to_be_bytes(), p.1.to_be_bytes()]).flatten().collect();
            f(Frame::Ack { largest: *largest, delay: *delay, first: *first, pairs: AckPairs::from_bytes(&b).unwrap() })
        }
        Owned::Stream(stream, epoch, seq, first, last, payload) => f(Frame::Stream(StreamFrame {
            stream: *stream,
            epoch: Epoch(*epoch),
            seq: *seq,
            first: *first,
            last: *last,
            payload,
        })),
    }
}

proptest! {
    #[test]
    fn packets_survive_the_trip(frames in vec(frame(), 1..20), max in 64usize..1473, tag in 1u32.., pn: u32) {
        let mut w = DataWriter::new(Vec::new(), max, tag, pn).unwrap();
        let sent: Vec<&Owned> = frames.iter().filter(|o| with(o, |f| w.push(&f)).is_ok()).collect();
        prop_assume!(!sent.is_empty());
        let packet = w.finish().unwrap();
        prop_assert!(packet.len() <= max);
        let Ok(Packet::Data { dst_tag, pn: got_pn, body }) = Packet::decode(&packet) else { panic!() };
        prop_assert_eq!((dst_tag, got_pn), (tag, pn));
        let got: Vec<_> = body.check().unwrap().collect();
        prop_assert_eq!(got.len(), sent.len());
        for (g, s) in got.iter().zip(sent) {
            prop_assert!(with(s, |f| f == *g));
        }
    }

    /// What is left without the end either decodes or says that the end is missing.
    #[test]
    fn cut_packets_say_so(frames in vec(frame(), 1..8), left: prop::sample::Index) {
        let mut w = DataWriter::new(Vec::new(), 4000, 1, 1).unwrap();
        for o in &frames { with(o, |f| w.push(&f)).unwrap(); }
        let packet = w.finish().unwrap();
        let left = 9 + left.index(packet.len() - 9);
        let Ok(Packet::Data { body, .. }) = Packet::decode(&packet[..left]) else { panic!() };
        if let Err(e) = body.check() { prop_assert!(e.is_cut(), "{e:?}"); }
    }

    /// Random bytes behind a valid first byte. Most are refused, so this mainly looks for panics.
    #[test]
    fn any_bytes(mut bytes in vec(any::<u8>(), 0..1500), kind in 0x18u8..0x1F, frame in 0u8..0x19) {
        if let Some(b) = bytes.first_mut() { *b = kind; }
        if let Some(b) = bytes.get_mut(9) { *b = frame; }
        written_again_reads_the_same(&bytes);
    }

    /// Valid packets with one damaged byte and a cut. Many are still accepted, with other content.
    #[test]
    fn damaged_packets(frames in vec(frame(), 1..8), at: prop::sample::Index, value: u8, cut in 0usize..12) {
        let mut w = DataWriter::new(Vec::new(), 4000, 1, 1).unwrap();
        for o in &frames { with(o, |f| w.push(&f)).unwrap(); }
        let mut packet = w.finish().unwrap();
        let i = at.index(packet.len());
        packet[i] = value;
        packet.truncate(packet.len() - cut.min(packet.len()));
        written_again_reads_the_same(&packet);
    }
}

/// If the bytes are accepted, encoding what was read and reading it again gives the same packet.
fn written_again_reads_the_same(bytes: &[u8]) {
    match Packet::decode(bytes) {
        Err(_) => {}
        Ok(Packet::Control(c)) => {
            let mut again = Vec::new();
            c.encode(&mut again).unwrap();
            assert_eq!(Packet::decode(&again), Ok(Packet::Control(c)));
        }
        Ok(Packet::Data { dst_tag, pn, body }) => {
            let Ok(frames) = body.check() else { return };
            let frames: Vec<_> = frames.collect();
            let mut w = DataWriter::new(Vec::new(), 1 << 20, dst_tag, pn).unwrap();
            for f in &frames {
                w.push(f).unwrap();
            }
            let again = w.finish().unwrap();
            let Ok(Packet::Data { dst_tag: tag2, pn: pn2, body }) = Packet::decode(&again) else { panic!() };
            assert_eq!((tag2, pn2), (dst_tag, pn));
            assert_eq!(body.check().unwrap().collect::<Vec<_>>(), frames);
        }
    }
}

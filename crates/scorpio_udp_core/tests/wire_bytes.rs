//! Exact bytes from the tables in sections 3.1 and 3.2 of the v2 spec, written by hand.

use scorpio_udp_core::seq::Epoch;
use scorpio_udp_core::wire::{
    max_payload, push_ack_pair, AckPair, AckPairs, Control, DataWriter, DecodeError, EncodeError, Frame, Packet,
    Params, Qos, Reason, StreamFrame,
};

const PARAMS: Params = Params { max_datagram: 1200, max_ack_delay_ms: 25, idle_timeout_ms: 5000 };
const PARAMS_BYTES: [u8; 8] = [0x04, 0xB0, 0x00, 0x19, 0x00, 0x00, 0x13, 0x88];
const TAG: u32 = 0x0102_0304;
const NONCE: u64 = 0x1112_1314_1516_1718;
const HEADER: [u8; 9] = [0x1C, 1, 2, 3, 4, 0xA0, 0xA1, 0xA2, 0xA3];

fn stream(payload: &[u8]) -> StreamFrame<'_> {
    StreamFrame { stream: 0x0506, epoch: Epoch(7), seq: 0x0809_0A0B, first: true, last: false, payload }
}

fn data(frames: &[u8]) -> Vec<u8> {
    [&HEADER, frames].concat()
}

/// Decodes a DATA packet that must have the expected header.
fn frames(bytes: &[u8]) -> Result<Vec<Frame<'_>>, DecodeError> {
    match Packet::decode(bytes)? {
        Packet::Data { dst_tag, pn, body } => {
            assert_eq!((dst_tag, pn), (TAG, 0xA0A1_A2A3));
            Ok(body.check()?.collect())
        }
        other => panic!("not a DATA packet: {other:?}"),
    }
}

fn writer() -> DataWriter {
    DataWriter::new(Vec::new(), 1200, TAG, 0xA0A1_A2A3).unwrap()
}

#[test]
fn control_packets() {
    let nonce = NONCE.to_be_bytes();
    let cases = [
        (
            Control::Init { src_tag: TAG, nonce: NONCE, params: PARAMS },
            [&[0x19, 1, 2, 3, 4][..], &nonce, &PARAMS_BYTES].concat(),
        ),
        (
            Control::InitOk { dst_tag: TAG, src_tag: 9, nonce: NONCE, params: PARAMS },
            [&[0x1A, 1, 2, 3, 4, 0, 0, 0, 9][..], &nonce, &PARAMS_BYTES].concat(),
        ),
        (
            Control::Reject { dst_tag: TAG, nonce: NONCE, reason: Reason::Busy },
            [&[0x1B, 1, 2, 3, 4][..], &nonce, &[2]].concat(),
        ),
        (Control::Gone { tag: TAG }, vec![0x1D, 1, 2, 3, 4]),
    ];
    for (packet, bytes) in cases {
        let mut out = Vec::new();
        packet.encode(&mut out).unwrap();
        assert_eq!(out, bytes);
        assert_eq!(Packet::decode(&bytes), Ok(Packet::Control(packet)));
        for n in 0..bytes.len() {
            assert_eq!(Packet::decode(&bytes[..n]), Err(DecodeError::Truncated));
        }
    }
}

#[test]
fn only_the_handshake_may_grow() {
    let longer = |c: Control| {
        let mut out = Vec::new();
        c.encode(&mut out).unwrap();
        out.push(0);
        Packet::decode(&out).map(|p| p == Packet::Control(c))
    };
    assert_eq!(longer(Control::Init { src_tag: 1, nonce: 1, params: PARAMS }), Ok(true));
    assert_eq!(longer(Control::InitOk { dst_tag: 1, src_tag: 1, nonce: 1, params: PARAMS }), Ok(true));
    assert_eq!(longer(Control::Reject { dst_tag: 1, nonce: 1, reason: Reason::Busy }), Err(DecodeError::TooLong));
    assert_eq!(longer(Control::Gone { tag: 1 }), Err(DecodeError::TooLong));
}

#[test]
fn zero_tag_or_nonce_is_refused_in_both_directions() {
    for c in [
        Control::Init { src_tag: 0, nonce: 1, params: PARAMS },
        Control::Init { src_tag: 1, nonce: 0, params: PARAMS },
        Control::InitOk { dst_tag: 0, src_tag: 1, nonce: 1, params: PARAMS },
        Control::InitOk { dst_tag: 1, src_tag: 0, nonce: 1, params: PARAMS },
        Control::InitOk { dst_tag: 1, src_tag: 1, nonce: 0, params: PARAMS },
        Control::Reject { dst_tag: 0, nonce: 1, reason: Reason::Busy },
        Control::Reject { dst_tag: 1, nonce: 0, reason: Reason::Busy },
        Control::Gone { tag: 0 },
    ] {
        let mut out = vec![42];
        assert_eq!(c.encode(&mut out), Err(EncodeError::Invalid));
        assert_eq!(out, [42]);
    }
    assert_eq!(Packet::decode(&[0x1D, 0, 0, 0, 0]), Err(DecodeError::ZeroId));
    assert_eq!(Packet::decode(&[0x1C, 0, 0, 0, 0, 0, 0, 0, 0, 1]), Err(DecodeError::ZeroId));
    assert!(DataWriter::new(Vec::new(), 1200, 0, 0).is_none());
}

/// Every first byte of a v1 packet, with and without its FIRST and NOT_LAST flags, is refused.
#[test]
fn v1_packets_are_unknown() {
    for command in 0..=8u8 {
        for flags in [0, 0x40, 0x80, 0xC0] {
            let packet = [command | flags; 40];
            assert_eq!(Packet::decode(&packet), Err(DecodeError::UnknownPacket));
        }
    }
}

#[test]
fn every_frame() {
    let mut pairs = Vec::new();
    push_ack_pair(&mut pairs, AckPair { missing: 1, received: 0x0203 });
    push_ack_pair(&mut pairs, AckPair { missing: 0x0405, received: 6 });
    let (stream_nr, epoch) = (0x0506, Epoch(7));
    let cases: Vec<(Frame<'_>, Vec<u8>)> = vec![
        (Frame::Ping, vec![0x01]),
        (
            Frame::Ack {
                largest: 0x0102_0304,
                delay: 0x0506,
                first: 0x0708,
                pairs: AckPairs::from_bytes(&pairs).unwrap(),
            },
            vec![0x02, 1, 2, 3, 4, 5, 6, 7, 8, 2, 0, 1, 2, 3, 4, 5, 0, 6],
        ),
        (
            Frame::Open { stream: stream_nr, epoch, qos: Qos::ReliableOrdered, window: 0x1000 },
            vec![0x03, 5, 6, 7, 3, 0x10, 0],
        ),
        (Frame::Refuse { stream: stream_nr, epoch, reason: Reason::Refused }, vec![0x04, 5, 6, 7, 8]),
        (Frame::Window { stream: stream_nr, epoch, limit: 0x0102_0304 }, vec![0x05, 5, 6, 7, 1, 2, 3, 4]),
        (Frame::Fin { stream: stream_nr, epoch, end: 0x0102_0304 }, vec![0x06, 5, 6, 7, 1, 2, 3, 4]),
        (Frame::Done { stream: stream_nr, epoch }, vec![0x07, 5, 6, 7]),
        (Frame::Reset { stream: stream_nr, epoch, reason: Reason::Timeout }, vec![0x08, 5, 6, 7, 4]),
        (Frame::Close { reason: Reason::ProtocolError }, vec![0x09, 6]),
        (Frame::Stream(stream(b"abc")), vec![0x15, 5, 6, 7, 8, 9, 10, 11, 0, 3, b'a', b'b', b'c']),
    ];
    let mut all = writer();
    let mut all_bytes = Vec::new();
    for (frame, bytes) in &cases {
        let mut w = writer();
        w.push(frame).unwrap();
        let packet = w.finish().unwrap();
        assert_eq!(packet, data(bytes));
        assert_eq!(frames(&packet).unwrap(), [*frame]);
        for n in 1..bytes.len() {
            assert_eq!(frames(&data(&bytes[..n])), Err(DecodeError::Truncated), "{frame:?} cut to {n}");
        }
        all.push(frame).unwrap();
        all_bytes.extend_from_slice(bytes);
    }
    let packet = all.finish().unwrap();
    assert_eq!(packet, data(&all_bytes));
    let expected: Vec<_> = cases.iter().map(|c| c.0).collect();
    assert_eq!(frames(&packet).unwrap(), expected);
}

#[test]
fn stream_flags() {
    for (first, last, byte) in [(false, false, 0x10), (true, false, 0x11), (false, true, 0x12), (true, true, 0x13)] {
        let s = StreamFrame { first, last, ..stream(b"x") };
        let short = writer().finish_with(&s).unwrap();
        assert_eq!(short, data(&[byte, 5, 6, 7, 8, 9, 10, 11, b'x']));
        assert_eq!(frames(&short).unwrap(), [Frame::Stream(s)]);
        let mut w = writer();
        w.push(&Frame::Stream(s)).unwrap();
        assert_eq!(w.finish().unwrap()[9], byte + 4);
    }
}

#[test]
fn empty_message_is_one_empty_stream_frame() {
    let s = StreamFrame { last: true, ..stream(b"") };
    let packet = writer().finish_with(&s).unwrap();
    assert_eq!(packet.len(), 17);
    assert_eq!(frames(&packet).unwrap(), [Frame::Stream(s)]);
}

#[test]
fn bad_frames() {
    let cases: [(&[u8], DecodeError); 13] = [
        (&[0x00], DecodeError::UnknownFrame),
        (&[0x0A], DecodeError::UnknownFrame),
        (&[0x18, 0, 0, 0, 0, 0, 0, 0, 0, 0], DecodeError::UnknownFrame),
        (&[0x01, 0xFF], DecodeError::UnknownFrame),
        (&[0x02, 0, 0, 0, 1, 0, 0, 0, 0, 0], DecodeError::ZeroCount),
        (&[0x02, 0, 0, 0, 1, 0, 0, 0, 1, 1, 0, 0, 0, 1], DecodeError::ZeroCount),
        (&[0x02, 0, 0, 0, 1, 0, 0, 0, 1, 1, 0, 1, 0, 0], DecodeError::ZeroCount),
        (&[0x02, 0, 0, 0, 1, 0, 0, 0, 1, 255, 0, 1, 0, 1], DecodeError::Truncated),
        (&[0x03, 0, 0, 0, 5, 0, 1], DecodeError::BadQos),
        (&[0x03, 0, 0, 0, 255, 0, 1], DecodeError::BadQos),
        (&[0x03, 0, 0, 0, 0, 0, 0], DecodeError::ZeroWindow),
        (&[0x14, 0, 0, 0, 0, 0, 0, 0, 0, 2, 1], DecodeError::Truncated),
        (&[0x14, 0, 0, 0, 0, 0, 0, 0, 0xFF, 0xFF], DecodeError::Truncated),
    ];
    for (bytes, error) in cases {
        assert_eq!(frames(&data(bytes)), Err(error), "{bytes:x?}");
        // A bad frame behind good ones spoils the whole packet.
        assert_eq!(frames(&data(&[&[0x01, 0x07, 0, 1, 2], bytes].concat())), Err(error));
    }

    // The tag must be readable, because the reaction to a bad body depends on it (spec section 9).
    let Ok(Packet::Data { dst_tag, body, .. }) = Packet::decode(&HEADER) else { panic!("header alone is readable") };
    assert_eq!(dst_tag, TAG);
    assert_eq!(body.check().err(), Some(DecodeError::NoFrames));
    for n in 0..HEADER.len() {
        assert_eq!(Packet::decode(&HEADER[..n]), Err(DecodeError::Truncated));
    }
}

#[test]
fn unknown_reason_is_read_as_reset() {
    assert_eq!(frames(&data(&[0x09, 200])).unwrap(), [Frame::Close { reason: Reason::Reset }]);
}

#[test]
fn writer_never_exceeds_the_datagram() {
    // The radio of scorpio_utils PR 28: 114 bytes, so 97 bytes of payload.
    let radio = || DataWriter::new(Vec::new(), 114, 1, 1).unwrap();
    assert_eq!(radio().finish_with(&stream(&[1; 97])).unwrap().len(), 114);
    let w = radio().finish_with(&stream(&[1; 98])).unwrap_err();
    assert!(w.is_empty());
    let mut w = radio();
    assert_eq!(w.push(&Frame::Stream(stream(&[1; 96]))), Err(EncodeError::NoRoom));
    assert_eq!(w.room(), 105);
    w.push(&Frame::Stream(stream(&[1; 95]))).unwrap();
    assert_eq!(w.push(&Frame::Ping), Err(EncodeError::NoRoom));
    assert_eq!(w.finish().unwrap().len(), 114);
}

#[test]
fn writer_refuses_what_the_receiver_would_reject() {
    let mut w = DataWriter::new(Vec::new(), 100_000, 1, 1).unwrap();
    let none = AckPairs::from_bytes(&[]).unwrap();
    let bad = [
        Frame::Ack { largest: 0, delay: 0, first: 0, pairs: none },
        Frame::Open { stream: 0, epoch: Epoch(0), qos: Qos::Unreliable, window: 0 },
        Frame::Stream(stream(&[0; 65536])),
    ];
    for frame in bad {
        assert_eq!(w.push(&frame), Err(EncodeError::Invalid));
    }
    assert!(w.finish().is_err(), "a packet without frames");
    assert!(AckPairs::from_bytes(&[0, 1, 0, 0]).is_none());
    assert!(AckPairs::from_bytes(&[0, 1, 1]).is_none());
    assert!(AckPairs::from_bytes(&[1; 1024]).is_none());
    assert!(DataWriter::new(Vec::new(), 8, 1, 1).is_none());
}

#[test]
fn ack_pairs_can_be_read_by_index() {
    let bytes = [0, 1, 0, 2, 0, 3, 0, 4];
    let pairs = AckPairs::from_bytes(&bytes).unwrap();
    assert_eq!(pairs.count(), 2);
    assert_eq!(pairs.get(0), Some(AckPair { missing: 1, received: 2 }));
    assert_eq!(pairs.get(1), Some(AckPair { missing: 3, received: 4 }));
    assert_eq!(pairs.get(2), None);
}

/// Several packets in one buffer, as needed to send them with one system call.
#[test]
fn packets_are_appended() {
    let mut buffer = Vec::with_capacity(500);
    Control::Gone { tag: 7 }.encode(&mut buffer).unwrap();
    let mut w = DataWriter::new(buffer, 10, 1, 2).unwrap();
    assert_eq!(w.room(), 1);
    w.push(&Frame::Ping).unwrap();
    assert_eq!(w.push(&Frame::Ping), Err(EncodeError::NoRoom));
    let buffer = w.finish().unwrap();
    let w = DataWriter::new(buffer, 1200, 1, 3).unwrap();
    let buffer =
        w.finish_with(&StreamFrame { stream: 0, epoch: Epoch(0), seq: 0, first: true, last: true, payload: b"" });
    let buffer = buffer.unwrap();
    assert_eq!(
        buffer,
        [
            0x1D, 0, 0, 0, 7, // GONE
            0x1C, 0, 0, 0, 1, 0, 0, 0, 2, 0x01, // DATA with PING
            0x1C, 0, 0, 0, 1, 0, 0, 0, 3, 0x13, 0, 0, 0, 0, 0, 0, 0, // DATA with an empty message
        ]
    );
    assert_eq!(buffer.capacity(), 500);
}

#[test]
fn cancel_returns_the_buffer_as_it_was() {
    let mut w = DataWriter::new(vec![1, 2, 3], 1200, 1, 1).unwrap();
    w.push(&Frame::Ping).unwrap();
    assert_eq!(w.cancel(), [1, 2, 3]);
}

#[test]
fn full_fragment_fills_the_datagram() {
    for datagram in [18, 64, 114, 1200, 1472] {
        let payload = vec![0; max_payload(datagram)];
        let w = || DataWriter::new(Vec::new(), datagram, 1, 1).unwrap();
        assert_eq!(w().finish_with(&stream(&payload)).unwrap().len(), datagram);
        assert!(w().finish_with(&stream(&vec![0; payload.len() + 1])).is_err());
    }
}

#[test]
fn reason_values() {
    let reasons = [
        Reason::Closed,
        Reason::NotAccepting,
        Reason::Busy,
        Reason::QosMismatch,
        Reason::Timeout,
        Reason::Replaced,
        Reason::ProtocolError,
        Reason::Reset,
        Reason::Refused,
    ];
    for (byte, reason) in (0..).zip(reasons) {
        assert_eq!((reason.to_byte(), Reason::from_byte(byte)), (byte, reason));
    }
    assert_eq!(Reason::from_byte(9), Reason::Reset);
}

/// Sets each tag and nonce to 0 in turn, given as offset and length.
#[test]
fn zero_ids_are_not_decoded() {
    let init = Control::Init { src_tag: 1, nonce: 1, params: PARAMS };
    let init_ok = Control::InitOk { dst_tag: 1, src_tag: 1, nonce: 1, params: PARAMS };
    let reject = Control::Reject { dst_tag: 1, nonce: 1, reason: Reason::Busy };
    for (packet, at, len) in
        [(init, 1, 4), (init, 5, 8), (init_ok, 1, 4), (init_ok, 5, 4), (init_ok, 9, 8), (reject, 1, 4), (reject, 5, 8)]
    {
        let mut b = Vec::new();
        packet.encode(&mut b).unwrap();
        b[at..at + len].fill(0);
        assert_eq!(Packet::decode(&b), Err(DecodeError::ZeroId), "{packet:?} at {at}");
    }
}

#[test]
fn ack_with_the_most_pairs() {
    let full = [1; 1020];
    let ack = Frame::Ack { largest: 0, delay: 0, first: 1, pairs: AckPairs::from_bytes(&full).unwrap() };
    let mut w = writer();
    w.push(&ack).unwrap();
    let packet = w.finish().unwrap();
    assert_eq!(packet[18], 255);
    assert_eq!(frames(&packet).unwrap(), [ack]);
}

#[test]
fn qos_values() {
    let modes =
        [Qos::Unreliable, Qos::LatestOnly, Qos::ReliableUnordered, Qos::ReliableOrdered, Qos::ReliableLatestOnly];
    for (byte, qos) in (0..).zip(modes) {
        assert_eq!((qos.to_byte(), Qos::from_byte(byte)), (byte, Some(qos)));
    }
    assert_eq!(Qos::from_byte(5), None);
}

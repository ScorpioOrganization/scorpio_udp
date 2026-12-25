//! The wire format as mathematics, and the proofs about it. No code here runs. Only the names of the types
//! remain in a normal build, and they are not part of the API.
//!
//! `encode` and `parse` are written independently of each other. The functions in the parent module are proven to
//! compute exactly these two, and the lemmas prove that `parse` reverses `encode`.

use super::*;
#[allow(unused_imports)]
use vstd::prelude::*;

verus! {

pub open spec fn b16(v: u16) -> Seq<u8> { seq![(v / 256) as u8, (v % 256) as u8] }
pub open spec fn b32(v: u32) -> Seq<u8> { b16((v / 0x1_0000) as u16) + b16((v % 0x1_0000) as u16) }
pub open spec fn b64(v: u64) -> Seq<u8> { b32((v / 0x1_0000_0000) as u32) + b32((v % 0x1_0000_0000) as u32) }

pub open spec fn u16_at(b: Seq<u8>, i: int) -> u16 { (b[i] * 256 + b[i + 1]) as u16 }
pub open spec fn u32_at(b: Seq<u8>, i: int) -> u32 { (u16_at(b, i) * 0x1_0000 + u16_at(b, i + 2)) as u32 }
pub open spec fn u64_at(b: Seq<u8>, i: int) -> u64 { (u32_at(b, i) * 0x1_0000_0000 + u32_at(b, i + 4)) as u64 }

/// A frame whose payload is a mathematical sequence instead of borrowed memory.
#[allow(inconsistent_fields)]
pub ghost enum FrameV {
    Ping,
    Ack { largest: u32, delay: u16, first: u16, pairs: Seq<u8> },
    Open { stream: u16, epoch: Epoch, qos: Qos, window: u16 },
    Refuse { stream: u16, epoch: Epoch, reason: Reason },
    Window { stream: u16, epoch: Epoch, limit: u32 },
    Fin { stream: u16, epoch: Epoch, end: u32 },
    Done { stream: u16, epoch: Epoch },
    Reset { stream: u16, epoch: Epoch, reason: Reason },
    Close { reason: Reason },
    Stream { stream: u16, epoch: Epoch, seq: u32, first: bool, last: bool, payload: Seq<u8> },
}

/// Every number in the range list is at least 1.
pub open spec fn pairs_ok(p: Seq<u8>) -> bool {
    &&& p.len() % 4 == 0
    &&& p.len() <= 1020
    &&& forall|i: int| 0 <= i < p.len() / 2 ==> #[trigger] u16_at(p, 2 * i) != 0
}

/// Every single field can be written and will be read back. Rules between frames belong to the stream logic.
pub open spec fn valid(f: FrameV) -> bool {
    match f {
        FrameV::Ack { first, pairs, .. } => first != 0 && pairs_ok(pairs),
        FrameV::Open { window, .. } => window != 0,
        FrameV::Stream { payload, .. } => payload.len() <= 0xFFFF,
        _ => true,
    }
}

pub open spec fn stream_type(first: bool, last: bool, with_length: bool) -> u8 {
    (0x10 + (if first { 1int } else { 0 }) + (if last { 2int } else { 0 }) + (if with_length { 4int } else { 0 })) as u8
}

/// The bytes of a frame (spec section 3.2). STREAM is written with its length.
pub open spec fn encode(f: FrameV) -> Seq<u8> {
    match f {
        FrameV::Ping => seq![0x01u8],
        FrameV::Ack { largest, delay, first, pairs } =>
            seq![0x02u8] + b32(largest) + b16(delay) + b16(first) + seq![(pairs.len() / 4) as u8] + pairs,
        FrameV::Open { stream, epoch, qos, window } =>
            seq![0x03u8] + b16(stream) + seq![epoch.0, qos.byte()] + b16(window),
        FrameV::Refuse { stream, epoch, reason } => seq![0x04u8] + b16(stream) + seq![epoch.0, reason.byte()],
        FrameV::Window { stream, epoch, limit } => seq![0x05u8] + b16(stream) + seq![epoch.0] + b32(limit),
        FrameV::Fin { stream, epoch, end } => seq![0x06u8] + b16(stream) + seq![epoch.0] + b32(end),
        FrameV::Done { stream, epoch } => seq![0x07u8] + b16(stream) + seq![epoch.0],
        FrameV::Reset { stream, epoch, reason } => seq![0x08u8] + b16(stream) + seq![epoch.0, reason.byte()],
        FrameV::Close { reason } => seq![0x09u8, reason.byte()],
        FrameV::Stream { stream, epoch, seq, first, last, payload } =>
            seq![stream_type(first, last, true)] + b16(stream) + seq![epoch.0] + b32(seq)
                + b16(payload.len() as u16) + payload,
    }
}

/// The bytes of a STREAM frame without length, which runs to the end of the packet.
pub open spec fn encode_tail(stream: u16, epoch: Epoch, seq: u32, first: bool, last: bool, payload: Seq<u8>) -> Seq<u8> {
    seq![stream_type(first, last, false)] + b16(stream) + seq![epoch.0] + b32(seq) + payload
}

/// Size of a frame without its variable part, or 0 for an unknown type.
pub open spec fn head_size(t: u8) -> int {
    if t == 0x01 { 1 } else if t == 0x02 { 10 } else if t == 0x03 { 7 } else if t == 0x04 { 5 }
    else if t == 0x05 { 8 } else if t == 0x06 { 8 } else if t == 0x07 { 4 } else if t == 0x08 { 5 }
    else if t == 0x09 { 2 } else if 0x10 <= t <= 0x13 { 8 } else if 0x14 <= t <= 0x17 { 10 } else { 0 }
}

/// The first frame of `b` and its size.
pub open spec fn parse(b: Seq<u8>) -> Result<(FrameV, int), DecodeError> {
    if b.len() == 0 {
        Err(DecodeError::Truncated)
    } else if head_size(b[0]) == 0 {
        Err(DecodeError::UnknownFrame)
    } else if b.len() < head_size(b[0]) {
        Err(DecodeError::Truncated)
    } else {
        let t = b[0];
        let stream = u16_at(b, 1);
        let epoch = Epoch(b[3]);
        if t == 0x01 {
            Ok((FrameV::Ping, 1))
        } else if t == 0x02 {
            let n = 10 + 4 * b[9];
            if b.len() < n { Err(DecodeError::Truncated) }
            else if u16_at(b, 7) == 0 || !pairs_ok(b.subrange(10, n)) { Err(DecodeError::ZeroCount) }
            else {
                Ok((FrameV::Ack { largest: u32_at(b, 1), delay: u16_at(b, 5), first: u16_at(b, 7), pairs: b.subrange(10, n) }, n))
            }
        } else if t == 0x03 {
            match Qos::parse(b[4]) {
                None => Err(DecodeError::BadQos),
                Some(qos) =>
                    if u16_at(b, 5) == 0 { Err(DecodeError::ZeroWindow) }
                    else { Ok((FrameV::Open { stream, epoch, qos, window: u16_at(b, 5) }, 7)) },
            }
        } else if t == 0x04 {
            Ok((FrameV::Refuse { stream, epoch, reason: Reason::parse(b[4]) }, 5))
        } else if t == 0x05 {
            Ok((FrameV::Window { stream, epoch, limit: u32_at(b, 4) }, 8))
        } else if t == 0x06 {
            Ok((FrameV::Fin { stream, epoch, end: u32_at(b, 4) }, 8))
        } else if t == 0x07 {
            Ok((FrameV::Done { stream, epoch }, 4))
        } else if t == 0x08 {
            Ok((FrameV::Reset { stream, epoch, reason: Reason::parse(b[4]) }, 5))
        } else if t == 0x09 {
            Ok((FrameV::Close { reason: Reason::parse(b[1]) }, 2))
        } else {
            let first = t % 2 == 1;
            let last = (t / 2) % 2 == 1;
            let seq = u32_at(b, 4);
            if t < 0x14 {
                Ok((FrameV::Stream { stream, epoch, seq, first, last, payload: b.subrange(8, b.len() as int) }, b.len() as int))
            } else {
                let n = 10 + u16_at(b, 8);
                if b.len() < n { Err(DecodeError::Truncated) }
                else { Ok((FrameV::Stream { stream, epoch, seq, first, last, payload: b.subrange(10, n) }, n)) }
            }
        }
    }
}

/// All frames of a packet body.
pub open spec fn parse_all(b: Seq<u8>) -> Result<Seq<FrameV>, DecodeError>
    decreases b.len(),
{
    if b.len() == 0 { Ok(Seq::empty()) } else {
        match parse(b) {
            Err(e) => Err(e),
            Ok((f, n)) => if n < 1 || n > b.len() { Err(DecodeError::Truncated) } else {
                match parse_all(b.subrange(n, b.len() as int)) {
                    Err(e) => Err(e),
                    Ok(rest) => Ok(seq![f] + rest),
                }
            },
        }
    }
}

/// The frames of a packet, which must have at least one.
pub open spec fn check_body(b: Seq<u8>) -> Result<Seq<FrameV>, DecodeError> {
    if b.len() == 0 { Err(DecodeError::NoFrames) } else { parse_all(b) }
}

/// The only errors that a packet can have because its end is missing.
pub open spec fn cut_error(e: DecodeError) -> bool { e is Truncated || e is NoFrames }

pub open spec fn encode_all(fs: Seq<FrameV>) -> Seq<u8>
    decreases fs.len(),
{
    if fs.len() == 0 { Seq::empty() } else { encode_all(fs.drop_last()) + encode(fs.last()) }
}

pub open spec fn all_valid(fs: Seq<FrameV>) -> bool { forall|i: int| 0 <= i < fs.len() ==> valid(#[trigger] fs[i]) }


pub proof fn parse_bounds(b: Seq<u8>)
    ensures parse(b) matches Ok((f, n)) ==> 1 <= n <= b.len(),
{
}

/// P24: the first `k` bytes of a correct packet body either decode or have an error that says so.
pub proof fn cut_body(b: Seq<u8>, k: int)
    requires check_body(b) is Ok, 0 <= k <= b.len(),
    ensures check_body(b.take(k)) matches Err(e) ==> cut_error(e),
{
    cut_frames(b, k);
}

proof fn cut_frames(b: Seq<u8>, k: int)
    requires parse_all(b) is Ok, 0 <= k <= b.len(),
    ensures parse_all(b.take(k)) matches Err(e) ==> cut_error(e),
    decreases b.len(),
{
    if k == 0 {
        return;
    }
    let c = b.take(k);
    assert(forall|i: int| 0 <= i < k ==> c[i] == b[i]);
    parse_bounds(b);
    let n = parse(b)->Ok_0.1;
    if head_size(b[0]) <= k {
        if 0x10 <= b[0] <= 0x13 {
            // It runs to the end, so what is left of it is a frame too.
            assert(parse(c)->Ok_0.1 == k);
            assert(parse_all(c.subrange(k, k)) is Ok);
        } else if n <= k {
            if n >= 10 {
                assert(c.subrange(10, n) =~= b.subrange(10, n));
            }
            assert(parse(c) is Ok && parse(c)->Ok_0.1 == n);
            let rest = b.subrange(n, b.len() as int);
            assert(c.subrange(n, k) =~= rest.take(k - n));
            cut_frames(rest, k - n);
            assert(parse_all(c.subrange(n, k)) matches Err(e) ==> parse_all(c) == Err::<Seq<FrameV>, DecodeError>(e));
        } else {
            assert(b[0] >= 0x14 ==> u16_at(c, 8) == u16_at(b, 8));
            assert(parse(c) == Err::<(FrameV, int), DecodeError>(DecodeError::Truncated));
        }
    }
}

// Reading a number back from where it was written. The big proofs below hide the arithmetic and use only these.

proof fn at16(b: Seq<u8>, i: int, v: u16)
    requires 0 <= i, i + 2 <= b.len(), b.subrange(i, i + 2) == b16(v),
    ensures u16_at(b, i) == v,
{
    let s = b.subrange(i, i + 2);
    assert(s[0] == b[i] && s[1] == b[i + 1]);
}

proof fn at32(b: Seq<u8>, i: int, v: u32)
    requires 0 <= i, i + 4 <= b.len(), b.subrange(i, i + 4) == b32(v),
    ensures u32_at(b, i) == v,
{
    assert(b.subrange(i, i + 2) =~= b.subrange(i, i + 4).subrange(0, 2));
    assert(b.subrange(i + 2, i + 4) =~= b.subrange(i, i + 4).subrange(2, 4));
    assert(b32(v).subrange(0, 2) =~= b16((v / 0x1_0000) as u16));
    assert(b32(v).subrange(2, 4) =~= b16((v % 0x1_0000) as u16));
    at16(b, i, (v / 0x1_0000) as u16);
    at16(b, i + 2, (v % 0x1_0000) as u16);
}

proof fn at64(b: Seq<u8>, i: int, v: u64)
    requires 0 <= i, i + 8 <= b.len(), b.subrange(i, i + 8) == b64(v),
    ensures u64_at(b, i) == v,
{
    assert(b.subrange(i, i + 4) =~= b.subrange(i, i + 8).subrange(0, 4));
    assert(b.subrange(i + 4, i + 8) =~= b.subrange(i, i + 8).subrange(4, 8));
    assert(b64(v).subrange(0, 4) =~= b32((v / 0x1_0000_0000) as u32));
    assert(b64(v).subrange(4, 8) =~= b32((v % 0x1_0000_0000) as u32));
    at32(b, i, (v / 0x1_0000_0000) as u32);
    at32(b, i + 4, (v % 0x1_0000_0000) as u32);
}

proof fn sizes(a: u16, b: u32, c: u64)
    ensures b16(a).len() == 2, b32(b).len() == 4, b64(c).len() == 8,
{
}

proof fn params_size(p: Params)
    ensures encode_params(p).len() == 8,
{
}

proof fn params_round_trip(b: Seq<u8>, i: int, p: Params)
    requires 0 <= i, i + 8 <= b.len(), b.subrange(i, i + 8) == encode_params(p),
    ensures params_at(b, i) == p,
{
    let e = encode_params(p);
    assert(b.subrange(i, i + 2) =~= b.subrange(i, i + 8).subrange(0, 2));
    assert(b.subrange(i + 2, i + 4) =~= b.subrange(i, i + 8).subrange(2, 4));
    assert(b.subrange(i + 4, i + 8) =~= b.subrange(i, i + 8).subrange(4, 8));
    assert(e.subrange(0, 2) =~= b16(p.max_datagram));
    assert(e.subrange(2, 4) =~= b16(p.max_ack_delay_ms));
    assert(e.subrange(4, 8) =~= b32(p.idle_timeout_ms));
    at16(b, i, p.max_datagram);
    at16(b, i + 2, p.max_ack_delay_ms);
    at32(b, i + 4, p.idle_timeout_ms);
}

/// P2 for one frame, whatever follows it.
pub proof fn frame_round_trip(f: FrameV, tail: Seq<u8>)
    requires valid(f),
    ensures parse(encode(f) + tail) == Ok::<(FrameV, int), DecodeError>((f, encode(f).len() as int)),
{
    hide(b16); hide(b32); hide(b64); hide(u16_at); hide(u32_at); hide(u64_at);
    let b = encode(f) + tail;
    match f {
        FrameV::Ping => {}
        FrameV::Close { reason } => {}
        FrameV::Ack { largest, delay, first, pairs } => {
            sizes(delay, largest, 0);
            sizes(first, largest, 0);
            assert(b.subrange(1, 5) =~= b32(largest));
            assert(b.subrange(5, 7) =~= b16(delay));
            assert(b.subrange(7, 9) =~= b16(first));
            assert(b.subrange(10, 10 + pairs.len() as int) =~= pairs);
            at32(b, 1, largest);
            at16(b, 5, delay);
            at16(b, 7, first);
        }
        FrameV::Open { stream, qos, window, .. } => {
            sizes(stream, 0, 0);
            sizes(window, 0, 0);
            assert(b.subrange(1, 3) =~= b16(stream));
            assert(b.subrange(5, 7) =~= b16(window));
            at16(b, 1, stream);
            at16(b, 5, window);
        }
        FrameV::Refuse { stream, .. } | FrameV::Done { stream, .. } | FrameV::Reset { stream, .. } => {
            sizes(stream, 0, 0);
            assert(b.subrange(1, 3) =~= b16(stream));
            at16(b, 1, stream);
        }
        FrameV::Window { stream, limit, .. } => {
            sizes(stream, limit, 0);
            assert(b.subrange(1, 3) =~= b16(stream));
            assert(b.subrange(4, 8) =~= b32(limit));
            at16(b, 1, stream);
            at32(b, 4, limit);
        }
        FrameV::Fin { stream, end, .. } => {
            sizes(stream, end, 0);
            assert(b.subrange(1, 3) =~= b16(stream));
            assert(b.subrange(4, 8) =~= b32(end));
            at16(b, 1, stream);
            at32(b, 4, end);
        }
        FrameV::Stream { stream, seq, payload, .. } => {
            let n = payload.len() as u16;
            sizes(stream, seq, 0);
            sizes(n, seq, 0);
            assert(b.subrange(1, 3) =~= b16(stream));
            assert(b.subrange(4, 8) =~= b32(seq));
            assert(b.subrange(8, 10) =~= b16(n));
            assert(b.subrange(10, 10 + payload.len() as int) =~= payload);
            at16(b, 1, stream);
            at32(b, 4, seq);
            at16(b, 8, n);
        }
    }
}

pub proof fn tail_round_trip(stream: u16, epoch: Epoch, seq: u32, first: bool, last: bool, payload: Seq<u8>)
    ensures ({
        let b = encode_tail(stream, epoch, seq, first, last, payload);
        parse(b) == Ok::<(FrameV, int), DecodeError>(
            (FrameV::Stream { stream, epoch, seq, first, last, payload }, b.len() as int))
    }),
{
    hide(b16); hide(b32); hide(b64); hide(u16_at); hide(u32_at); hide(u64_at);
    let b = encode_tail(stream, epoch, seq, first, last, payload);
    sizes(stream, seq, 0);
    assert(b.subrange(1, 3) =~= b16(stream));
    assert(b.subrange(4, 8) =~= b32(seq));
    at16(b, 1, stream);
    at32(b, 4, seq);
    assert(b.subrange(8, b.len() as int) =~= payload);
}

pub proof fn frame_size(f: FrameV)
    ensures encode(f).len() >= 1,
{
}

/// P2 for a whole packet body: the frames come back, followed by whatever comes after them.
pub proof fn body_round_trip(fs: Seq<FrameV>, tail: Seq<u8>)
    requires all_valid(fs), parse_all(tail) is Ok,
    ensures parse_all(encode_all(fs) + tail) == Ok::<Seq<FrameV>, DecodeError>(fs + parse_all(tail)->Ok_0),
    decreases fs.len(),
{
    hide(parse); hide(encode); hide(valid);
    if fs.len() == 0 {
        assert(encode_all(fs) + tail =~= tail);
        assert(fs + parse_all(tail)->Ok_0 =~= parse_all(tail)->Ok_0);
    } else {
        let f = fs.last();
        let more = encode(f) + tail;
        frame_round_trip(f, tail);
        frame_size(f);
        let n = encode(f).len() as int;
        assert(more.subrange(n, more.len() as int) =~= tail);
        assert(parse_all(more) == Ok::<Seq<FrameV>, DecodeError>(seq![f] + parse_all(tail)->Ok_0));
        assert(all_valid(fs.drop_last()));
        body_round_trip(fs.drop_last(), more);
        assert(encode_all(fs) + tail =~= encode_all(fs.drop_last()) + more);
        assert(fs.drop_last() + (seq![f] + parse_all(tail)->Ok_0) =~= fs + parse_all(tail)->Ok_0);
    }
}

pub open spec fn control_valid(c: Control) -> bool {
    match c {
        Control::Init { src_tag, nonce, .. } => src_tag != 0 && nonce != 0,
        Control::InitOk { dst_tag, src_tag, nonce, .. } => dst_tag != 0 && src_tag != 0 && nonce != 0,
        Control::Reject { dst_tag, nonce, .. } => dst_tag != 0 && nonce != 0,
        Control::Gone { tag } => tag != 0,
    }
}

pub open spec fn encode_params(p: Params) -> Seq<u8> {
    b16(p.max_datagram) + b16(p.max_ack_delay_ms) + b32(p.idle_timeout_ms)
}

pub open spec fn params_at(b: Seq<u8>, i: int) -> Params {
    Params { max_datagram: u16_at(b, i), max_ack_delay_ms: u16_at(b, i + 2), idle_timeout_ms: u32_at(b, i + 4) }
}

/// The bytes of a packet outside of a connection (spec section 3.1).
pub open spec fn encode_control(c: Control) -> Seq<u8> {
    match c {
        Control::Init { src_tag, nonce, params } => seq![0x19u8] + b32(src_tag) + b64(nonce) + encode_params(params),
        Control::InitOk { dst_tag, src_tag, nonce, params } =>
            seq![0x1Au8] + b32(dst_tag) + b32(src_tag) + b64(nonce) + encode_params(params),
        Control::Reject { dst_tag, nonce, reason } => seq![0x1Bu8] + b32(dst_tag) + b64(nonce) + seq![reason.byte()],
        Control::Gone { tag } => seq![0x1Du8] + b32(tag),
    }
}

pub open spec fn encode_header(dst_tag: u32, pn: u32) -> Seq<u8> { seq![0x1Cu8] + b32(dst_tag) + b32(pn) }

pub ghost enum PacketV {
    Control(Control),
    Data { dst_tag: u32, pn: u32, body: Seq<u8> },
}

pub open spec fn parse_packet(b: Seq<u8>) -> Result<PacketV, DecodeError> {
    if b.len() == 0 {
        Err(DecodeError::Truncated)
    } else if b[0] == 0x19 {
        if b.len() < 21 { Err(DecodeError::Truncated) }
        else if u32_at(b, 1) == 0 || u64_at(b, 5) == 0 { Err(DecodeError::ZeroId) }
        else { Ok(PacketV::Control(Control::Init { src_tag: u32_at(b, 1), nonce: u64_at(b, 5), params: params_at(b, 13) })) }
    } else if b[0] == 0x1A {
        if b.len() < 25 { Err(DecodeError::Truncated) }
        else if u32_at(b, 1) == 0 || u32_at(b, 5) == 0 || u64_at(b, 9) == 0 { Err(DecodeError::ZeroId) }
        else {
            Ok(PacketV::Control(Control::InitOk {
                dst_tag: u32_at(b, 1), src_tag: u32_at(b, 5), nonce: u64_at(b, 9), params: params_at(b, 17),
            }))
        }
    } else if b[0] == 0x1B {
        if b.len() < 14 { Err(DecodeError::Truncated) }
        else if b.len() > 14 { Err(DecodeError::TooLong) }
        else if u32_at(b, 1) == 0 || u64_at(b, 5) == 0 { Err(DecodeError::ZeroId) }
        else { Ok(PacketV::Control(Control::Reject { dst_tag: u32_at(b, 1), nonce: u64_at(b, 5), reason: Reason::parse(b[13]) })) }
    } else if b[0] == 0x1C {
        if b.len() < 9 { Err(DecodeError::Truncated) }
        else if u32_at(b, 1) == 0 { Err(DecodeError::ZeroId) }
        else { Ok(PacketV::Data { dst_tag: u32_at(b, 1), pn: u32_at(b, 5), body: b.subrange(9, b.len() as int) }) }
    } else if b[0] == 0x1D {
        if b.len() < 5 { Err(DecodeError::Truncated) }
        else if b.len() > 5 { Err(DecodeError::TooLong) }
        else if u32_at(b, 1) == 0 { Err(DecodeError::ZeroId) }
        else { Ok(PacketV::Control(Control::Gone { tag: u32_at(b, 1) })) }
    } else {
        Err(DecodeError::UnknownPacket)
    }
}

/// P2 for the packets outside of a connection.
pub proof fn control_round_trip(c: Control)
    requires control_valid(c),
    ensures parse_packet(encode_control(c)) == Ok::<PacketV, DecodeError>(PacketV::Control(c)),
{
    hide(b16); hide(b32); hide(b64); hide(u16_at); hide(u32_at); hide(u64_at);
    hide(encode_params); hide(params_at);
    let b = encode_control(c);
    match c {
        Control::Init { src_tag, nonce, params } => {
            sizes(0, src_tag, nonce);
            params_size(params);
            assert(b.subrange(1, 5) =~= b32(src_tag));
            assert(b.subrange(5, 13) =~= b64(nonce));
            assert(b.subrange(13, 21) =~= encode_params(params));
            at32(b, 1, src_tag);
            at64(b, 5, nonce);
            params_round_trip(b, 13, params);
        }
        Control::InitOk { dst_tag, src_tag, nonce, params } => {
            sizes(0, dst_tag, nonce);
            sizes(0, src_tag, nonce);
            params_size(params);
            assert(b.subrange(1, 5) =~= b32(dst_tag));
            assert(b.subrange(5, 9) =~= b32(src_tag));
            assert(b.subrange(9, 17) =~= b64(nonce));
            assert(b.subrange(17, 25) =~= encode_params(params));
            at32(b, 1, dst_tag);
            at32(b, 5, src_tag);
            at64(b, 9, nonce);
            params_round_trip(b, 17, params);
        }
        Control::Reject { dst_tag, nonce, .. } => {
            sizes(0, dst_tag, nonce);
            assert(b.subrange(1, 5) =~= b32(dst_tag));
            assert(b.subrange(5, 13) =~= b64(nonce));
            at32(b, 1, dst_tag);
            at64(b, 5, nonce);
        }
        Control::Gone { tag } => {
            sizes(0, tag, 0);
            assert(b.subrange(1, 5) =~= b32(tag));
            at32(b, 1, tag);
        }
    }
}

/// P2 for the header of a DATA packet.
pub proof fn data_round_trip(dst_tag: u32, pn: u32, body: Seq<u8>)
    requires dst_tag != 0,
    ensures parse_packet(encode_header(dst_tag, pn) + body) == Ok::<PacketV, DecodeError>(PacketV::Data { dst_tag, pn, body }),
{
    hide(b16); hide(b32); hide(b64); hide(u16_at); hide(u32_at); hide(u64_at);
    let b = encode_header(dst_tag, pn) + body;
    sizes(0, dst_tag, 0);
    sizes(0, pn, 0);
    assert(b.subrange(1, 5) =~= b32(dst_tag));
    assert(b.subrange(5, 9) =~= b32(pn));
    at32(b, 1, dst_tag);
    at32(b, 5, pn);
    assert(b.subrange(9, b.len() as int) =~= body);
}

/// P2 for a packet that ends with a STREAM frame without length.
pub proof fn packet_with_tail(
    dst_tag: u32, pn: u32, fs: Seq<FrameV>, stream: u16, epoch: Epoch, seq: u32, first: bool, last: bool, payload: Seq<u8>,
)
    requires dst_tag != 0, all_valid(fs),
    ensures ({
        let body = encode_all(fs) + encode_tail(stream, epoch, seq, first, last, payload);
        &&& parse_packet(encode_header(dst_tag, pn) + body) == Ok::<PacketV, DecodeError>(PacketV::Data { dst_tag, pn, body })
        &&& check_body(body) == Ok::<Seq<FrameV>, DecodeError>(
                fs.push(FrameV::Stream { stream, epoch, seq, first, last, payload }))
    }),
{
    hide(parse);
    let f = FrameV::Stream { stream, epoch, seq, first, last, payload };
    let tail = encode_tail(stream, epoch, seq, first, last, payload);
    assert(tail.len() >= 8);
    data_round_trip(dst_tag, pn, encode_all(fs) + tail);
    tail_round_trip(stream, epoch, seq, first, last, payload);
    assert(tail.subrange(tail.len() as int, tail.len() as int) =~= Seq::<u8>::empty());
    assert(parse_all(Seq::<u8>::empty()) == Ok::<Seq<FrameV>, DecodeError>(Seq::empty()));
    assert(parse_all(tail)->Ok_0 =~= seq![f]);
    body_round_trip(fs, tail);
    assert(fs + seq![f] =~= fs.push(f));
}

} // verus!

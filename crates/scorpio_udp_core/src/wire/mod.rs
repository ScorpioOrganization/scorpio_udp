//! Packets and frames as bytes (spec section 3, properties P1 and P2).
//!
//! This folder is the only place that knows byte positions and type codes.
//!
//! Decoding has two steps, because the reaction to bad input depends on the tag (spec section 9). [`Packet::decode`]
//! reads the header, then the caller checks the tag, and [`Body::check`] checks all frames before any of them is used.

// Verus has no specification for `is_empty` on slices and `is_multiple_of`.
#![allow(clippy::len_zero, clippy::manual_is_multiple_of)]

use crate::seq::Epoch;
use alloc::vec::Vec;
use vstd::prelude::*;
use vstd::slice::slice_subrange;
#[cfg(verus_only)]
use vstd::slice::spec_slice_len;

#[allow(missing_docs)]
#[doc(hidden)]
pub mod model;
// Verus also needs the names of the mathematical types in a normal build.
#[allow(unused_imports)]
use model::*;

verus! {

/// Why bytes are not a packet or not a frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DecodeError {
    /// The first byte is no v2 packet type. Every v1 packet ends here.
    UnknownPacket,
    /// It ends before all its fields.
    Truncated,
    /// It has bytes left over.
    TooLong,
    /// A tag or nonce is 0.
    ZeroId,
    /// A DATA packet without a frame.
    NoFrames,
    /// The first byte of a frame is unknown.
    UnknownFrame,
    /// A number of packets in an ACK is 0.
    ZeroCount,
    /// The QoS value is above 4.
    BadQos,
    /// An OPEN with window 0.
    ZeroWindow,
}

impl DecodeError {
    /// What is left of a correct DATA packet that lost its end either decodes or gives one of these errors, see
    /// [`model::cut_body`]. All others show that something else is wrong.
    pub fn is_cut(self) -> (r: bool)
        ensures r <==> cut_error(self),
    {
        matches!(self, DecodeError::Truncated | DecodeError::NoFrames)
    }
}

/// Why something was not written. The buffer is unchanged then.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EncodeError {
    /// It does not fit into the datagram.
    NoRoom,
    /// A single field has a value that cannot be written, such as a tag of 0.
    Invalid,
}

/// The delivery mode of a stream (spec section 7).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Qos {
    /// Best effort, any order.
    Unreliable,
    /// Best effort, never an older message after a newer one.
    LatestOnly,
    /// Exactly once, any order.
    ReliableUnordered,
    /// Exactly once, in order.
    ReliableOrdered,
    /// The newest message always arrives, older ones may be skipped.
    ReliableLatestOnly,
}

impl Qos {
    /// The value on the wire, as mathematics.
    pub open spec fn byte(self) -> u8 {
        match self { Qos::Unreliable => 0, Qos::LatestOnly => 1, Qos::ReliableUnordered => 2, Qos::ReliableOrdered => 3, Qos::ReliableLatestOnly => 4 }
    }

    /// Reading the value, as mathematics.
    pub open spec fn parse(b: u8) -> Option<Qos> {
        if b == 0 { Some(Qos::Unreliable) } else if b == 1 { Some(Qos::LatestOnly) }
        else if b == 2 { Some(Qos::ReliableUnordered) } else if b == 3 { Some(Qos::ReliableOrdered) }
        else if b == 4 { Some(Qos::ReliableLatestOnly) } else { None }
    }

    /// The value on the wire.
    pub fn to_byte(self) -> (r: u8)
        ensures r == self.byte(),
    {
        match self { Qos::Unreliable => 0, Qos::LatestOnly => 1, Qos::ReliableUnordered => 2, Qos::ReliableOrdered => 3, Qos::ReliableLatestOnly => 4 }
    }

    /// `None` for values above 4 (finding F11).
    pub fn from_byte(b: u8) -> (r: Option<Self>)
        ensures r == Qos::parse(b),
    {
        match b {
            0 => Some(Qos::Unreliable),
            1 => Some(Qos::LatestOnly),
            2 => Some(Qos::ReliableUnordered),
            3 => Some(Qos::ReliableOrdered),
            4 => Some(Qos::ReliableLatestOnly),
            _ => None,
        }
    }
}

/// Reason codes (spec section 10). SPEC-GUESS: the list may still change.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Reason {
    /// Regular end.
    Closed,
    /// The side takes no connections or streams.
    NotAccepting,
    /// Too many are waiting.
    Busy,
    /// Both sides opened the stream with different modes.
    QosMismatch,
    /// It took too long.
    Timeout,
    /// A newer connection took over.
    Replaced,
    /// The peer broke the protocol.
    ProtocolError,
    /// Ended at once. Unknown codes are read as this one.
    Reset,
    /// The application said no.
    Refused,
}

impl Reason {
    /// The value on the wire, as mathematics.
    pub open spec fn byte(self) -> u8 {
        match self {
            Reason::Closed => 0, Reason::NotAccepting => 1, Reason::Busy => 2, Reason::QosMismatch => 3,
            Reason::Timeout => 4, Reason::Replaced => 5, Reason::ProtocolError => 6, Reason::Reset => 7, Reason::Refused => 8,
        }
    }

    /// Reading the value, as mathematics.
    pub open spec fn parse(b: u8) -> Reason {
        if b == 0 { Reason::Closed } else if b == 1 { Reason::NotAccepting } else if b == 2 { Reason::Busy }
        else if b == 3 { Reason::QosMismatch } else if b == 4 { Reason::Timeout } else if b == 5 { Reason::Replaced }
        else if b == 6 { Reason::ProtocolError } else if b == 8 { Reason::Refused } else { Reason::Reset }
    }

    /// The value on the wire.
    pub fn to_byte(self) -> (r: u8)
        ensures r == self.byte(),
    {
        match self {
            Reason::Closed => 0, Reason::NotAccepting => 1, Reason::Busy => 2, Reason::QosMismatch => 3,
            Reason::Timeout => 4, Reason::Replaced => 5, Reason::ProtocolError => 6, Reason::Reset => 7, Reason::Refused => 8,
        }
    }

    /// Reads a reason code. There is no invalid one.
    pub fn from_byte(b: u8) -> (r: Self)
        ensures r == Reason::parse(b),
    {
        match b {
            0 => Reason::Closed,
            1 => Reason::NotAccepting,
            2 => Reason::Busy,
            3 => Reason::QosMismatch,
            4 => Reason::Timeout,
            5 => Reason::Replaced,
            6 => Reason::ProtocolError,
            8 => Reason::Refused,
            _ => Reason::Reset,
        }
    }
}

/// What each side announces in the handshake.
///
/// The ranges of section 10 are checked by the connection logic, not here.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Params {
    /// Largest datagram the side can receive.
    pub max_datagram: u16,
    /// Longest time it holds back an acknowledgement.
    pub max_ack_delay_ms: u16,
    /// Time without a packet after which it gives up.
    pub idle_timeout_ms: u32,
}

/// The packets that need no connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Control {
    /// First packet of the dialer.
    Init {
        /// Tag that the sender wants to see on every packet to it.
        src_tag: u32,
        /// Names this attempt.
        nonce: u64,
        /// Limits of the sender.
        params: Params,
    },
    /// Answer of the acceptor.
    InitOk {
        /// `src_tag` of the INIT.
        dst_tag: u32,
        /// Tag of the acceptor.
        src_tag: u32,
        /// Copied from the INIT.
        nonce: u64,
        /// Limits of the sender.
        params: Params,
    },
    /// The acceptor does not want the connection.
    Reject {
        /// `src_tag` of the INIT.
        dst_tag: u32,
        /// Copied from the INIT.
        nonce: u64,
        /// Why.
        reason: Reason,
    },
    /// The tag of a DATA packet is unknown here.
    Gone {
        /// The unknown tag.
        tag: u32,
    },
}

/// A packet whose frames are not checked yet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Packet<'a> {
    /// INIT, INIT_OK, REJECT or GONE.
    Control(Control),
    /// DATA.
    Data {
        /// Tag of the receiver.
        dst_tag: u32,
        /// Low half of the packet number, see [`crate::seq::restore`].
        pn: u32,
        /// The frames.
        body: Body<'a>,
    },
}

/// The frames of a DATA packet before they are checked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Body<'a>(&'a [u8]);

/// One pair of an ACK: going down from the range before, `missing` numbers were not received, then `received` were.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AckPair {
    /// Numbers not received, at least 1.
    pub missing: u16,
    /// Numbers received, at least 1.
    pub received: u16,
}

/// The pairs of an ACK, still in the memory of the datagram.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AckPairs<'a>(&'a [u8]);

/// One frame. Its payload stays in the memory of the datagram.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Frame<'a> {
    /// Asks for an acknowledgement.
    Ping,
    /// Received packets.
    Ack {
        /// Low half of the highest packet number received.
        largest: u32,
        /// Time since it arrived in 0.1 ms.
        delay: u16,
        /// How many packets up to and including it were received, at least 1.
        first: u16,
        /// The older ranges.
        pairs: AckPairs<'a>,
    },
    /// Opens or accepts a stream.
    Open {
        /// Stream number.
        stream: u16,
        /// Epoch of the sender.
        epoch: Epoch,
        /// Delivery mode.
        qos: Qos,
        /// Receive window of the sender in fragments, at least 1.
        window: u16,
    },
    /// Turns down an OPEN.
    Refuse {
        /// Stream number.
        stream: u16,
        /// Epoch of the receiver.
        epoch: Epoch,
        /// Why.
        reason: Reason,
    },
    /// Raises the send limit.
    Window {
        /// Stream number.
        stream: u16,
        /// Epoch of the receiver.
        epoch: Epoch,
        /// Low half of the first number that may not be sent.
        limit: u32,
    },
    /// No more messages.
    Fin {
        /// Stream number.
        stream: u16,
        /// Epoch of the sender.
        epoch: Epoch,
        /// `final` in the spec: low half of the number of fragments of this incarnation.
        end: u32,
    },
    /// Everything up to the FIN of the receiver arrived.
    Done {
        /// Stream number.
        stream: u16,
        /// Epoch of the receiver.
        epoch: Epoch,
    },
    /// Ends the stream at once.
    Reset {
        /// Stream number.
        stream: u16,
        /// Epoch of the sender.
        epoch: Epoch,
        /// Why.
        reason: Reason,
    },
    /// Ends the connection.
    Close {
        /// Why.
        reason: Reason,
    },
    /// One fragment of a message.
    Stream(StreamFrame<'a>),
}

/// One fragment of a message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StreamFrame<'a> {
    /// Stream number.
    pub stream: u16,
    /// Epoch of the sender.
    pub epoch: Epoch,
    /// Low half of the fragment number.
    pub seq: u32,
    /// First fragment of its message.
    pub first: bool,
    /// Last fragment of its message.
    pub last: bool,
    /// Bytes of the message.
    pub payload: &'a [u8],
}

impl<'a> View for StreamFrame<'a> {
    type V = FrameV;
    open spec fn view(&self) -> FrameV {
        FrameV::Stream {
            stream: self.stream, epoch: self.epoch, seq: self.seq, first: self.first, last: self.last, payload: self.payload@,
        }
    }
}

impl<'a> View for AckPairs<'a> {
    type V = Seq<u8>;
    closed spec fn view(&self) -> Seq<u8> { self.0@ }
}

impl<'a> View for Body<'a> {
    type V = Seq<u8>;
    closed spec fn view(&self) -> Seq<u8> { self.0@ }
}

impl<'a> View for Frame<'a> {
    type V = FrameV;
    open spec fn view(&self) -> FrameV {
        match *self {
            Frame::Ping => FrameV::Ping,
            Frame::Ack { largest, delay, first, pairs } => FrameV::Ack { largest, delay, first, pairs: pairs@ },
            Frame::Open { stream, epoch, qos, window } => FrameV::Open { stream, epoch, qos, window },
            Frame::Refuse { stream, epoch, reason } => FrameV::Refuse { stream, epoch, reason },
            Frame::Window { stream, epoch, limit } => FrameV::Window { stream, epoch, limit },
            Frame::Fin { stream, epoch, end } => FrameV::Fin { stream, epoch, end },
            Frame::Done { stream, epoch } => FrameV::Done { stream, epoch },
            Frame::Reset { stream, epoch, reason } => FrameV::Reset { stream, epoch, reason },
            Frame::Close { reason } => FrameV::Close { reason },
            Frame::Stream(s) => s@,
        }
    }
}

impl<'a> View for Packet<'a> {
    type V = PacketV;
    open spec fn view(&self) -> PacketV {
        match *self {
            Packet::Control(c) => PacketV::Control(c),
            Packet::Data { dst_tag, pn, body } => PacketV::Data { dst_tag, pn, body: body@ },
        }
    }
}

fn get16(b: &[u8], i: usize) -> (r: u16)
    requires i + 2 <= b@.len(),
    ensures r == u16_at(b@, i as int),
{
    proof { assert(b@.len() == spec_slice_len(b)); }
    b[i] as u16 * 256 + b[i + 1] as u16
}

fn get32(b: &[u8], i: usize) -> (r: u32)
    requires i + 4 <= b@.len(),
    ensures r == u32_at(b@, i as int),
{
    proof { assert(b@.len() == spec_slice_len(b)); }
    get16(b, i) as u32 * 0x1_0000 + get16(b, i + 2) as u32
}

fn get64(b: &[u8], i: usize) -> (r: u64)
    requires i + 8 <= b@.len(),
    ensures r == u64_at(b@, i as int),
{
    proof { assert(b@.len() == spec_slice_len(b)); }
    get32(b, i) as u64 * 0x1_0000_0000 + get32(b, i + 4) as u64
}

fn get_params(b: &[u8], i: usize) -> (r: Params)
    requires i + 8 <= b@.len(),
    ensures r == params_at(b@, i as int),
{
    proof { assert(b@.len() == spec_slice_len(b)); }
    Params { max_datagram: get16(b, i), max_ack_delay_ms: get16(b, i + 2), idle_timeout_ms: get32(b, i + 4) }
}

impl<'a> Packet<'a> {
    /// Reads the header of a datagram. Copies nothing and never fails in another way than `Err` (P1).
    ///
    /// The caller drops datagrams above its own `max_datagram` before, because only it knows that limit.
    pub fn decode(b: &'a [u8]) -> (r: Result<Self, DecodeError>)
        ensures
            r matches Ok(p) ==> parse_packet(b@) == Ok::<PacketV, DecodeError>(p@),
            r matches Err(e) ==> parse_packet(b@) == Err::<PacketV, DecodeError>(e),
    {
        if b.len() == 0 {
            return Err(DecodeError::Truncated);
        }
        let (min, max) = match b[0] {
            0x19 => (21, usize::MAX),
            0x1A => (25, usize::MAX),
            0x1B => (14, 14),
            0x1C => (DATA_HEADER, usize::MAX),
            0x1D => (5, 5),
            _ => return Err(DecodeError::UnknownPacket),
        };
        if b.len() < min {
            return Err(DecodeError::Truncated);
        }
        if b.len() > max {
            return Err(DecodeError::TooLong);
        }
        let tag = get32(b, 1);
        if tag == 0 {
            return Err(DecodeError::ZeroId);
        }
        match b[0] {
            0x19 => {
                let nonce = get64(b, 5);
                if nonce == 0 {
                    return Err(DecodeError::ZeroId);
                }
                Ok(Packet::Control(Control::Init { src_tag: tag, nonce, params: get_params(b, 13) }))
            }
            0x1A => {
                let (src_tag, nonce) = (get32(b, 5), get64(b, 9));
                if src_tag == 0 || nonce == 0 {
                    return Err(DecodeError::ZeroId);
                }
                Ok(Packet::Control(Control::InitOk { dst_tag: tag, src_tag, nonce, params: get_params(b, 17) }))
            }
            0x1B => {
                let nonce = get64(b, 5);
                if nonce == 0 {
                    return Err(DecodeError::ZeroId);
                }
                Ok(Packet::Control(Control::Reject { dst_tag: tag, nonce, reason: Reason::from_byte(b[13]) }))
            }
            0x1C => Ok(Packet::Data { dst_tag: tag, pn: get32(b, 5), body: Body(slice_subrange(b, 9, b.len())) }),
            _ => Ok(Packet::Control(Control::Gone { tag })),
        }
    }
}

impl<'a> Body<'a> {
    /// Checks every frame before the first one is used, so a bad packet has no effect at all.
    pub fn check(self) -> (r: Result<Frames<'a>, DecodeError>)
        ensures
            r matches Ok(f) ==> check_body(self@) == Ok::<Seq<FrameV>, DecodeError>(f.left()),
            r matches Err(e) ==> check_body(self@) == Err::<Seq<FrameV>, DecodeError>(e),
    {
        if self.0.len() == 0 {
            return Err(DecodeError::NoFrames);
        }
        let mut rest = self.0;
        while rest.len() > 0
            invariant
                parse_all(self@) is Ok <==> parse_all(rest@) is Ok,
                parse_all(rest@) matches Err(e) ==> parse_all(self@) == Err::<Seq<FrameV>, DecodeError>(e),
            decreases rest.len(),
        {
            proof { parse_bounds(rest@); }
            let (_, n) = read_frame(rest)?;
            rest = slice_subrange(rest, n, rest.len());
        }
        Ok(Frames { rest: self.0 })
    }
}

/// The frames of a checked packet.
#[derive(Clone, Copy, Debug)]
pub struct Frames<'a> {
    rest: &'a [u8],
}

impl<'a> Frames<'a> {
    #[verifier::type_invariant]
    spec fn inv(self) -> bool { parse_all(self.rest@) is Ok }

    /// The frames that `next_frame` will still return.
    pub closed spec fn left(self) -> Seq<FrameV> { parse_all(self.rest@)->Ok_0 }

    /// The next frame, or `None` after the last one.
    pub fn next_frame(&mut self) -> (r: Option<Frame<'a>>)
        ensures
            r is None ==> old(self).left().len() == 0,
            r matches Some(f) ==> old(self).left() =~= seq![f@] + final(self).left(),
    {
        proof { use_type_invariant(&*self); parse_bounds(self.rest@); }
        let rest = self.rest;
        if rest.len() == 0 {
            return None;
        }
        match read_frame(rest) {
            Ok((f, n)) => {
                self.rest = slice_subrange(rest, n, rest.len());
                Some(f)
            }
            Err(_) => { proof { assert(false); } None }
        }
    }
}

impl<'a> AckPairs<'a> {
    #[verifier::type_invariant]
    spec fn inv(self) -> bool { pairs_ok(self.0@) }

    /// Reads pairs from bytes that [`push_ack_pair`] wrote. `None` if one is 0 or there are more than 255.
    pub fn from_bytes(b: &'a [u8]) -> (r: Option<Self>)
        ensures r is Some <==> pairs_ok(b@), r matches Some(p) ==> p@ == b@,
    {
        if b.len() % 4 != 0 || b.len() > 1020 {
            return None;
        }
        let mut i: usize = 0;
        while i < b.len() / 2
            invariant
                b@.len() % 4 == 0, b@.len() <= 1020, i <= b@.len() / 2,
                forall|k: int| 0 <= k < i ==> #[trigger] u16_at(b@, 2 * k) != 0,
            decreases b@.len() / 2 - i,
        {
            if get16(b, 2 * i) == 0 {
                proof { assert(u16_at(b@, 2 * (i as int)) == 0); }
                return None;
            }
            i += 1;
        }
        Some(AckPairs(b))
    }

    /// Number of pairs.
    pub fn count(&self) -> (r: usize)
        ensures r == self@.len() / 4,
    {
        self.0.len() / 4
    }

    /// Pair number `i`, from new to old.
    pub fn get(&self, i: usize) -> (r: Option<AckPair>)
        ensures
            r is Some <==> i < self@.len() / 4,
            r matches Some(p) ==> p.missing != 0 && p.received != 0
                && p.missing == u16_at(self@, 4 * i) && p.received == u16_at(self@, 4 * i + 2),
    {
        proof { use_type_invariant(self); }
        if i >= self.0.len() / 4 {
            return None;
        }
        proof {
            assert(u16_at(self.0@, 2 * (2 * i as int)) != 0);
            assert(u16_at(self.0@, 2 * (2 * i + 1)) != 0);
        }
        Some(AckPair { missing: get16(self.0, 4 * i), received: get16(self.0, 4 * i + 2) })
    }
}

/// Appends a pair for [`AckPairs::from_bytes`].
pub fn push_ack_pair(out: &mut Vec<u8>, pair: AckPair)
    ensures final(out)@ == old(out)@ + b16(pair.missing) + b16(pair.received),
{
    put16(out, pair.missing);
    put16(out, pair.received);
}

/// The first frame of `b` and its size.
fn read_frame<'a>(b: &'a [u8]) -> (r: Result<(Frame<'a>, usize), DecodeError>)
    ensures
        r matches Ok((f, n)) ==> parse(b@) == Ok::<(FrameV, int), DecodeError>((f@, n as int)),
        r matches Err(e) ==> parse(b@) == Err::<(FrameV, int), DecodeError>(e),
{
    if b.len() == 0 {
        return Err(DecodeError::Truncated);
    }
    let t = b[0];
    let head = match t {
        0x01 => 1,
        0x02 => 10,
        0x03 => 7,
        0x04 | 0x08 => 5,
        0x05 | 0x06 => 8,
        0x07 => 4,
        0x09 => 2,
        0x10..=0x13 => 8,
        0x14..=0x17 => 10,
        _ => return Err(DecodeError::UnknownFrame),
    };
    if b.len() < head {
        return Err(DecodeError::Truncated);
    }
    if t == 0x01 {
        return Ok((Frame::Ping, 1));
    }
    if t == 0x09 {
        return Ok((Frame::Close { reason: Reason::from_byte(b[1]) }, 2));
    }
    if t == 0x02 {
        let n = 10 + 4 * b[9] as usize;
        if b.len() < n {
            return Err(DecodeError::Truncated);
        }
        let first = get16(b, 7);
        if first == 0 {
            return Err(DecodeError::ZeroCount);
        }
        return match AckPairs::from_bytes(slice_subrange(b, 10, n)) {
            None => Err(DecodeError::ZeroCount),
            Some(pairs) => Ok((Frame::Ack { largest: get32(b, 1), delay: get16(b, 5), first, pairs }, n)),
        };
    }
    let stream = get16(b, 1);
    let epoch = Epoch(b[3]);
    match t {
        0x03 => {
            let qos = match Qos::from_byte(b[4]) {
                None => return Err(DecodeError::BadQos),
                Some(q) => q,
            };
            let window = get16(b, 5);
            if window == 0 {
                return Err(DecodeError::ZeroWindow);
            }
            Ok((Frame::Open { stream, epoch, qos, window }, 7))
        }
        0x04 => Ok((Frame::Refuse { stream, epoch, reason: Reason::from_byte(b[4]) }, 5)),
        0x05 => Ok((Frame::Window { stream, epoch, limit: get32(b, 4) }, 8)),
        0x06 => Ok((Frame::Fin { stream, epoch, end: get32(b, 4) }, 8)),
        0x07 => Ok((Frame::Done { stream, epoch }, 4)),
        0x08 => Ok((Frame::Reset { stream, epoch, reason: Reason::from_byte(b[4]) }, 5)),
        _ => {
            let (first, last) = (t % 2 == 1, (t / 2) % 2 == 1);
            let (start, end) = if t < 0x14 { (8, b.len()) } else { (10, 10 + get16(b, 8) as usize) };
            if b.len() < end {
                return Err(DecodeError::Truncated);
            }
            let payload = slice_subrange(b, start, end);
            Ok((Frame::Stream(StreamFrame { stream, epoch, seq: get32(b, 4), first, last, payload }), end))
        }
    }
}

fn put16(out: &mut Vec<u8>, v: u16)
    ensures final(out)@ == old(out)@ + b16(v),
{
    out.push((v / 256) as u8);
    out.push((v % 256) as u8);
    proof { assert(out@ =~= old(out)@ + b16(v)); }
}

fn put32(out: &mut Vec<u8>, v: u32)
    ensures final(out)@ == old(out)@ + b32(v),
{
    put16(out, (v / 0x1_0000) as u16);
    put16(out, (v % 0x1_0000) as u16);
    proof { assert(out@ =~= old(out)@ + b32(v)); }
}

fn put64(out: &mut Vec<u8>, v: u64)
    ensures final(out)@ == old(out)@ + b64(v),
{
    put32(out, (v / 0x1_0000_0000) as u32);
    put32(out, (v % 0x1_0000_0000) as u32);
    proof { assert(out@ =~= old(out)@ + b64(v)); }
}

fn put_params(out: &mut Vec<u8>, p: Params)
    ensures final(out)@ == old(out)@ + encode_params(p),
{
    put16(out, p.max_datagram);
    put16(out, p.max_ack_delay_ms);
    put32(out, p.idle_timeout_ms);
    proof { assert(out@ =~= old(out)@ + encode_params(p)); }
}

impl Control {
    /// Appends the packet to `out` and keeps what is already there. A tag or nonce of 0 is `Invalid`.
    pub fn encode(&self, out: &mut Vec<u8>) -> (r: Result<(), EncodeError>)
        ensures
            r is Ok <==> control_valid(*self),
            r is Ok ==> final(out)@ == old(out)@ + encode_control(*self),
            r is Err ==> final(out)@ == old(out)@,
    {
        hide(b16); hide(b32); hide(b64); hide(encode_params);
        match *self {
            Control::Init { src_tag, nonce, params } => {
                if src_tag == 0 || nonce == 0 {
                    return Err(EncodeError::Invalid);
                }
                out.push(0x19);
                put32(out, src_tag);
                put64(out, nonce);
                put_params(out, params);
            }
            Control::InitOk { dst_tag, src_tag, nonce, params } => {
                if dst_tag == 0 || src_tag == 0 || nonce == 0 {
                    return Err(EncodeError::Invalid);
                }
                out.push(0x1A);
                put32(out, dst_tag);
                put32(out, src_tag);
                put64(out, nonce);
                put_params(out, params);
            }
            Control::Reject { dst_tag, nonce, reason } => {
                if dst_tag == 0 || nonce == 0 {
                    return Err(EncodeError::Invalid);
                }
                out.push(0x1B);
                put32(out, dst_tag);
                put64(out, nonce);
                out.push(reason.to_byte());
            }
            Control::Gone { tag } => {
                if tag == 0 {
                    return Err(EncodeError::Invalid);
                }
                out.push(0x1D);
                put32(out, tag);
            }
        }
        proof { assert(out@ =~= old(out)@ + encode_control(*self)); }
        Ok(())
    }
}

/// Bytes of a DATA packet before its frames.
pub const DATA_HEADER: usize = 9;

/// Bytes of a STREAM frame without length, before its payload.
pub const STREAM_HEADER: usize = 8;

/// The most payload one STREAM frame can carry if it has the datagram for itself. 0 if there is no room for any.
///
/// `datagram` is the smaller `max_datagram` of both sides (spec section 5.2).
pub fn max_payload(datagram: usize) -> (r: usize)
    ensures
        r == if datagram <= 17 { 0 } else { datagram - 17 },
        r > 0 ==> DATA_HEADER + STREAM_HEADER + r == datagram,
{
    if datagram <= DATA_HEADER + STREAM_HEADER { 0 } else { datagram - DATA_HEADER - STREAM_HEADER }
}

/// Appends one DATA packet to a buffer.
///
/// It owns the buffer while it writes and gives it back at the end, so one buffer can serve all packets. Like
/// [`Control::encode`] it keeps what is already in the buffer: the caller clears it, or puts several packets behind
/// each other to send them with one system call.
// Rust does not see that the proofs read the ghost fields.
#[allow(dead_code)]
pub struct DataWriter {
    out: Vec<u8>,
    start: usize,
    max: usize,
    before: Ghost<Seq<u8>>,
    frames: Ghost<Seq<FrameV>>,
    dst_tag: Ghost<u32>,
    pn: Ghost<u32>,
}

impl DataWriter {
    /// Holds for every writer: `new` makes it true and each method keeps it. It is a condition instead of a type
    /// invariant, because Verus does not allow calls that may allocate while an invariant is open.
    pub closed spec fn wf(self) -> bool {
        &&& self.dst_tag@ != 0
        &&& self.start == self.before@.len()
        &&& self.start + 9 <= self.out@.len()
        &&& self.out@.len() - self.start <= self.max
        &&& self.out@ == self.before@ + (encode_header(self.dst_tag@, self.pn@) + encode_all(self.frames@))
        &&& all_valid(self.frames@)
    }

    /// The frames written so far.
    pub closed spec fn written(self) -> Seq<FrameV> { self.frames@ }

    /// What the buffer held before this packet.
    pub closed spec fn prefix(self) -> Seq<u8> { self.before@ }

    /// Size of the packet so far.
    pub closed spec fn size(self) -> int { self.out@.len() - self.start }

    /// Largest size of the packet.
    pub closed spec fn limit(self) -> int { self.max as int }

    /// Tag of the receiver.
    pub closed spec fn tag(self) -> u32 { self.dst_tag@ }

    /// Low half of the packet number.
    pub closed spec fn number(self) -> u32 { self.pn@ }

    /// The buffer holds its old content, then a packet within the limit from which the receiver reads `frames`.
    pub open spec fn good(self, buffer: Seq<u8>, frames: Seq<FrameV>) -> bool {
        exists|packet: Seq<u8>| {
            &&& buffer == #[trigger] (self.prefix() + packet)
            &&& packet.len() <= self.limit()
            &&& parse_packet(packet) matches Ok(PacketV::Data { dst_tag, pn, body })
                && dst_tag == self.tag() && pn == self.number()
                && check_body(body) == Ok::<Seq<FrameV>, DecodeError>(frames)
        }
    }

    /// Starts a packet of at most `max_datagram` bytes behind the content of `buffer`.
    /// `None` if `dst_tag` is 0 or not even the header fits.
    ///
    /// `max_datagram` is the smaller value of both sides (spec section 5.2).
    pub fn new(buffer: Vec<u8>, max_datagram: usize, dst_tag: u32, pn: u32) -> (r: Option<Self>)
        ensures
            r is Some <==> dst_tag != 0 && max_datagram >= 9,
            r matches Some(w) ==> {
                &&& w.wf()
                &&& w.prefix() == buffer@
                &&& w.written().len() == 0
                &&& w.size() == 9
                &&& w.limit() == max_datagram
                &&& w.tag() == dst_tag
                &&& w.number() == pn
            },
    {
        if dst_tag == 0 || max_datagram < DATA_HEADER {
            return None;
        }
        let mut out = buffer;
        let start = out.len();
        out.push(0x1C);
        put32(&mut out, dst_tag);
        put32(&mut out, pn);
        proof { assert(out@ =~= buffer@ + (encode_header(dst_tag, pn) + encode_all(Seq::empty()))); }
        Some(DataWriter {
            out, start, max: max_datagram,
            before: Ghost(buffer@), frames: Ghost(Seq::empty()), dst_tag: Ghost(dst_tag), pn: Ghost(pn),
        })
    }

    /// Bytes that are still free.
    pub fn room(&self) -> (r: usize)
        requires self.wf(),
        ensures r == self.limit() - self.size(),
    {
        self.max - (self.out.len() - self.start)
    }

    /// No frame was written yet.
    pub fn is_empty(&self) -> (r: bool)
        requires self.wf(),
        ensures r == (self.written().len() == 0),
    {
        proof {
            if self.frames@.len() > 0 { frame_size(self.frames@.last()); }
        }
        self.out.len() - self.start == DATA_HEADER
    }

    /// Appends a frame, STREAM with its length. Changes nothing if it returns an error.
    ///
    /// Every frame that is valid and fits is written: the error says exactly which of the two is wrong.
    pub fn push(&mut self, frame: &Frame<'_>) -> (r: Result<(), EncodeError>)
        requires old(self).wf(),
        ensures
            final(self).wf(),
            r is Ok <==> valid(frame@) && old(self).size() + encode(frame@).len() <= old(self).limit(),
            r == Err::<(), EncodeError>(EncodeError::Invalid) <==> !valid(frame@),
            r is Ok ==> final(self).written() == old(self).written().push(frame@),
            r is Ok ==> final(self).size() == old(self).size() + encode(frame@).len(),
            r is Err ==> final(self).written() == old(self).written() && final(self).size() == old(self).size(),
            final(self).prefix() == old(self).prefix(),
            final(self).limit() == old(self).limit(),
            final(self).tag() == old(self).tag(),
            final(self).number() == old(self).number(),
    {
        hide(parse); hide(parse_all); hide(parse_packet);
        let size = match frame_len(frame) {
            None => return Err(EncodeError::Invalid),
            Some(n) => n,
        };
        if size > self.room() {
            return Err(EncodeError::NoRoom);
        }
        let ghost earlier = self.out@;
        write_frame(&mut self.out, frame);
        proof {
            let new = self.frames@.push(frame@);
            assert(new.drop_last() =~= self.frames@);
            assert(encode_all(new) == encode_all(self.frames@) + encode(frame@));
            assert(self.out@ =~= self.before@ + (encode_header(self.dst_tag@, self.pn@) + encode_all(new)));
        }
        self.frames = Ghost(self.frames@.push(frame@));
        Ok(())
    }

    /// Ends the packet. The writer comes back if it has no frame, because such a packet is not allowed.
    pub fn finish(self) -> (r: Result<Vec<u8>, Self>)
        requires self.wf(),
        ensures
            r is Ok <==> self.written().len() > 0,
            r matches Ok(b) ==> self.good(b@, self.written()),
            r matches Err(w) ==> w == self,
    {
        hide(parse); hide(parse_packet); hide(encode); hide(valid);
        if self.is_empty() {
            return Err(self);
        }
        proof {
            let body = encode_all(self.frames@);
            frame_size(self.frames@.last());
            data_round_trip(self.dst_tag@, self.pn@, body);
            body_round_trip(self.frames@, Seq::empty());
            assert(body + Seq::<u8>::empty() =~= body);
            assert(self.frames@ + Seq::<FrameV>::empty() =~= self.frames@);
            let packet = encode_header(self.dst_tag@, self.pn@) + body;
            assert(self.out@ == self.prefix() + packet);
        }
        Ok(self.out)
    }

    /// Ends the packet with a STREAM frame without length, which saves 2 bytes. The writer comes back unchanged
    /// exactly when the frame does not fit.
    pub fn finish_with(self, s: &StreamFrame<'_>) -> (r: Result<Vec<u8>, Self>)
        requires self.wf(),
        ensures
            r is Ok <==> self.size() + 8 + s.payload@.len() <= self.limit(),
            r matches Ok(b) ==> self.good(b@, self.written().push(s@)),
            r matches Err(w) ==> w == self,
    {
        hide(parse); hide(parse_packet); hide(parse_all); hide(encode_all);
        let room = self.room();
        if room < STREAM_HEADER || s.payload.len() > room - STREAM_HEADER {
            return Err(self);
        }
        let mut out = self.out;
        write_tail(&mut out, s);
        proof {
            let tail = encode_tail(s.stream, s.epoch, s.seq, s.first, s.last, s.payload@);
            let packet = encode_header(self.dst_tag@, self.pn@) + (encode_all(self.frames@) + tail);
            assert(out@ =~= self.prefix() + packet);
            assert(tail.len() == 8 + s.payload@.len());
            packet_with_tail(self.dst_tag@, self.pn@, self.frames@, s.stream, s.epoch, s.seq, s.first, s.last, s.payload@);
        }
        Ok(out)
    }

    /// Drops the packet and gives the buffer back with its old content.
    pub fn cancel(self) -> (r: Vec<u8>)
        requires self.wf(),
        ensures r@ == self.prefix(),
    {
        let mut out = self.out;
        out.truncate(self.start);
        proof { assert(out@ =~= self.before@); }
        out
    }
}

/// Size of a frame as [`DataWriter::push`] writes it, or `None` if a field has a value that cannot be written.
///
/// It checks single fields only. FIRST and LAST that do not fit together are the business of the stream logic.
pub fn frame_len(frame: &Frame<'_>) -> (r: Option<usize>)
    ensures
        r is Some <==> valid(frame@),
        r matches Some(n) ==> n == encode(frame@).len(),
{
    Some(match *frame {
        Frame::Ping => 1,
        Frame::Ack { first, pairs, .. } => {
            proof { use_type_invariant(&pairs); }
            if first == 0 {
                return None;
            }
            10 + pairs.0.len()
        }
        Frame::Open { window, .. } => {
            if window == 0 {
                return None;
            }
            7
        }
        Frame::Refuse { .. } | Frame::Reset { .. } => 5,
        Frame::Window { .. } | Frame::Fin { .. } => 8,
        Frame::Done { .. } => 4,
        Frame::Close { .. } => 2,
        Frame::Stream(s) => {
            if s.payload.len() > 0xFFFF {
                return None;
            }
            10 + s.payload.len()
        }
    })
}

fn write_frame(out: &mut Vec<u8>, frame: &Frame<'_>)
    requires valid(frame@),
    ensures final(out)@ == old(out)@ + encode(frame@),
{
    hide(b16); hide(b32);
    match *frame {
        Frame::Ping => out.push(0x01),
        Frame::Ack { largest, delay, first, pairs } => {
            out.push(0x02);
            put32(out, largest);
            put16(out, delay);
            put16(out, first);
            out.push((pairs.0.len() / 4) as u8);
            out.extend_from_slice(pairs.0);
        }
        Frame::Open { stream, epoch, qos, window } => {
            write_head(out, 0x03, stream, epoch);
            out.push(qos.to_byte());
            put16(out, window);
        }
        Frame::Refuse { stream, epoch, reason } => {
            write_head(out, 0x04, stream, epoch);
            out.push(reason.to_byte());
        }
        Frame::Window { stream, epoch, limit } => {
            write_head(out, 0x05, stream, epoch);
            put32(out, limit);
        }
        Frame::Fin { stream, epoch, end } => {
            write_head(out, 0x06, stream, epoch);
            put32(out, end);
        }
        Frame::Done { stream, epoch } => write_head(out, 0x07, stream, epoch),
        Frame::Reset { stream, epoch, reason } => {
            write_head(out, 0x08, stream, epoch);
            out.push(reason.to_byte());
        }
        Frame::Close { reason } => {
            out.push(0x09);
            out.push(reason.to_byte());
        }
        Frame::Stream(s) => {
            let t = 0x14 + if s.first { 1 } else { 0 } + if s.last { 2 } else { 0 };
            write_head(out, t, s.stream, s.epoch);
            put32(out, s.seq);
            put16(out, s.payload.len() as u16);
            out.extend_from_slice(s.payload);
        }
    }
    proof { assert(out@ =~= old(out)@ + encode(frame@)); }
}

fn write_tail(out: &mut Vec<u8>, s: &StreamFrame<'_>)
    ensures final(out)@ == old(out)@ + encode_tail(s.stream, s.epoch, s.seq, s.first, s.last, s.payload@),
{
    write_head(out, 0x10 + if s.first { 1 } else { 0 } + if s.last { 2 } else { 0 }, s.stream, s.epoch);
    put32(out, s.seq);
    out.extend_from_slice(s.payload);
    proof { assert(out@ =~= old(out)@ + encode_tail(s.stream, s.epoch, s.seq, s.first, s.last, s.payload@)); }
}

fn write_head(out: &mut Vec<u8>, t: u8, stream: u16, epoch: Epoch)
    ensures final(out)@ == old(out)@ + (seq![t] + b16(stream) + seq![epoch.0]),
{
    out.push(t);
    put16(out, stream);
    out.push(epoch.0);
    proof { assert(out@ =~= old(out)@ + (seq![t] + b16(stream) + seq![epoch.0])); }
}

} // verus!

impl<'a> Iterator for Frames<'a> {
    type Item = Frame<'a>;

    fn next(&mut self) -> Option<Frame<'a>> {
        self.next_frame()
    }
}

impl core::fmt::Debug for DataWriter {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("DataWriter").field("len", &self.out.len()).field("max", &self.max).finish()
    }
}

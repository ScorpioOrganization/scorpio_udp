//! One stream number of a connection with all its parts: its life in [`crate::stream`], the messages of this side in
//! [`crate::send`], those of the peer in [`crate::receive`] and the limit for the peer in [`crate::flow`].
//!
//! It turns frames into calls of the parts and passes on what the application must know. The caller packs the frames
//! and calls [`Channel::settle`] after everything that it does with a channel.

use crate::connection::Cause;
use crate::flow::ReceiveLimit;
use crate::receive::Receive;
use crate::scheduler::{Level, Offer};
#[cfg(verus_only)]
use crate::send::Ready;
use crate::send::{Payload, Piece, Send, SendError};
use crate::seq::{restore, Epoch};
#[cfg(verus_only)]
use crate::stream::out;
use crate::stream::{End, Fragment, Kind, Notice, OpenError, Stream, Timeouts};
use crate::time::earlier;
#[cfg(verus_only)]
use crate::time::earlier_spec;
use crate::wire::{Frame, Qos, Reason, StreamFrame, STREAM_HEADER};
use alloc::boxed::Box;
use alloc::vec::Vec;
use core::num::NonZeroU64;
use vstd::prelude::*;

verus! {

/// Local settings of a stream. The two sides can have different ones.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StreamConfig {
    /// Fragments that this side is ready to hold, at least 1. The largest message that the peer can send.
    pub window: u16,
    /// UNRELIABLE: how many messages wait to be sent or read before the oldest is dropped, at least 1.
    pub depth: u16,
    /// RELIABLE_UNORDERED and RELIABLE_ORDERED: how many fragments are queued or not acknowledged before `send` reports
    /// Full. 1 to 2^30 - 1. A larger message is taken when there is nothing else, so a small buffer never makes a message
    /// too large.
    pub buffer: u32,
    /// The same modes: how many fragments are queued that were never sent before `send` reports Full. A small number keeps
    /// old messages from waiting here when the link is slow, so that the application can still drop them. A larger message
    /// is taken when no other waits, so with 0 or 1 one message waits at a time. `u32::MAX`, the default, is no limit.
    pub unsent: u32,
    /// Priority of the messages of this side.
    pub level: Level,
    /// Most bytes per second of this side.
    pub rate: Option<NonZeroU64>,
    /// How long a best-effort stream waits for a missing fragment, in microseconds.
    pub reassembly_timeout: u64,
}

impl Default for StreamConfig {
    fn default() -> Self {
        StreamConfig { window: 4096, depth: 16, buffer: 4096, unsent: u32::MAX, level: Level::Normal, rate: None, reassembly_timeout: 500_000 }
    }
}

impl StreamConfig {
    /// Every value is in its range.
    pub fn is_valid(&self) -> bool {
        self.window != 0 && self.depth != 0 && self.buffer != 0 && self.buffer < 0x4000_0000
    }
}

/// Why a stream ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ended {
    /// It ended by itself.
    Stream(End),
    /// The whole connection ended.
    Connection(Cause),
}

/// What the application must know about a stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StreamEvent {
    /// The peer wants to open it. Accept or refuse it, unless it is withdrawn or the connection ends first.
    Asked {
        /// Mode of the stream.
        qos: Qos,
    },
    /// The peer does not want it any more.
    Withdrawn,
    /// It is open.
    Opened,
    /// The peer closes it. No new messages are accepted.
    PeerCloses,
    /// A message can be read. This comes again after a read found nothing.
    Readable,
    /// After [`SendError::Full`]: there is room now for the smallest message that was refused since the last such event. An
    /// even smaller one may fit earlier, so try it when there is one.
    Writable,
    /// It is over, or it was not opened. What arrived completely can still be read until the number is opened again.
    Ended {
        /// Why.
        end: Ended,
        /// How many own messages the application of the peer may not have. It can be too high, never too low.
        /// In the best-effort modes only messages that never started to be sent are counted.
        unconfirmed: usize,
    },
}

/// A frame of a channel in a packet, for the send history.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sent {
    /// OPEN, REFUSE, FIN, DONE or RESET.
    Control(Kind, Epoch),
    /// WINDOW with the epoch of the peer and the limit.
    Window(Epoch, u64),
    /// STREAM with the epoch of this side and the number of the fragment.
    Data(Epoch, u64),
}

/// The peer did something that ends the whole connection with ProtocolError.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Violation;

/// The messages of one incarnation.
struct Data {
    /// `None` after the end.
    send: Option<Send>,
    receive: Receive,
    /// Only in the reliable modes.
    limit: Option<ReceiveLimit>,
    /// STREAM frames that are neither acknowledged nor lost.
    flying: u64,
    /// The number of own fragments is known, and FIN can go out.
    finished: bool,
}

impl Data {
    spec fn wf(self) -> bool {
        &&& self.send matches Some(s) ==> s.wf()
        &&& self.receive.wf()
        &&& self.limit matches Some(l) ==> l.wf()
    }

    spec fn spec_busy(self) -> bool {
        ||| self.send matches Some(s) && s.spec_ready() is Some
        ||| self.limit matches Some(l) && (l.due() || l.spec_confirmed() < l.spec_limit())
        ||| self.flying > 0
    }

    /// Something of this side can go out or is on its way.
    fn busy(&self) -> (r: bool)
        requires self.wf(),
        ensures r == self.spec_busy(),
    {
        let sends = match &self.send { Some(s) => s.ready().is_some(), None => false };
        let raises = match &self.limit { Some(l) => l.is_busy(), None => false };
        sends || raises || self.flying > 0
    }
}

/// See the module.
pub struct Channel {
    number: u16,
    stream: Stream,
    config: StreamConfig,
    /// Window of the peer from the OPEN that waits.
    peer_window: u16,
    /// The largest window that any OPEN of this side had. It never shrinks, because it is hard to say when the last
    /// fragment for an older window is gone. A peer with a bug is then noticed later, a correct one is never blamed.
    widest: u16,
    /// The application has a stream or waits for one.
    used: bool,
    /// Stays after the end until all is read or the number is opened again.
    data: Option<Box<Data>>,
    busy: bool,
    /// The size of the smallest message for which `send` reported Full, if the application was not told yet that there is
    /// room. An event for every fragment would cost too much.
    full: Option<usize>,
    /// The application knows that there is something to read.
    told: bool,
}

/// What [`Channel::settle`] found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Status {
    /// A control frame must go out, see [`Channel::control`].
    pub control: bool,
    /// The next STREAM frame.
    pub offer: Option<Offer>,
    /// There is a frame that could go out or a STREAM frame is on its way.
    pub busy: bool,
    /// Something is not over yet. A connection that closes waits for this.
    pub loud: bool,
    /// An OPEN of the peer has no answer.
    pub waits: bool,
    /// When [`Channel::on_timer`] must be called.
    pub deadline: Option<u64>,
}

/// The scheduler's view of what a stream sends next.
spec fn offer_of(ready: Ready) -> Offer {
    let bytes = frame_size_spec(ready.bytes);
    match ready.message {
        None => Offer::Continue { bytes },
        Some(message) => {
            let size: usize = if ready.bytes == 0 { 1 } else { ready.bytes };
            let pieces = (if message == 0 { 0 } else { message - 1 }) / (size as int) + 1;
            Offer::Start { bytes, message: at_most_max(message + at_most_max(pieces * STREAM_HEADER)) }
        }
    }
}

spec fn at_most_max(n: int) -> usize { if n > usize::MAX { usize::MAX } else { n as usize } }

spec fn frame_size_spec(payload: usize) -> u16 {
    if payload + STREAM_HEADER > 0xFFFF { 0xFFFF } else { (payload + STREAM_HEADER) as u16 }
}

impl Channel {
    /// What the rest of the connection has to know about this channel. The caller keeps a copy, and it must never be an
    /// old one: a control frame, a message or a timer that nobody knows of would wait for ever.
    #[doc(hidden)]
    pub closed spec fn status(self, t: Timeouts) -> Status {
        let control = self.spec_control();
        Status {
            control,
            offer: self.spec_offer(),
            busy: (self.data matches Some(d) && d.spec_busy()) || control,
            loud: !(self.stream@.free() && self.stream@.want is None && self.stream@.waiting is None),
            waits: self.stream@.waiting is Some,
            deadline: if self.spec_live() {
                earlier_spec(self.stream.spec_deadline(t), self.data->0.receive.spec_deadline())
            } else {
                self.stream.spec_deadline(t)
            },
        }
    }

    spec fn spec_control(self) -> bool {
        ||| exists|k: Kind| #[trigger] out(self.stream@, k) is Wanted
        ||| self.stream@.phase is Open && (self.data matches Some(d) && (d.limit matches Some(l) && l.due()))
    }

    spec fn spec_offer(self) -> Option<Offer> {
        if self.stream@.phase is Open && self.stream@.open is Clear && self.spec_live() {
            match self.data->0.send->0.spec_ready() { Some(ready) => Some(offer_of(ready)), None => None }
        } else {
            None
        }
    }

    #[doc(hidden)]
    pub closed spec fn spec_live(self) -> bool { self.data matches Some(d) && d.send is Some }

    /// Holds after `new` and after every method.
    pub closed spec fn wf(self) -> bool {
        &&& self.stream.wf()
        &&& self.data matches Some(d) ==> d.wf()
    }

    /// A number that was never used.
    pub fn new(number: u16) -> (r: Self)
        ensures
            r.wf(), !r.spec_live(),
            forall|t: Timeouts| #[trigger] r.status(t) == (Status {
                control: false, offer: None, busy: false, loud: false, waits: false, deadline: None,
            }),
    {
        Channel {
            number,
            stream: Stream::new(number),
            config: StreamConfig {
                window: 1, depth: 1, buffer: 1, unsent: 1, level: Level::Normal, rate: None, reassembly_timeout: 0,
            },
            peer_window: 1,
            widest: 0,
            used: false,
            data: None,
            busy: false,
            full: None,
            told: false,
        }
    }

    /// Level of the frames of this stream.
    pub fn level(&self) -> Level {
        self.config.level
    }

    /// Most bytes per second.
    pub fn rate(&self) -> Option<NonZeroU64> {
        self.config.rate
    }

    /// Changes the level.
    pub fn set_level(&mut self, level: Level)
        requires old(self).wf(),
        ensures
            final(self).wf(), final(self).spec_live() == old(self).spec_live(),
            forall|t: Timeouts| #[trigger] final(self).status(t) == old(self).status(t),
    {
        self.config.level = level;
    }

    /// Changes the rate limit.
    pub fn set_rate(&mut self, rate: Option<NonZeroU64>)
        requires old(self).wf(),
        ensures
            final(self).wf(), final(self).spec_live() == old(self).spec_live(),
            forall|t: Timeouts| #[trigger] final(self).status(t) == old(self).status(t),
    {
        self.config.rate = rate;
    }

    /// The stream is open, so the scheduler must know it.
    pub fn is_live(&self) -> (r: bool)
        ensures r == self.spec_live(),
    {
        match &self.data { Some(d) => d.send.is_some(), None => false }
    }

    /// Opens the stream, or joins the peer if it asked for the same. The answer comes as an event.
    pub fn open(
        &mut self, qos: Qos, config: &StreamConfig, fragment: usize, now: u64, out: &mut Vec<StreamEvent>,
    ) -> (r: Result<(), OpenError>)
        requires old(self).wf(),
        ensures final(self).wf(),
    {
        match self.stream.open(qos, config.window, now) {
            Err(e) => Err(e),
            Ok(notice) => {
                self.begin(config);
                let _ = self.act(notice, fragment, out);
                Ok(())
            }
        }
    }

    /// Accepts the stream that the peer asked for.
    pub fn accept(&mut self, config: &StreamConfig, fragment: usize, now: u64) -> (r: Result<(), OpenError>)
        requires old(self).wf(),
        ensures final(self).wf(),
    {
        match self.stream.accept(config.window, now) {
            Err(e) => Err(e),
            Ok(()) => {
                self.begin(config);
                let window = self.peer_window;
                let _ = self.establish(window, fragment);
                Ok(())
            }
        }
    }

    /// Turns down the stream that the peer asked for.
    pub fn refuse(&mut self, reason: Reason, fragment: usize, now: u64, out: &mut Vec<StreamEvent>)
        requires old(self).wf(),
        ensures final(self).wf(),
    {
        let notice = self.stream.refuse(reason, now);
        let _ = self.act(notice, fragment, out);
    }

    /// Everything accepted is still delivered in both directions, then the stream ends.
    pub fn close(&mut self, fragment: usize, now: u64, out: &mut Vec<StreamEvent>)
        requires old(self).wf(),
        ensures final(self).wf(),
    {
        let notice = self.stream.close(now);
        self.close_send();
        let _ = self.act(notice, fragment, out);
    }

    /// Ends the stream at once.
    pub fn reset(&mut self, fragment: usize, out: &mut Vec<StreamEvent>)
        requires old(self).wf(),
        ensures final(self).wf(),
    {
        let notice = self.stream.reset();
        let _ = self.act(notice, fragment, out);
    }

    /// The connection ended.
    pub fn cut(&mut self, cause: Cause, out: &mut Vec<StreamEvent>)
        requires old(self).wf(),
        ensures final(self).wf(),
    {
        if self.used {
            self.finish_use(Ended::Connection(cause), out);
        }
    }

    /// Queues a message, or gives it back.
    pub fn send(&mut self, message: Payload) -> (r: Result<(), (SendError, Payload)>)
        requires old(self).wf(),
        ensures final(self).wf(),
    {
        if !self.stream.accepts_messages() {
            return Err((SendError::Closed, message));
        }
        let Some(data) = &mut self.data else { return Err((SendError::Closed, message)) };
        let Some(send) = &mut data.send else { return Err((SendError::Closed, message)) };
        let size = message.len();
        let r = send.send(message);
        if let Err((SendError::Full, _)) = &r {
            // Several tasks can wait with messages of different sizes. The smallest fits first.
            self.full = match self.full { Some(s) if s < size => Some(s), _ => Some(size) };
        }
        r
    }

    /// Drops the messages that wait, see [`Send::drop_waiting`].
    pub fn drop_waiting(&mut self)
        requires old(self).wf(),
        ensures final(self).wf(),
    {
        if let Some(data) = &mut self.data {
            if let Some(send) = &mut data.send {
                send.drop_waiting();
            }
        }
    }

    /// Takes the next message.
    pub fn recv(&mut self) -> (r: Option<Vec<u8>>)
        requires old(self).wf(),
        ensures final(self).wf(),
    {
        let Some(data) = &mut self.data else { return None };
        let m = data.receive.next();
        let untaken = data.receive.untaken();
        let highest = data.receive.highest();
        if let Some(limit) = &mut data.limit {
            limit.update(untaken, highest);
        }
        match m {
            Some(m) => Some(m.payload),
            None => {
                self.told = false;
                None
            }
        }
    }

    /// A frame of the peer for this number. With `turn_down` an OPEN gets this answer.
    pub fn on_frame(
        &mut self, frame: &Frame<'_>, turn_down: Option<Reason>, fragment: usize, now: u64, out: &mut Vec<StreamEvent>,
    ) -> (r: Result<(), Violation>)
        requires old(self).wf(),
        ensures final(self).wf(),
    {
        let notice = match *frame {
            Frame::Open { epoch, qos, window, .. } => {
                self.stream.on_open(epoch, qos, window, turn_down, now)
            }
            Frame::Refuse { epoch, reason, .. } => self.stream.on_refuse(epoch, reason),
            Frame::Reset { epoch, reason, .. } => self.stream.on_reset(epoch, reason),
            Frame::Done { epoch, .. } => {
                if self.is_mine(epoch) {
                    if let Some(data) = &mut self.data {
                        if let Some(send) = &mut data.send {
                            send.confirm_all();
                        }
                    }
                }
                self.stream.on_done(epoch, now)
            }
            Frame::Fin { epoch, end, .. } => return self.on_fin(epoch, end, fragment, now, out),
            Frame::Window { epoch, limit, .. } => return self.on_window(epoch, limit),
            Frame::Stream(f) => return self.on_data(&f, fragment, now, out),
            Frame::Ping | Frame::Ack { .. } | Frame::Close { .. } => None,
        };
        self.act(notice, fragment, out)
    }

    fn on_fin(&mut self, epoch: Epoch, end: u32, fragment: usize, now: u64, out: &mut Vec<StreamEvent>)
        -> (r: Result<(), Violation>)
        requires old(self).wf(),
        ensures final(self).wf(),
    {
        if !self.is_theirs(epoch) {
            return Ok(());
        }
        let Some(data) = &self.data else { return Ok(()) };
        let Some(end) = restore(data.receive.base(), end) else { return Err(Violation) };
        let notice = self.stream.on_fin(epoch, end, now);
        self.act(notice, fragment, out)?;
        let Some(end) = self.stream.peer_end() else { return Ok(()) };
        let Some(data) = &mut self.data else { return Ok(()) };
        if data.receive.fin(now, end).is_err() {
            return self.violation(fragment, out);
        }
        self.taken_in(fragment, now, out)
    }

    fn on_window(&mut self, epoch: Epoch, limit: u32) -> (r: Result<(), Violation>)
        requires old(self).wf(),
        ensures final(self).wf(),
    {
        if !self.is_mine(epoch) {
            return Ok(());
        }
        let Some(data) = &mut self.data else { return Ok(()) };
        let Some(send) = &mut data.send else { return Ok(()) };
        let Some(limit) = restore(send.limit(), limit) else { return Err(Violation) };
        send.on_limit(limit);
        Ok(())
    }

    fn on_data(&mut self, f: &StreamFrame<'_>, fragment: usize, now: u64, out: &mut Vec<StreamEvent>)
        -> (r: Result<(), Violation>)
        requires old(self).wf(),
        ensures final(self).wf(),
    {
        if !self.is_theirs(f.epoch) {
            return Ok(());
        }
        let Some(data) = &self.data else { return Ok(()) };
        let Some(seq) = restore(data.receive.base(), f.seq) else { return Err(Violation) };
        match self.stream.on_fragment(f.epoch, seq, now) {
            Fragment::Ignore => return Ok(()),
            Fragment::Ended(end) => return self.act(Some(Notice::Ended(end)), fragment, out),
            Fragment::Take => {}
        }
        let Some(data) = &mut self.data else { return Ok(()) };
        let above = match &data.limit { Some(l) => seq >= l.limit(), None => false };
        if above && seq < self.widest as u64 {
            // SPEC-GAP 6.1: this side gave up an `open` and opened again with a smaller window, and the late OPEN of the
            // peer met the second one. Its fragments kept to the first window. Its RESET is on the way.
            return Ok(());
        }
        if above || data.receive.fragment(now, seq, f.first, f.last, f.payload).is_err() {
            return self.violation(fragment, out);
        }
        let untaken = data.receive.untaken();
        let highest = data.receive.highest();
        if let Some(limit) = &mut data.limit {
            limit.update(untaken, highest);
        }
        self.taken_in(fragment, now, out)
    }

    /// The receiving side may have come further.
    fn taken_in(&mut self, fragment: usize, now: u64, out: &mut Vec<StreamEvent>) -> (r: Result<(), Violation>)
        requires old(self).wf(),
        ensures final(self).wf(),
    {
        let Some(data) = &self.data else { return Ok(()) };
        if !self.told && data.receive.has_message() {
            self.told = true;
            out.push(StreamEvent::Readable);
        }
        let notice = self.stream.received_below(data.receive.base(), now);
        self.act(notice, fragment, out)
    }

    /// The peer broke a rule about data, which ends only this stream.
    fn violation(&mut self, fragment: usize, out: &mut Vec<StreamEvent>) -> (r: Result<(), Violation>)
        requires old(self).wf(),
        ensures final(self).wf(),
    {
        let notice = self.stream.violation();
        self.act(notice, fragment, out)
    }

    /// The epoch of this side in the live incarnation.
    fn is_mine(&self, epoch: Epoch) -> bool
        requires self.wf(),
    {
        match self.stream.epochs() { Some((mine, _)) => mine.0 == epoch.0, None => false }
    }

    /// The epoch of the peer in the live incarnation.
    fn is_theirs(&self, epoch: Epoch) -> bool
        requires self.wf(),
    {
        match self.stream.epochs() { Some((_, theirs)) => theirs.0 == epoch.0, None => false }
    }

    /// The application starts to use the number.
    fn begin(&mut self, config: &StreamConfig)
        requires old(self).wf(),
        ensures final(self).wf(), final(self).peer_window == old(self).peer_window,
    {
        self.config = *config;
        if config.window > self.widest {
            self.widest = config.window;
        }
        self.used = true;
        self.data = None;
        self.full = None;
        self.told = false;
    }

    /// Both sides sent OPEN. `window` is that of the peer.
    fn establish(&mut self, window: u16, fragment: usize) -> (r: Result<(), Violation>)
        requires old(self).wf(),
        ensures final(self).wf(),
    {
        let Some((_, theirs)) = self.stream.epochs() else { return Ok(()) };
        let Some(qos) = self.stream.qos() else { return Ok(()) };
        let c = self.config;
        let Some(send) = Send::new(qos, window, c.buffer, c.unsent, c.depth, fragment) else { return Err(Violation) };
        let Some(receive) = Receive::new(qos, c.window, c.depth, c.reassembly_timeout) else { return Err(Violation) };
        let limit = match qos {
            Qos::Unreliable | Qos::LatestOnly => None,
            _ => Some(ReceiveLimit::new(theirs, c.window)),
        };
        self.data = Some(Box::new(Data { send: Some(send), receive, limit, flying: 0, finished: false }));
        Ok(())
    }

    fn close_send(&mut self)
        requires old(self).wf(),
        ensures final(self).wf(),
    {
        if let Some(data) = &mut self.data {
            if let Some(send) = &mut data.send {
                send.close();
            }
        }
    }

    fn finish_use(&mut self, end: Ended, out: &mut Vec<StreamEvent>)
        requires old(self).wf(),
        ensures final(self).wf(),
    {
        let mut unconfirmed = 0;
        if let Some(data) = &mut self.data {
            if let Some(send) = &data.send {
                unconfirmed = send.unconfirmed();
            }
            data.send = None;
            data.limit = None;
            data.flying = 0;
        }
        self.used = false;
        self.full = None;
        out.push(StreamEvent::Ended { end, unconfirmed });
    }

    /// Does what a notice of the stream asks for.
    fn act(&mut self, notice: Option<Notice>, fragment: usize, out: &mut Vec<StreamEvent>) -> (r: Result<(), Violation>)
        requires old(self).wf(),
        ensures final(self).wf(),
    {
        match notice {
            None => {}
            Some(Notice::Asked { qos, window }) => {
                self.peer_window = window;
                out.push(StreamEvent::Asked { qos });
            }
            Some(Notice::Withdrawn) => out.push(StreamEvent::Withdrawn),
            Some(Notice::Opened { window }) => {
                self.establish(window, fragment)?;
                out.push(StreamEvent::Opened);
            }
            Some(Notice::PeerCloses) => {
                self.close_send();
                out.push(StreamEvent::PeerCloses);
            }
            Some(Notice::Ended(end)) => self.finish_use(Ended::Stream(end), out),
            Some(Notice::Broken) => return Err(Violation),
        }
        Ok(())
    }

    /// The next control frame or WINDOW that must go out. Call [`Channel::sent`] when it is in a packet.
    pub fn control(&self) -> (r: Option<(Sent, Frame<'static>)>)
        requires self.wf(),
        ensures forall|t: Timeouts| r is Some <==> (#[trigger] self.status(t)).control,
    {
        if let Some((kind, frame)) = self.stream.wanted() {
            let epoch = match frame {
                Frame::Open { epoch, .. } | Frame::Refuse { epoch, .. } | Frame::Fin { epoch, .. }
                | Frame::Done { epoch, .. } | Frame::Reset { epoch, .. } => epoch,
                _ => return None,
            };
            return Some((Sent::Control(kind, epoch), frame));
        }
        let (_, theirs) = self.stream.epochs()?;
        let Some(data) = &self.data else { return None };
        let Some(limit) = &data.limit else { return None };
        let limit = limit.wanted()?;
        let frame = Frame::Window { stream: self.number, epoch: theirs, limit: crate::seq::to_wire(limit) };
        Some((Sent::Window(theirs, limit), frame))
    }

    /// The next STREAM frame. Call [`Channel::sent`] when it is in a packet, before anything else.
    pub fn piece(&self) -> (r: Option<(Sent, StreamFrame<'_>)>)
        requires self.wf(),
        ensures
            r matches Some((s, _)) ==> s is Data,
            forall|t: Timeouts| r is Some <==> (#[trigger] self.status(t)).offer is Some,
    {
        let epoch = self.stream.may_send_data()?;
        let Some(data) = &self.data else { return None };
        let Some(send) = &data.send else { return None };
        let p = send.next()?;
        Some((Sent::Data(epoch, p.seq), self.frame(epoch, p)))
    }

    /// The fragment of a packet once more, for a probe.
    pub fn again(&self, sent: Sent) -> (r: Option<StreamFrame<'_>>)
        requires self.wf(),
    {
        let Sent::Data(epoch, seq) = sent else { return None };
        if !self.is_mine(epoch) {
            return None;
        }
        let Some(data) = &self.data else { return None };
        let Some(send) = &data.send else { return None };
        let p = send.again(seq)?;
        Some(self.frame(epoch, p))
    }

    fn frame<'a>(&'a self, epoch: Epoch, p: Piece<'a>) -> StreamFrame<'a>
        requires self.wf(),
    {
        StreamFrame {
            stream: self.number, epoch, seq: crate::seq::to_wire(p.seq), first: p.first, last: p.last, payload: p.data,
        }
    }

    /// The frame from [`Channel::control`], [`Channel::piece`] or [`Channel::again`] is in a packet.
    pub fn sent(&mut self, sent: Sent, out: &mut Vec<StreamEvent>)
        requires old(self).wf(),
        ensures final(self).wf(),
    {
        match sent {
            Sent::Control(kind, _) => self.stream.sent(kind),
            Sent::Window(_, limit) => {
                if let Some(data) = &mut self.data {
                    if let Some(l) = &mut data.limit {
                        l.sent(limit);
                    }
                }
            }
            Sent::Data(_, seq) => {
                if let Some(data) = &mut self.data {
                    if let Some(send) = &mut data.send {
                        send.sent(seq);
                        data.flying = data.flying.saturating_add(1);
                        // Less waits for its first time now.
                        if let Some(size) = self.full {
                            if send.fits(size) {
                                self.full = None;
                                out.push(StreamEvent::Writable);
                            }
                        }
                    }
                }
            }
        }
    }

    /// A packet with this frame was acknowledged.
    pub fn acknowledged(&mut self, sent: Sent, fragment: usize, now: u64, out: &mut Vec<StreamEvent>)
        -> (r: Result<(), Violation>)
        requires old(self).wf(),
        ensures final(self).wf(),
    {
        match sent {
            Sent::Control(kind, epoch) => {
                let notice = self.stream.acknowledged(kind, epoch, now);
                return self.act(notice, fragment, out);
            }
            Sent::Window(epoch, limit) => {
                if let Some(data) = &mut self.data {
                    if let Some(l) = &mut data.limit {
                        l.acknowledged(epoch, limit);
                    }
                }
            }
            Sent::Data(epoch, seq) => {
                if self.is_mine(epoch) {
                    if let Some(data) = &mut self.data {
                        data.flying = data.flying.saturating_sub(1);
                        if let Some(send) = &mut data.send {
                            send.acked(seq);
                            if let Some(size) = self.full {
                                if send.fits(size) {
                                    self.full = None;
                                    out.push(StreamEvent::Writable);
                                }
                            }
                        }
                    }
                }
            }
        }
        Ok(())
    }

    /// A packet with this frame was lost.
    pub fn lost(&mut self, sent: Sent)
        requires old(self).wf(),
        ensures final(self).wf(),
    {
        if let Sent::Data(epoch, seq) = sent {
            if self.is_mine(epoch) {
                if let Some(data) = &mut self.data {
                    data.flying = data.flying.saturating_sub(1);
                    if let Some(send) = &mut data.send {
                        send.lost(seq);
                    }
                }
            }
        } else {
            self.send_again(sent);
        }
    }

    /// A probe sends this frame again if it is a control frame or WINDOW. STREAM frames come from [`Channel::again`].
    pub fn send_again(&mut self, sent: Sent)
        requires old(self).wf(),
        ensures final(self).wf(),
    {
        match sent {
            Sent::Control(kind, epoch) => self.stream.lost(kind, epoch),
            Sent::Window(epoch, limit) => {
                if let Some(data) = &mut self.data {
                    if let Some(l) = &mut data.limit {
                        l.lost(epoch, limit);
                    }
                }
            }
            Sent::Data(..) => {}
        }
    }

    /// Does what is due.
    pub fn on_timer(&mut self, timeouts: &Timeouts, fragment: usize, now: u64, out: &mut Vec<StreamEvent>)
        -> (r: Result<(), Violation>)
        requires old(self).wf(),
        ensures final(self).wf(),
    {
        if let Some(data) = &mut self.data {
            if data.send.is_some() {
                data.receive.on_timer(now);
            }
        }
        if self.is_live() {
            self.taken_in(fragment, now, out)?;
        }
        let notice = self.stream.on_timer(timeouts, now);
        self.act(notice, fragment, out)
    }

    /// Call this after everything that happened to the channel. `progress`: a frame arrived or was acknowledged, or the
    /// application queued or took something, so the timers of the stream start again.
    pub fn settle(&mut self, progress: bool, timeouts: &Timeouts, fragment: usize, now: u64, out: &mut Vec<StreamEvent>)
        -> (r: Result<Status, Violation>)
        requires old(self).wf(),
        ensures
            final(self).wf(),
            // Nothing is forgotten.
            r matches Ok(status) ==> status == final(self).status(*timeouts),
    {
        if let Some(end) = self.own_end() {
            let notice = self.stream.finish(end, now);
            self.act(notice, fragment, out)?;
        }
        let busy = match &self.data { Some(d) => d.busy(), None => false };
        if progress || busy != self.busy {
            self.busy = busy;
            self.stream.data(busy, now);
        }
        let control = self.control().is_some();
        proof { let _ = self.status(*timeouts).control; }
        let offer = self.offer();
        let mut deadline = self.stream.deadline(timeouts);
        if let Some(data) = &self.data {
            if data.send.is_some() {
                deadline = earlier(deadline, data.receive.deadline());
            }
        }
        Ok(Status {
            control,
            offer,
            busy: busy || control,
            loud: !self.stream.is_quiet(),
            waits: self.stream.peer_waits(),
            deadline,
        })
    }

    /// The number of own fragments, once and as soon as FIN can go out.
    fn own_end(&mut self) -> (r: Option<u64>)
        requires old(self).wf(),
        ensures final(self).wf(),
    {
        let qos = self.stream.qos()?;
        let Some(data) = &mut self.data else { return None };
        if data.finished {
            return None;
        }
        let Some(send) = &data.send else { return None };
        let end = send.last()?;
        let ready = match qos { Qos::Unreliable | Qos::LatestOnly => send.all_sent(), _ => true };
        if !ready {
            return None;
        }
        data.finished = true;
        Some(end)
    }

    fn offer(&self) -> (r: Option<Offer>)
        requires self.wf(),
        ensures r == self.spec_offer(),
    {
        self.stream.may_send_data()?;
        let Some(data) = &self.data else { return None };
        let Some(send) = &data.send else { return None };
        let ready = send.ready()?;
        let bytes = frame_size(ready.bytes);
        Some(match ready.message {
            None => Offer::Continue { bytes },
            Some(message) => {
                // An empty message is one fragment.
                let size = if ready.bytes == 0 { 1 } else { ready.bytes };
                let pieces = message.saturating_sub(1) / size + 1;
                Offer::Start { bytes, message: message.saturating_add(pieces.saturating_mul(STREAM_HEADER)) }
            }
        })
    }
}

/// Size of a STREAM frame. No datagram is larger than 65535 bytes.
fn frame_size(payload: usize) -> (r: u16)
    ensures r == frame_size_spec(payload),
{
    let n = payload.saturating_add(STREAM_HEADER);
    if n > 0xFFFF { 0xFFFF } else { n as u16 }
}

} // verus!

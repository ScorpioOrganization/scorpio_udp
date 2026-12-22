//! A confirmed connection as a whole: is the peer still there, and how does it end (spec sections 5.1, 5.3 and 5.4).
//!
//! The handshake before it is in [`crate::handshake`], the streams on it in [`crate::stream`]. When a method reports an
//! end, all streams end with the same cause in the same step.

use crate::time::{after, Cooldown, MS};
#[cfg(verus_only)]
use crate::time::{after_spec, later};
use crate::wire::{Params, Reason};
use vstd::prelude::*;

verus! {

/// Why a connection ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Cause {
    /// This side closed it.
    Closed,
    /// The peer closed it.
    ClosedByPeer(Reason),
    /// Nothing arrived for too long.
    IdleTimeout,
    /// The peer does not know the connection any more.
    PeerRestarted,
    /// A newer connection to the same peer took over.
    Replaced,
    /// The peer sent something that is not allowed.
    ProtocolError,
    /// The socket failed.
    SocketError,
}

impl Cause {
    /// Only these two ends tell the peer. The others are silent.
    pub open spec fn spec_close(self) -> Option<Reason> {
        match self {
            Cause::Closed => Some(Reason::Closed),
            Cause::ProtocolError => Some(Reason::ProtocolError),
            _ => None,
        }
    }

    /// The reason in the CLOSE frame that this end sends, if it sends one.
    pub fn close(self) -> (r: Option<Reason>)
        ensures r == self.spec_close(),
    {
        match self {
            Cause::Closed => Some(Reason::Closed),
            Cause::ProtocolError => Some(Reason::ProtocolError),
            _ => None,
        }
    }
}

/// What to do with a packet that carries the right tag.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Arrival {
    /// Handle its frames.
    Handle,
    /// The connection is closed here. Drop the packet and send CLOSE with this reason again.
    CloseAgain(Reason),
    /// Drop it.
    Drop,
    /// The connection is forgotten. Its tag is unknown now.
    Unknown,
}

/// What is due.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Due {
    /// Send a PING.
    Ping,
    /// The connection ended. Send CLOSE if [`Cause::close`] says so.
    End(Cause),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[doc(hidden)]
pub enum State {
    Connected,
    /// `close()` was called, streams finish.
    Draining,
    /// CLOSE was sent. The tag is remembered until then.
    Closed { until: u64, reason: Reason },
    /// Nothing is left.
    Forgotten,
}

/// One connection after the handshake.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Connection {
    state: State,
    /// Time without a packet after which it ends.
    idle: u64,
    close_timeout: u64,
    /// Probe timeout of the send history.
    pto: u64,
    /// When the last packet arrived.
    arrived: u64,
    /// When the last packet arrived or the last PING was due.
    stirred: u64,
    /// A stream has something to send or on its way.
    busy: bool,
    /// When a stream last made progress.
    since: u64,
    closes: Cooldown,
}

/// The shortest idle timeout that the spec allows.
pub const MIN_IDLE: u64 = 200 * MS;

impl Connection {
    #[doc(hidden)]
    pub closed spec fn wf(self) -> bool { self.idle >= MIN_IDLE }

    #[doc(hidden)]
    pub closed spec fn spec_state(self) -> State { self.state }

    /// When CLOSE was sent last.
    #[doc(hidden)]
    pub closed spec fn spec_last_close(self) -> Option<u64> { self.closes.spec_last() }

    /// When the last packet arrived.
    #[doc(hidden)]
    pub closed spec fn spec_arrived(self) -> u64 { self.arrived }

    /// Silence of this length is a reason for a PING.
    #[doc(hidden)]
    pub closed spec fn spec_ping_at(self) -> u64 { after_spec(self.stirred, self.idle / 5) }

    #[doc(hidden)]
    pub closed spec fn spec_busy(self) -> bool { self.busy }

    /// CLOSE was sent at `now`, and the tag is remembered for idle_timeout or 3 probe timeouts.
    #[doc(hidden)]
    pub open spec fn closed_at(self, before: Self, reason: Reason, now: u64) -> bool {
        &&& self.spec_state() == State::Closed { until: after_spec(now, before.spec_patience()), reason }
        &&& self.spec_last_close() == Some(now)
    }

    /// The peer had its time to bring the closing further.
    #[doc(hidden)]
    pub closed spec fn spec_close_due(self, now: u64) -> bool {
        self.state is Draining && !self.busy && after_spec(self.since, self.close_timeout) <= now
    }

    /// Streams can still exist.
    #[doc(hidden)]
    pub open spec fn alive(self) -> bool { self.spec_state() is Connected || self.spec_state() is Draining }

    /// A connection that was confirmed at `now`.
    pub fn new(own: &Params, peer: &Params, close_timeout: u64, now: u64) -> (r: Self)
        ensures r.wf(), r.spec_state() is Connected,
    {
        // SPEC-GAP 5.3: both sides announce idle_timeout, but the spec does not say what the value of the peer is for.
        // The smaller one counts for both, as in RFC 9000 section 10.1, so both sides give up at the same time.
        let ms = if own.idle_timeout_ms < peer.idle_timeout_ms { own.idle_timeout_ms } else { peer.idle_timeout_ms };
        let idle = ms as u64 * MS;
        Connection {
            state: State::Connected,
            idle: if idle < MIN_IDLE { MIN_IDLE } else { idle },
            close_timeout,
            pto: 0,
            arrived: now,
            stirred: now,
            busy: false,
            since: now,
            closes: Cooldown::new(),
        }
    }

    /// The probe timeout changed.
    pub fn set_pto(&mut self, pto: u64)
        requires old(self).wf(),
        ensures final(self).wf(), final(self).spec_state() == old(self).spec_state(),
    {
        self.pto = pto;
    }

    /// A DATA packet with the tag of this connection arrived. It is valid and no duplicate. `has_close`: one of its
    /// frames is CLOSE. If the result is `Handle`, that frame goes to [`Connection::on_close`] in its turn.
    pub fn on_packet(&mut self, has_close: bool, now: u64) -> (r: Arrival)
        requires old(self).wf(),
        ensures
            final(self).wf(),
            r is Handle <==> old(self).alive(),
            r is Handle ==> final(self).spec_state() == old(self).spec_state() && final(self).spec_arrived() == now,
            // Section 5.4: a CLOSE draws no answer, also when this side has sent CLOSE itself.
            has_close ==> !(r is CloseAgain),
            has_close && !old(self).alive() ==> final(self).spec_state() is Forgotten,
            !has_close ==> final(self).spec_state() == old(self).spec_state(),
            r is Unknown <==> old(self).spec_state() is Forgotten,
            // Section 5.4: every other packet draws the CLOSE again, but not too often.
            old(self).spec_state() is Closed && !has_close
                && !(old(self).spec_last_close() matches Some(t) && now < t + Cooldown::WAIT) ==> r is CloseAgain,
            r matches Arrival::CloseAgain(why) ==> old(self).spec_state()->reason == why
                // P15: at most one CLOSE in 50 ms.
                && (old(self).spec_last_close() matches Some(t) ==> now >= t + Cooldown::WAIT)
                && final(self).spec_last_close() == Some(now),
    {
        match self.state {
            State::Connected | State::Draining => {
                self.arrived = now;
                self.stirred = now;
                Arrival::Handle
            }
            State::Closed { .. } if has_close => {
                self.state = State::Forgotten;
                Arrival::Drop
            }
            State::Closed { reason, .. } => if self.closes.allow(now) { Arrival::CloseAgain(reason) } else { Arrival::Drop },
            State::Forgotten => Arrival::Unknown,
        }
    }

    /// Starts to close. New streams and messages are refused, and the caller closes every stream. `busy` as in
    /// [`Connection::progress`].
    pub fn close(&mut self, busy: bool, now: u64) -> (r: bool)
        requires old(self).wf(),
        ensures
            final(self).wf(),
            r <==> old(self).spec_state() is Connected,
            r ==> final(self).spec_state() is Draining && final(self).spec_busy() == busy,
            !r ==> *final(self) == *old(self),
    {
        match self.state {
            State::Connected => {
                self.busy = busy;
                self.state = State::Draining;
                self.since = now;
                true
            }
            _ => false,
        }
    }

    /// Something of a stream arrived, was acknowledged, queued, sent, taken by the application or stopped by a limit. A
    /// call of the application that changed nothing does not count.
    ///
    /// `busy`: a stream has data, a control frame or a WINDOW that this side could send, that waits only for its turn or
    /// its `stream_rate`, or that is on its way. With an old value a closing connection could end before its data left.
    pub fn progress(&mut self, busy: bool, now: u64)
        requires old(self).wf(),
        ensures final(self).wf(), final(self).spec_state() == old(self).spec_state(), final(self).spec_busy() == busy,
    {
        self.busy = busy;
        self.since = now;
    }

    /// The value of the last [`Connection::progress`] or [`Connection::close`].
    pub fn is_busy(&self) -> (r: bool)
        ensures r == self.spec_busy(),
    {
        self.busy
    }

    /// Every stream ended and every control frame is acknowledged. A connection that drains ends now.
    pub fn drained(&mut self, now: u64) -> (r: Option<Cause>)
        requires old(self).wf(),
        ensures
            final(self).wf(),
            r is Some <==> old(self).spec_state() is Draining,
            r is Some ==> r->0 is Closed && final(self).closed_at(*old(self), Reason::Closed, now),
            r is None ==> *final(self) == *old(self),
    {
        match self.state {
            State::Draining => self.end(Cause::Closed, now),
            _ => None,
        }
    }

    /// Ends the connection from this side: `abort()`, an error of the peer or of the socket, or a newer connection.
    ///
    /// The result is `None` if it has ended before. If [`Cause::close`] gives a reason, send CLOSE with it once.
    pub fn end(&mut self, cause: Cause, now: u64) -> (r: Option<Cause>)
        requires old(self).wf(),
        ensures
            final(self).wf(),
            r is Some <==> old(self).alive(),
            r is None ==> *final(self) == *old(self),
            r is Some && now < u64::MAX ==> later(final(self).spec_deadline(), now),
            r matches Some(c) ==> c == cause && match cause.spec_close() {
                Some(why) => final(self).closed_at(*old(self), why, now),
                None => final(self).spec_state() is Forgotten,
            },
    {
        match self.state {
            State::Connected | State::Draining => {}
            _ => return None,
        }
        self.state = match cause.close() {
            Some(reason) => {
                self.closes = Cooldown::new();
                self.closes.allow(now);
                State::Closed { until: after(now, self.patience()), reason }
            }
            None => State::Forgotten,
        };
        Some(cause)
    }

    /// CLOSE of the peer. It draws no answer, also when this side has sent CLOSE itself.
    pub fn on_close(&mut self, reason: Reason) -> (r: Option<Cause>)
        requires old(self).wf(),
        ensures
            final(self).wf(), final(self).spec_state() is Forgotten,
            r == if old(self).alive() { Some(Cause::ClosedByPeer(reason)) } else { None },
    {
        self.forget(Cause::ClosedByPeer(reason))
    }

    /// GONE of the peer with the tag that this side sends to.
    pub fn on_gone(&mut self) -> (r: Option<Cause>)
        requires old(self).wf(),
        ensures
            final(self).wf(), final(self).spec_state() is Forgotten,
            r == if old(self).alive() { Some(Cause::PeerRestarted) } else { None },
    {
        self.forget(Cause::PeerRestarted)
    }

    fn forget(&mut self, cause: Cause) -> (r: Option<Cause>)
        ensures
            final(self).idle == old(self).idle, final(self).spec_state() is Forgotten,
            r == if old(self).alive() { Some(cause) } else { None },
    {
        let r = match self.state { State::Connected | State::Draining => Some(cause), _ => None };
        self.state = State::Forgotten;
        r
    }

    /// Time without a packet after which the peer counts as gone: idle_timeout, or 3 probe timeouts if that is longer.
    fn patience(&self) -> (r: u64)
        ensures r == self.spec_patience(), r >= self.idle,
    {
        let probes = self.pto.saturating_mul(3);
        if probes > self.idle { probes } else { self.idle }
    }

    #[doc(hidden)]
    pub closed spec fn spec_patience(self) -> u64 {
        let probes = if self.pto * 3 > u64::MAX { u64::MAX } else { (self.pto * 3) as u64 };
        if probes > self.idle { probes } else { self.idle }
    }

    /// When [`Connection::on_timer`] must be called.
    pub fn deadline(&self) -> (r: Option<u64>)
        requires self.wf(),
        ensures r == self.spec_deadline(),
    {
        match self.state {
            State::Connected | State::Draining => {
                let mut at = after(self.arrived, self.patience());
                let ping = after(self.stirred, self.idle / 5);
                if ping < at {
                    at = ping;
                }
                let close = after(self.since, self.close_timeout);
                if self.waits_for_peer() && close < at {
                    at = close;
                }
                Some(at)
            }
            State::Closed { until, .. } => Some(until),
            State::Forgotten => None,
        }
    }

    #[doc(hidden)]
    pub closed spec fn spec_deadline(self) -> Option<u64> {
        match self.state {
            State::Connected | State::Draining => {
                let idle = after_spec(self.arrived, self.spec_patience());
                let ping = after_spec(self.stirred, self.idle / 5);
                let close = after_spec(self.since, self.close_timeout);
                let first = if ping < idle { ping } else { idle };
                Some(if self.state is Draining && !self.busy && close < first { close } else { first })
            }
            State::Closed { until, .. } => Some(until),
            State::Forgotten => None,
        }
    }

    /// It drains, and only the peer can bring it further.
    fn waits_for_peer(&self) -> (r: bool)
        ensures r == (self.state is Draining && !self.busy),
    {
        match self.state { State::Draining => !self.busy, _ => false }
    }

    /// Does what is due. Calling it too early or too often does no harm.
    pub fn on_timer(&mut self, now: u64) -> (r: Option<Due>)
        requires old(self).wf(),
        ensures
            final(self).wf(),
            // P21: afterwards the next deadline is later than now.
            now < u64::MAX ==> later(final(self).spec_deadline(), now),
            later(old(self).spec_deadline(), now) ==> *final(self) == *old(self) && r is None,
            // Section 5.3: each of them only when its time has come, and the end before the PING.
            old(self).alive() ==> r == if after_spec(old(self).spec_arrived(), old(self).spec_patience()) <= now {
                Some(Due::End(Cause::IdleTimeout))
            } else if old(self).spec_close_due(now) {
                Some(Due::End(Cause::Closed))
            } else if old(self).spec_ping_at() <= now {
                Some(Due::Ping)
            } else {
                None
            },
            r is Some && r->0 is Ping ==> old(self).alive() && final(self).spec_state() == old(self).spec_state(),
            r is Some && r->0 is End ==> old(self).alive() && if r->0->End_0 is Closed {
                final(self).closed_at(*old(self), Reason::Closed, now)
            } else {
                final(self).spec_state() is Forgotten
            },
            r is None ==> old(self).alive() == final(self).alive(),
    {
        match self.state {
            State::Connected | State::Draining => {
                if after(self.arrived, self.patience()) <= now {
                    self.end(Cause::IdleTimeout, now);
                    return Some(Due::End(Cause::IdleTimeout));
                }
                if self.waits_for_peer() && after(self.since, self.close_timeout) <= now {
                    self.end(Cause::Closed, now);
                    return Some(Due::End(Cause::Closed));
                }
                if after(self.stirred, self.idle / 5) <= now {
                    // SPEC-GAP 5.3: a lost PING is not sent again, so another one is due after the same time.
                    self.stirred = now;
                    return Some(Due::Ping);
                }
                None
            }
            State::Closed { until, .. } => {
                if until <= now {
                    self.state = State::Forgotten;
                }
                None
            }
            State::Forgotten => None,
        }
    }

    /// New streams and messages are welcome.
    pub fn is_connected(&self) -> (r: bool)
        ensures r <==> self.spec_state() is Connected,
    {
        matches!(self.state, State::Connected)
    }

    /// `close()` was called and streams finish.
    pub fn is_draining(&self) -> (r: bool)
        ensures r <==> self.spec_state() is Draining,
    {
        matches!(self.state, State::Draining)
    }

    /// The tag can be given to another connection.
    pub fn is_forgotten(&self) -> (r: bool)
        ensures r <==> self.spec_state() is Forgotten,
    {
        matches!(self.state, State::Forgotten)
    }
}

} // verus!

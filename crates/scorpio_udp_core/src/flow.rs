//! The send limit that this side gives to the peer (spec section 6.3, finding F9), for the reliable modes.
//!
//! The peer may send fragments below the limit. The limit is the lowest fragment that the application has not taken
//! plus the window, so this side never has to hold more than a window. A WINDOW frame raises it.

use crate::seq::Epoch;
use vstd::prelude::*;

verus! {

/// Decides when a WINDOW frame must go out.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ReceiveLimit {
    /// Epoch of the peer in this incarnation. WINDOW frames carry it.
    peer: Epoch,
    window: u16,
    /// The highest limit that was sent.
    limit: u64,
    /// The highest limit that the peer is known to have.
    confirmed: u64,
    /// The lowest fragment that the application has not taken.
    untaken: u64,
    /// One more than the highest fragment that arrived.
    arrived: u64,
    /// The newest WINDOW was lost.
    again: bool,
}

/// Growth of the limit that is worth a frame: a quarter of the window, at least 1.
#[doc(hidden)]
pub open spec fn worth(window: int) -> int { if window / 4 >= 1 { window / 4 } else { 1 } }

/// `untaken + window`, or the end of the numbers.
#[doc(hidden)]
pub open spec fn newest(untaken: int, window: int) -> int {
    if untaken + window > u64::MAX { u64::MAX as int } else { untaken + window }
}

impl ReceiveLimit {
    #[doc(hidden)]
    pub closed spec fn wf(self) -> bool {
        &&& self.confirmed <= self.limit <= newest(self.untaken as int, self.window as int)
        &&& self.again ==> self.confirmed < self.limit
    }

    #[doc(hidden)]
    pub closed spec fn spec_limit(self) -> int { self.limit as int }

    #[doc(hidden)]
    pub closed spec fn spec_confirmed(self) -> int { self.confirmed as int }

    #[doc(hidden)]
    pub closed spec fn spec_newest(self) -> int { newest(self.untaken as int, self.window as int) }

    /// What [`ReceiveLimit::update`] was told last.
    #[doc(hidden)]
    pub closed spec fn spec_untaken(self) -> int { self.untaken as int }

    #[doc(hidden)]
    pub closed spec fn spec_window(self) -> int { self.window as int }

    /// The peer is never allowed more than a window above what the application took.
    #[doc(hidden)]
    pub proof fn limit_is_covered(self)
        requires self.wf(),
        ensures self.spec_limit() <= self.spec_untaken() + self.spec_window(),
    {
    }

    #[doc(hidden)]
    pub closed spec fn spec_arrived(self) -> int { self.arrived as int }

    #[doc(hidden)]
    pub closed spec fn spec_again(self) -> bool { self.again }

    #[doc(hidden)]
    pub closed spec fn spec_peer(self) -> Epoch { self.peer }

    /// A WINDOW must go out.
    #[doc(hidden)]
    pub open spec fn due(self) -> bool {
        let grown = self.spec_newest() - self.spec_limit();
        self.spec_again() || grown >= worth(self.spec_window()) || grown > 0 && self.spec_arrived() >= self.spec_limit()
    }

    /// The state after the OPEN of this side, which announced `window`. `peer` is the epoch of the peer.
    pub fn new(peer: Epoch, window: u16) -> (r: Self)
        ensures r.wf(), r.spec_peer() == peer, r.spec_window() == window, r.spec_limit() == window, r.spec_newest() == window, r.spec_arrived() == 0, !r.spec_again(),
            r.spec_untaken() == 0,
    {
        ReceiveLimit { peer, window, limit: window as u64, confirmed: window as u64, untaken: 0, arrived: 0, again: false }
    }

    /// Call this after every fragment received and every message taken. Smaller numbers than before are ignored.
    ///
    /// `untaken` is the lowest fragment that the application has not taken, `arrived` one more than the highest that
    /// arrived.
    pub fn update(&mut self, untaken: u64, arrived: u64)
        requires old(self).wf(),
        ensures
            final(self).wf(),
            final(self).spec_limit() == old(self).spec_limit(),
            final(self).spec_window() == old(self).spec_window(),
            final(self).spec_newest() >= old(self).spec_newest(),
            final(self).spec_newest() >= newest(untaken as int, old(self).spec_window()),
            final(self).spec_arrived() >= arrived,
            final(self).spec_untaken() == if untaken > old(self).spec_untaken() { untaken as int } else { old(self).spec_untaken() },
    {
        if untaken > self.untaken {
            self.untaken = untaken;
        }
        if arrived > self.arrived {
            self.arrived = arrived;
        }
    }

    /// The limit that must be sent now. Call [`ReceiveLimit::sent`] when it is in a packet.
    pub fn wanted(&self) -> (r: Option<u64>)
        requires self.wf(),
        ensures
            // P11 and P12: never more than a window above what the application took, and never down.
            r matches Some(l) ==> l == self.spec_newest() && l >= self.spec_limit(),
            r is Some <==> self.due(),
            // No deadlock: without a frame to send, the peer has room or the application has everything unread.
            r is None ==> self.spec_arrived() < self.spec_limit() || self.spec_limit() == self.spec_newest(),
    {
        let newest = self.untaken.saturating_add(self.window as u64);
        let grown = newest - self.limit;
        let worth = if self.window / 4 >= 1 { self.window as u64 / 4 } else { 1 };
        if self.again || grown >= worth || grown > 0 && self.arrived >= self.limit { Some(newest) } else { None }
    }

    /// The limit from [`ReceiveLimit::wanted`] is in a packet now.
    pub fn sent(&mut self, limit: u64)
        requires old(self).wf(),
        ensures
            final(self).wf(),
            final(self).spec_newest() == old(self).spec_newest(),
            final(self).spec_untaken() == old(self).spec_untaken(), final(self).spec_window() == old(self).spec_window(),
            final(self).spec_limit() >= old(self).spec_limit(),
            limit == old(self).spec_newest() ==> final(self).spec_limit() == limit && !final(self).spec_again(),
    {
        let newest = self.untaken.saturating_add(self.window as u64);
        if limit >= self.limit && limit <= newest {
            self.limit = limit;
            self.again = false;
        }
    }

    /// A packet with this WINDOW was acknowledged. One of an earlier incarnation does not count.
    pub fn acknowledged(&mut self, peer: Epoch, limit: u64)
        requires old(self).wf(),
        ensures
            final(self).wf(),
            final(self).spec_limit() == old(self).spec_limit(),
            final(self).spec_newest() == old(self).spec_newest(),
            final(self).spec_untaken() == old(self).spec_untaken(), final(self).spec_window() == old(self).spec_window(),
            peer != old(self).spec_peer() ==> *final(self) == *old(self),
            peer == old(self).spec_peer() ==> final(self).spec_confirmed()
                == if old(self).spec_confirmed() < limit <= old(self).spec_limit() { limit as int } else { old(self).spec_confirmed() as int },
            peer == old(self).spec_peer() ==> final(self).spec_again()
                == (old(self).spec_again() && final(self).spec_confirmed() != final(self).spec_limit()),
    {
        if peer.0 != self.peer.0 {
            return;
        }
        if limit > self.confirmed && limit <= self.limit {
            self.confirmed = limit;
        }
        if self.confirmed == self.limit {
            self.again = false;
        }
    }

    /// A packet with this limit was lost. Only the newest limit counts, and it goes out with its value of then.
    pub fn lost(&mut self, peer: Epoch, limit: u64)
        requires old(self).wf(),
        ensures
            final(self).wf(),
            final(self).spec_limit() == old(self).spec_limit(),
            final(self).spec_newest() == old(self).spec_newest(),
            final(self).spec_untaken() == old(self).spec_untaken(), final(self).spec_window() == old(self).spec_window(),
            peer == old(self).spec_peer() && limit == old(self).spec_limit() && old(self).spec_confirmed() < limit ==>
                final(self).spec_again(),
            peer != old(self).spec_peer() || limit != old(self).spec_limit() ==> *final(self) == *old(self),
    {
        if peer.0 == self.peer.0 && limit == self.limit && self.confirmed < limit {
            self.again = true;
        }
    }

    /// A WINDOW must go out or is on its way. Then the peer is not to blame for doing nothing: this counts as busy for
    /// [`crate::stream::Stream::data`] and [`crate::connection::Connection::progress`].
    pub fn is_busy(&self) -> (r: bool)
        requires self.wf(),
        ensures r <==> self.due() || self.spec_confirmed() < self.spec_limit(),
    {
        self.confirmed < self.limit || self.wanted().is_some()
    }

    /// The highest limit that was sent. A fragment at or above it is an error of the peer.
    pub fn limit(&self) -> (r: u64)
        ensures r == self.spec_limit(),
    {
        self.limit
    }
}

} // verus!

//! How a connection to one peer address comes to life (spec sections 5.1 and 5.2).
//!
//! A [`Handshake`] holds the own attempt, the half open records of the peer and the confirmed link. What happens on the
//! link afterwards is in [`crate::connection`]. Limits over all peers are decided outside and come in as an [`Offer`].
//! Tags and nonces come in as random numbers. A tag must differ from all tags that this side still remembers.

// Verus has no specification for `is_empty` on vectors, and closures would need their own conditions.
#![allow(clippy::len_zero, clippy::manual_map, clippy::too_many_arguments)]

use crate::time::{after, earlier, MS, SECOND};
#[cfg(verus_only)]
use crate::time::{after_spec, later};
use crate::wire::{Control, Params, Reason};
use alloc::vec::Vec;
use vstd::prelude::*;

verus! {

/// Settings of this side.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Config {
    /// What this side announces.
    pub params: Params,
    /// After this time an attempt gives up. `None`: never.
    pub connect_timeout: Option<u64>,
    /// How long an answered INIT is remembered.
    pub half_open_timeout: u64,
}

/// The ranges of spec section 10.
pub open spec fn params_ok(p: Params) -> bool {
    64 <= p.max_datagram <= 1472 && p.max_ack_delay_ms <= 1000 && 200 <= p.idle_timeout_ms <= 600_000
}

/// Whether the peer may announce these values.
pub fn check_params(p: &Params) -> (r: bool)
    ensures r == params_ok(*p),
{
    64 <= p.max_datagram && p.max_datagram <= 1472 && p.max_ack_delay_ms <= 1000 && 200 <= p.idle_timeout_ms
        && p.idle_timeout_ms <= 600_000
}

/// Whether this side takes a new connection, decided over all peers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Offer {
    /// It does.
    Yes,
    /// It accepts none, or has no room.
    No(Reason),
    /// max_half_open is reached. The INIT is dropped, the peer repeats it.
    Silent,
}

/// A confirmed connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Link {
    /// Names the attempt that made it.
    pub nonce: u64,
    /// Tag on every packet to this side.
    pub own_tag: u32,
    /// Tag on every packet to the peer.
    pub peer_tag: u32,
    /// What the peer announced.
    pub peer: Params,
    /// This side sent the INIT.
    pub dialed: bool,
}

/// Result of [`Handshake::connect`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Connect {
    /// There is a connection already.
    Connected,
    /// Send this INIT. The result comes later.
    Send(Control),
    /// The result comes later.
    Pending,
    /// A tag or nonce of 0 is not allowed. Nothing happened.
    ZeroId,
}

/// A connection was confirmed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Confirmed {
    /// The new connection.
    pub link: Link,
    /// The older one to the same peer. It ends with the cause Replaced.
    pub replaced: Option<Link>,
    /// It is the result of a `connect`. Otherwise the application gets it as an incoming connection.
    pub awaited: bool,
}

/// To whom the tag of a DATA packet belongs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Owner {
    /// Nobody here. A connection that ended after it sent CLOSE is not known here: look for its tag first, until
    /// [`crate::connection::Connection::is_forgotten`].
    Unknown,
    /// The confirmed connection.
    Link,
    /// A half open record, which this packet confirmed.
    New(Confirmed),
}

/// What is due.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Due {
    /// Send this INIT.
    Send(Control),
    /// `connect` failed. The reason of the last REJECT, or `None` if nobody answered.
    Failed(Option<Reason>),
}

/// An answered INIT that no DATA has confirmed yet.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[doc(hidden)]
pub struct Half {
    pub nonce: u64,
    pub own_tag: u32,
    pub peer_tag: u32,
    pub peer: Params,
    pub until: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[doc(hidden)]
pub enum Phase {
    /// The next INIT goes out at `at`, the one after it `gap` later.
    Dialing { at: u64, gap: u64 },
    /// The peer dials as well and this side lets it.
    Waiting { until: u64 },
}

/// The own attempt.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[doc(hidden)]
pub struct Dial {
    pub nonce: u64,
    pub tag: u32,
    pub phase: Phase,
    pub give_up: Option<u64>,
    pub refused: Option<Reason>,
}

/// Everything between this side and one peer address.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Handshake {
    dial: Option<Dial>,
    half: Vec<Half>,
    link: Option<Link>,
}

/// Time until the first repetition of an INIT. It doubles each time.
pub const FIRST_GAP: u64 = 100 * MS;

/// Longest time between two INIT.
pub const LAST_GAP: u64 = SECOND;

/// SPEC-GUESS 5.2: how long a side lets the peer dial before it goes on itself.
pub const WAIT: u64 = SECOND;

impl Phase {
    #[doc(hidden)]
    pub open spec fn when(self) -> u64 { match self { Phase::Dialing { at, .. } => at, Phase::Waiting { until } => until } }
}

/// The packet is an INIT for this attempt.
#[doc(hidden)]
pub open spec fn is_init(c: Control, d: Dial) -> bool {
    c matches Control::Init { src_tag, nonce, .. } && src_tag == d.tag && nonce == d.nonce
}

impl Handshake {
    #[doc(hidden)]
    pub closed spec fn wf(self) -> bool {
        // No attempt runs beside a confirmed connection.
        &&& self.dial is Some ==> self.link is None
        &&& self.dial matches Some(d) ==> (d.phase matches Phase::Dialing { gap, .. } ==> FIRST_GAP <= gap <= LAST_GAP)
    }

    #[doc(hidden)]
    pub closed spec fn spec_link(self) -> Option<Link> { self.link }

    #[doc(hidden)]
    pub closed spec fn spec_dial(self) -> Option<Dial> { self.dial }

    #[doc(hidden)]
    pub closed spec fn spec_half(self) -> Seq<Half> { self.half@ }

    /// A half open record has this tag.
    #[doc(hidden)]
    pub open spec fn half_tag(self, tag: u32) -> bool {
        exists|i: int| 0 <= i < self.spec_half().len() && (#[trigger] self.spec_half()[i]).own_tag == tag
    }

    #[doc(hidden)]
    pub open spec fn half_nonce(self, nonce: u64) -> bool {
        exists|i: int| 0 <= i < self.spec_half().len() && (#[trigger] self.spec_half()[i]).nonce == nonce
    }

    /// A peer that nothing is known about.
    pub fn new() -> (r: Self)
        ensures r.wf(), r.spec_link() is None, r.spec_dial() is None, r.spec_half().len() == 0,
    {
        Handshake { dial: None, half: Vec::new(), link: None }
    }

    /// The application wants a connection. `tag` and `nonce` are new random numbers.
    pub fn connect(&mut self, nonce: u64, tag: u32, config: &Config, now: u64) -> (r: Connect)
        requires old(self).wf(),
        ensures
            final(self).wf(),
            final(self).spec_link() == old(self).spec_link(),
            final(self).spec_half() == old(self).spec_half(),
            r is Connected <==> old(self).spec_link() is Some,
            r is Connected || r is ZeroId ==> *final(self) == *old(self),
            // A known record of the peer comes first, no INIT is sent then.
            r matches Connect::Send(c) ==> old(self).spec_half().len() == 0 && old(self).spec_dial() is None
                && final(self).spec_dial() is Some && is_init(c, final(self).spec_dial()->0),
            r is Pending ==> final(self).spec_dial() is Some,
    {
        if self.link.is_some() {
            return Connect::Connected;
        }
        if self.dial.is_some() {
            return Connect::Pending;
        }
        if nonce == 0 || tag == 0 {
            return Connect::ZeroId;
        }
        let give_up = match config.connect_timeout { Some(t) => Some(after(now, t)), None => None };
        let wait = self.half.len() > 0;
        let phase = if wait {
            Phase::Waiting { until: after(now, WAIT) }
        } else {
            Phase::Dialing { at: after(now, FIRST_GAP), gap: FIRST_GAP }
        };
        self.dial = Some(Dial { nonce, tag, phase, give_up, refused: None });
        if wait { Connect::Pending } else { Connect::Send(Control::Init { src_tag: tag, nonce, params: config.params }) }
    }

    /// The application does not want the connection any more. Nothing is sent.
    pub fn cancel(&mut self) -> (r: bool)
        requires old(self).wf(),
        ensures
            final(self).wf(), final(self).spec_dial() is None,
            final(self).spec_link() == old(self).spec_link(), final(self).spec_half() == old(self).spec_half(),
            r <==> old(self).spec_dial() is Some,
    {
        let r = self.dial.is_some();
        self.dial = None;
        r
    }

    /// Forgets the half open records, so that no late packet makes a connection of them.
    pub fn forget_half_open(&mut self)
        requires old(self).wf(),
        ensures
            final(self).wf(), final(self).spec_half().len() == 0,
            final(self).spec_link() == old(self).spec_link(), final(self).spec_dial() == old(self).spec_dial(),
    {
        self.half.clear();
    }

    /// INIT of the peer. `own_tag` is a new random number for the case that it is accepted.
    ///
    /// At most one packet is the answer, and a confirmed connection never notices (P15, P17).
    pub fn on_init(
        &mut self, src_tag: u32, nonce: u64, params: Params, offer: Offer, own_tag: u32, config: &Config, now: u64,
    ) -> (r: Option<Control>)
        requires old(self).wf(),
        ensures
            final(self).wf(),
            final(self).spec_link() == old(self).spec_link(),
            // The own attempt goes on or waits, it never ends here. A wait never gets longer.
            final(self).spec_dial() is Some <==> old(self).spec_dial() is Some,
            old(self).spec_dial() matches Some(d) ==> {
                let e = final(self).spec_dial()->0;
                &&& e.nonce == d.nonce && e.tag == d.tag && e.give_up == d.give_up
                &&& e == d || nonce > d.nonce && d.phase is Dialing && e.phase == Phase::Waiting { until: after_spec(now, WAIT) }
            },
            // The own INIT that comes back does nothing.
            old(self).spec_dial() is Some && old(self).spec_dial()->0.nonce == nonce && !old(self).half_nonce(nonce)
                ==> r is None && *final(self) == *old(self),
            // Two sides that dial each other: the larger nonce wins.
            old(self).spec_dial() is Some && old(self).spec_dial()->0.nonce > nonce && !old(self).half_nonce(nonce)
                ==> r is None && *final(self) == *old(self),
            // The peer wins if it can hold what this side needs, also when this side accepts nothing.
            old(self).spec_dial() is Some && old(self).spec_dial()->0.nonce < nonce && params_ok(params) && !(offer is Silent)
                ==> r is Some && r->0 is InitOk,
            // A repeated INIT gets the answer of the first one, with the tags of then, and leaves no second record.
            old(self).spec_link() is Some && old(self).spec_link()->0.nonce == nonce ==> *final(self) == *old(self)
                && r == same_answer(old(self).spec_link()->0, config.params),
            old(self).half_nonce(nonce) && !(old(self).spec_link() is Some && old(self).spec_link()->0.nonce == nonce) ==> {
                &&& final(self).spec_half().len() == old(self).spec_half().len()
                &&& exists|i: int| 0 <= i < old(self).spec_half().len() && {
                    let h = #[trigger] old(self).spec_half()[i];
                    h.nonce == nonce && r == Some(
                        Control::InitOk { dst_tag: h.peer_tag, src_tag: h.own_tag, nonce, params: config.params })
                }
            },
            // Only an INIT that is accepted leaves something behind, and it is one record.
            final(self).spec_half().len() <= old(self).spec_half().len() + 1,
            final(self).spec_half().len() > old(self).spec_half().len() ==> {
                &&& r is Some && r->0 is InitOk
                &&& params_ok(params)
                &&& final(self).spec_half() == old(self).spec_half().push(
                    Half { nonce, own_tag, peer_tag: src_tag, peer: params, until: after_spec(now, config.half_open_timeout) })
                &&& offer is Yes || offer is No && old(self).spec_dial() is Some
            },
            r matches Some(c) ==> c is InitOk || c is Reject,
            r matches Some(Control::Reject { .. }) ==> *final(self) == *old(self),
    {
        if let Some(l) = &self.link {
            if l.nonce == nonce {
                // SPEC-GAP 5.2: an own INIT can also come back after its connection was confirmed. It is dropped.
                return if l.dialed { None } else { Some(init_ok(l.peer_tag, l.own_tag, nonce, config)) };
            }
        }
        if let Some(i) = self.find_nonce(nonce) {
            let h = self.half[i];
            self.half.set(i, Half { until: after(now, config.half_open_timeout), ..h });
            return Some(init_ok(h.peer_tag, h.own_tag, nonce, config));
        }
        if let Some(d) = &self.dial {
            if nonce <= d.nonce {
                return None;
            }
        }
        if !check_params(&params) {
            return Some(Control::Reject { dst_tag: src_tag, nonce, reason: Reason::ProtocolError });
        }
        match offer {
            Offer::Yes => {}
            Offer::Silent => return None,
            Offer::No(reason) => if self.dial.is_none() {
                return Some(Control::Reject { dst_tag: src_tag, nonce, reason });
            },
        }
        self.half.push(
            Half { nonce, own_tag, peer_tag: src_tag, peer: params, until: after(now, config.half_open_timeout) });
        if let Some(d) = self.dial {
            // SPEC-GAP 5.2: a wait that has begun does not start again.
            if let Phase::Dialing { .. } = d.phase {
                self.dial = Some(Dial { phase: Phase::Waiting { until: after(now, WAIT) }, ..d });
            }
        }
        Some(init_ok(src_tag, own_tag, nonce, config))
    }

    /// INIT_OK of the peer. If it confirms the connection, a DATA packet must follow at once, a PING if there is nothing
    /// else.
    pub fn on_init_ok(&mut self, dst_tag: u32, src_tag: u32, nonce: u64, params: Params) -> (r: Option<Confirmed>)
        requires old(self).wf(),
        ensures
            final(self).wf(),
            // F21: it counts only for an attempt that dials, with the right tag and nonce.
            r is Some <==> {
                &&& old(self).spec_dial() matches Some(d) && d.phase is Dialing && d.tag == dst_tag && d.nonce == nonce
                &&& params_ok(params)
            },
            r is None ==> *final(self) == *old(self),
            old(self).spec_link() is Some ==> r is None,
            r matches Some(c) ==> confirmed(*old(self), *final(self), c)
                && c.link == (Link { nonce, own_tag: dst_tag, peer_tag: src_tag, peer: params, dialed: true }),
    {
        let d = self.dial?;
        let dialing = matches!(d.phase, Phase::Dialing { .. });
        if !dialing || d.tag != dst_tag || d.nonce != nonce || !check_params(&params) {
            return None;
        }
        Some(self.confirm(Link { nonce, own_tag: d.tag, peer_tag: src_tag, peer: params, dialed: true }))
    }

    /// REJECT of the peer. The attempt goes on, because the peer may accept or dial a moment later.
    pub fn on_reject(&mut self, dst_tag: u32, nonce: u64, reason: Reason) -> (r: bool)
        requires old(self).wf(),
        ensures
            final(self).wf(),
            final(self).spec_link() == old(self).spec_link(), final(self).spec_half() == old(self).spec_half(),
            r <==> (old(self).spec_dial() matches Some(d) && d.tag == dst_tag && d.nonce == nonce),
            !r ==> *final(self) == *old(self),
            r ==> final(self).spec_dial() == Some(Dial { refused: Some(reason), ..old(self).spec_dial()->0 }),
    {
        match self.dial {
            Some(d) if d.tag == dst_tag && d.nonce == nonce => {
                self.dial = Some(Dial { refused: Some(reason), ..d });
                true
            }
            _ => false,
        }
    }

    /// A DATA packet from this peer whose frames are valid. The first one confirms a half open record.
    pub fn on_data(&mut self, tag: u32) -> (r: Owner)
        requires old(self).wf(),
        ensures
            final(self).wf(),
            !(r is New) ==> *final(self) == *old(self),
            r is Link <==> old(self).spec_link() is Some && old(self).spec_link()->0.own_tag == tag,
            r is Unknown <==> !(r is Link) && !old(self).half_tag(tag),
            r matches Owner::New(c) ==> confirmed(*old(self), *final(self), c) && c.link.own_tag == tag && !c.link.dialed,
    {
        if let Some(l) = &self.link {
            if l.own_tag == tag {
                return Owner::Link;
            }
        }
        match self.find_tag(tag) {
            None => Owner::Unknown,
            Some(i) => {
                let h = self.half[i];
                Owner::New(self.confirm(
                    Link { nonce: h.nonce, own_tag: h.own_tag, peer_tag: h.peer_tag, peer: h.peer, dialed: false }))
            }
        }
    }

    /// GONE of the peer. True if it is about the confirmed connection, which is forgotten here then.
    pub fn on_gone(&mut self, tag: u32) -> (r: bool)
        requires old(self).wf(),
        ensures
            final(self).wf(),
            r <==> old(self).spec_link() is Some && old(self).spec_link()->0.peer_tag == tag,
            !r ==> *final(self) == *old(self),
            r ==> final(self).spec_link() is None && final(self).spec_dial() == old(self).spec_dial()
                && final(self).spec_half() == old(self).spec_half(),
    {
        match &self.link {
            Some(l) if l.peer_tag == tag => {}
            _ => return false,
        }
        self.link = None;
        true
    }

    /// The connection with this tag ended, and `connect` dials again. If a newer connection took over already, that one
    /// stays.
    pub fn disconnected(&mut self, own_tag: u32) -> (r: bool)
        requires old(self).wf(),
        ensures
            final(self).wf(),
            r <==> old(self).spec_link() is Some && old(self).spec_link()->0.own_tag == own_tag,
            r ==> final(self).spec_link() is None,
            !r ==> *final(self) == *old(self),
            final(self).spec_dial() == old(self).spec_dial(), final(self).spec_half() == old(self).spec_half(),
    {
        match &self.link {
            Some(l) if l.own_tag == own_tag => {}
            _ => return false,
        }
        self.link = None;
        true
    }

    /// A DATA packet with the tag of a half open record that does not decode (section 9). The record goes. The result is
    /// the tag for the CLOSE(ProtocolError) that the peer gets. A confirmed connection never notices.
    pub fn on_bad_data(&mut self, tag: u32) -> (r: Option<u32>)
        requires old(self).wf(),
        ensures
            final(self).wf(),
            final(self).spec_link() == old(self).spec_link(), final(self).spec_dial() == old(self).spec_dial(),
            r is Some <==> old(self).half_tag(tag),
            r is None ==> *final(self) == *old(self),
            r matches Some(peer) ==> exists|i: int| 0 <= i < old(self).spec_half().len() && {
                let h = #[trigger] old(self).spec_half()[i];
                h.own_tag == tag && h.peer_tag == peer && final(self).spec_half() == old(self).spec_half().remove(i)
            },
    {
        // SPEC-GAP 9: nothing remembers this CLOSE, so it goes out once. If it is lost, the next packet draws GONE.
        let i = self.find_tag(tag)?;
        let peer = self.half[i].peer_tag;
        proof { assert(self.spec_half()[i as int].own_tag == tag); }
        self.half.remove(i);
        Some(peer)
    }

    /// When [`Handshake::on_timer`] must be called.
    pub fn deadline(&self) -> (r: Option<u64>)
        requires self.wf(),
        ensures
            r matches Some(at) ==> self.due_at(at),
            r matches Some(at) ==> forall|t: u64| #[trigger] self.due_at(t) ==> at <= t,
            r is None ==> forall|t: u64| !#[trigger] self.due_at(t),
    {
        let mut at = None;
        if let Some(d) = &self.dial {
            at = Some(match d.phase { Phase::Dialing { at, .. } => at, Phase::Waiting { until } => until });
            at = earlier(at, d.give_up);
        }
        let ghost dial_at = at;
        let mut i = 0;
        while i < self.half.len()
            invariant
                i <= self.half@.len(),
                self.dial matches Some(d) ==> dial_at is Some && dial_at->0 <= d.phase.when()
                    && (d.give_up matches Some(g) ==> dial_at->0 <= g)
                    && (dial_at->0 == d.phase.when() || dial_at == d.give_up),
                self.dial is None ==> dial_at is None,
                dial_at matches Some(t) ==> at is Some && at->0 <= t,
                forall|k: int| 0 <= k < i ==> at is Some && at->0 <= (#[trigger] self.half@[k]).until,
                at matches Some(t) ==> dial_at == Some(t) || exists|k: int| 0 <= k < i && (#[trigger] self.half@[k]).until == t,
            decreases self.half@.len() - i,
        {
            at = earlier(at, Some(self.half[i].until));
            i += 1;
        }
        at
    }

    /// Something is due at `t`.
    #[doc(hidden)]
    pub closed spec fn due_at(self, t: u64) -> bool {
        ||| self.dial matches Some(d) && (d.phase.when() == t || d.give_up == Some(t))
        ||| exists|i: int| 0 <= i < self.half@.len() && (#[trigger] self.half@[i]).until == t
    }

    /// Does what is due. Calling it too early or too often does no harm.
    pub fn on_timer(&mut self, config: &Config, now: u64) -> (r: Option<Due>)
        requires old(self).wf(),
        ensures
            final(self).wf(),
            final(self).spec_link() == old(self).spec_link(),
            // P21: afterwards everything is later than now.
            now < u64::MAX ==> forall|t: u64| #[trigger] final(self).due_at(t) ==> t > now,
            r matches Some(Due::Send(c)) ==> old(self).spec_dial() is Some && final(self).spec_dial() is Some
                && is_init(c, old(self).spec_dial()->0),
            // F12: connecting ends, and it ends only this way.
            r matches Some(Due::Failed(why)) ==> old(self).spec_dial() is Some && final(self).spec_dial() is None
                && why == old(self).spec_dial()->0.refused,
            r is Some && r->0 is Failed <==> (old(self).spec_dial() matches Some(d) && d.give_up is Some && d.give_up->0 <= now),
            r is None ==> final(self).spec_dial() == old(self).spec_dial(),
    {
        let mut i = 0;
        while i < self.half.len()
            invariant
                i <= self.half@.len(), self.dial == old(self).dial, self.link == old(self).link,
                forall|k: int| 0 <= k < i ==> (#[trigger] self.half@[k]).until > now,
            decreases self.half@.len() - i,
        {
            if self.half[i].until <= now {
                self.half.remove(i);
            } else {
                i += 1;
            }
        }
        let d = self.dial?;
        if let Some(g) = d.give_up {
            if g <= now {
                self.dial = None;
                return Some(Due::Failed(d.refused));
            }
        }
        let gap = match d.phase {
            Phase::Dialing { at, gap } => if at <= now { if gap >= LAST_GAP / 2 { LAST_GAP } else { gap * 2 } } else { return None },
            Phase::Waiting { until } => if until <= now { FIRST_GAP } else { return None },
        };
        self.dial = Some(Dial { phase: Phase::Dialing { at: after(now, gap), gap }, ..d });
        Some(Due::Send(Control::Init { src_tag: d.tag, nonce: d.nonce, params: config.params }))
    }

    /// The confirmed connection.
    pub fn link(&self) -> (r: Option<Link>)
        ensures r == self.spec_link(),
    {
        self.link
    }

    /// `connect` has no result yet.
    pub fn is_connecting(&self) -> (r: bool)
        ensures r <==> self.spec_dial() is Some,
    {
        self.dial.is_some()
    }

    /// Number of half open records, for max_half_open.
    pub fn half_open(&self) -> (r: usize)
        ensures r == self.spec_half().len(),
    {
        self.half.len()
    }

    /// This side uses the tag towards this peer, so no other connection may get it.
    pub fn uses_tag(&self, tag: u32) -> (r: bool)
        ensures
            r <==> (self.spec_link() matches Some(l) && l.own_tag == tag) || (self.spec_dial() matches Some(d) && d.tag == tag)
                || self.half_tag(tag),
    {
        let link = match &self.link { Some(l) => l.own_tag == tag, None => false };
        let dial = match &self.dial { Some(d) => d.tag == tag, None => false };
        link || dial || self.find_tag(tag).is_some()
    }

    /// Nothing is known about this peer, so the record can go.
    pub fn is_empty(&self) -> (r: bool)
        ensures r <==> self.spec_link() is None && self.spec_dial() is None && self.spec_half().len() == 0,
    {
        self.link.is_none() && self.dial.is_none() && self.half.len() == 0
    }

    /// The link is confirmed: the older one and all half open records go, and a waiting `connect` has its result.
    fn confirm(&mut self, link: Link) -> (r: Confirmed)
        ensures final(self).wf(), confirmed(*old(self), *final(self), r), r.link == link,
    {
        let r = Confirmed { link, replaced: self.link, awaited: self.dial.is_some() };
        self.link = Some(link);
        self.half = Vec::new();
        self.dial = None;
        r
    }

    fn find_nonce(&self, nonce: u64) -> (r: Option<usize>)
        ensures
            r is Some <==> self.half_nonce(nonce),
            r matches Some(i) ==> i < self.half@.len() && self.half@[i as int].nonce == nonce,
    {
        let mut i = 0;
        while i < self.half.len()
            invariant i <= self.half@.len(), forall|k: int| 0 <= k < i ==> (#[trigger] self.half@[k]).nonce != nonce,
            decreases self.half@.len() - i,
        {
            if self.half[i].nonce == nonce {
                proof { assert(self.spec_half()[i as int].nonce == nonce); }
                return Some(i);
            }
            i += 1;
        }
        None
    }

    fn find_tag(&self, tag: u32) -> (r: Option<usize>)
        ensures
            r is Some <==> self.half_tag(tag),
            r matches Some(i) ==> i < self.half@.len() && self.half@[i as int].own_tag == tag,
    {
        let mut i = 0;
        while i < self.half.len()
            invariant i <= self.half@.len(), forall|k: int| 0 <= k < i ==> (#[trigger] self.half@[k]).own_tag != tag,
            decreases self.half@.len() - i,
        {
            if self.half[i].own_tag == tag {
                proof { assert(self.spec_half()[i as int].own_tag == tag); }
                return Some(i);
            }
            i += 1;
        }
        None
    }
}

/// The answer to an INIT whose connection is confirmed already: none if it is the own one that came back.
#[doc(hidden)]
pub open spec fn same_answer(l: Link, params: Params) -> Option<Control> {
    if l.dialed { None } else { Some(Control::InitOk { dst_tag: l.peer_tag, src_tag: l.own_tag, nonce: l.nonce, params }) }
}

/// One connection per peer: the new one is the only thing left, and it reports what it replaced.
#[doc(hidden)]
pub open spec fn confirmed(a: Handshake, b: Handshake, c: Confirmed) -> bool {
    &&& b.spec_link() == Some(c.link)
    &&& b.spec_dial() is None
    &&& b.spec_half().len() == 0
    &&& c.replaced == a.spec_link()
    &&& c.awaited == a.spec_dial() is Some
}

fn init_ok(dst_tag: u32, src_tag: u32, nonce: u64, config: &Config) -> (r: Control)
    ensures r == (Control::InitOk { dst_tag, src_tag, nonce, params: config.params }),
{
    Control::InitOk { dst_tag, src_tag, nonce, params: config.params }
}

} // verus!

//! What one stream does with received fragments: the QoS modes, the send limit of the peer, and giving up.
//!
//! [`crate::reassembly`] puts messages together. This part decides when a message goes to the application, what is
//! dropped when the application is slow, and when a best-effort stream stops waiting for something that was lost.

use crate::reassembly::*;
use crate::waiting::Waiting;
use crate::wire::Qos;
use vstd::prelude::*;

verus! {

/// The peer broke the protocol. The stream has to end with ProtocolError.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Broken;

/// The receiving side of one stream.
pub struct Receive {
    qos: Qos,
    window: Reassembly,
    waiting: Waiting,
    /// The most messages that may wait. Not for the modes that lose nothing.
    depth: usize,
    /// How long a best-effort stream waits for a missing fragment.
    timeout: u64,
    /// The number after the highest one received.
    highest: u64,
    /// The number after the last fragment of the stream, from FIN.
    last: Option<u64>,
    /// When the newest fragment or the FIN came.
    touched: u64,
    /// When to look again. It can be too early.
    timer: Option<u64>,
    /// Every message that ever became ready, in this order. For the proof only.
    log: Ghost<Seq<Message>>,
}

#[doc(hidden)]
pub open spec fn reliable(q: Qos) -> bool { q is ReliableUnordered || q is ReliableOrdered || q is ReliableLatestOnly }

/// The modes that never drop a message.
#[doc(hidden)]
pub open spec fn lossless(q: Qos) -> bool { q is ReliableUnordered || q is ReliableOrdered }

#[doc(hidden)]
pub open spec fn within(m: Message, q: int) -> bool { m.start <= q < m.end }

/// The messages have no fragment in common, so none comes twice (P5).
#[doc(hidden)]
pub open spec fn disjoint(log: Seq<Message>) -> bool {
    forall|i: int, j: int| 0 <= i < j < log.len() ==>
        (#[trigger] log[i]).end <= (#[trigger] log[j]).start || log[j].end <= log[i].start
}

/// Each message starts where the one before ended, from 0 on: nothing is missing (P6).
#[doc(hidden)]
pub open spec fn gapless(log: Seq<Message>) -> bool {
    forall|i: int| 0 <= i < log.len() ==> (#[trigger] log[i]).start == if i == 0 { 0 } else { log[i - 1].end }
}

/// Later messages have higher numbers (P7).
#[doc(hidden)]
pub open spec fn rising(log: Seq<Message>) -> bool {
    forall|i: int, j: int| 0 <= i < j < log.len() ==> (#[trigger] log[i]).end <= (#[trigger] log[j]).start
}

/// Every message is exactly one that the peer sent (P4). `sent` is what it sends under each number.
#[doc(hidden)]
pub open spec fn all_sent(log: Seq<Message>, sent: spec_fn(int) -> SlotV) -> bool {
    forall|i: int| 0 <= i < log.len() ==> {
        &&& complete(sent, (#[trigger] log[i]).start as int, log[i].end - 1)
        &&& log[i].payload@ == join(sent, log[i].start as int, log[i].end as int)
    }
}

/// Every held fragment is what the peer sent under its number.
#[doc(hidden)]
pub open spec fn holds_sent(w: Reassembly, sent: spec_fn(int) -> SlotV) -> bool {
    forall|q: int| #[trigger] w.slot(q) is Held ==> w.slot(q) == sent(q)
}

/// Fragment `q` and the next one fit together: a message starts exactly after another one ended.
#[doc(hidden)]
pub open spec fn next_fits(sent: spec_fn(int) -> SlotV, q: int) -> bool {
    sent(q) is Held && sent(q + 1) is Held ==> sent(q)->Held_last == sent(q + 1)->Held_first
}

/// What a correct peer sends: whole messages, one behind the other, from number 0 on.
#[doc(hidden)]
pub open spec fn well_cut(sent: spec_fn(int) -> SlotV) -> bool {
    &&& sent(0) is Held ==> sent(0)->Held_first
    &&& forall|q: int| #[trigger] next_fits(sent, q)
    &&& forall|q: int| #[trigger] sent(q) is Held && sent(q)->Held_payload.len() == 0 ==>
        sent(q)->Held_first && sent(q)->Held_last
}

/// If fragment `q` is finished, then so is its whole message.
spec fn finished_whole(w: Reassembly, sent: spec_fn(int) -> SlotV, q: int) -> bool {
    w.slot(q) is Finished ==> {
        &&& sent(q) is Held
        &&& sent(q)->Held_first || w.slot(q - 1) is Finished
        &&& sent(q)->Held_last || w.slot(q + 1) is Finished
    }
}

/// From `base` on only whole messages are finished, and the window knows rightly that a message ends below `base`.
spec fn aligned(w: Reassembly, sent: spec_fn(int) -> SlotV) -> bool {
    &&& forall|q: int| q >= w.spec_base() ==> #[trigger] finished_whole(w, sent, q)
    &&& w.spec_boundary() && w.spec_base() > 0 ==>
        sent(w.spec_base() - 1) is Held && sent(w.spec_base() - 1)->Held_last
}

/// The log and the window agree.
spec fn log_ok(log: Seq<Message>, w: Reassembly, qos: Qos) -> bool {
    &&& w.wf()
    &&& forall|i: int| 0 <= i < log.len() ==> (#[trigger] log[i]).start < log[i].end
    &&& forall|i: int, q: int| 0 <= i < log.len() && within(#[trigger] log[i], q) ==> #[trigger] w.slot(q) is Finished
    &&& disjoint(log)
    &&& reliable(qos) ==> w.spec_boundary()
    &&& reliable(qos) ==> forall|q: int| 0 <= q && #[trigger] w.slot(q) is Finished ==> logged(log, q)
    &&& qos is LatestOnly && log.len() > 0 ==> log.last().end <= w.spec_base()
    &&& qos is LatestOnly ==> rising(log)
    &&& qos is ReliableOrdered || qos is ReliableLatestOnly ==> {
        &&& gapless(log)
        &&& w.spec_base() == if log.len() == 0 { 0 } else { log.last().end as int }
        &&& forall|q: int| q >= w.spec_base() ==> !(#[trigger] w.slot(q) is Finished)
    }
}

/// The message with this number became ready.
#[doc(hidden)]
pub open spec fn logged(log: Seq<Message>, q: int) -> bool { exists|i: int| 0 <= i < log.len() && within(#[trigger] log[i], q) }

/// Nothing that could go to the application is still in the window.
spec fn settled(w: Reassembly, qos: Qos) -> bool {
    forall|a: int, z: int| #[trigger] complete(w.at(), a, z) ==> in_order(qos) && a != w.spec_base()
}

/// The modes in which a message has to wait for all before it.
spec fn in_order(q: Qos) -> bool { q is ReliableOrdered || q is ReliableLatestOnly }

/// Everything that is here fits into one window from the oldest waiting message on (P11).
spec fn bounded(waiting: Seq<Message>, w: Reassembly) -> bool {
    forall|i: int, q: int| 0 <= i < waiting.len() && !(#[trigger] w.slot(q) is Empty) ==>
        q < (#[trigger] waiting[i]).start + w.spec_window()
}

impl Receive {
    /// What holds in every step.
    spec fn wf_inside(self) -> bool {
        &&& self.window.wf()
        &&& log_ok(self.log@, self.window, self.qos)
        &&& self.waiting.wf()
        &&& self.waiting.messages().len() <= self.log@.len()
        &&& self.waiting.messages() == self.log@.skip(self.spec_position())
        &&& self.depth >= 1
        &&& reliable(self.qos) ==> bounded(self.waiting.messages(), self.window)
        &&& !lossless(self.qos) ==> self.waiting.messages().len() <= self.depth
            && self.waiting.spec_fragments() <= self.window.spec_window()
    }

    /// A best-effort stream that waits for something has a timer.
    spec fn timer_ok(self) -> bool {
        self.timer is None && !reliable(self.qos) ==> {
            &&& forall|q: int| !(#[trigger] self.window.slot(q) is Held)
            &&& self.last matches Some(l) ==> l <= self.window.spec_base()
        }
    }

    #[doc(hidden)]
    pub closed spec fn wf(self) -> bool {
        &&& self.wf_inside()
        &&& self.timer_ok()
        &&& settled(self.window, self.qos)
    }

    #[doc(hidden)]
    pub closed spec fn spec_qos(self) -> Qos { self.qos }

    /// All messages that ever became ready for the application, in this order. Some modes drop a few of them later.
    #[doc(hidden)]
    pub closed spec fn log(self) -> Seq<Message> { self.log@ }

    /// How many messages of the log were taken or dropped. The next one goes to the application next.
    #[doc(hidden)]
    pub closed spec fn position(self) -> int { self.spec_position() }

    spec fn spec_position(self) -> int { self.log@.len() - self.waiting.messages().len() }

    #[doc(hidden)]
    pub closed spec fn spec_window(self) -> int { self.window.spec_window() }

    #[doc(hidden)]
    pub closed spec fn spec_base(self) -> int { self.window.spec_base() }

    #[doc(hidden)]
    pub closed spec fn spec_last(self) -> Option<u64> { self.last }

    /// The peer kept to one sequence of messages, and nothing else came out (P4).
    #[doc(hidden)]
    pub closed spec fn honest(self, sent: spec_fn(int) -> SlotV) -> bool {
        &&& holds_sent(self.window, sent) && all_sent(self.log@, sent)
        &&& aligned(self.window, sent)
        &&& self.highest > 0 ==> sent(self.highest - 1) is Held
    }

    /// The send limit allows the peer to use this number.
    #[doc(hidden)]
    pub open spec fn allows(self, seq: int) -> bool {
        exists|u: int| #[trigger] self.is_taken(u) && seq < u + self.spec_window()
    }

    /// The application took everything below `u`, or it was dropped.
    #[doc(hidden)]
    pub closed spec fn is_taken(self, u: int) -> bool {
        &&& u <= self.window.spec_base()
        &&& forall|i: int| 0 <= i < self.waiting.messages().len() ==> u <= (#[trigger] self.waiting.messages()[i]).start
    }

    /// What no event changes and what only grows (P12).
    #[doc(hidden)]
    pub closed spec fn follows(self, old: Self) -> bool {
        &&& self.qos == old.qos
        &&& self.window.spec_window() == old.window.spec_window()
        &&& self.window.spec_base() >= old.window.spec_base()
        &&& old.log@.is_prefix_of(self.log@)
        &&& self.spec_position() >= old.spec_position()
        &&& forall|u: int| old.is_taken(u) ==> #[trigger] self.is_taken(u)
    }

    /// The promises of the modes about everything that ever became ready.
    pub proof fn promises(self)
        requires self.wf(),
        ensures
            // P5, all modes: no fragment is in two messages.
            disjoint(self.log()),
            // P6: the messages are the first ones that were sent, without a gap.
            self.spec_qos() is ReliableOrdered || self.spec_qos() is ReliableLatestOnly ==> gapless(self.log()),
            // P7
            self.spec_qos() is LatestOnly || self.spec_qos() is ReliableOrdered
                || self.spec_qos() is ReliableLatestOnly ==> rising(self.log()),
            // Reliable modes: everything below `base` is in a message.
            reliable(self.spec_qos()) ==> forall|q: int| 0 <= q < self.spec_base() ==> #[trigger] logged(self.log(), q),
    {
        if in_order(self.qos) { gapless_rises(self.log@); }
        assert forall|q: int| reliable(self.qos) && 0 <= q < self.window.spec_base()
            implies #[trigger] logged(self.log@, q) by {
            self.window.below_base(q);
        }
    }

    /// The sender may add to what it sends.
    #[doc(hidden)]
    pub proof fn honest_for(self, sent: spec_fn(int) -> SlotV, more: spec_fn(int) -> SlotV)
        requires self.honest(sent), forall|q: int| #[trigger] sent(q) is Held ==> more(q) == sent(q),
        ensures self.honest(more),
    {
        assert forall|i: int| 0 <= i < self.log@.len() implies {
            &&& complete(more, (#[trigger] self.log@[i]).start as int, self.log@[i].end - 1)
            &&& self.log@[i].payload@ == join(more, self.log@[i].start as int, self.log@[i].end as int)
        } by {
            let m = self.log@[i];
            assert(forall|q: int| m.start <= q < m.end ==> #[trigger] sent(q) is Held);
            assert forall|q: int| m.start <= q <= m.end - 1 implies {
                &&& #[trigger] more(q) is Held
                &&& more(q)->Held_first == (q == m.start)
                &&& more(q)->Held_last == (q == m.end - 1)
            } by { assert(sent(q) is Held); }
            join_same(sent, more, m.start as int, m.end as int);
        }
        assert forall|q: int| #[trigger] self.window.slot(q) is Held implies self.window.slot(q) == more(q) by {
            assert(sent(q) is Held);
        }
        assert forall|q: int| q >= self.window.spec_base() implies #[trigger] finished_whole(self.window, more, q) by {
            assert(finished_whole(self.window, sent, q));
        }
    }

    #[doc(hidden)]
    pub proof fn keeps_mode(self, old: Self)
        requires self.follows(old),
        ensures self.spec_qos() == old.spec_qos(), self.spec_window() == old.spec_window(), self.spec_base() >= old.spec_base(),
    {
    }

    #[doc(hidden)]
    pub proof fn log_is_sent(self, sent: spec_fn(int) -> SlotV, i: int)
        requires self.honest(sent), 0 <= i < self.log().len(),
        ensures
            complete(sent, self.log()[i].start as int, self.log()[i].end - 1),
            self.log()[i].payload@ == join(sent, self.log()[i].start as int, self.log()[i].end as int),
    {
    }

    #[doc(hidden)]
    pub proof fn keeps_taken(self, old: Self, u: int)
        requires self.follows(old), old.is_taken(u),
        ensures self.is_taken(u),
    {
    }

    #[doc(hidden)]
    pub proof fn starts_untaken(self)
        requires self.wf(), self.log().len() == 0,
        ensures self.is_taken(0),
    {
        self.window.small();
    }

    /// `None` if `window` or `depth` is 0. `depth` is the most messages that wait for the application in UNRELIABLE.
    /// `timeout` is reassembly_timeout.
    pub fn new(qos: Qos, window: u16, depth: u16, timeout: u64) -> (r: Option<Self>)
        ensures
            r is Some <==> window != 0 && depth != 0,
            r matches Some(s) ==> {
                &&& s.wf() && s.spec_qos() == qos && s.spec_window() == window && s.spec_base() == 0
                &&& s.log().len() == 0 && s.position() == 0 && s.spec_last() is None
                &&& forall|sent: spec_fn(int) -> SlotV| #[trigger] s.honest(sent)
            },
    {
        if depth == 0 {
            return None;
        }
        let depth = match qos {
            Qos::LatestOnly | Qos::ReliableLatestOnly => 1,
            _ => depth as usize,
        };
        let w = Reassembly::new(window)?;
        let r = Receive {
            qos,
            window: w,
            waiting: Waiting::new(),
            depth,
            timeout,
            highest: 0,
            last: None,
            touched: 0,
            timer: None,
            log: Ghost(Seq::empty()),
        };
        proof {
            assert(r.waiting.messages() =~= r.log@.skip(0));
            assert forall|q: int| !(#[trigger] w.slot(q) is Held) by {
                if q < 0 { w.below_base(q); }
            }
            assert forall|a: int, z: int| !#[trigger] complete(w.at(), a, z) by {
                if complete(w.at(), a, z) { assert(w.at()(a) is Held); assert(w.slot(a) is Held); }
            }
            assert forall|sent: spec_fn(int) -> SlotV| #[trigger] r.honest(sent) by {
                assert forall|q: int| q >= 0 implies #[trigger] finished_whole(w, sent, q) by {
                    assert(w.slot(q) is Empty);
                }
            }
        }
        Some(r)
    }

    fn is_reliable(&self) -> (r: bool)
        ensures r == reliable(self.qos),
    {
        matches!(self.qos, Qos::ReliableUnordered | Qos::ReliableOrdered | Qos::ReliableLatestOnly)
    }

    fn is_in_order(&self) -> (r: bool)
        ensures r == in_order(self.qos),
    {
        matches!(self.qos, Qos::ReliableOrdered | Qos::ReliableLatestOnly)
    }

    /// Only the window differs, the messages stay.
    spec fn same_messages(self, old: Self) -> bool {
        &&& self.qos == old.qos
        &&& self.waiting == old.waiting
        &&& self.depth == old.depth
        &&& self.timeout == old.timeout
        &&& self.highest == old.highest
        &&& self.last == old.last
        &&& self.touched == old.touched
        &&& self.timer == old.timer
        &&& self.log == old.log
        &&& self.window.spec_window() == old.window.spec_window()
        &&& self.window.spec_base() >= old.window.spec_base()
    }

    /// Stores a fragment.
    fn put(&mut self, now: u64, seq: u64, first: bool, last: bool, payload: &[u8]) -> (r: Insert)
        requires
            old(self).wf_inside(), settled(old(self).window, old(self).qos), seq < u64::MAX,
            reliable(old(self).qos) ==> forall|i: int| 0 <= i < old(self).waiting.messages().len() ==>
                seq < (#[trigger] old(self).waiting.messages()[i]).start + old(self).window.spec_window(),
        ensures
            final(self).wf_inside(), final(self).same_messages(*old(self)),
            r is Duplicate || r is Ahead || r is Invalid ==> *final(self) == *old(self),
            r is Ahead ==> old(self).window.slot(seq as int) is Empty
                && seq >= old(self).window.spec_base() + old(self).window.spec_window(),
            r is Dropped ==> !reliable(old(self).qos) && less(final(self).window, old(self).window),
            r is Invalid ==> !old(self).window.fits(seq as int, first, last, payload@.len() as int)
                && old(self).window.slot(seq as int) is Empty && seq >= old(self).window.spec_base(),
            !(r is Complete) && !in_order(old(self).qos) ==> settled(final(self).window, final(self).qos),
            r matches Insert::Complete(a) ==> {
                &&& !in_order(old(self).qos) ==>
                    forall|x: int, y: int| #[trigger] complete(final(self).window.at(), x, y) ==> x == a
                &&& forall|q: int| q != seq ==> #[trigger] final(self).window.slot(q) == old(self).window.slot(q)
                &&& exists|z: int| seq <= z && #[trigger] complete(final(self).window.at(), a as int, z)
                &&& a <= seq
            },
            forall|sent: spec_fn(int) -> SlotV| #[trigger] old(self).honest(sent)
                && sent(seq as int) == (SlotV::Held { first, last, payload: payload@ }) ==> final(self).honest(sent),
    {
        hide(complete);
        let ghost w = self.window;
        let r = self.window.insert(now, seq, first, last, payload);
        proof {
            let n = self.window;
            w.base_is_open();
            if seq < w.spec_base() { w.below_base(seq as int); }
            assert(!(w.slot(seq as int) is Empty) ==> r is Duplicate);
            if reliable(self.qos) && r is Dropped { assert(first); }
            if r is Dropped {
                assert forall|q: int| #[trigger] n.slot(q) is Held implies n.slot(q) == w.slot(q) by {
                    n.held_is_in_window(q);
                }
                less_settled(n, w, self.qos);
            }
            assert forall|q: int| #[trigger] n.slot(q) is Finished implies w.slot(q) is Finished || r is Dropped by {
                if q != seq && !(r is Dropped) { assert(n.slot(q) == w.slot(q)); }
            }
            assert forall|i: int, q: int| 0 <= i < self.log@.len() && within(#[trigger] self.log@[i], q)
                implies #[trigger] n.slot(q) is Finished by {
                assert(w.at()(q) is Finished);
                assert(n.at()(q) is Finished);
            }
            if r is Stored || r is Complete {
                assert forall|x: int, y: int| #[trigger] complete(n.at(), x, y) && !(x <= seq <= y)
                    implies complete(w.at(), x, y) by {
                    reveal(complete);
                    assert forall|q: int| x <= q <= y implies #[trigger] w.at()(q) == n.at()(q) by {
                        assert(n.slot(q) == w.slot(q));
                    }
                }
            }
            if let Insert::Complete(a) = r {
                let z = choose|z: int| seq <= z && #[trigger] complete(n.at(), a as int, z);
                assert forall|x: int, y: int| #[trigger] complete(n.at(), x, y) && x <= seq <= y implies x == a by {
                    complete_once(n.at(), a as int, z, x, y, seq as int);
                }
            }
            assert(reliable(self.qos) ==> bounded(self.waiting.messages(), n)) by {
                assert forall|i: int, q: int| reliable(self.qos) && 0 <= i < self.waiting.messages().len()
                    && !(#[trigger] n.slot(q) is Empty) implies
                    q < (#[trigger] self.waiting.messages()[i]).start + n.spec_window() by {
                    if q != seq { assert(n.slot(q) == w.slot(q)); }
                }
            }
            assert forall|sent: spec_fn(int) -> SlotV| #[trigger] old(self).honest(sent)
                && sent(seq as int) == (SlotV::Held { first, last, payload: payload@ })
                implies self.honest(sent) by {
                assert forall|q: int| #[trigger] n.slot(q) is Held implies n.slot(q) == sent(q) by {
                    n.held_is_in_window(q);
                    if q != seq { assert(n.slot(q) == w.slot(q)); }
                }
                put_aligned(w, n, sent, seq as int, r is Dropped);
            }
        }
        r
    }

    /// Gives up everything below `to`.
    fn give_up(&mut self, to: u64)
        requires old(self).wf_inside(), settled(old(self).window, old(self).qos), !reliable(old(self).qos),
        ensures
            final(self).wf_inside(), final(self).same_messages(*old(self)), settled(final(self).window, final(self).qos),
            less(final(self).window, old(self).window),
            final(self).window.spec_base() >= to,
            forall|q: int| q >= to && #[trigger] old(self).window.slot(q) is Empty ==> final(self).window.slot(q) is Empty,
            forall|sent: spec_fn(int) -> SlotV| #[trigger] old(self).honest(sent) ==> final(self).honest(sent),
    {
        hide(complete);
        let ghost w = self.window;
        self.window.skip_to(to);
        proof {
            let n = self.window;
            assert forall|q: int| #[trigger] n.slot(q) is Held implies n.slot(q) == w.slot(q) by {
                n.held_is_in_window(q);
            }
            less_settled(n, w, self.qos);
            assert forall|i: int, q: int| 0 <= i < self.log@.len() && within(#[trigger] self.log@[i], q)
                implies #[trigger] n.slot(q) is Finished by {
                assert(w.at()(q) is Finished);
                assert(n.at()(q) is Finished);
            }
            assert forall|sent: spec_fn(int) -> SlotV| #[trigger] old(self).honest(sent) implies self.honest(sent) by {
                skip_aligned(w, n, sent);
            }
        }
    }

    /// Drops the oldest messages when more wait than the mode allows.
    fn trim(&mut self)
        requires
            old(self).window.wf(), log_ok(old(self).log@, old(self).window, old(self).qos),
            old(self).waiting.wf(),
            0 < old(self).waiting.messages().len() <= old(self).log@.len(),
            old(self).waiting.messages() == old(self).log@.skip(old(self).spec_position()),
            old(self).depth >= 1,
            reliable(old(self).qos) ==> bounded(old(self).waiting.messages(), old(self).window),
            old(self).log@.last().end - old(self).log@.last().start <= old(self).window.spec_window(),
            !lossless(old(self).qos) ==> old(self).waiting.spec_fragments() <= 2 * old(self).window.spec_window(),
        ensures
            final(self).wf_inside(), final(self).window == old(self).window, final(self).log == old(self).log,
            final(self).qos == old(self).qos, final(self).last == old(self).last, final(self).timer == old(self).timer,
            final(self).depth == old(self).depth, final(self).timeout == old(self).timeout,
            final(self).highest == old(self).highest,
            lossless(old(self).qos) ==> *final(self) == *old(self),
            final(self).spec_position() >= old(self).spec_position(),
            forall|u: int| old(self).is_taken(u) ==> #[trigger] final(self).is_taken(u),
    {
        hide(log_ok);
        match self.qos {
            Qos::ReliableUnordered | Qos::ReliableOrdered => return,
            _ => {}
        }
        proof { self.window.small(); }
        while self.waiting.len() > self.depth || self.waiting.fragments() > self.window.window() as u64
            invariant
                self.window.wf(), log_ok(self.log@, self.window, self.qos), !lossless(self.qos),
                self.waiting.wf(), 0 < self.waiting.messages().len() <= self.log@.len(),
                self.waiting.messages() == self.log@.skip(self.spec_position()),
                self.depth >= 1, reliable(self.qos) ==> bounded(self.waiting.messages(), self.window),
                self.log@.last().end - self.log@.last().start <= self.window.spec_window() <= 0xFFFF,
                self.waiting.spec_fragments() <= 2 * self.window.spec_window(),
                self.window == old(self).window, self.log == old(self).log, self.qos == old(self).qos,
                self.last == old(self).last, self.timer == old(self).timer, self.depth == old(self).depth,
                self.timeout == old(self).timeout, self.highest == old(self).highest,
                self.spec_position() >= old(self).spec_position(),
                forall|u: int| old(self).is_taken(u) ==> #[trigger] self.is_taken(u),
            decreases self.waiting.messages().len(),
        {
            let ghost before = *self;
            proof { self.waiting.one_message(); }
            self.waiting.pop();
            proof {
                let (a, b) = (before.waiting.messages(), self.waiting.messages());
                assert(b =~= self.log@.skip(self.spec_position()));
                assert(forall|i: int| 0 <= i < b.len() ==> #[trigger] b[i] == a[i + 1]);
                assert forall|u: int| old(self).is_taken(u) implies #[trigger] self.is_taken(u) by {
                    assert(before.is_taken(u));
                }
            }
        }
        proof { self.waiting.one_message(); }
    }

    /// Hands over the message that starts at `start` if it is complete, and drops what the mode does not keep.
    fn deliver(&mut self, start: u64) -> (r: bool)
        requires old(self).wf_inside(), in_order(old(self).qos) ==> start == old(self).window.spec_base(),
        ensures
            final(self).wf_inside(), final(self).follows(*old(self)), final(self).last == old(self).last,
            final(self).timer == old(self).timer, final(self).depth == old(self).depth,
            final(self).timeout == old(self).timeout, final(self).highest == old(self).highest,
            less(final(self).window, old(self).window),
            lossless(old(self).qos) ==> final(self).spec_position() == old(self).spec_position(),
            !r ==> *final(self) == *old(self) && forall|z: int| !#[trigger] complete(old(self).window.at(), start as int, z),
            r ==> !(final(self).window.slot(start as int) is Held) && final(self).window.spec_base() >= old(self).window.spec_base(),
            r && start == old(self).window.spec_base() ==> final(self).window.spec_base() > start,
            forall|sent: spec_fn(int) -> SlotV| #[trigger] old(self).honest(sent) ==> final(self).honest(sent),
    {
        hide(complete);
        let ghost w = self.window;
        let ghost log = self.log@;
        let Some(m) = self.window.take(start) else { return false; };
        let ghost middle = self.window;
        if let Qos::LatestOnly = self.qos {
            self.window.skip_to(start);
        }
        proof {
            taken(log, w, middle, self.window, self.qos, m);
            assert forall|sent: spec_fn(int) -> SlotV| #[trigger] old(self).honest(sent) implies
                holds_sent(self.window, sent) && all_sent(log.push(m), sent) && aligned(self.window, sent) by {
                is_sent(w, sent, m);
                take_aligned(w, middle, sent, m);
                assert forall|q: int| #[trigger] middle.slot(q) is Held implies middle.slot(q) == sent(q) by {
                    assert(middle.slot(q) == w.slot(q));
                }
                skip_aligned(middle, self.window, sent);
            }
        }
        let ghost waiting = self.waiting.messages();
        self.log = Ghost(log.push(m));
        let ghost message = m;
        self.waiting.push(m);
        let ghost pushed = *self;
        proof {
            let n = self.window;
            let s = message.start as int;
            assert(n.spec_window() == w.spec_window());
            assert(w.at()(message.end - 1) is Held && w.at()(s) is Held) by { reveal(complete); }
            assert(w.slot(message.end - 1) is Held && w.slot(s) is Held);
            w.held_is_in_window(message.end - 1);
            w.held_is_in_window(s);
            assert(self.waiting.messages() =~= self.log@.skip(self.spec_position()));
            assert forall|u: int| old(self).is_taken(u) implies #[trigger] self.is_taken(u) by {}
            assert(reliable(self.qos) ==> bounded(self.waiting.messages(), n)) by {
                assert forall|i: int, q: int| reliable(self.qos) && 0 <= i < self.waiting.messages().len()
                    && !(#[trigger] n.slot(q) is Empty) implies
                    q < (#[trigger] self.waiting.messages()[i]).start + n.spec_window() by {
                    if !(w.slot(q) is Empty) {
                        w.held_is_in_window(q);
                    } else {
                        assert(n.slot(q) is Finished);
                    }
                }
            }
        }
        self.trim();
        true
    }

    /// Sets the timer if there is none.
    fn arm(&mut self, now: u64)
        requires old(self).wf_inside(), settled(old(self).window, old(self).qos),
        ensures final(self).wf(), final(self).follows(*old(self)), final(self).last == old(self).last,
            final(self).log == old(self).log, final(self).waiting == old(self).waiting, final(self).window == old(self).window,
            final(self).highest == old(self).highest,
    {
        hide(log_ok);
        if self.timer.is_none() && !self.is_reliable() {
            self.timer = Some(now.saturating_add(self.timeout));
        }
    }

    /// A STREAM frame arrived.
    pub fn fragment(&mut self, now: u64, seq: u64, first: bool, last: bool, payload: &[u8]) -> (r: Result<(), Broken>)
        requires old(self).wf(),
        ensures
            final(self).wf(),
            final(self).follows(*old(self)),
            final(self).spec_last() == old(self).spec_last(),
            // Exactly once: only `next` takes from these modes.
            lossless(old(self).spec_qos()) ==> final(self).position() == old(self).position(),
            forall|sent: spec_fn(int) -> SlotV| #[trigger] old(self).honest(sent)
                && sent(seq as int) == (SlotV::Held { first, last, payload: payload@ }) ==> final(self).honest(sent),
            // P18: a correct peer is never blamed.
            forall|sent: spec_fn(int) -> SlotV| #[trigger] old(self).honest(sent) && well_cut(sent)
                && sent(seq as int) == (SlotV::Held { first, last, payload: payload@ }) && seq < u64::MAX
                && (old(self).spec_last() matches Some(l) ==> seq < l)
                && (reliable(old(self).spec_qos()) ==> old(self).allows(seq as int)) ==> r is Ok,
    {
        hide(log_ok);
        hide(complete);
        if let Some(end) = self.last {
            if seq >= end {
                return Err(Broken);
            }
        }
        if seq == u64::MAX {
            return Err(Broken);
        }
        let keep = self.is_reliable();
        if keep {
            if let Some(low) = self.waiting.lowest() {
                if seq >= low && seq - low >= self.window.window() as u64 {
                    return Err(Broken);
                }
            }
        }
        proof {
            self.window.small();
            if seq < self.window.spec_base() { self.window.below_base(seq as int); }
        }
        let mut result = self.put(now, seq, first, last, payload);
        let ghost mut tried = *old(self);
        if let Insert::Ahead = result {
            if keep {
                return Err(Broken);
            }
            self.give_up(seq - (self.window.window() as u64 - 1));
            proof { tried = *self; }
            result = self.put(now, seq, first, last, payload);
        }
        match result {
            Insert::Duplicate => return Ok(()),
            Insert::Ahead | Insert::Invalid => {
                proof {
                    assert forall|sent: spec_fn(int) -> SlotV| #[trigger] old(self).honest(sent) && well_cut(sent)
                        && sent(seq as int) == (SlotV::Held { first, last, payload: payload@ }) implies false by {
                        assert(tried.honest(sent));
                        sent_fits(tried.window, sent, seq as int);
                    }
                }
                return Err(Broken);
            }
            _ => {}
        }
        if seq >= self.highest {
            self.highest = seq + 1;
        }
        self.touched = now;
        let ghost stored = *self;
        proof {
            assert forall|sent: spec_fn(int) -> SlotV| #[trigger] old(self).honest(sent)
                && sent(seq as int) == (SlotV::Held { first, last, payload: payload@ }) implies stored.honest(sent) by {}
        }
        if self.is_in_order() {
            loop
                invariant
                    self.wf_inside(), in_order(self.qos), self.follows(*old(self)), self.last == old(self).last,
                    lossless(self.qos) ==> self.spec_position() == old(self).spec_position(),
                    forall|sent: spec_fn(int) -> SlotV| #[trigger] stored.honest(sent) ==> self.honest(sent),
                ensures
                    settled(self.window, self.qos),
                decreases u64::MAX - self.window.spec_base(),
            {
                let base = self.window.base();
                if !self.deliver(base) {
                    break;
                }
                proof { self.window.small(); }
            }
        } else if let Insert::Complete(start) = result {
            let ghost before = *self;
            let _done = self.deliver(start);
            proof {
                assert(_done);
                delivered_all(self.window, before.window, self.qos, start as int);
            }
        }
        self.arm(now);
        Ok(())
    }

    /// A FIN arrived: the stream has `last` fragments.
    pub fn fin(&mut self, now: u64, last: u64) -> (r: Result<(), Broken>)
        requires old(self).wf(),
        ensures
            final(self).wf(), final(self).follows(*old(self)), final(self).log() == old(self).log(),
            final(self).position() == old(self).position(),
            r is Ok ==> final(self).spec_last() == Some(last),
            old(self).spec_last() matches Some(l) ==> final(self).spec_last() == Some(l),
            forall|sent: spec_fn(int) -> SlotV| #[trigger] old(self).honest(sent) ==> final(self).honest(sent),
            // P18: `last` is above everything that was sent, and always the same.
            forall|sent: spec_fn(int) -> SlotV| #[trigger] old(self).honest(sent)
                && (forall|q: int| #[trigger] sent(q) is Held ==> q < last)
                && (old(self).spec_last() matches Some(l) ==> l == last) ==> r is Ok,
    {
        hide(log_ok);
        if let Some(l) = self.last {
            return if l == last { Ok(()) } else { Err(Broken) };
        }
        if last < self.highest {
            return Err(Broken);
        }
        self.last = Some(last);
        self.touched = now;
        if last > self.window.base() {
            self.arm(now);
        }
        Ok(())
    }

    /// The next message for the application.
    #[allow(clippy::should_implement_trait)]
    pub fn next(&mut self) -> (r: Option<Message>)
        requires old(self).wf(),
        ensures
            final(self).wf(), final(self).follows(*old(self)), final(self).log() == old(self).log(),
            final(self).spec_last() == old(self).spec_last(),
            r is None <==> old(self).position() == old(self).log().len(),
            r is None ==> final(self).position() == old(self).position(),
            r matches Some(m) ==> m == old(self).log()[old(self).position()]
                && final(self).position() == old(self).position() + 1,
            forall|sent: spec_fn(int) -> SlotV| #[trigger] old(self).honest(sent) ==> final(self).honest(sent),
    {
        hide(log_ok);
        let ghost a = self.waiting.messages();
        proof { self.waiting.one_message(); }
        let r = self.waiting.pop();
        proof {
            self.waiting.one_message();
            let b = self.waiting.messages();
            if r is Some {
                assert(b =~= self.log@.skip(self.spec_position()));
                assert(forall|i: int| 0 <= i < b.len() ==> #[trigger] b[i] == a[i + 1]);

            }
        }
        r
    }

    /// Everything below is finished: it was handed over, or a best-effort mode gave it up.
    pub fn base(&self) -> (r: u64)
        ensures r == self.spec_base(),
    {
        self.window.base()
    }

    /// `next` has a message.
    pub fn has_message(&self) -> (r: bool)
        requires self.wf(),
        ensures r <==> self.position() < self.log().len(),
    {
        self.waiting.len() > 0
    }

    /// The number after the highest one received.
    pub fn highest(&self) -> u64 {
        self.highest
    }

    /// The lowest number that the application did not take yet. The peer may send below this plus the window. What a
    /// newer message replaced counts as taken.
    pub fn untaken(&self) -> (r: u64)
        requires self.wf(),
        ensures self.is_taken(r as int), forall|u: int| self.is_taken(u) ==> u <= r,
    {
        let base = self.window.base();
        match self.waiting.lowest() {
            Some(low) if low < base => low,
            _ => base,
        }
    }

    /// Everything below the FIN of the peer is finished, so DONE can go out.
    pub fn finished(&self) -> (r: bool)
        ensures r <==> (self.spec_last() matches Some(l) && self.spec_base() >= l),
    {
        match self.last {
            Some(l) => self.window.base() >= l,
            None => false,
        }
    }

    /// When to call `on_timer`. Never in the reliable modes.
    pub fn deadline(&self) -> (r: Option<u64>)
        ensures r == self.spec_deadline(),
    {
        self.timer
    }

    #[doc(hidden)]
    pub closed spec fn spec_deadline(self) -> Option<u64> { self.timer }

    /// Gives up what a best-effort stream waited for too long. Calling it early does no harm.
    pub fn on_timer(&mut self, now: u64)
        requires old(self).wf(),
        ensures
            final(self).wf(), final(self).follows(*old(self)), final(self).log() == old(self).log(),
            final(self).position() == old(self).position(), final(self).spec_last() == old(self).spec_last(),
            reliable(old(self).spec_qos()) ==> *final(self) == *old(self),
            // No busy loop (P21).
            !reliable(old(self).spec_qos()) ==> (final(self).spec_deadline() matches Some(d) ==> d > now),
            forall|sent: spec_fn(int) -> SlotV| #[trigger] old(self).honest(sent) ==> final(self).honest(sent),
    {
        hide(log_ok);
        if self.is_reliable() {
            return;
        }
        loop
            invariant
                self.wf_inside(), settled(self.window, self.qos), !reliable(self.qos), self.follows(*old(self)),
                self.log == old(self).log, self.waiting == old(self).waiting, self.last == old(self).last,
                forall|sent: spec_fn(int) -> SlotV| #[trigger] old(self).honest(sent) ==> self.honest(sent),
            ensures
                self.wf(), self.timer matches Some(d) ==> d > now,
            decreases u64::MAX - self.window.spec_base(),
        {
            let (to, since) = match (self.window.front(), self.last) {
                (Some(front), _) => front,
                (None, Some(l)) if l > self.window.base() => (l, self.touched),
                _ => {
                    self.timer = None;
                    break;
                }
            };
            let due = since.saturating_add(self.timeout);
            if now < due {
                self.timer = Some(due);
                break;
            }
            self.give_up(to);
            proof { self.window.small(); }
        }
    }
}

/// After the only complete message went out, no other is left.
proof fn delivered_all(n: Reassembly, w: Reassembly, qos: Qos, start: int)
    requires
        less(n, w), !(n.slot(start) is Held), !in_order(qos),
        forall|x: int, y: int| #[trigger] complete(w.at(), x, y) ==> x == start,
    ensures settled(n, qos),
{
    assert forall|a: int, z: int| #[trigger] complete(n.at(), a, z) implies false by {
        assert(n.at()(a) is Held);
        assert forall|q: int| a <= q <= z implies #[trigger] w.at()(q) == n.at()(q) by {
            assert(n.at()(q) is Held);
            assert(n.slot(q) is Held);
        }
        assert(complete(w.at(), a, z));
    }
}

/// A fragment of a correct peer fits next to what is here.
proof fn sent_fits(w: Reassembly, sent: spec_fn(int) -> SlotV, seq: int)
    requires
        w.wf(), holds_sent(w, sent), aligned(w, sent), well_cut(sent), sent(seq) is Held,
        w.slot(seq) is Empty, seq >= w.spec_base(),
    ensures
        w.fits(seq, sent(seq)->Held_first, sent(seq)->Held_last, sent(seq)->Held_payload.len() as int),
{
    w.small();
    assert(next_fits(sent, seq - 1));
    assert(next_fits(sent, seq));
    if seq > w.spec_base() { assert(finished_whole(w, sent, seq - 1)); }
    assert(finished_whole(w, sent, seq + 1));
}

/// Storing a fragment, or giving it up with the slots behind it, cuts no message that is finished.
proof fn put_aligned(w: Reassembly, n: Reassembly, sent: spec_fn(int) -> SlotV, seq: int, dropped: bool)
    requires
        w.wf(), n.wf(), holds_sent(w, sent), aligned(w, sent), sent(seq) is Held,
        !dropped ==> n.spec_base() == w.spec_base() && n.spec_boundary() == w.spec_boundary()
            && forall|q: int| q != seq ==> #[trigger] n.slot(q) == w.slot(q),
        !dropped ==> n.slot(seq) == w.slot(seq) || w.slot(seq) is Empty && n.slot(seq) is Held,
        dropped ==> {
            &&& w.slot(seq) is Empty && seq == w.spec_base() && n.spec_base() > seq
            &&& forall|q: int| q >= n.spec_base() ==> #[trigger] n.slot(q) == w.slot(q)
            &&& n.spec_boundary() == if n.spec_base() == seq + 1 { sent(seq)->Held_last } else {
                message_ends(w.slot(n.spec_base() - 1))
            }
        },
    ensures aligned(n, sent),
{
    n.base_is_open();
    assert forall|q: int| q >= n.spec_base() implies #[trigger] finished_whole(n, sent, q) by {
        assert(finished_whole(w, sent, q));
        assert(q != seq ==> n.slot(q) == w.slot(q));
        assert(q + 1 != seq ==> n.slot(q + 1) == w.slot(q + 1));
        if q > n.spec_base() { assert(q - 1 != seq ==> n.slot(q - 1) == w.slot(q - 1)); }
        if q == n.spec_base() { assert(!(n.slot(q) is Finished)); }
    }
    if dropped {
        w.small();
        let b = n.spec_base();
        if b != seq + 1 {
            assert(finished_whole(w, sent, b - 1));
            assert(n.slot(b) == w.slot(b));
        }
    }
}

/// Moving `base` keeps it, wherever it stops.
proof fn skip_aligned(w: Reassembly, n: Reassembly, sent: spec_fn(int) -> SlotV)
    requires
        w.wf(), n.wf(), holds_sent(w, sent), aligned(w, sent), n.spec_base() >= w.spec_base(),
        n.spec_base() == w.spec_base() ==> n == w,
        n.spec_base() > w.spec_base() ==> n.spec_boundary() == message_ends(w.slot(n.spec_base() - 1)),
        forall|q: int| q >= n.spec_base() ==> #[trigger] n.slot(q) == w.slot(q),
    ensures aligned(n, sent),
{
    let b = n.spec_base();
    if b > w.spec_base() {
        n.base_is_open();
        assert forall|q: int| q >= b implies #[trigger] finished_whole(n, sent, q) by {
            assert(finished_whole(w, sent, q));
            assert(n.slot(q) == w.slot(q) && n.slot(q + 1) == w.slot(q + 1));
            if q > b { assert(n.slot(q - 1) == w.slot(q - 1)); }
        }
        assert(finished_whole(w, sent, b - 1));
        assert(n.slot(b) == w.slot(b));
    }
}

/// Taking a whole message finishes a whole message.
proof fn take_aligned(w: Reassembly, n: Reassembly, sent: spec_fn(int) -> SlotV, m: Message)
    requires
        w.wf(), n.wf(), aligned(w, sent), complete(sent, m.start as int, m.end - 1), m.start < m.end,
        n.spec_base() >= w.spec_base(),
        n.spec_boundary() == (w.spec_boundary() || n.spec_base() > w.spec_base()),
        forall|q: int| #[trigger] n.slot(q) == if m.start <= q < m.end { SlotV::Finished } else { w.slot(q) },
    ensures aligned(n, sent),
{
    n.base_is_open();
    w.small();
    assert forall|q: int| q >= w.spec_base() implies #[trigger] finished_whole(n, sent, q) by {
        assert(finished_whole(w, sent, q));
        if m.start <= q < m.end { assert(sent(q) is Held); }
    }
    let b = n.spec_base();
    if b > w.spec_base() {
        n.below_base(b - 1);
        assert(finished_whole(n, sent, b - 1));
    }
}

/// The new window holds nothing that the old one did not hold.
spec fn less(n: Reassembly, w: Reassembly) -> bool {
    forall|q: int| #[trigger] n.slot(q) is Held ==> n.slot(q) == w.slot(q)
}

proof fn less_settled(n: Reassembly, w: Reassembly, qos: Qos)
    requires less(n, w), settled(w, qos), !in_order(qos),
    ensures settled(n, qos),
{
    assert forall|a: int, z: int| #[trigger] complete(n.at(), a, z) implies complete(w.at(), a, z) by {
        assert forall|q: int| a <= q <= z implies #[trigger] w.at()(q) == n.at()(q) by {
            assert(n.at()(q) is Held);
            assert(n.slot(q) is Held);
        }
    }
}

/// A fragment is in one complete message only.
proof fn complete_once(at: spec_fn(int) -> SlotV, a: int, z: int, x: int, y: int, q: int)
    requires complete(at, a, z), complete(at, x, y), a <= q <= z, x <= q <= y,
    ensures a == x, z == y,
{
    assert(at(a) is Held && at(x) is Held);
    assert(at(z) is Held && at(y) is Held);
}

proof fn gapless_rises(log: Seq<Message>)
    requires gapless(log), forall|i: int| 0 <= i < log.len() ==> (#[trigger] log[i]).start < log[i].end,
    ensures rising(log),
{
    assert forall|i: int, j: int| 0 <= i < j < log.len() implies
        (#[trigger] log[i]).end <= (#[trigger] log[j]).start by { gapless_pair(log, i, j); }
}

proof fn gapless_pair(log: Seq<Message>, i: int, j: int)
    requires gapless(log), forall|i: int| 0 <= i < log.len() ==> (#[trigger] log[i]).start < log[i].end, 0 <= i < j < log.len(),
    ensures log[i].end <= log[j].start,
    decreases j - i,
{
    assert(log[j].start == log[j - 1].end);
    if i < j - 1 { gapless_pair(log, i, j - 1); }
}

/// What came out of the window is exactly what the peer sent.
proof fn is_sent(w: Reassembly, sent: spec_fn(int) -> SlotV, m: Message)
    requires
        holds_sent(w, sent), complete(w.at(), m.start as int, m.end - 1),
        m.payload@ == join(w.at(), m.start as int, m.end as int),
    ensures
        complete(sent, m.start as int, m.end - 1), m.payload@ == join(sent, m.start as int, m.end as int),
{
    assert forall|q: int| m.start <= q < m.end implies #[trigger] w.at()(q) == sent(q) && sent(q) is Held by {
        assert(w.at()(q) is Held);
        assert(w.slot(q) is Held);
    }
    assert(complete(sent, m.start as int, m.end - 1)) by {
        assert forall|q: int| m.start <= q <= m.end - 1 implies {
            &&& #[trigger] sent(q) is Held
            &&& sent(q)->Held_first == (q == m.start)
            &&& sent(q)->Held_last == (q == m.end - 1)
        } by { assert(w.at()(q) == sent(q)); }
    }
    join_same(w.at(), sent, m.start as int, m.end as int);
}

/// The log and the window still agree after a message went from the window to the log.
proof fn taken(log: Seq<Message>, w: Reassembly, middle: Reassembly, n: Reassembly, qos: Qos, m: Message)
    requires
        log_ok(log, w, qos), m.start < m.end, complete(w.at(), m.start as int, m.end - 1),
        in_order(qos) ==> m.start == w.spec_base(),
        middle.wf(), n.wf(), middle.spec_window() == w.spec_window(), n.spec_window() == w.spec_window(),
        middle.spec_base() >= w.spec_base(), n.spec_base() >= middle.spec_base(),
        middle.spec_boundary() == (w.spec_boundary() || middle.spec_base() > w.spec_base()),
        forall|q: int| #[trigger] middle.slot(q) == if m.start <= q < m.end { SlotV::Finished } else { w.slot(q) },
        !(qos is LatestOnly) ==> n == middle,
        qos is LatestOnly ==> n.spec_base() >= m.start,
        forall|q: int| q >= n.spec_base() ==> #[trigger] n.slot(q) == middle.slot(q),
    ensures
        log_ok(log.push(m), n, qos), less(n, w), !(n.slot(m.start as int) is Held),
        m.start == w.spec_base() ==> n.spec_base() > m.start,
        w.spec_base() <= m.start,
{
    let new = log.push(m);
    let s = m.start as int;
    assert(w.at()(s) is Held);
    assert(w.slot(s) is Held);
    w.held_is_in_window(s);
    middle.base_is_open();
    n.base_is_open();
    assert forall|q: int| s <= q < m.end implies #[trigger] w.slot(q) is Held by { assert(w.at()(q) is Held); }
    assert forall|q: int| #[trigger] middle.slot(q) is Finished implies n.slot(q) is Finished by {
        if q < n.spec_base() { n.below_base(q); } else { assert(n.slot(q) == middle.slot(q)); }
    }
    assert forall|q: int| #[trigger] n.slot(q) is Held implies n.slot(q) == w.slot(q) by {
        n.held_is_in_window(q);
        assert(n.slot(q) == middle.slot(q));
    }
    if n.spec_base() >= s && n.spec_base() < m.end {
        assert(middle.slot(n.spec_base()) is Finished);
        assert(false);
    }
    assert forall|i: int, q: int| 0 <= i < new.len() && within(#[trigger] new[i], q)
        implies #[trigger] n.slot(q) is Finished by {
        if i < log.len() { assert(within(log[i], q)); assert(w.slot(q) is Finished); }
        assert(middle.slot(q) is Finished);
    }
    assert forall|i: int, j: int| 0 <= i < j < new.len() implies
        (#[trigger] new[i]).end <= (#[trigger] new[j]).start || new[j].end <= new[i].start by {
        if j == log.len() {
            let l = log[i];
            if within(l, s) { assert(w.slot(s) is Finished); }
            if s <= l.start < m.end { assert(within(l, l.start as int)); assert(w.slot(l.start as int) is Finished); }
        }
    }
    if reliable(qos) {
        assert forall|q: int| 0 <= q && #[trigger] n.slot(q) is Finished implies logged(new, q) by {
            assert(middle.slot(q) is Finished);
            if s <= q < m.end {
                assert(within(new[log.len() as int], q));
            } else {
                assert(w.slot(q) is Finished);
                let i = choose|i: int| 0 <= i < log.len() && within(#[trigger] log[i], q);
                assert(within(new[i], q));
            }
        }
    }
    if in_order(qos) {
        assert(gapless(new)) by {
            assert forall|i: int| 0 <= i < new.len() implies
                (#[trigger] new[i]).start == if i == 0 { 0 } else { new[i - 1].end } by {
                if i < log.len() { assert(log[i].start == if i == 0 { 0 } else { log[i - 1].end }); }
            }
        }
        if n.spec_base() > m.end {
            let q = m.end as int;
            n.below_base(q);
            assert(middle.slot(q) == w.slot(q));
            assert(w.slot(q) is Finished);
            assert(false);
        }
        assert forall|q: int| q >= n.spec_base() implies !(#[trigger] n.slot(q) is Finished) by {
            assert(middle.slot(q) == w.slot(q));
        }
    }
}

} // verus!

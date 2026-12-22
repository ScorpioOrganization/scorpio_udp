//! Proof only: the sending side of one stream and the receiving side of the other computer together. Nothing here
//! knows more than their contracts and that the network delivers only STREAM frames that the sender made.

use crate::fragment::count_spec;
use crate::reassembly::*;
use crate::receive::*;
use crate::send::{continues, fragment_of, log_matches, sent_part, Send};
use crate::wire::Qos;
use vstd::prelude::*;

verus! {

/// Everything that `r` got came from `s`. The two mode values are the same.
spec fn connected(s: Send, r: Receive) -> bool {
    s.wf() && r.wf() && r.honest(s.stream()) && s.spec_payload() > 0 && s.spec_qos() == r.spec_qos()
}

/// A frame that was sent at any time in the past arrives.
fn arrives(Ghost(s): Ghost<Send>, r: &mut Receive, now: u64, seq: u64, first: bool, last: bool, payload: &[u8])
    requires
        connected(s, *old(r)), s.stream()(seq as int) == (SlotV::Held { first, last, payload: payload@ }),
    ensures connected(s, *final(r)),
{
    let ghost before = *r;
    let _ = r.fragment(now, seq, first, last, payload);
    proof { r.keeps_mode(before); }
}

/// Whatever the sender does later, what the receiver has stays right.
proof fn sender_goes_on(s: Send, later: Send, r: Receive)
    requires connected(s, r), later.wf(), later.follows(s), later.spec_payload() == s.spec_payload(), later.spec_qos() == s.spec_qos(),
    ensures connected(later, r),
{
    s.promises();
    later.keeps_stream(s);
    r.honest_for(s.stream(), later.stream());
}

/// P4: each message that comes out is one message that was sent, byte for byte, found under the same number.
proof fn each_message_was_sent(s: Send, r: Receive, i: int) -> (j: int)
    requires connected(s, r), 0 <= i < r.log().len(),
    ensures
        0 <= j < s.log().len(), r.log()[i].start == s.log()[j].0, r.log()[i].payload@ == s.log()[j].1,
        r.log()[i].end == s.log()[j].0 + count_spec(s.log()[j].1.len() as int, s.spec_payload()),
{
    s.promises();
    r.log_is_sent(s.stream(), i);
    let m = r.log()[i];
    assert(s.stream()(m.start as int) is Held);
    let j = message_at(s.log(), s.stream(), s.spec_payload(), s.spec_next(), m.start as int);
    one_message(s.log(), s.stream(), s.spec_payload(), s.spec_next(), j, m);
    j
}

/// P6: RELIABLE_ORDERED hands over the messages that were sent, in this order, from the first one on, without a gap.
proof fn ordered_is_a_prefix(s: Send, r: Receive, n: int)
    requires
        connected(s, r), r.spec_qos() is ReliableOrdered || r.spec_qos() is ReliableLatestOnly, 0 <= n <= r.log().len(),
    ensures
        n <= s.log().len(),
        forall|i: int| 0 <= i < n ==> (#[trigger] r.log()[i]).payload@ == s.log()[i].1 && r.log()[i].start == s.log()[i].0,
    decreases n,
{
    if n > 0 {
        ordered_is_a_prefix(s, r, n - 1);
        let i = n - 1;
        r.promises();
        s.promises();
        let j = each_message_was_sent(s, r, i);
        if i > 0 {
            let k = each_message_was_sent(s, r, i - 1);
            starts_rise(s.log(), s.stream(), s.spec_payload(), s.spec_next());
            assert(r.log()[i].start == r.log()[i - 1].end);
            assert(k == i - 1) by {
                if k < i - 1 { assert(s.log()[k].0 < s.log()[i - 1].0); }
                if k > i - 1 { assert(s.log()[i - 1].0 < s.log()[k].0); }
            }
            if i < s.log().len() {
                assert(continues(s.log(), s.spec_payload(), i));
                assert(s.log()[i].0 == r.log()[i].start);
            }
            if j < i { assert(s.log()[j].0 <= s.log()[i - 1].0); }
            if j > i { assert(s.log()[i].0 < s.log()[j].0); }
        } else {
            assert(continues(s.log(), s.spec_payload(), 0));
            starts_rise(s.log(), s.stream(), s.spec_payload(), s.spec_next());
            if j > 0 { assert(s.log()[0].0 < s.log()[j].0); }
        }
    }
}

/// The receiver got a FIN with the number that the closed sender gave, and is finished, so that it can send DONE.
spec fn finished(s: Send, r: Receive) -> bool {
    &&& connected(s, r) && reliable(r.spec_qos())
    &&& r.spec_last() matches Some(l) && r.spec_base() >= l && s.spec_final() == Some(l as int)
}

/// Then nothing waits at the sender any more, not even without a number.
proof fn finished_means_all_started(s: Send, r: Receive)
    requires finished(s, r),
    ensures s.is_empty(), s.spec_final() == Some(s.spec_next()),
{
    r.promises();
    s.promises();
    s.final_is_all();
    s.next_is_natural();
    let q = s.spec_next();
    if s.spec_final()->0 > q {
        assert(logged(r.log(), q));
        let i = choose|i: int| 0 <= i < r.log().len() && within(#[trigger] r.log()[i], q);
        r.log_is_sent(s.stream(), i);
        assert(s.stream()(q) is Held);
    }
}

/// The receiving half of P13 for the messages that got a number: all of them are in the log of the receiver.
proof fn finished_means_all(s: Send, r: Receive, j: int) -> (i: int)
    requires finished(s, r), 0 <= j < s.log().len(),
    ensures 0 <= i < r.log().len(), r.log()[i].payload@ == s.log()[j].1, r.log()[i].start == s.log()[j].0,
{
    finished_means_all_started(s, r);
    r.promises();
    s.promises();
    starts_rise(s.log(), s.stream(), s.spec_payload(), s.spec_next());
    let q = s.log()[j].0;
    ends_below(s.log(), s.stream(), s.spec_payload(), s.spec_next(), j);
    assert(logged(r.log(), q));
    let i = choose|i: int| 0 <= i < r.log().len() && within(#[trigger] r.log()[i], q);
    let k = each_message_was_sent(s, r, i);
    if k < j { ends_before(s.log(), s.stream(), s.spec_payload(), s.spec_next(), k, j); }
    if k > j { assert(s.log()[j].0 < s.log()[k].0); }
    i
}

/// The same for what the application gave to `send`: in the modes that lose nothing every accepted message is there.
proof fn finished_means_all_accepted(s: Send, r: Receive, j: int) -> (i: int)
    requires finished(s, r), lossless(s.spec_qos()), 0 <= j < s.accepted().len(),
    ensures 0 <= i < r.log().len(), r.log()[i].payload@ == s.accepted()[j],
{
    finished_means_all_started(s, r);
    s.promises();
    assert(s.accepted() == sent_part(s.log()));
    finished_means_all(s, r, j)
}

/// In RELIABLE_LATEST_ONLY the newest message is there.
proof fn finished_means_the_newest(s: Send, r: Receive) -> (i: int)
    requires finished(s, r), s.accepted().len() > 0,
    ensures 0 <= i < r.log().len(), r.log()[i].payload@ == s.accepted().last(),
{
    finished_means_all_started(s, r);
    s.promises();
    finished_means_all(s, r, s.log().len() - 1)
}

// About the log of a sender.

proof fn count_at_least_one(len: int, payload: int)
    requires payload > 0, len >= 0,
    ensures count_spec(len, payload) >= 1,
{
    if len > 0 { assert((len - 1) / payload >= 0) by (nonlinear_arith) requires len > 0, payload > 0; }
}

proof fn ends_before(log: Seq<(int, Seq<u8>)>, stream: spec_fn(int) -> SlotV, payload: int, next: int, i: int, j: int)
    requires log_matches(log, stream, payload, next), payload > 0, 0 <= i < j < log.len(),
    ensures log[i].0 + count_spec(log[i].1.len() as int, payload) <= log[j].0,
    decreases j - i,
{
    hide(count_spec);
    assert(continues(log, payload, j));
    count_at_least_one(log[j - 1].1.len() as int, payload);
    if i < j - 1 { ends_before(log, stream, payload, next, i, j - 1); }
}

proof fn starts_rise(log: Seq<(int, Seq<u8>)>, stream: spec_fn(int) -> SlotV, payload: int, next: int)
    requires log_matches(log, stream, payload, next), payload > 0,
    ensures forall|i: int, j: int| 0 <= i < j < log.len() ==> (#[trigger] log[i]).0 < (#[trigger] log[j]).0,
{
    assert forall|i: int, j: int| 0 <= i < j < log.len() implies (#[trigger] log[i]).0 < (#[trigger] log[j]).0 by {
        count_at_least_one(log[i].1.len() as int, payload);
        ends_before(log, stream, payload, next, i, j);
    }
}

proof fn ends_below(log: Seq<(int, Seq<u8>)>, stream: spec_fn(int) -> SlotV, payload: int, next: int, i: int)
    requires log_matches(log, stream, payload, next), payload > 0, 0 <= i < log.len(),
    ensures 0 <= log[i].0 < log[i].0 + count_spec(log[i].1.len() as int, payload) <= next,
{
    count_at_least_one(log[i].1.len() as int, payload);
    if i < log.len() - 1 {
        ends_before(log, stream, payload, next, i, log.len() - 1);
        count_at_least_one(log.last().1.len() as int, payload);
    }
    if i > 0 {
        ends_before(log, stream, payload, next, 0, i);
        count_at_least_one(log[0].1.len() as int, payload);
    }
    assert(continues(log, payload, 0));
}

/// The message that number `q` belongs to.
proof fn message_at(log: Seq<(int, Seq<u8>)>, stream: spec_fn(int) -> SlotV, payload: int, next: int, q: int) -> (j: int)
    requires log_matches(log, stream, payload, next), payload > 0, stream(q) is Held,
    ensures 0 <= j < log.len(), log[j].0 <= q < log[j].0 + count_spec(log[j].1.len() as int, payload),
{
    assert(0 <= q < next);
    search(log, stream, payload, next, q, log.len() - 1)
}

proof fn search(log: Seq<(int, Seq<u8>)>, stream: spec_fn(int) -> SlotV, payload: int, next: int, q: int, k: int) -> (j: int)
    requires
        log_matches(log, stream, payload, next), payload > 0, 0 <= k < log.len(), 0 <= q,
        q < log[k].0 + count_spec(log[k].1.len() as int, payload),
    ensures 0 <= j < log.len(), log[j].0 <= q < log[j].0 + count_spec(log[j].1.len() as int, payload),
    decreases k,
{
    hide(count_spec);
    if log[k].0 <= q {
        k
    } else {
        assert(k > 0) by { assert(continues(log, payload, 0)); }
        assert(continues(log, payload, k));
        search(log, stream, payload, next, q, k - 1)
    }
}

/// A complete message in the stream that starts inside message `j` is message `j`.
proof fn one_message(log: Seq<(int, Seq<u8>)>, stream: spec_fn(int) -> SlotV, payload: int, next: int, j: int, m: Message)
    requires
        log_matches(log, stream, payload, next), payload > 0, 0 <= j < log.len(),
        log[j].0 <= m.start < log[j].0 + count_spec(log[j].1.len() as int, payload),
        complete(stream, m.start as int, m.end - 1), m.payload@ == join(stream, m.start as int, m.end as int),
    ensures
        m.start == log[j].0, m.payload@ == log[j].1, m.end == log[j].0 + count_spec(log[j].1.len() as int, payload),
{
    hide(count_spec);
    let (x, data) = log[j];
    let count = count_spec(data.len() as int, payload);
    assert forall|k: int| 0 <= k < count implies #[trigger] stream(x + k) == fragment_of(data, payload, k) by {}
    assert(complete(stream, x, x + count - 1)) by {
        assert forall|q: int| x <= q <= x + count - 1 implies {
            &&& #[trigger] stream(q) is Held
            &&& stream(q)->Held_first == (q == x)
            &&& stream(q)->Held_last == (q == x + count - 1)
        } by { assert(stream(x + (q - x)) == fragment_of(data, payload, q - x)); }
    }
    complete_is_one_message(stream, stream, m.start as int, m.end - 1, x, x + count - 1);
    fragments_join_to_message(stream, x, data, payload);
}

} // verus!

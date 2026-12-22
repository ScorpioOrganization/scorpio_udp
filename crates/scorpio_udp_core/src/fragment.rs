//! Cutting a message into fragments (spec section 6.2, property P8).

use vstd::prelude::*;

verus! {

/// One fragment of a message: the bytes `start..end` of it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fragment {
    /// First byte.
    pub start: usize,
    /// One past the last byte.
    pub end: usize,
    /// It is the first fragment of its message.
    pub first: bool,
    /// It is the last fragment of its message.
    pub last: bool,
}

/// How a message is cut. Each fragment can be computed on its own, so a resend needs no stored list.
#[derive(Clone, Copy, Debug)]
pub struct Fragmentation {
    len: usize,
    payload: usize,
    count: usize,
}

/// `max(1, ceil(len / payload))`
pub open spec fn count_spec(len: int, payload: int) -> int {
    if len == 0 { 1 } else { (len - 1) / payload + 1 }
}

impl Fragmentation {
    #[verifier::type_invariant]
    spec fn inv(self) -> bool {
        self.payload > 0 && self.count == count_spec(self.len as int, self.payload as int)
    }

    /// Length of the message.
    pub closed spec fn spec_len(self) -> int { self.len as int }

    /// The most bytes one fragment carries.
    pub closed spec fn spec_payload(self) -> int { self.payload as int }

    /// Cuts a message of `len` bytes into fragments of at most `payload` bytes. `None` if `payload` is 0.
    ///
    /// The largest useful `payload` is [`crate::wire::max_payload`]. A smaller one leaves room for other frames.
    pub fn new(len: usize, payload: usize) -> (r: Option<Self>)
        ensures
            r is None <==> payload == 0,
            r matches Some(f) ==> f.spec_len() == len && f.spec_payload() == payload,
    {
        if payload == 0 {
            return None;
        }
        let count = if len == 0 { 1 } else {
            assert((len - 1) / payload as int <= len - 1) by (nonlinear_arith) requires len >= 1, payload > 0;
            (len - 1) / payload + 1
        };
        Some(Fragmentation { len, payload, count })
    }

    /// The number of fragments, at least 1.
    #[allow(clippy::len_without_is_empty)]
    pub fn count(&self) -> (r: usize)
        ensures r == count_spec(self.spec_len(), self.spec_payload()), r >= 1,
    {
        proof {
            use_type_invariant(self);
            if self.len > 0 {
                assert((self.len - 1) / self.payload as int >= 0) by (nonlinear_arith)
                    requires self.len > 0, self.payload > 0;
            }
        }
        self.count
    }

    /// Fragment number `index`, or `None` behind the last one.
    pub fn get(&self, index: usize) -> (r: Option<Fragment>)
        ensures
            r is Some <==> index < count_spec(self.spec_len(), self.spec_payload()),
            r matches Some(f) ==> {
                &&& f.start == index * self.spec_payload()
                &&& f.end == if f.last { self.spec_len() } else { (index + 1) * self.spec_payload() }
                &&& f.start <= f.end <= self.spec_len()
                &&& f.end - f.start <= self.spec_payload()
                &&& f.start == f.end ==> self.spec_len() == 0
                &&& f.first == (index == 0)
                &&& f.last == (index + 1 == count_spec(self.spec_len(), self.spec_payload()))
            },
    {
        proof { use_type_invariant(self); }
        if index >= self.count {
            return None;
        }
        proof {
            let (l, p, i) = (self.len as int, self.payload as int, index as int);
            assert((i + 1) * p == i * p + p) by (nonlinear_arith);
            if l == 0 {
                assert(i * p == 0) by (nonlinear_arith) requires i == 0;
            } else {
                let c = (l - 1) / p;
                assert(c * p <= l - 1 < c * p + p) by (nonlinear_arith) requires p > 0, c == (l - 1) / p;
                assert(i * p <= c * p) by (nonlinear_arith) requires 0 <= i <= c, p > 0;
                if i < c {
                    assert((i + 1) * p <= c * p) by (nonlinear_arith) requires i + 1 <= c, p > 0;
                } else {
                    assert(i == c);
                }
            }
            assert(i * p >= 0) by (nonlinear_arith) requires i >= 0, p > 0;
        }
        let start = index * self.payload;
        let last = index + 1 == self.count;
        let end = if last { self.len } else { start + self.payload };
        Some(Fragment { start, end, first: index == 0, last })
    }
}

} // verus!

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::max_payload;
    use alloc::vec::Vec;

    fn all(len: usize, datagram: usize) -> Vec<(usize, usize, bool, bool)> {
        let f = Fragmentation::new(len, max_payload(datagram)).unwrap();
        let v: Vec<_> = (0..).map_while(|i| f.get(i)).map(|x| (x.start, x.end, x.first, x.last)).collect();
        assert_eq!(v.len(), f.count(), "{len} bytes in {datagram}");
        v
    }

    #[test]
    fn no_room_for_payload() {
        assert!(Fragmentation::new(1, max_payload(17)).is_none());
        assert!(Fragmentation::new(1, max_payload(0)).is_none());
        assert_eq!(all(2, 18), [(0, 1, true, false), (1, 2, false, true)]);
    }

    #[test]
    fn empty_message_is_one_empty_fragment() {
        assert_eq!(all(0, 1200), [(0, 0, true, true)]);
    }

    #[test]
    fn full_fragment_does_not_start_another_one() {
        assert_eq!(all(1183, 1200), [(0, 1183, true, true)]);
        assert_eq!(all(2 * 1183, 1200), [(0, 1183, true, false), (1183, 2366, false, true)]);
        assert_eq!(all(98, 114), [(0, 97, true, false), (97, 98, false, true)]);
    }

    /// Finding F2: the C++ version announced one packet too many for 505 + 503 * k bytes.
    #[test]
    fn every_byte_once_and_count_right() {
        for datagram in [18, 64, 114, 512, 1200, 1472] {
            for len in (0..3000).chain([100_000]) {
                let v = all(len, datagram);
                assert!(v.windows(2).all(|w| w[0].1 == w[1].0 && !w[0].3 && !w[1].2));
                assert_eq!((v[0].0, v[0].2), (0, true));
                assert_eq!((v[v.len() - 1].1, v[v.len() - 1].3), (len, true));
            }
        }
    }

    #[test]
    fn huge_length_does_not_overflow() {
        let f = Fragmentation::new(usize::MAX, 1).unwrap();
        assert_eq!(f.count(), usize::MAX);
        assert_eq!(f.get(usize::MAX - 1).unwrap().end, usize::MAX);
        assert!(f.get(usize::MAX).is_none());
    }
}

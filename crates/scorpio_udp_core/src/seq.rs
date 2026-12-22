//! Numbers that are 64 bit inside and 32 bit on the wire (spec section 4, property P3).

use vstd::prelude::*;

verus! {

/// `v` is a number with the low half `wire` in the range `expected - 2^31 <= v < expected + 2^31`.
pub open spec fn nearest(expected: int, wire: int, v: int) -> bool {
    expected - 0x8000_0000 <= v < expected + 0x8000_0000 && v % 0x1_0000_0000 == wire
}

/// The part of a number that goes on the wire.
pub fn to_wire(value: u64) -> (r: u32)
    ensures r == value % 0x1_0000_0000,
{
    (value % 0x1_0000_0000) as u32
}

/// Restores the 64 bit number nearest to `expected` whose low 32 bits are `wire`.
///
/// `None` means that this number would be below 0 or above `u64::MAX`, which only a broken peer can cause.
pub fn restore(expected: u64, wire: u32) -> (r: Option<u64>)
    ensures
        r matches Some(v) ==> nearest(expected as int, wire as int, v as int),
        r is None ==> forall|v: int| nearest(expected as int, wire as int, v) ==> v < 0 || v > u64::MAX,
{
    let ahead = wire.wrapping_sub(to_wire(expected));
    if ahead < 0x8000_0000 {
        expected.checked_add(ahead as u64)
    } else {
        expected.checked_sub(0x1_0000_0000 - ahead as u64)
    }
}

/// P3: whatever number the peer meant, it comes back unchanged if it is inside the range.
pub proof fn restore_is_unique(expected: int, sent: int, restored: int)
    requires
        nearest(expected, sent % 0x1_0000_0000, sent),
        nearest(expected, sent % 0x1_0000_0000, restored),
    ensures sent == restored,
{
}

/// The 8 bit counter that tells two lives of the same stream number apart.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Epoch(pub u8);

impl Epoch {
    /// The epoch of the next OPEN, 255 is followed by 0.
    pub fn next(self) -> (r: Self)
        ensures r.0 == (self.0 + 1) % 256,
    {
        Epoch(self.0.wrapping_add(1))
    }
}

} // verus!

#[cfg(test)]
mod tests {
    use super::*;

    const WRAP: u64 = 1 << 32;
    const HALF: u64 = 1 << 31;

    #[test]
    fn wire_value_is_the_low_half() {
        assert_eq!(to_wire(0x0123_4567_89AB_CDEF), 0x89AB_CDEF);
    }

    #[test]
    fn restores_across_the_wrap_in_both_directions() {
        assert_eq!(restore(WRAP - 1, 5), Some(WRAP + 5));
        assert_eq!(restore(WRAP + 5, u32::MAX), Some(WRAP - 1));
        assert_eq!(restore(7 * WRAP, 0), Some(7 * WRAP));
    }

    #[test]
    fn half_range_edge_goes_to_the_lower_value() {
        assert_eq!(restore(WRAP, to_wire(HALF)), Some(HALF));
        assert_eq!(restore(WRAP, to_wire(HALF) - 1), Some(WRAP + HALF - 1));
    }

    #[test]
    fn value_below_zero_is_an_error() {
        assert_eq!(restore(0, u32::MAX), None);
        assert_eq!(restore(10, 11 + (1 << 31)), None);
        assert_eq!(restore(10, 0), Some(0));
    }

    #[test]
    fn epoch_wraps() {
        assert_eq!(Epoch(0).next(), Epoch(1));
        assert_eq!(Epoch(255).next(), Epoch(0));
    }
}

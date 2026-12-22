//! Consistent Overhead Byte Stuffing: bytes without a zero that stand for any bytes, so that a zero can mark the end of
//! a frame on a link that carries only a stream of bytes.
//!
//! The content is cut into blocks. Each starts with its length, this byte included, and stands for its bytes and the
//! zero after them. A block of 255 bytes is full and has no zero after it, and neither has the last one.

use alloc::vec::Vec;
use vstd::prelude::*;

verus! {

/// The length byte of a full block.
const FULL: u8 = 0xFF;

/// The most bytes that [`stuff`] makes of `size` bytes.
#[doc(hidden)]
pub open spec fn most(size: int) -> int { if size <= 0 { 1 } else { size + (size + 253) / 254 } }

/// The content of a frame without its end, `None` if this is no frame.
#[doc(hidden)]
pub open spec fn content_of(frame: Seq<u8>) -> Option<Seq<u8>>
    decreases frame.len(),
{
    if frame.len() == 0 {
        Some(Seq::empty())
    } else if frame[0] == 0 || frame[0] > frame.len() {
        None
    } else {
        let n = frame[0] as int;
        match content_of(frame.subrange(n, frame.len() as int)) {
            Some(rest) => Some(frame.subrange(1, n) + zero_after(n, frame.len() > n) + rest),
            None => None,
        }
    }
}

/// What a block of `n` bytes stands for besides its own bytes.
#[doc(hidden)]
pub open spec fn zero_after(n: int, more: bool) -> Seq<u8> { if n != 0xFF && more { seq![0u8] } else { Seq::empty() } }

/// These bytes are whole blocks that stand for `content`, if another block follows.
spec fn stands_for(blocks: Seq<u8>, content: Seq<u8>) -> bool {
    forall|last: Seq<u8>| last.len() > 0 && content_of(last) is Some ==>
        content_of(#[trigger] (blocks + last)) == Some(content + content_of(last)->0)
}

/// `block` is one block.
spec fn is_block(block: Seq<u8>) -> bool { block.len() > 0 && block[0] == block.len() }

proof fn one_block(block: Seq<u8>)
    requires is_block(block),
    ensures content_of(block) == Some(block.subrange(1, block.len() as int)),
{
    let n = block.len() as int;
    assert(block.subrange(n, n) =~= Seq::<u8>::empty());
    assert(content_of(block.subrange(n, n)) == Some(Seq::<u8>::empty()));
    assert(block.subrange(1, n) + zero_after(n, false) + Seq::<u8>::empty() =~= block.subrange(1, n));
}

/// A block at the front of a frame.
proof fn block_first(block: Seq<u8>, last: Seq<u8>)
    requires is_block(block), last.len() > 0, content_of(last) is Some,
    ensures content_of(block + last) == Some(
        block.subrange(1, block.len() as int) + zero_after(block.len() as int, true) + content_of(last)->0),
{
    let n = block.len() as int;
    let both = block + last;
    assert(both[0] == block[0]);
    assert(both.subrange(n, both.len() as int) =~= last);
    assert(both.subrange(1, n) =~= block.subrange(1, n));
}

/// Another block goes behind the others.
proof fn one_more(blocks: Seq<u8>, content: Seq<u8>, block: Seq<u8>)
    requires stands_for(blocks, content), is_block(block),
    ensures
        stands_for(blocks + block, content + block.subrange(1, block.len() as int) + zero_after(block.len() as int, true)),
{
    hide(content_of);
    let own = block.subrange(1, block.len() as int) + zero_after(block.len() as int, true);
    let sum = content + block.subrange(1, block.len() as int) + zero_after(block.len() as int, true);
    assert forall|last: Seq<u8>| last.len() > 0 && content_of(last) is Some implies
        content_of(#[trigger] (blocks + block + last)) == Some(sum + content_of(last)->0) by {
        block_first(block, last);
        let both = block + last;
        assert(content_of(both) is Some);
        assert(blocks + block + last =~= blocks + both);
        assert(sum + content_of(last)->0 =~= content + (own + content_of(last)->0));
    }
}

/// A frame that is being written behind `before`.
#[allow(dead_code)]
struct Open {
    /// Where the last block starts. Its length is not written yet.
    start: usize,
    length: u8,
    /// The blocks that are complete, what they stand for, and how many are full.
    blocks: Ghost<Seq<u8>>,
    done: Ghost<Seq<u8>>,
    full: Ghost<int>,
}

impl Open {
    /// `out` has all of `taken`.
    spec fn wf(self, out: Seq<u8>, before: Seq<u8>, taken: Seq<u8>) -> bool {
        let (blocks, done, full) = (self.blocks@, self.done@, self.full@);
        &&& self.start == before.len() + blocks.len()
        &&& self.start < out.len() && self.length == out.len() - self.start
        &&& out.subrange(0, self.start as int) == before + blocks
        &&& stands_for(blocks, done)
        &&& taken == done + self.last(out)
        &&& forall|k: int| 0 <= k < blocks.len() ==> #[trigger] blocks[k] != 0
        &&& forall|k: int| self.start < k < out.len() ==> #[trigger] out[k] != 0
        &&& full >= 0 && blocks.len() == done.len() + full
        &&& full * 254 + self.length - 1 <= taken.len()
    }

    /// The content of the last block.
    spec fn last(self, out: Seq<u8>) -> Seq<u8> { out.subrange(self.start + 1, out.len() as int) }

    /// Completes the block and starts another one. If it was not full, that takes a zero.
    fn next_block(&mut self, out: &mut Vec<u8>, Ghost(before): Ghost<Seq<u8>>, Ghost(taken): Ghost<Seq<u8>>)
        requires old(self).wf(old(out)@, before, taken),
        ensures
            final(self).wf(final(out)@, before, taken + zero_after(old(self).length as int, true)),
            final(self).length == 1,
            final(self).full@ == old(self).full@ + if old(self).length == FULL { 1int } else { 0 },
    {
        hide(content_of);
        hide(stands_for);
        let ghost open = out@;
        out.set(self.start, self.length);
        proof {
            let n = self.length as int;
            let block = out@.subrange(self.start as int, out@.len() as int);
            assert(block.subrange(1, n) =~= self.last(open));
            one_more(self.blocks@, self.done@, block);
            assert(out@.subrange(0, self.start as int) =~= open.subrange(0, self.start as int));
            assert(out@ =~= out@.subrange(0, self.start as int) + block);
            assert(out@ =~= before + (self.blocks@ + block));
            self.done@ = self.done@ + block.subrange(1, n) + zero_after(n, true);
            assert(taken + zero_after(n, true) =~= self.done@ + Seq::<u8>::empty());
            self.blocks@ = self.blocks@ + block;
            self.full@ = self.full@ + if n == 0xFF { 1int } else { 0 };
        }
        self.start = out.len();
        self.length = 1;
        out.push(1);
        proof {
            assert(self.last(out@) =~= Seq::<u8>::empty());
            assert(out@.subrange(0, self.start as int) =~= before + self.blocks@);
        }
    }
}

/// Appends the bytes that stand for `content`. None of them is a zero, and the caller adds one as the end.
pub fn stuff(content: &[u8], out: &mut Vec<u8>)
    ensures
        final(out)@.len() >= old(out)@.len(), final(out)@.subrange(0, old(out)@.len() as int) == old(out)@,
        ({
            let frame = final(out)@.subrange(old(out)@.len() as int, final(out)@.len() as int);
            &&& content_of(frame) == Some(content@)
            &&& forall|i: int| 0 <= i < frame.len() ==> #[trigger] frame[i] != 0
            &&& frame.len() <= most(content@.len() as int)
        }),
{
    hide(content_of);
    let ghost before = out@;
    let mut open = Open {
        start: out.len(), length: 1, blocks: Ghost(Seq::empty()), done: Ghost(Seq::empty()), full: Ghost(0),
    };
    out.push(1);
    let mut i = 0;
    proof {
        assert(content@.subrange(0, 0) =~= Seq::<u8>::empty());
        assert(open.last(out@) =~= Seq::<u8>::empty());
        assert(out@.subrange(0, before.len() as int) =~= before + Seq::<u8>::empty());
        assert(Seq::<u8>::empty() + Seq::<u8>::empty() =~= Seq::<u8>::empty());
        assert forall|last: Seq<u8>| last.len() > 0 && content_of(last) is Some implies
            content_of(#[trigger] (Seq::<u8>::empty() + last)) == Some(Seq::<u8>::empty() + content_of(last)->0) by {
            assert(Seq::<u8>::empty() + last =~= last);
            assert(Seq::<u8>::empty() + content_of(last)->0 =~= content_of(last)->0);
        }
    }
    while i < content.len()
        invariant
            i <= content@.len(), open.wf(out@, before, content@.subrange(0, i as int)),
            open.full@ > 0 ==> open.full@ * 254 < i,
        decreases content@.len() - i,
    {
        let byte = content[i];
        let ghost taken = content@.subrange(0, i as int);
        proof { assert(content@.subrange(0, i + 1) =~= taken.push(byte)); }
        // Closed only when more follows, so a full block at the very end costs nothing.
        if open.length == FULL {
            open.next_block(out, Ghost(before), Ghost(taken));
            proof { assert(taken + Seq::<u8>::empty() =~= taken); }
        }
        if byte == 0 {
            open.next_block(out, Ghost(before), Ghost(taken));
            proof { assert(taken + seq![0u8] =~= taken.push(byte)); }
        } else {
            let ghost was = out@;
            out.push(byte);
            open.length += 1;
            proof {
                assert(open.last(out@) =~= open.last(was).push(byte));
                assert(out@.subrange(0, open.start as int) =~= was.subrange(0, open.start as int));
                assert(taken.push(byte) =~= open.done@ + open.last(out@));
            }
        }
        i += 1;
    }
    let ghost was = out@;
    out.set(open.start, open.length);
    proof {
        let block = out@.subrange(open.start as int, out@.len() as int);
        let frame = out@.subrange(before.len() as int, out@.len() as int);
        one_block(block);
        assert(block.subrange(1, block.len() as int) =~= open.last(was));
        assert(out@.subrange(0, open.start as int) =~= was.subrange(0, open.start as int));
        assert(out@ =~= before + open.blocks@ + block);
        assert(frame =~= open.blocks@ + block);
        assert(content@.subrange(0, content@.len() as int) =~= content@);
        assert(out@.subrange(0, before.len() as int) =~= before);
    }
}

/// Puts the content of a frame without its end into `content`, in place of what is there. `false` if it is damaged.
pub fn unstuff(frame: &[u8], content: &mut Vec<u8>) -> (r: bool)
    ensures
        r <==> content_of(frame@) is Some, r ==> final(content)@ == content_of(frame@)->0,
        final(content)@.len() <= frame@.len(),
{
    content.clear();
    let mut at = 0;
    proof { assert(frame@.subrange(0, frame@.len() as int) =~= frame@); }
    while at < frame.len()
        invariant
            at <= frame@.len(), content@.len() <= at,
            ({
                let rest = content_of(frame@.subrange(at as int, frame@.len() as int));
                &&& content_of(frame@) is Some <==> rest is Some
                &&& rest is Some ==> content_of(frame@)->0 =~= content@ + rest->0
            }),
        decreases frame@.len() - at,
    {
        let length = frame[at];
        let ghost rest = frame@.subrange(at as int, frame@.len() as int);
        if length == 0 || length as usize > frame.len() - at {
            return false;
        }
        let end = at + length as usize;
        let ghost before = content@;
        content.extend_from_slice(vstd::slice::slice_subrange(frame, at + 1, end));
        proof {
            assert(rest.subrange(1, length as int) =~= frame@.subrange(at + 1, end as int));
            assert(rest.subrange(length as int, rest.len() as int) =~= frame@.subrange(end as int, frame@.len() as int));
            assert(content@ =~= before + rest.subrange(1, length as int));
        }
        at = end;
        if length != FULL && at != frame.len() {
            content.push(0);
        }
    }
    proof { assert(frame@.subrange(at as int, frame@.len() as int) =~= Seq::empty()); }
    true
}

} // verus!

//! What writing one arena block may do to the device, as a predicate the commit's
//! proofs use without unfolding: `block_frame` is closed, and `lemma_frame_facts` is
//! the only way to its parts.
use vstd::prelude::*;

#[cfg(verus_only)]
use crate::layout::LayoutView;
#[cfg(verus_only)]
use tardis_slot::axioms::{
    after_write, lemma_after_failed_write_wf, lemma_after_write_wf, lemma_with_sector, sector,
    DevState,
};
#[cfg(verus_only)]
use tardis_slot::refine::{device_step, write_step};

verus! {

/// Whether sector `lba` belongs to block `b`.
pub open spec fn in_block(l: LayoutView, b: nat, lba: nat) -> bool {
    l.block_lba(b) <= lba < l.block_lba(b) + 8
}

/// What writing block `b` may do to a device state: nothing persisted changes, every
/// sector outside the block reads back as before, and only sectors of the block join
/// those in flight.
pub closed spec fn block_frame(l: LayoutView, old: DevState, s: DevState, b: nat) -> bool {
    &&& s.wf()
    &&& s.slot_sectors == old.slot_sectors
    &&& s.arena_sectors == old.arena_sectors
    &&& s.persisted == old.persisted
    &&& forall|lba: nat| #[trigger] s.in_flight(lba) ==> old.in_flight(lba) || in_block(l, b, lba)
    &&& forall|lba: nat|
        lba < old.sectors() && !in_block(l, b, lba) ==> #[trigger] sector(s.current, lba) == sector(
            old.current,
            lba,
        )
}

/// One sector write inside block `b` keeps the block frame, is a device step, and when
/// it succeeds the sector reads back as written and no other sector changes.
pub proof fn lemma_sector_write(
    l: LayoutView,
    s0: DevState,
    pre: DevState,
    post: DevState,
    b: nat,
    lba: nat,
    data: Seq<u8>,
    ok: bool,
)
    requires
        block_frame(l, s0, pre, b),
        in_block(l, b, lba),
        lba < pre.sectors(),
        data.len() == 512,
        ok ==> post == after_write(pre, lba, data),
        !ok ==> tardis_slot::axioms::after_failed_write(pre, post, lba, data),
    ensures
        device_step(pre, post),
        block_frame(l, s0, post, b),
        ok ==> sector(post.current, lba) == data,
        ok ==> forall|x: nat|
            x < pre.sectors() && x != lba ==> #[trigger] sector(post.current, x) == sector(
                pre.current,
                x,
            ),
{
    assert(write_step(pre, post, lba, data));
    if ok {
        lemma_after_write_wf(pre, lba, data);
        lemma_with_sector(pre.current, pre.sectors(), lba, data);
    } else {
        lemma_after_failed_write_wf(pre, post, lba, data);
    }
    assert forall|x: nat| #[trigger] post.in_flight(x) implies s0.in_flight(x) || in_block(
        l,
        b,
        x,
    ) by {
        if !pre.in_flight(x) {
            assert(x == lba);
        }
    }
}

/// The parts of `block_frame`.
pub proof fn lemma_frame_facts(l: LayoutView, old: DevState, s: DevState, b: nat)
    requires
        block_frame(l, old, s, b),
    ensures
        s.wf(),
        s.slot_sectors == old.slot_sectors,
        s.arena_sectors == old.arena_sectors,
        s.persisted == old.persisted,
        forall|lba: nat| #[trigger] s.in_flight(lba) ==> old.in_flight(lba) || in_block(l, b, lba),
        forall|lba: nat|
            lba < old.sectors() && !in_block(l, b, lba) ==> #[trigger] sector(s.current, lba)
                == sector(old.current, lba),
{
}

/// A well-formed state is in its own frame.
pub proof fn lemma_frame_refl(l: LayoutView, s: DevState, b: nat)
    requires
        s.wf(),
    ensures
        block_frame(l, s, s, b),
{
}

} // verus!

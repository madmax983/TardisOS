//! Lemma 9, `bytes_refine_epochs`: the bytes on the device refine the abstract machine.
//!
//! A device state `s` *refines* a machine state `m` (`refines`) when the disk its slots
//! decode to is the machine's view of the slots, the arena it reads back is the
//! machine's `cur`, and every image the next reader can find (`observable`: a crash
//! outcome or what reads return) is the outcome of a `Step::Crash` of `m`
//! (`obs_refines`). The executable commit (`commit::commit_epoch_traced`) is verified
//! to take a device that refines a reachable machine state to one that refines another,
//! through device states each of which `obs_refines` some reachable machine state; the
//! executable recovery (`recover`) is verified to return what the model's `rec_root`
//! and `read` give for what the device reads back.
//!
//! `bytes_refine_epochs` puts the two together: wherever power is cut during a commit,
//! the image left boots into a device that refines a machine state reached by a
//! `Step::Crash`, whose invariant holds, so every epoch the recovered root retains reads
//! back as the store committed under it (`reads_back_anywhere`). The only facts about
//! the device used are `tardis-slot`'s device contract and its crash axioms, over the
//! whole device, arena included; nothing is assumed about hashes.
use vstd::prelude::*;

#[cfg(verus_only)]
use crate::arena::{arena_of, block_bytes, dev_fits, lemma_block_by_sectors};
#[cfg(verus_only)]
use crate::layout::LayoutView;
#[cfg(verus_only)]
use crate::machine::{good, inv, slot_outcome, step, trace, view, Machine, Slots, Step};
#[cfg(verus_only)]
use crate::plan::Config;
#[cfg(verus_only)]
use crate::root::{read, rec_root};
#[cfg(verus_only)]
use tardis_slot::algebra::Value;
#[cfg(verus_only)]
use tardis_slot::axioms::{sector, DevState};
#[cfg(verus_only)]
use tardis_slot::codec::decode;
#[cfg(verus_only)]
use tardis_slot::model::{recover, Checkpoint, Disk};
#[cfg(verus_only)]
use tardis_slot::refine::{
    commit_outcome, crash_safe, disk_of, lemma_decode_ignores_arena, lemma_observable_obeys_model,
    observable, slots_agree,
};

verus! {

/// Whether sector `lba` lies in an arena block the machine has a write pending to.
pub open spec fn dirty_sector(l: LayoutView, m: Machine, lba: nat) -> bool {
    2 * l.slot_sectors <= lba && m.dirty.contains(((lba - 2 * l.slot_sectors) as nat) / 8)
}

/// Whether the image `c` is the outcome of a `Step::Crash` of `m`: its slots decode to
/// a disk the slots of `m` can be left as, and every block without a pending write
/// holds what `m` made durable.
pub open spec fn crash_ok(l: LayoutView, m: Machine, c: Seq<u8>) -> bool {
    let a = arena_of(c, l);
    &&& slot_outcome(m.slots, decode(c, l.slot_sectors))
    &&& a.len() == m.arena.len()
    &&& forall|b: nat| #[trigger]
        m.dirty.contains(b) || b >= a.len() || a[b as int] == m.arena[b as int]
}

/// Whether every image the next reader can find in `s` is a crash outcome of `m`.
pub open spec fn obs_refines(l: LayoutView, s: DevState, m: Machine) -> bool {
    &&& dev_fits(s, l)
    &&& forall|c: Seq<u8>| #[trigger] observable(s, c) ==> crash_ok(l, m, c)
}

/// Whether the device state `s` refines the machine state `m`.
pub open spec fn refines(l: LayoutView, s: DevState, m: Machine) -> bool {
    &&& obs_refines(l, s, m)
    &&& decode(s.current, l.slot_sectors) == view(m.slots)
    &&& arena_of(s.current, l) == m.cur
}

/// Whether `m` is reached from `m0` by a trace of the machine.
pub open spec fn reachable(cfg: Config, m0: Machine, m: Machine) -> bool {
    exists|tr: Seq<Machine>, steps: Seq<Step>| #[trigger]
        trace(cfg, tr, steps) && tr[0] == m0 && tr[tr.len() - 1] == m
}

/// The device state a boot finds after power was cut leaving the image `c`: nothing
/// pending, and `c` both persisted and read back.
pub open spec fn boot_state(s: DevState, c: Seq<u8>) -> DevState {
    DevState { persisted: c, current: c, pending: Seq::empty(), ..s }
}

/// The machine state after `Step::Crash` to the image `c`.
pub open spec fn crashed(cfg: Config, l: LayoutView, m: Machine, c: Seq<u8>) -> Machine {
    Machine {
        slots: Slots::Quiet { disk: decode(c, l.slot_sectors) },
        arena: arena_of(c, l),
        cur: arena_of(c, l),
        dirty: Set::empty(),
        phase: crate::machine::Phase::Idle,
        reached: crate::machine::reach(cfg, m.reached, decode(c, l.slot_sectors)),
        ..m
    }
}

// ---------------------------------------------------------------------------------------
// Reachability
// ---------------------------------------------------------------------------------------
/// Every state reaches itself.
pub proof fn lemma_reachable_refl(cfg: Config, m0: Machine)
    ensures
        reachable(cfg, m0, m0),
{
    let tr = seq![m0];
    let steps = Seq::<Step>::empty();
    assert(trace(cfg, tr, steps));
    assert(tr[0] == m0 && tr[tr.len() - 1] == m0);
}

/// A step from a reachable state reaches its successor.
pub proof fn lemma_reachable_step(cfg: Config, m0: Machine, m: Machine, m2: Machine, s: Step)
    requires
        reachable(cfg, m0, m),
        step(cfg, m, m2, s),
    ensures
        reachable(cfg, m0, m2),
{
    let (tr, steps) = lemma_reachable_trace(cfg, m0, m);
    let tr2 = tr.push(m2);
    let steps2 = steps.push(s);
    assert forall|i: int| 0 <= i < steps2.len() implies step(
        cfg,
        #[trigger] tr2[i],
        tr2[i + 1],
        steps2[i],
    ) by {
        if i < steps.len() {
            assert(tr2[i] == tr[i] && tr2[i + 1] == tr[i + 1] && steps2[i] == steps[i]);
        }
    }
    assert(trace(cfg, tr2, steps2));
    assert(tr2[0] == m0 && tr2[tr2.len() - 1] == m2);
}

/// A trace that witnesses reachability.
pub proof fn lemma_reachable_trace(cfg: Config, m0: Machine, m: Machine) -> (r: (
    Seq<Machine>,
    Seq<Step>,
))
    requires
        reachable(cfg, m0, m),
    ensures
        trace(cfg, r.0, r.1),
        r.0[0] == m0,
        r.0[r.0.len() - 1] == m,
{
    choose|tr: Seq<Machine>, steps: Seq<Step>| #[trigger]
        trace(cfg, tr, steps) && tr[0] == m0 && tr[tr.len() - 1] == m
}

/// A state reachable from one where the invariant holds satisfies it.
pub proof fn lemma_reachable_inv(cfg: Config, m0: Machine, m: Machine)
    requires
        inv(cfg, m0),
        reachable(cfg, m0, m),
    ensures
        inv(cfg, m),
{
    let (tr, steps) = lemma_reachable_trace(cfg, m0, m);
    crate::proofs::lemma_trace_inv(cfg, tr, steps, tr.len() - 1);
}

// ---------------------------------------------------------------------------------------
// Images and blocks
// ---------------------------------------------------------------------------------------
/// A block whose eight sectors hold the eight chunks of `v` is `v`.
pub proof fn lemma_block_from_sectors(dev: Seq<u8>, l: LayoutView, b: nat, v: Seq<u8>)
    requires
        v.len() == 4096,
        dev.len() >= (l.block_lba(b) + 8) * 512,
        forall|k: nat|
            k < 8 ==> #[trigger] sector(dev, l.block_lba(b) + k) == v.subrange(
                (512 * k) as int,
                (512 * k + 512) as int,
            ),
    ensures
        block_bytes(dev, l, b) == v,
{
    let base = l.block_lba(b) * 512;
    assert forall|i: int| 0 <= i < 4096 implies block_bytes(dev, l, b)[i] == v[i] by {
        let k = (i / 512) as nat;
        let o = i % 512;
        assert(k < 8);
        assert(sector(dev, l.block_lba(b) + k) == v.subrange(
            (512 * k) as int,
            (512 * k + 512) as int,
        ));
        assert(sector(dev, l.block_lba(b) + k)[o] == dev[base + i]);
        assert(v.subrange((512 * k) as int, (512 * k + 512) as int)[o] == v[i]);
    }
    assert(block_bytes(dev, l, b) =~= v);
}

/// The sectors of block `b` lie inside a device that fits the layout.
pub proof fn lemma_block_inside(s: DevState, l: LayoutView, b: nat)
    requires
        dev_fits(s, l),
        b < l.blocks,
    ensures
        l.block_lba(b) + 8 <= s.sectors(),
        2 * l.slot_sectors <= l.block_lba(b),
        s.persisted.len() >= (l.block_lba(b) + 8) * 512,
        s.current.len() >= (l.block_lba(b) + 8) * 512,
        forall|k: nat|
            k < 8 ==> #[trigger] ((l.block_lba(b) + k - 2 * l.slot_sectors) as nat) / 8 == b,
{
    assert(8 * b + 8 <= 8 * l.blocks) by (nonlinear_arith)
        requires
            b < l.blocks,
    ;
    assert forall|k: nat| k < 8 implies #[trigger] ((l.block_lba(b) + k - 2
        * l.slot_sectors) as nat) / 8 == b by {
        assert((8 * b + k) / 8 == b) by (nonlinear_arith)
            requires
                k < 8,
        ;
    }
}

/// An image that agrees with the persisted image of `s` on every sector not in flight
/// is a crash outcome of `m`, when the slots of `m` are quiet with the persisted disk,
/// its arena is the persisted arena, and only sectors of dirty blocks are in flight.
pub proof fn lemma_image_ok(l: LayoutView, s: DevState, m: Machine, c: Seq<u8>)
    requires
        s.wf(),
        dev_fits(s, l),
        m.slots is Quiet,
        decode(s.persisted, l.slot_sectors) == view(m.slots),
        arena_of(s.persisted, l) == m.arena,
        forall|lba: nat| #[trigger] s.in_flight(lba) ==> dirty_sector(l, m, lba),
        c.len() == s.persisted.len(),
        forall|lba: nat|
            lba < s.sectors() && !s.in_flight(lba) ==> #[trigger] sector(c, lba) == sector(
                s.persisted,
                lba,
            ),
    ensures
        crash_ok(l, m, c),
        decode(c, l.slot_sectors) == view(m.slots),
        forall|b: nat|
            b < l.blocks && !m.dirty.contains(b) ==> #[trigger] arena_of(c, l)[b as int]
                == m.arena[b as int],
{
    let ss = l.slot_sectors;
    assert(slots_agree(c, s.persisted, ss)) by {
        assert forall|lba: nat| lba < 2 * ss implies #[trigger] sector(c, lba) == sector(
            s.persisted,
            lba,
        ) by {
            assert(!dirty_sector(l, m, lba));
        }
    }
    assert(s.persisted.len() >= 2 * ss * 512);
    lemma_decode_ignores_arena(c, s.persisted, ss);
    assert forall|b: nat| b < l.blocks && !m.dirty.contains(b) implies #[trigger] arena_of(
        c,
        l,
    )[b as int] == m.arena[b as int] by {
        lemma_block_inside(s, l, b);
        assert forall|k: nat| k < 8 implies #[trigger] sector(c, l.block_lba(b) + k) == sector(
            s.persisted,
            l.block_lba(b) + k,
        ) by {
            assert(!dirty_sector(l, m, l.block_lba(b) + k));
        }
        lemma_block_by_sectors(c, s.persisted, l, b);
    }
    let a = arena_of(c, l);
    assert forall|b: nat| #[trigger]
        m.dirty.contains(b) || b >= a.len() || a[b as int] == m.arena[b as int] by {
        if !m.dirty.contains(b) && b < a.len() {
            assert(arena_of(c, l)[b as int] == m.arena[b as int]);
        }
    }
}

/// The quiet-slots refinement: when the slots of `m` are quiet with the persisted disk,
/// its arena is the persisted arena and only sectors of dirty blocks are in flight,
/// everything observable is a crash outcome of `m`, the slots read back as `m`'s, and
/// so does every block without a pending write.
pub proof fn lemma_quiet_obs(l: LayoutView, s: DevState, m: Machine)
    requires
        s.wf(),
        dev_fits(s, l),
        m.slots is Quiet,
        decode(s.persisted, l.slot_sectors) == view(m.slots),
        arena_of(s.persisted, l) == m.arena,
        forall|lba: nat| #[trigger] s.in_flight(lba) ==> dirty_sector(l, m, lba),
    ensures
        obs_refines(l, s, m),
        decode(s.current, l.slot_sectors) == view(m.slots),
        forall|b: nat|
            b < l.blocks && !m.dirty.contains(b) ==> #[trigger] arena_of(s.current, l)[b as int]
                == m.arena[b as int],
{
    assert forall|c: Seq<u8>| #[trigger] observable(s, c) implies crash_ok(l, m, c) by {
        lemma_observable_obeys_model(s, c);
        lemma_image_ok(l, s, m, c);
    }
    assert(observable(s, s.current));
    lemma_observable_obeys_model(s, s.current);
    lemma_image_ok(l, s, m, s.current);
}

/// After a successful flush the device refines a machine state with quiet slots holding
/// what the slots read back before, nothing dirty, and the arena read back before.
pub proof fn lemma_flush_refines(l: LayoutView, s: DevState, m: Machine)
    requires
        s.wf(),
        dev_fits(s, l),
        m.slots == (Slots::Quiet { disk: decode(s.current, l.slot_sectors) }),
        m.arena == arena_of(s.current, l),
        m.cur == m.arena,
        m.dirty == Set::<nat>::empty(),
    ensures
        refines(l, tardis_slot::axioms::after_flush(s), m),
        tardis_slot::axioms::after_flush(s).wf(),
{
    let s2 = tardis_slot::axioms::after_flush(s);
    tardis_slot::axioms::lemma_after_flush_wf(s);
    assert forall|lba: nat| #[trigger] s2.in_flight(lba) implies dirty_sector(l, m, lba) by {
        let k = choose|k: int| 0 <= k < s2.pending.len() && (#[trigger] s2.pending[k]).0 == lba;
    }
    lemma_quiet_obs(l, s2, m);
}

/// What the commit of the root leaves refines the machine: every image observable in a
/// state that is crash safe for a commit started from the quiescent state `s2` decodes
/// to an outcome of that commit and keeps the arena of `s2`.
pub proof fn lemma_slot_images(
    l: LayoutView,
    s2: DevState,
    s: DevState,
    next: Checkpoint,
    c: Seq<u8>,
)
    requires
        s2.wf(),
        dev_fits(s2, l),
        crash_safe(s2, s, next),
        observable(s, c),
        s.wf(),
        s.slot_sectors == s2.slot_sectors,
        s.arena_sectors == s2.arena_sectors,
    ensures
        commit_outcome(disk_of(s2), decode(c, l.slot_sectors), next),
        arena_of(c, l) == arena_of(s2.persisted, l),
        c.len() == s2.persisted.len(),
{
    lemma_observable_obeys_model(s, c);
    assert forall|b: int| 0 <= b < l.blocks implies arena_of(c, l)[b] == arena_of(
        s2.persisted,
        l,
    )[b] by {
        lemma_block_inside(s2, l, b as nat);
        assert forall|k: nat| k < 8 implies #[trigger] sector(c, l.block_lba(b as nat) + k)
            == sector(s2.persisted, l.block_lba(b as nat) + k) by {
            assert(s2.in_arena(l.block_lba(b as nat) + k));
        }
        lemma_block_by_sectors(c, s2.persisted, l, b as nat);
    }
    assert(arena_of(c, l) =~= arena_of(s2.persisted, l));
}

// ---------------------------------------------------------------------------------------
// Lemma 9
// ---------------------------------------------------------------------------------------
/// Booting after a crash: an image observable in a device state that `obs_refines` the
/// machine state `m` boots into a device that refines the crashed machine state, which
/// is one `Step::Crash` from `m`.
pub proof fn lemma_boot_refines(cfg: Config, l: LayoutView, s: DevState, m: Machine, c: Seq<u8>)
    requires
        obs_refines(l, s, m),
        observable(s, c),
        s.wf(),
    ensures
        step(cfg, m, crashed(cfg, l, m, c), Step::Crash(decode(c, l.slot_sectors), arena_of(c, l))),
        refines(l, boot_state(s, c), crashed(cfg, l, m, c)),
{
    let m2 = crashed(cfg, l, m, c);
    let s2 = boot_state(s, c);
    lemma_observable_obeys_model(s, c);
    assert(crash_ok(l, m, c));
    assert(s2.current == s2.persisted);
    tardis_slot::axioms::lemma_quiescent_reads_intact(s2, 0);
    tardis_slot::axioms::lemma_quiescent_reads_intact(s2, s2.slot_sectors);
    assert forall|lba: nat| lba < s2.sectors() && !s2.in_flight(lba) implies #[trigger] sector(
        s2.current,
        lba,
    ) == sector(s2.persisted, lba) by {}
    assert(s2.wf());
    assert forall|lba: nat| #[trigger] s2.in_flight(lba) implies dirty_sector(l, m2, lba) by {
        let k = choose|k: int| 0 <= k < s2.pending.len() && (#[trigger] s2.pending[k]).0 == lba;
    }
    lemma_quiet_obs(l, s2, m2);
}

/// Lemma 9, `bytes_refine_epochs`.
///
/// Let `m0` satisfy the invariant, and let the device state `s` `obs_refines` a machine
/// state `m` reachable from `m0`: every state a commit passes through does, by the
/// postcondition of `commit_epoch_traced`. Then wherever power is cut in `s`, the image
/// `c` left boots into a device that refines a machine state `m2` reachable from `m0`
/// by one more step, `m2` satisfies the invariant, and the root recovery decodes from
/// what the booted device reads back is the machine's good root, every epoch of which
/// reads back from the arena as the store the machine committed under it. With the
/// postconditions of `read_root` and `read_epoch`, that is what the executable recovery
/// returns.
pub proof fn bytes_refine_epochs(
    cfg: Config,
    l: LayoutView,
    m0: Machine,
    m: Machine,
    s: DevState,
    c: Seq<u8>,
)
    requires
        cfg == l.config(),
        inv(cfg, m0),
        reachable(cfg, m0, m),
        obs_refines(l, s, m),
        observable(s, c),
        s.wf(),
    ensures
        reachable(cfg, m0, crashed(cfg, l, m, c)),
        inv(cfg, crashed(cfg, l, m, c)),
        refines(l, boot_state(s, c), crashed(cfg, l, m, c)),
        rec_root(cfg.codec, decode(c, l.slot_sectors)) == good(cfg, crashed(cfg, l, m, c)),
        rec_root(cfg.codec, decode(c, l.slot_sectors)) matches Some(r) ==> forall|ep: nat|
         #[trigger]
            r.entries.dom().contains(ep) ==> read(arena_of(c, l), r.entries[ep]) == Some(
                m.stores[ep],
            ),
{
    let m2 = crashed(cfg, l, m, c);
    lemma_boot_refines(cfg, l, s, m, c);
    lemma_reachable_step(cfg, m0, m, m2, Step::Crash(decode(c, l.slot_sectors), arena_of(c, l)));
    lemma_reachable_inv(cfg, m0, m2);
    let d = decode(c, l.slot_sectors);
    let a = arena_of(c, l);
    assert(slot_outcome(m.slots, d));
    assert(a.len() == m.arena.len());
    let (tr, steps) = lemma_reachable_trace(cfg, m0, m);
    crate::proofs::reads_back_anywhere(cfg, tr, steps, tr.len() - 1, d, a);
}

} // verus!

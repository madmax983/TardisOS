//! The phases of a commit as closed predicates, for the executable commit's proofs.
//!
//! The machine's invariant and step relation are large; an executable function whose
//! proof context holds them unfolded runs out of solver resources. The commit in
//! `commit` therefore carries only the closed predicates of this module through its
//! steps, and the lemmas here, which see their bodies, move from one to the next by the
//! machine-step lemmas of `commit`. `lemma_finished` opens the last one.
use vstd::prelude::*;

#[cfg(verus_only)]
use crate::arena::{block_bytes, dev_fits};
#[cfg(verus_only)]
use crate::commit::{
    all_covered, base_ok, commit_hyp, covered, flushed, lemma_covered_append, lemma_flush_blocks,
    lemma_slot_failed, lemma_slot_ok, lemma_start, lemma_trace_append, lemma_trace_push,
    lemma_trace_wf, lemma_write, lemma_writing_refines, plan_for, started, writing, wrote,
};
#[cfg(verus_only)]
use crate::frame::block_frame;
#[cfg(verus_only)]
use crate::image::{root_view, root_wf, RootImage, Snapshot, SnapshotParts};
#[cfg(verus_only)]
use crate::layout::LayoutView;
#[cfg(verus_only)]
use crate::machine::{inv, step, view, Machine, Phase, Slots, Step};
#[cfg(verus_only)]
use crate::plan::Plan;
#[cfg(verus_only)]
use crate::planner::{plan_matches, PlanImage};
#[cfg(verus_only)]
use crate::refinement::{
    lemma_reachable_inv, lemma_reachable_refl, lemma_reachable_step, reachable, refines,
};
#[cfg(verus_only)]
use crate::root::rec_root;
#[cfg(verus_only)]
use heap::vec::Vec;
#[cfg(verus_only)]
use tardis_slot::algebra::{Store, Value};
#[cfg(verus_only)]
use tardis_slot::axioms::{after_flush, DevState};
#[cfg(verus_only)]
use tardis_slot::codec::decode;
#[cfg(verus_only)]
use tardis_slot::model::recover;
#[cfg(verus_only)]
use tardis_slot::refine::{commit_post, crash_safe, device_step, device_trace, disk_of};
#[cfg(verus_only)]
use tardis_slot::CellId;

verus! {

/// The hypothesis of the commit's refinement, closed.
pub closed spec fn hyp(l: LayoutView, s0: DevState, m0: Machine, base: SnapshotParts) -> bool {
    commit_hyp(l, s0, m0, base)
}

/// What the commit has done so far: the device trace from `s0` to `s`, every state of
/// it covered, and `m` reachable from `m0`.
pub open spec fn so_far(
    l: LayoutView,
    m0: Machine,
    s0: DevState,
    ds: Seq<DevState>,
    m: Machine,
    s: DevState,
) -> bool {
    &&& device_trace(ds, s0, s)
    &&& all_covered(l.config(), l, m0, ds)
    &&& reachable(l.config(), m0, m)
}

/// The commit is writing block `i` of the plan `p`.
pub closed spec fn writing_at(
    l: LayoutView,
    m0: Machine,
    s0: DevState,
    p_img: Seq<u8>,
    p: Plan,
    ws: Seq<(nat, Value)>,
    i: nat,
    ds: Seq<DevState>,
    m: Machine,
    s: DevState,
    stores: Map<nat, Store>,
) -> bool {
    &&& l.wf()
    &&& so_far(l, m0, s0, ds, m, s)
    &&& writing(l, p_img, s, m)
    &&& m.phase == (Phase::Writing { plan: p, done: i })
    &&& m.stores == stores
    &&& ws == p.writes(l.config())
    &&& i <= ws.len()
}

/// The commit stopped after an error, with a device that refines an idle machine
/// state whose stores are `stores`.
pub closed spec fn stopped(
    l: LayoutView,
    m0: Machine,
    s0: DevState,
    ds: Seq<DevState>,
    m: Machine,
    s: DevState,
    stores: Map<nat, Store>,
) -> bool {
    &&& l.wf()
    &&& so_far(l, m0, s0, ds, m, s)
    &&& refines(l, s, m)
    &&& m.phase is Idle
    &&& m.stores == stores
}

/// The blocks are written and flushed; the root is next.
pub closed spec fn written(
    l: LayoutView,
    m0: Machine,
    s0: DevState,
    p: Plan,
    ds: Seq<DevState>,
    m: Machine,
    s: DevState,
    stores: Map<nat, Store>,
) -> bool {
    &&& l.wf()
    &&& so_far(l, m0, s0, ds, m, s)
    &&& refines(l, s, m)
    &&& s.wf()
    &&& s.pending.len() == 0
    &&& m.phase == (Phase::Written { plan: p })
    &&& m.slots is Quiet
    &&& m.dirty == Set::<nat>::empty()
    &&& m.cur == m.arena
    &&& m.stores == stores
}

/// The commit returned: the device refines a machine state that satisfies the
/// hypothesis again, with the caller's base as it now is.
pub closed spec fn finished(
    l: LayoutView,
    m0: Machine,
    s0: DevState,
    base: SnapshotParts,
    ds: Seq<DevState>,
    m: Machine,
    s: DevState,
) -> bool {
    &&& so_far(l, m0, s0, ds, m, s)
    &&& commit_hyp(l, s, m, base)
}

/// What `finished` says.
pub proof fn lemma_finished(
    l: LayoutView,
    m0: Machine,
    s0: DevState,
    base: SnapshotParts,
    ds: Seq<DevState>,
    m: Machine,
    s: DevState,
)
    requires
        finished(l, m0, s0, base, ds, m, s),
    ensures
        device_trace(ds, s0, s),
        all_covered(l.config(), l, m0, ds),
        reachable(l.config(), m0, m),
        commit_hyp(l, s, m, base),
{
}

/// What `hyp` says.
pub proof fn lemma_hyp(l: LayoutView, s0: DevState, m0: Machine, base: SnapshotParts)
    ensures
        hyp(l, s0, m0, base) == commit_hyp(l, s0, m0, base),
{
}

/// Returning before the device was touched: nothing happened.
pub proof fn lemma_untouched(l: LayoutView, s0: DevState, m0: Machine, base: SnapshotParts)
    requires
        hyp(l, s0, m0, base),
    ensures
        finished(l, m0, s0, base, seq![s0], m0, s0),
{
    let ds = seq![s0];
    lemma_reachable_refl(l.config(), m0);
    assert(covered(l.config(), l, m0, s0));
    assert(ds[0] == s0);
}

/// Steps 1 to 5, with the flush that succeeded: the commit is writing block 0.
pub(crate) proof fn lemma_begin(
    l: LayoutView,
    s0: DevState,
    m0: Machine,
    root: Option<RootImage>,
    base: Snapshot,
    next: Seq<(CellId, Vec<u8>)>,
    pi: PlanImage,
) -> (r: (Seq<DevState>, Machine))
    requires
        hyp(l, s0, m0, base@),
        root is None ==> recover(decode(s0.current, l.slot_sectors)) is None,
        root matches Some(rt) ==> root_wf(rt@, l) && rec_root(
            crate::entry::entry_codec(),
            decode(s0.current, l.slot_sectors),
        ) == Some(root_view(rt@)),
        plan_matches(l, root, base, next, pi),
        base@.0.0 < pi.epoch.0,
    ensures
        writing_at(
            l,
            m0,
            s0,
            after_flush(s0).persisted,
            plan_for(root, base, next),
            plan_for(root, base, next).writes(l.config()),
            0,
            r.0,
            r.1,
            after_flush(s0),
            r.1.stores,
        ),
        base_ok(r.1, base@),
        r.1.stores.dom().contains(plan_for(root, base, next).epoch()),
        r.1.stores[plan_for(root, base, next).epoch()] == plan_for(root, base, next).store,
{
    let cfg = l.config();
    let p = plan_for(root, base, next);
    let s1 = after_flush(s0);
    lemma_start(l, s0, m0, root, base, next, pi);
    let m1 = started(cfg, m0, p);
    lemma_writing_refines(l, s1.persisted, s1, m1);
    lemma_reachable_refl(cfg, m0);
    tardis_slot::axioms::lemma_after_flush_wf(s0);
    assert(device_step(s0, s1));
    let ds0 = seq![s0];
    assert(device_trace(ds0, s0, s0));
    lemma_trace_push(ds0, s0, s0, s1);
    let ds = ds0.push(s1);
    assert forall|i: int| 0 <= i < ds.len() implies covered(cfg, l, m0, #[trigger] ds[i]) by {
        if i == 0 {
            assert(ds[0] == s0);
            assert(covered(cfg, l, m0, s0));
        } else {
            assert(ds[1] == s1);
        }
    }
    (ds, m1)
}

/// Step 6 for block `i`: a write that succeeded moves to block `i + 1`, one that failed
/// stops the commit.
pub proof fn lemma_next_block(
    l: LayoutView,
    m0: Machine,
    s0: DevState,
    p_img: Seq<u8>,
    p: Plan,
    ws: Seq<(nat, Value)>,
    i: nat,
    ds: Seq<DevState>,
    m: Machine,
    s: DevState,
    stores: Map<nat, Store>,
    bt: Seq<DevState>,
    s2: DevState,
    ok: bool,
) -> (r: (Seq<DevState>, Machine))
    requires
        writing_at(l, m0, s0, p_img, p, ws, i, ds, m, s, stores),
        i < ws.len(),
        ws[i as int].0 < l.blocks,
        device_trace(bt, s, s2),
        forall|k: int| 0 <= k < bt.len() ==> block_frame(l, s, #[trigger] bt[k], ws[i as int].0),
        ok ==> block_bytes(s2.current, l, ws[i as int].0) == ws[i as int].1,
    ensures
        ok ==> writing_at(l, m0, s0, p_img, p, ws, i + 1, r.0, r.1, s2, stores),
        !ok ==> stopped(l, m0, s0, r.0, r.1, s2, stores),
{
    let cfg = l.config();
    lemma_write(l, m0, p_img, s, m, p, i, bt, s2, ok);
    let junk = block_bytes(s2.current, l, ws[i as int].0);
    let m2 = wrote(m, p, cfg, i, ok, junk);
    lemma_trace_append(ds, bt, s0, s, s2);
    lemma_covered_append(cfg, l, m0, ds, bt);
    (ds + bt.skip(1), m2)
}

/// A failed flush after the block writes is `Step::Abort`.
pub proof fn lemma_abort(
    l: LayoutView,
    m0: Machine,
    s0: DevState,
    p_img: Seq<u8>,
    p: Plan,
    ws: Seq<(nat, Value)>,
    i: nat,
    ds: Seq<DevState>,
    m: Machine,
    s: DevState,
    stores: Map<nat, Store>,
) -> (r: Machine)
    requires
        writing_at(l, m0, s0, p_img, p, ws, i, ds, m, s, stores),
    ensures
        stopped(l, m0, s0, ds, r, s, stores),
{
    let cfg = l.config();
    lemma_writing_refines(l, p_img, s, m);
    let m2 = Machine { phase: Phase::Idle, ..m };
    assert(step(cfg, m, m2, Step::Abort));
    lemma_reachable_step(cfg, m0, m, m2, Step::Abort);
    m2
}

/// Step 7: the flush after the last block write.
pub proof fn lemma_blocks_flushed(
    l: LayoutView,
    m0: Machine,
    s0: DevState,
    p_img: Seq<u8>,
    p: Plan,
    ws: Seq<(nat, Value)>,
    ds: Seq<DevState>,
    m: Machine,
    s: DevState,
    stores: Map<nat, Store>,
) -> (r: (Seq<DevState>, Machine))
    requires
        writing_at(l, m0, s0, p_img, p, ws, ws.len(), ds, m, s, stores),
    ensures
        written(l, m0, s0, p, r.0, r.1, after_flush(s), stores),
{
    let cfg = l.config();
    let s2 = after_flush(s);
    lemma_flush_blocks(l, m0, p_img, s, m, p);
    assert(device_step(s, s2));
    lemma_trace_push(ds, s0, s, s2);
    let ds2 = ds.push(s2);
    let m2 = flushed(m, p);
    assert forall|k: int| 0 <= k < ds2.len() implies covered(cfg, l, m0, #[trigger] ds2[k]) by {
        if k < ds.len() {
            assert(ds2[k] == ds[k]);
        } else {
            assert(ds2[k] == s2);
            assert(covered(cfg, l, m0, s2));
        }
    }
    (ds2, m2)
}

/// Step 8: the commit of the root. Whatever it returned, every state it went through is
/// covered, and the device it left refines the machine state after `Step::SlotOk` or
/// `Step::SlotFailed`.
pub proof fn lemma_root_committed(
    l: LayoutView,
    m0: Machine,
    s0: DevState,
    p: Plan,
    ds: Seq<DevState>,
    m: Machine,
    s2: DevState,
    stores: Map<nat, Store>,
    ct: Seq<DevState>,
    s3: DevState,
    ok: bool,
) -> (r: (Seq<DevState>, Machine))
    requires
        written(l, m0, s0, p, ds, m, s2, stores),
        commit_post(s2, s3, p.checkpoint(l.config()), ok),
        device_trace(ct, s2, s3),
        forall|i: int|
            1 <= i < ct.len() ==> crash_safe(
                after_flush(s2),
                #[trigger] ct[i],
                p.checkpoint(l.config()),
            ),
    ensures
        so_far(l, m0, s0, r.0, r.1, s3),
        refines(l, s3, r.1),
        r.1.phase is Idle,
        r.1.stores == stores,
        ok ==> r.1.acks.contains(p.epoch()) && r.1.acked == p.epoch(),
        l.wf(),
{
    let cfg = l.config();
    lemma_ct_covered(l, m0, s0, p, ds, m, s2, stores, ct, s3);
    lemma_trace_append(ds, ct, s0, s2, s3);
    lemma_covered_append(cfg, l, m0, ds, ct);
    let ds2 = ds + ct.skip(1);
    if ok {
        lemma_slot_ok(l, m0, s2, m, p, s3);
        let d = disk_of(s3);
        let m3 = Machine {
            slots: Slots::Quiet { disk: d },
            phase: Phase::Idle,
            reached: m.reached.insert(p.epoch()),
            acks: m.acks.insert(p.epoch()),
            acked: p.epoch(),
            ..m
        };
        (ds2, m3)
    } else {
        lemma_slot_failed(l, m0, s2, m, p, s3);
        let v = decode(s3.current, l.slot_sectors);
        let m3 = Machine {
            slots: Slots::Pending { from: view(m.slots), next: p.checkpoint(cfg), view: v },
            phase: Phase::Idle,
            ..m
        };
        (ds2, m3)
    }
}

/// Every state the commit of the root went through is covered.
pub proof fn lemma_ct_covered(
    l: LayoutView,
    m0: Machine,
    s0: DevState,
    p: Plan,
    ds: Seq<DevState>,
    m: Machine,
    s2: DevState,
    stores: Map<nat, Store>,
    ct: Seq<DevState>,
    s3: DevState,
)
    requires
        written(l, m0, s0, p, ds, m, s2, stores),
        device_trace(ct, s2, s3),
        forall|i: int|
            1 <= i < ct.len() ==> crash_safe(
                after_flush(s2),
                #[trigger] ct[i],
                p.checkpoint(l.config()),
            ),
    ensures
        all_covered(l.config(), l, m0, ct),
{
    let cfg = l.config();
    tardis_slot::refine::lemma_quiescent_images(s2);
    assert(s2.pending =~= Seq::<(nat, Seq<u8>)>::empty());
    assert(after_flush(s2) == s2);
    assert(covered(cfg, l, m0, s2));
    assert forall|k: int| 0 <= k < ct.len() implies covered(cfg, l, m0, #[trigger] ct[k]) by {
        if k == 0 {
            assert(ct[0] == s2);
        } else {
            lemma_trace_wf(ct, s2, s3, k);
            assert(crash_safe(s2, ct[k], p.checkpoint(cfg)));
            lemma_ct_state(l, m0, s2, m, p, ct[k]);
        }
    }
}

/// One state of the commit of the root is covered.
pub proof fn lemma_ct_state(
    l: LayoutView,
    m0: Machine,
    s2: DevState,
    m: Machine,
    p: Plan,
    t: DevState,
)
    requires
        refines(l, s2, m),
        reachable(l.config(), m0, m),
        s2.wf(),
        s2.pending.len() == 0,
        m.phase == (Phase::Written { plan: p }),
        m.slots is Quiet,
        m.dirty == Set::<nat>::empty(),
        m.cur == m.arena,
        crash_safe(s2, t, p.checkpoint(l.config())),
        t.wf(),
        t.slot_sectors == s2.slot_sectors,
        t.arena_sectors == s2.arena_sectors,
    ensures
        covered(l.config(), l, m0, t),
{
    lemma_slot_failed(l, m0, s2, m, p, t);
}

/// A stopped commit has finished, with a base the machine still holds.
pub proof fn lemma_stopped_finished(
    l: LayoutView,
    m0: Machine,
    s0: DevState,
    base: SnapshotParts,
    ds: Seq<DevState>,
    m: Machine,
    s: DevState,
    m1: Machine,
    base0: SnapshotParts,
)
    requires
        hyp(l, s0, m0, base0),
        stopped(l, m0, s0, ds, m, s, m1.stores),
        base_ok(m1, base),
        s.wf(),
    ensures
        finished(l, m0, s0, base, ds, m, s),
{
    lemma_reachable_inv(l.config(), m0, m);
}

/// The commit of the root returned: the commit has finished.
pub proof fn lemma_end(
    l: LayoutView,
    m0: Machine,
    s0: DevState,
    base: SnapshotParts,
    ds: Seq<DevState>,
    m: Machine,
    s: DevState,
    base0: SnapshotParts,
)
    requires
        hyp(l, s0, m0, base0),
        so_far(l, m0, s0, ds, m, s),
        refines(l, s, m),
        m.phase is Idle,
        base_ok(m, base),
        s.wf(),
        l.wf(),
    ensures
        finished(l, m0, s0, base, ds, m, s),
{
    lemma_reachable_inv(l.config(), m0, m);
}

} // verus!

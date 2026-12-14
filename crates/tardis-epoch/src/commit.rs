//! The commit: read the root, plan, flush, write the delta's blocks, flush, and commit
//! the new root through `tardis-slot`.
//!
//! `commit_epoch` is verified against the machine of `machine`: when the device it is
//! called on refines a machine state that satisfies the invariant (`commit_hyp`), every
//! device state it passes through `obs_refines` a machine state reachable from it, and
//! the state it returns in refines one (`refinement::refines`). That is the commit half
//! of lemma 9; `refinement::bytes_refine_epochs` is the rest.
use heap::vec::Vec;
use vstd::prelude::*;

use crate::arena::check_geometry;
#[cfg(verus_only)]
use crate::arena::{arena_of, block_bytes, dev_fits, lemma_block_by_sectors};
use crate::error::EpochError;
#[cfg(verus_only)]
use crate::frame::{
    block_frame, in_block, lemma_frame_facts, lemma_frame_refl, lemma_sector_write,
};
#[cfg(verus_only)]
use crate::image::{root_view, snapshot_store, SnapshotParts};
use crate::image::{RootImage, Snapshot};
use crate::layout::{Layout, BLOCK_SECTORS};
#[cfg(verus_only)]
use crate::layout::{LayoutView, BLOCK_BYTES, MAX_SECTORS};
use crate::machine::Machine;
#[cfg(verus_only)]
use crate::machine::{inv, reach, step, view, Phase, Slots, Step};
#[cfg(verus_only)]
use crate::plan::Config;
use crate::plan::Plan;
use crate::planner::plan_commit;
#[cfg(verus_only)]
use crate::planner::{good_of, plan_matches, plan_of, writes_view};
use crate::recover::read_root;
#[cfg(verus_only)]
use crate::refinement::{
    dirty_sector, lemma_block_from_sectors, lemma_block_inside, lemma_flush_refines,
    lemma_quiet_obs, lemma_reachable_refl, lemma_reachable_step, lemma_slot_images, obs_refines,
    reachable, refines,
};
#[cfg(verus_only)]
use crate::root::rec_root;
#[cfg(verus_only)]
use crate::steps::{
    finished, hyp, lemma_abort, lemma_begin, lemma_blocks_flushed, lemma_end, lemma_next_block,
    lemma_root_committed, lemma_stopped_finished, lemma_untouched, stopped, writing_at, written,
};
use tardis_slot::algebra::Store;
use tardis_slot::axioms::DevState;
#[cfg(verus_only)]
use tardis_slot::axioms::{
    after_flush, after_write, lemma_after_failed_write_wf, lemma_after_write_wf, lemma_with_sector,
    sector,
};
#[cfg(verus_only)]
use tardis_slot::codec::{decode, store_of};
#[cfg(verus_only)]
use tardis_slot::image::cells_view;
#[cfg(verus_only)]
use tardis_slot::model::recover;
#[cfg(verus_only)]
use tardis_slot::refine::{device_step, device_trace, observable, write_step};
use tardis_slot::{commit_traced, BlockDevice, CellId, Epoch, Lba};

verus! {

// ---------------------------------------------------------------------------------------
// Specification
// ---------------------------------------------------------------------------------------
/// Whether the caller's parent store is the store the machine committed under its
/// epoch (or the blank snapshot, epoch 0).
pub open spec fn base_ok(m: Machine, base: SnapshotParts) -> bool {
    base.0.0 == 0 || (m.stores.dom().contains(base.0.0 as nat) && m.stores[base.0.0 as nat]
        == snapshot_store(base))
}

/// The hypothesis of the refinement half of `commit_epoch`: the device refines a
/// machine state that satisfies the invariant, is between commits, and committed the
/// caller's parent store.
pub open spec fn commit_hyp(l: LayoutView, s0: DevState, m0: Machine, base: SnapshotParts) -> bool {
    &&& l.wf()
    &&& s0.wf()
    &&& inv(l.config(), m0)
    &&& refines(l, s0, m0)
    &&& m0.phase is Idle
    &&& base_ok(m0, base)
}

/// Whether some machine state reachable from `m0` covers every image observable in
/// `s`.
pub open spec fn covered(cfg: Config, l: LayoutView, m0: Machine, s: DevState) -> bool {
    exists|m: Machine| #[trigger] obs_refines(l, s, m) && reachable(cfg, m0, m)
}

/// Whether every state of the device trace `ds` is covered.
pub open spec fn all_covered(cfg: Config, l: LayoutView, m0: Machine, ds: Seq<DevState>) -> bool {
    forall|i: int| 0 <= i < ds.len() ==> covered(cfg, l, m0, #[trigger] ds[i])
}

/// The device trace of a commit, its first state the device the commit was given, and
/// the machine state its last state refines.
pub type CommitTrace = (Seq<DevState>, Machine);

/// What `write_blocks` threads through its loop as ghost state: whether the
/// refinement hypothesis holds, the starting machine state and device, the durable
/// bytes after the flush before planning, the plan, the trace so far, the machine
/// state it refines, and the store history.
type BlockGhost = (bool, Machine, DevState, Seq<u8>, Plan, Seq<DevState>, Machine, Map<nat, Store>);

/// What a commit returns when it is acknowledged.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Committed {
    /// The epoch committed.
    pub epoch: Epoch,
    /// Its parent: the epoch of the store the delta was taken against.
    pub parent: Epoch,
    /// The number of arena blocks written.
    pub blocks_written: u64,
}

// ---------------------------------------------------------------------------------------
// Device traces
// ---------------------------------------------------------------------------------------
/// A device step keeps the device well formed and its geometry.
pub proof fn lemma_step_wf(pre: DevState, post: DevState)
    requires
        pre.wf(),
        device_step(pre, post),
    ensures
        post.wf(),
        post.slot_sectors == pre.slot_sectors,
        post.arena_sectors == pre.arena_sectors,
{
    if post == after_flush(pre) {
        tardis_slot::axioms::lemma_after_flush_wf(pre);
    } else if post != pre {
        let (lba, data) = choose|lba: nat, data: Seq<u8>| #[trigger]
            write_step(pre, post, lba, data);
        if post == after_write(pre, lba, data) {
            lemma_after_write_wf(pre, lba, data);
        } else {
            lemma_after_failed_write_wf(pre, post, lba, data);
        }
    }
}

/// Every state of a device trace from a well-formed state is well formed, with the
/// same geometry.
pub proof fn lemma_trace_wf(tr: Seq<DevState>, first: DevState, last: DevState, i: int)
    requires
        device_trace(tr, first, last),
        first.wf(),
        0 <= i < tr.len(),
    ensures
        tr[i].wf(),
        tr[i].slot_sectors == first.slot_sectors,
        tr[i].arena_sectors == first.arena_sectors,
    decreases i,
{
    if i > 0 {
        lemma_trace_wf(tr, first, last, i - 1);
        assert(device_step(tr[i - 1], tr[i - 1 + 1]));
        lemma_step_wf(tr[i - 1], tr[i]);
    }
}

/// Two device traces, one after the other.
pub proof fn lemma_trace_append(
    t1: Seq<DevState>,
    t2: Seq<DevState>,
    a: DevState,
    b: DevState,
    c: DevState,
)
    requires
        device_trace(t1, a, b),
        device_trace(t2, b, c),
    ensures
        device_trace(t1 + t2.skip(1), a, c),
{
    let t = t1 + t2.skip(1);
    assert forall|i: int| 0 <= i < t.len() - 1 implies device_step(#[trigger] t[i], t[i + 1]) by {
        if i < t1.len() - 1 {
            assert(t[i] == t1[i] && t[i + 1] == t1[i + 1]);
        } else if i == t1.len() - 1 {
            assert(t[i] == t1[i] && t[i] == t2[0] && t[i + 1] == t2[1]);
            assert(device_step(t2[0], t2[0int + 1]));
        } else {
            let j = i - t1.len() + 1;
            assert(t[i] == t2[j] && t[i + 1] == t2[j + 1]);
        }
    }
    if t2.len() == 1 {
        assert(t[t.len() - 1] == t1[t1.len() - 1]);
    } else {
        assert(t[t.len() - 1] == t2[t2.len() - 1]);
    }
}

/// One state after another.
pub proof fn lemma_trace_push(t: Seq<DevState>, a: DevState, b: DevState, c: DevState)
    requires
        device_trace(t, a, b),
        device_step(b, c),
    ensures
        device_trace(t.push(c), a, c),
{
    let t2 = t.push(c);
    assert forall|i: int| 0 <= i < t2.len() - 1 implies device_step(
        #[trigger] t2[i],
        t2[i + 1],
    ) by {
        if i < t.len() - 1 {
            assert(t2[i] == t[i] && t2[i + 1] == t[i + 1]);
        }
    }
}

/// Covering is kept by appending a covered trace.
pub proof fn lemma_covered_append(
    cfg: Config,
    l: LayoutView,
    m0: Machine,
    t1: Seq<DevState>,
    t2: Seq<DevState>,
)
    requires
        t2.len() >= 1,
        all_covered(cfg, l, m0, t1),
        all_covered(cfg, l, m0, t2),
    ensures
        all_covered(cfg, l, m0, t1 + t2.skip(1)),
{
    let t = t1 + t2.skip(1);
    assert forall|i: int| 0 <= i < t.len() implies covered(cfg, l, m0, #[trigger] t[i]) by {
        if i < t1.len() {
            assert(t[i] == t1[i]);
        } else {
            assert(t[i] == t2.skip(1)[i - t1.len()]);
            assert(t[i] == t2[i - t1.len() + 1]);
        }
    }
}

// ---------------------------------------------------------------------------------------
// Writing a block
// ---------------------------------------------------------------------------------------
/// Sector `k` of a block value.
fn chunk(value: &[u8], k: usize) -> (r: [u8; 512])
    requires
        value@.len() == 4096,
        k < 8,
    ensures
        r@ == value@.subrange(512 * k as int, 512 * k as int + 512),
{
    let mut out = [0u8;512];
    let mut i: usize = 0;
    while i < 512
        invariant
            i <= 512,
            k < 8,
            value@.len() == 4096,
            out@.len() == 512,
            forall|j: int| 0 <= j < i ==> out@[j] == value@[512 * k + j],
        decreases 512 - i,
    {
        out[i] = value[512 * k + i];
        i += 1;
    }
    assert(out@ =~= value@.subrange(512 * k as int, 512 * k as int + 512));
    out
}

/// Writes `value` to block `b`, one sector at a time, stopping at the first error.
// `k as usize` with `k < 8`.
#[allow(clippy::cast_possible_truncation)]
fn write_block<D: BlockDevice>(dev: &mut D, layout: &Layout, b: u64, value: &[u8]) -> (r: (
    Result<(), EpochError>,
    Ghost<Seq<DevState>>,
))
    requires
        dev_fits(old(dev).view(), layout@),
        (b as nat) < layout@.blocks,
        value@.len() == BLOCK_BYTES,
    ensures
        block_frame(layout@, old(dev).view(), final(dev).view(), b as nat),
        r.0 is Ok ==> block_bytes(final(dev).view().current, layout@, b as nat) == value@,
        r.0 matches Err(e) ==> e is Device,
        device_trace(r.1@, old(dev).view(), final(dev).view()),
        forall|i: int|
            0 <= i < r.1@.len() ==> block_frame(
                layout@,
                old(dev).view(),
                #[trigger] r.1@[i],
                b as nat,
            ),
{
    let ghost l = layout@;
    let ghost s0 = dev.view();
    proof {
        lemma_block_inside(s0, l, b as nat);
        assert(l.block_lba(b as nat) + 8 <= MAX_SECTORS as nat);
        lemma_frame_refl(l, s0, b as nat);
    }
    let base = 2 * layout.slot_sectors() + BLOCK_SECTORS * b;
    let ghost mut tr = seq![s0];
    let mut k: u64 = 0;
    while k < BLOCK_SECTORS
        invariant
            k <= 8,
            s0 == old(dev).view(),
            l == layout@,
            dev_fits(s0, l),
            (b as nat) < l.blocks,
            base as nat == l.block_lba(b as nat),
            base + 8 <= s0.sectors(),
            value@.len() == 4096,
            block_frame(l, s0, dev.view(), b as nat),
            dev_fits(dev.view(), l),
            forall|j: nat|
                j < k ==> #[trigger] sector(dev.view().current, l.block_lba(b as nat) + j)
                    == value@.subrange(512 * j as int, 512 * j as int + 512),
            device_trace(tr, s0, dev.view()),
            forall|i: int| 0 <= i < tr.len() ==> block_frame(l, s0, #[trigger] tr[i], b as nat),
        decreases 8 - k,
    {
        let data = chunk(value, k as usize);
        let lba = base + k;
        let ghost pre = dev.view();
        proof {
            lemma_frame_facts(l, s0, pre, b as nat);
        }
        let res = dev.write_sector(Lba(lba), &data);
        let ghost post = dev.view();
        proof {
            lemma_sector_write(l, s0, pre, post, b as nat, lba as nat, data@, res is Ok);
            lemma_trace_push(tr, s0, pre, post);
            let ghost before = tr;
            tr = tr.push(post);
            assert forall|i: int| 0 <= i < tr.len() implies block_frame(
                l,
                s0,
                #[trigger] tr[i],
                b as nat,
            ) by {
                if i < before.len() {
                    assert(tr[i] == before[i]);
                }
            }
            lemma_frame_facts(l, s0, post, b as nat);
            if res is Ok {
                assert forall|j: nat| j < k + 1 implies #[trigger] sector(
                    post.current,
                    l.block_lba(b as nat) + j,
                ) == value@.subrange(512 * j as int, 512 * j as int + 512) by {
                    if j < k {
                        assert(sector(pre.current, l.block_lba(b as nat) + j) == value@.subrange(
                            512 * j as int,
                            512 * j as int + 512,
                        ));
                    }
                }
            }
        }
        if let Err(e) = res {
            return (Err(EpochError::Device(e)), Ghost(tr));
        }
        k += 1;
    }
    proof {
        lemma_frame_facts(l, s0, dev.view(), b as nat);
        lemma_block_from_sectors(dev.view().current, l, b as nat, value@);
    }
    (Ok(()), Ghost(tr))
}

} // verus!
verus! {

// ---------------------------------------------------------------------------------------
// The machine steps of a commit
// ---------------------------------------------------------------------------------------
/// The state of a commit while it writes blocks: nothing persisted changed since the
/// flush that started it (`p_img`), the slots are quiet with the disk persisted, only
/// sectors of dirty blocks are in flight, and the arena reads back as the machine's
/// `cur`.
pub open spec fn writing(l: LayoutView, p_img: Seq<u8>, s: DevState, m: Machine) -> bool {
    &&& s.wf()
    &&& dev_fits(s, l)
    &&& s.persisted == p_img
    &&& m.slots == (Slots::Quiet { disk: decode(p_img, l.slot_sectors) })
    &&& m.arena == arena_of(p_img, l)
    &&& forall|lba: nat| #[trigger] s.in_flight(lba) ==> dirty_sector(l, m, lba)
    &&& arena_of(s.current, l) == m.cur
}

/// A commit's writing state refines its machine state.
pub proof fn lemma_writing_refines(l: LayoutView, p_img: Seq<u8>, s: DevState, m: Machine)
    requires
        writing(l, p_img, s, m),
    ensures
        refines(l, s, m),
{
    lemma_quiet_obs(l, s, m);
}

/// The plan a computed plan stands for.
pub open spec fn plan_for(
    root: Option<RootImage>,
    base: Snapshot,
    next: Seq<(CellId, Vec<u8>)>,
) -> Plan {
    plan_of(good_of(root), base@.0.0 as nat, snapshot_store(base@), store_of(cells_view(next)))
}

/// The machine state after `Step::Start(p)` from `m`.
pub open spec fn started(cfg: Config, m: Machine, p: Plan) -> Machine {
    Machine {
        slots: Slots::Quiet { disk: view(m.slots) },
        arena: m.cur,
        dirty: Set::empty(),
        phase: Phase::Writing { plan: p, done: 0 },
        stores: m.stores.insert(p.epoch(), p.store),
        reached: reach(cfg, m.reached, view(m.slots)),
        ..m
    }
}

/// Step 1 to 5: reading the root, planning, and the flush that succeeded are
/// `Step::Start` of the plan, and the flushed device is in the writing state.
pub(crate) proof fn lemma_start(
    l: LayoutView,
    s0: DevState,
    m0: Machine,
    root: Option<RootImage>,
    base: Snapshot,
    next: Seq<(CellId, Vec<u8>)>,
    pi: crate::planner::PlanImage,
)
    requires
        commit_hyp(l, s0, m0, base@),
        root is None ==> recover(decode(s0.current, l.slot_sectors)) is None,
        root matches Some(rt) ==> crate::image::root_wf(rt@, l) && rec_root(
            crate::entry::entry_codec(),
            decode(s0.current, l.slot_sectors),
        ) == Some(root_view(rt@)),
        plan_matches(l, root, base, next, pi),
        base@.0.0 < pi.epoch.0,
    ensures
        reachable(l.config(), m0, started(l.config(), m0, plan_for(root, base, next))),
        writing(
            l,
            after_flush(s0).persisted,
            after_flush(s0),
            started(l.config(), m0, plan_for(root, base, next)),
        ),
        base_ok(started(l.config(), m0, plan_for(root, base, next)), base@),
        after_flush(s0).wf(),
{
    let cfg = l.config();
    let p = plan_for(root, base, next);
    let m1 = started(cfg, m0, p);
    let s1 = after_flush(s0);
    if let Some(rt) = root {
        crate::image::lemma_root_view(rt@, l);
        let g = root_view(rt@);
        if g.entries.dom().contains(p.resumed) {
            let i = choose|i: int| 0 <= i < rt@.1.len() && rt@.1[i].epoch.0 as nat == p.resumed;
            assert(rt@.1[i].parent.0 < rt@.1[i].epoch.0);
        }
    }
    assert(crate::machine::start_ok(cfg, m0, p));
    assert(step(cfg, m0, m1, Step::Start(p)));
    lemma_reachable_refl(cfg, m0);
    lemma_reachable_step(cfg, m0, m0, m1, Step::Start(p));
    lemma_flush_refines(l, s0, m1);
    tardis_slot::axioms::lemma_after_flush_wf(s0);
    assert forall|lba: nat| #[trigger] s1.in_flight(lba) implies dirty_sector(l, m1, lba) by {
        let k = choose|k: int| 0 <= k < s1.pending.len() && (#[trigger] s1.pending[k]).0 == lba;
    }
    assert(m1.stores[base@.0.0 as nat] == m0.stores[base@.0.0 as nat]);
}

/// The machine state after one block write of a plan, successful or not.
pub open spec fn wrote(
    m: Machine,
    p: Plan,
    cfg: Config,
    i: nat,
    ok: bool,
    junk: Seq<u8>,
) -> Machine {
    Machine {
        cur: m.cur.update(
            p.writes(cfg)[i as int].0 as int,
            if ok {
                p.writes(cfg)[i as int].1
            } else {
                junk
            },
        ),
        dirty: m.dirty.insert(p.writes(cfg)[i as int].0),
        phase: if ok {
            Phase::Writing { plan: p, done: i + 1 }
        } else {
            Phase::Idle
        },
        ..m
    }
}

/// Step 6: one block write is `Step::WriteOk` or `Step::WriteFailed`, every device
/// state it went through is covered by the machine state after it, and a successful
/// one leaves the writing state.
pub proof fn lemma_write(
    l: LayoutView,
    m0: Machine,
    p_img: Seq<u8>,
    s: DevState,
    m: Machine,
    p: Plan,
    i: nat,
    bt: Seq<DevState>,
    s2: DevState,
    ok: bool,
)
    requires
        writing(l, p_img, s, m),
        reachable(l.config(), m0, m),
        m.phase == (Phase::Writing { plan: p, done: i }),
        i < p.writes(l.config()).len(),
        p.writes(l.config())[i as int].0 < l.blocks,
        device_trace(bt, s, s2),
        forall|k: int|
            0 <= k < bt.len() ==> block_frame(
                l,
                s,
                #[trigger] bt[k],
                p.writes(l.config())[i as int].0,
            ),
        ok ==> block_bytes(s2.current, l, p.writes(l.config())[i as int].0) == p.writes(
            l.config(),
        )[i as int].1,
    ensures
        ({
            let junk = block_bytes(s2.current, l, p.writes(l.config())[i as int].0);
            let m2 = wrote(m, p, l.config(), i, ok, junk);
            &&& reachable(l.config(), m0, m2)
            &&& all_covered(l.config(), l, m0, bt)
            &&& ok ==> writing(l, p_img, s2, m2)
            &&& refines(l, s2, m2)
        }),
{
    let cfg = l.config();
    let b = p.writes(cfg)[i as int].0;
    let junk = block_bytes(s2.current, l, b);
    let m2 = wrote(m, p, cfg, i, ok, junk);
    let st = if ok {
        Step::WriteOk
    } else {
        Step::WriteFailed(junk)
    };
    assert(step(cfg, m, m2, st));
    lemma_reachable_step(cfg, m0, m, m2, st);
    lemma_block_inside(s, l, b);
    // Every state of the block write is covered by the state after it.
    assert forall|k: int| 0 <= k < bt.len() implies covered(cfg, l, m0, #[trigger] bt[k]) by {
        let t = bt[k];
        lemma_frame_facts(l, s, t, b);
        assert forall|lba: nat| #[trigger] t.in_flight(lba) implies dirty_sector(l, m2, lba) by {
            if !s.in_flight(lba) {
                assert(in_block(l, b, lba));
                let j = (lba - l.block_lba(b)) as nat;
                assert(lba == l.block_lba(b) + j);
            }
        }
        lemma_quiet_obs(l, t, m2);
    }
    // The state the write returned in.
    assert(bt[bt.len() - 1] == s2);
    lemma_frame_facts(l, s, s2, b);
    assert forall|lba: nat| #[trigger] s2.in_flight(lba) implies dirty_sector(l, m2, lba) by {
        if !s.in_flight(lba) {
            assert(in_block(l, b, lba));
            let j = (lba - l.block_lba(b)) as nat;
            assert(lba == l.block_lba(b) + j);
        }
    }
    assert(arena_of(s2.current, l) =~= m2.cur) by {
        assert forall|x: int| 0 <= x < l.blocks implies arena_of(s2.current, l)[x] == m2.cur[x] by {
            if x != b {
                lemma_block_inside(s, l, x as nat);
                assert forall|k: nat| k < 8 implies #[trigger] sector(
                    s2.current,
                    l.block_lba(x as nat) + k,
                ) == sector(s.current, l.block_lba(x as nat) + k) by {
                    assert(!in_block(l, b, l.block_lba(x as nat) + k)) by {
                        if x < b {
                            assert(l.block_lba(x as nat) + 8 <= l.block_lba(b)) by (nonlinear_arith)
                                requires
                                    x < b,
                                    l.block_lba(x as nat) == 2 * l.slot_sectors + 8 * x,
                                    l.block_lba(b) == 2 * l.slot_sectors + 8 * b,
                            ;
                        } else {
                            assert(l.block_lba(b) + 8 <= l.block_lba(x as nat)) by (nonlinear_arith)
                                requires
                                    x > b,
                                    l.block_lba(x as nat) == 2 * l.slot_sectors + 8 * x,
                                    l.block_lba(b) == 2 * l.slot_sectors + 8 * b,
                            ;
                        }
                    }
                }
                lemma_block_by_sectors(s2.current, s.current, l, x as nat);
            }
        }
    }
    lemma_quiet_obs(l, s2, m2);
}

/// The machine state after `Step::FlushBlocks`.
pub open spec fn flushed(m: Machine, p: Plan) -> Machine {
    Machine { arena: m.cur, dirty: Set::empty(), phase: Phase::Written { plan: p }, ..m }
}

/// Step 7: the flush after the block writes is `Step::FlushBlocks`.
pub proof fn lemma_flush_blocks(
    l: LayoutView,
    m0: Machine,
    p_img: Seq<u8>,
    s: DevState,
    m: Machine,
    p: Plan,
)
    requires
        writing(l, p_img, s, m),
        reachable(l.config(), m0, m),
        m.phase == (Phase::Writing { plan: p, done: p.writes(l.config()).len() }),
    ensures
        reachable(l.config(), m0, flushed(m, p)),
        refines(l, after_flush(s), flushed(m, p)),
        after_flush(s).wf(),
        after_flush(s).pending.len() == 0,
        decode(after_flush(s).persisted, l.slot_sectors) == view(m.slots),
{
    let m2 = flushed(m, p);
    lemma_reachable_step(l.config(), m0, m, m2, Step::FlushBlocks);
    lemma_quiet_obs(l, s, m);
    lemma_flush_refines(l, s, m2);
}

/// Step 8, not acknowledged: the commit of the root left `s3`, every state on the way is
/// covered by the machine state after `Step::SlotFailed` of what it reads back.
pub proof fn lemma_slot_failed(
    l: LayoutView,
    m0: Machine,
    s2: DevState,
    m: Machine,
    p: Plan,
    s3: DevState,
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
        tardis_slot::refine::crash_safe(s2, s3, p.checkpoint(l.config())),
        s3.wf(),
        s3.slot_sectors == s2.slot_sectors,
        s3.arena_sectors == s2.arena_sectors,
    ensures
        ({
            let v = decode(s3.current, l.slot_sectors);
            let m3 = Machine {
                slots: Slots::Pending {
                    from: view(m.slots),
                    next: p.checkpoint(l.config()),
                    view: v,
                },
                phase: Phase::Idle,
                ..m
            };
            &&& reachable(l.config(), m0, m3)
            &&& refines(l, s3, m3)
            &&& covered(l.config(), l, m0, s3)
        }),
{
    let cfg = l.config();
    let next = p.checkpoint(cfg);
    let v = decode(s3.current, l.slot_sectors);
    let m3 = Machine {
        slots: Slots::Pending { from: view(m.slots), next, view: v },
        phase: Phase::Idle,
        ..m
    };
    tardis_slot::refine::lemma_quiescent_images(s2);
    assert(observable(s3, s3.current));
    lemma_slot_images(l, s2, s3, next, s3.current);
    assert(tardis_slot::refine::disk_of(s2) == view(m.slots));
    assert(step(cfg, m, m3, Step::SlotFailed(v)));
    lemma_reachable_step(cfg, m0, m, m3, Step::SlotFailed(v));
    assert forall|c: Seq<u8>| #[trigger] observable(s3, c) implies crate::refinement::crash_ok(
        l,
        m3,
        c,
    ) by {
        lemma_slot_images(l, s2, s3, next, c);
    }
}

/// Step 8, acknowledged: `Step::SlotOk` of the disk persisted.
pub proof fn lemma_slot_ok(
    l: LayoutView,
    m0: Machine,
    s2: DevState,
    m: Machine,
    p: Plan,
    s3: DevState,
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
        tardis_slot::refine::commit_post(s2, s3, p.checkpoint(l.config()), true),
    ensures
        ({
            let d = tardis_slot::refine::disk_of(s3);
            let m3 = Machine {
                slots: Slots::Quiet { disk: d },
                phase: Phase::Idle,
                reached: m.reached.insert(p.epoch()),
                acks: m.acks.insert(p.epoch()),
                acked: p.epoch(),
                ..m
            };
            &&& reachable(l.config(), m0, m3)
            &&& refines(l, s3, m3)
        }),
{
    let cfg = l.config();
    let next = p.checkpoint(cfg);
    let d = tardis_slot::refine::disk_of(s3);
    let m3 = Machine {
        slots: Slots::Quiet { disk: d },
        phase: Phase::Idle,
        reached: m.reached.insert(p.epoch()),
        acks: m.acks.insert(p.epoch()),
        acked: p.epoch(),
        ..m
    };
    tardis_slot::refine::lemma_quiescent_images(s2);
    tardis_slot::refine::lemma_quiescent_images(s3);
    assert(observable(s3, s3.current));
    lemma_slot_images(l, s2, s3, next, s3.current);
    assert(tardis_slot::refine::disk_of(s2) == view(m.slots));
    assert(step(cfg, m, m3, Step::SlotOk(d)));
    lemma_reachable_step(cfg, m0, m, m3, Step::SlotOk(d));
    assert forall|c: Seq<u8>| #[trigger] observable(s3, c) implies crate::refinement::crash_ok(
        l,
        m3,
        c,
    ) by {
        lemma_slot_images(l, s2, s3, next, c);
        if c != s3.current {
            tardis_slot::axioms::lemma_quiescent_crash_is_identity(s3, c);
        }
    }
}

} // verus!
verus! {

// ---------------------------------------------------------------------------------------
// The commit
// ---------------------------------------------------------------------------------------
/// Steps 6 and 7 of a commit: writes the plan's blocks in order, then flushes. Stops
/// at the first error; a failed flush is `Step::Abort`.
fn write_blocks<D: BlockDevice>(
    dev: &mut D,
    layout: &Layout,
    writes: &[(u64, Vec<u8>)],
    Ghost(g): Ghost<BlockGhost>,
) -> (r: (Result<(), EpochError>, Ghost<CommitTrace>))
    requires
        old(dev).view().wf(),
        dev_fits(old(dev).view(), layout@),
        forall|i: int|
            0 <= i < writes@.len() ==> (#[trigger] writes@[i]).0 < layout@.blocks
                && writes@[i].1@.len() == BLOCK_BYTES,
        g.0 ==> writing_at(
            layout@,
            g.1,
            g.2,
            g.3,
            g.4,
            writes_view(writes@),
            0,
            g.5,
            g.6,
            old(dev).view(),
            g.7,
        ),
    ensures
        final(dev).view().wf(),
        final(dev).view().slot_sectors == old(dev).view().slot_sectors,
        r.0 is Ok ==> final(dev).view().pending.len() == 0,
        r.0 matches Err(e) ==> e is Device,
        g.0 ==> (r.0 is Ok ==> written(
            layout@,
            g.1,
            g.2,
            g.4,
            r.1@.0,
            r.1@.1,
            final(dev).view(),
            g.7,
        )),
        g.0 ==> (r.0 is Err ==> stopped(layout@, g.1, g.2, r.1@.0, r.1@.1, final(dev).view(), g.7)),
{
    let ghost (h, m0, s0, p_img, p, ds_in, m_in, stores) = g;
    let ghost l = layout@;
    let ghost ws = writes_view(writes@);
    let ghost mut ds = ds_in;
    let ghost mut m = m_in;
    let n = writes.len();
    let mut i: usize = 0;
    while i < n
        invariant
            l == layout@,
            n == writes@.len(),
            ws == writes_view(writes@),
            i <= n,
            (h, m0, s0, p_img, p, ds_in, m_in, stores) == g,
            dev.view().wf(),
            dev_fits(dev.view(), l),
            dev.view().slot_sectors == old(dev).view().slot_sectors,
            forall|x: int|
                0 <= x < writes@.len() ==> (#[trigger] writes@[x]).0 < l.blocks
                    && writes@[x].1@.len() == BLOCK_BYTES,
            h ==> writing_at(l, m0, s0, p_img, p, ws, i as nat, ds, m, dev.view(), stores),
        decreases n - i,
    {
        let b = writes[i].0;
        let ghost s = dev.view();
        let (res, Ghost(bt)) = write_block(dev, layout, b, writes[i].1.as_slice());
        let ghost s2 = dev.view();
        proof {
            lemma_frame_facts(l, s, s2, b as nat);
            if h {
                assert(ws[i as int] == (b as nat, writes@[i as int].1@));
                let r = lemma_next_block(
                    l,
                    m0,
                    s0,
                    p_img,
                    p,
                    ws,
                    i as nat,
                    ds,
                    m,
                    s,
                    stores,
                    bt,
                    s2,
                    res is Ok,
                );
                ds = r.0;
                m = r.1;
            }
        }
        if let Err(e) = res {
            return (Err(e), Ghost((ds, m)));
        }
        i += 1;
    }
    let ghost sw = dev.view();
    if let Err(e) = dev.flush() {
        proof {
            if h {
                m = lemma_abort(l, m0, s0, p_img, p, ws, i as nat, ds, m, sw, stores);
            }
        }
        return (Err(EpochError::Device(e)), Ghost((ds, m)));
    }
    proof {
        tardis_slot::axioms::lemma_after_flush_wf(sw);
        if h {
            let r = lemma_blocks_flushed(l, m0, s0, p_img, p, ws, ds, m, sw, stores);
            ds = r.0;
            m = r.1;
        }
    }
    (Ok(()), Ghost((ds, m)))
}

/// Commits `next` as a new epoch on top of `base`, the store it was derived from.
///
/// `base` is the snapshot recovery returned or the last commit left. Writes only the cells whose
/// bytes differ from `base`'s (all of them when the root no longer retains `base`'s
/// epoch), each to the lowest free block, then commits the new root through
/// `tardis-slot`. On success `base` becomes the store committed.
///
/// The protocol is ADR 0002's: read the root back, plan (pure; a plan that cannot be
/// made returns before the device is touched), flush, write the blocks, flush, commit
/// the root. A failed request ends the commit; the next commit, in this boot or the
/// next, plans on what the device then reads back.
///
/// # Errors
///
/// The errors of [`read_root`] and of planning (wrong cells, a value that is not one
/// block, no epoch left, a `base` newer than the root), [`EpochError::Device`] when a
/// flush or a block write fails, and [`EpochError::Slot`] when the commit of the root
/// fails. Only `Ok` is an acknowledgement.
pub fn commit_epoch<D: BlockDevice>(
    dev: &mut D,
    layout: &Layout,
    base: &mut Snapshot,
    next: Vec<(CellId, Vec<u8>)>,
) -> (r: Result<Committed, EpochError>)
    requires
        old(dev).view().wf(),
        layout@.wf(),
    ensures
        final(dev).view().wf(),
        r matches Ok(c) ==> final(base)@ == (c.epoch, next@),
        r is Err ==> final(base)@ == old(base)@,
        r matches Err(EpochError::Slot(e)) ==> !(e is TooLarge),
{
    commit_epoch_traced(dev, layout, base, next, Ghost(vstd::pervasive::arbitrary())).0
}

/// [`commit_epoch`] with the refinement half of lemma 9 in its postcondition.
///
/// When the device refines the machine state `m0` (`steps::hyp`, which is `commit_hyp`), the
/// commit has `finished`: the device trace of the commit is returned, every state of it
/// is covered by a machine state reachable from `m0`, and the device left refines a
/// reachable machine state that satisfies the hypothesis again with the new base, so
/// commits chain (`steps::lemma_finished`). An acknowledged commit is acknowledged by
/// that machine state, which holds the store committed under the epoch.
pub fn commit_epoch_traced<D: BlockDevice>(
    dev: &mut D,
    layout: &Layout,
    base: &mut Snapshot,
    next: Vec<(CellId, Vec<u8>)>,
    Ghost(m0): Ghost<Machine>,
) -> (r: (Result<Committed, EpochError>, Ghost<CommitTrace>))
    requires
        old(dev).view().wf(),
        layout@.wf(),
    ensures
        final(dev).view().wf(),
        r.0 matches Ok(c) ==> final(base)@ == (c.epoch, next@),
        r.0 is Err ==> final(base)@ == old(base)@,
        r.0 matches Err(EpochError::Slot(e)) ==> !(e is TooLarge),
        hyp(layout@, old(dev).view(), m0, old(base)@) ==> finished(
            layout@,
            m0,
            old(dev).view(),
            final(base)@,
            r.1@.0,
            r.1@.1,
            final(dev).view(),
        ),
        hyp(layout@, old(dev).view(), m0, old(base)@) ==> (r.0 matches Ok(c) ==> {
            &&& r.1@.1.acks.contains(c.epoch.0 as nat)
            &&& r.1@.1.acked == c.epoch.0 as nat
            &&& r.1@.1.stores[c.epoch.0 as nat] == store_of(cells_view(next@))
        }),
{
    let ghost l = layout@;
    let ghost s0 = dev.view();
    let ghost h = hyp(l, s0, m0, base@);
    let ghost untouched = (seq![s0], m0);
    proof {
        if h {
            lemma_untouched(l, s0, m0, base@);
        }
    }
    if let Err(e) = check_geometry(dev, layout) {
        return (Err(e), Ghost(untouched));
    }
    let root: Option<RootImage> = match read_root(dev, layout) {
        Ok(root) => root,
        Err(e) => {
            return (Err(e), Ghost(untouched));
        },
    };
    let plan = match plan_commit(layout, &root, base, next.as_slice()) {
        Ok(plan) => plan,
        Err(e) => {
            return (Err(e), Ghost(untouched));
        },
    };
    let ghost p = plan_for(root, *base, next@);
    proof {
        crate::planner::lemma_checkpoint_fits_slot(l, p, root);
    }
    // Step 2: what the plan was made from becomes durable, or nothing happens.
    if let Err(e) = dev.flush() {
        return (Err(EpochError::Device(e)), Ghost(untouched));
    }
    let ghost s1 = dev.view();
    let ghost mut ds = seq![s0];
    let ghost mut m1 = m0;
    proof {
        tardis_slot::axioms::lemma_after_flush_wf(s0);
        if h {
            let r = lemma_begin(l, s0, m0, root, *base, next@, plan);
            ds = r.0;
            m1 = r.1;
        }
    }
    let ghost stores = m1.stores;
    // Steps 6 and 7: the block writes, then the flush that makes them durable.
    let (res, g) = write_blocks(
        dev,
        layout,
        &plan.writes,
        Ghost((h, m0, s0, s1.persisted, p, ds, m1, stores)),
    );
    if let Err(e) = res {
        proof {
            if h {
                lemma_stopped_finished(l, m0, s0, base@, g@.0, g@.1, dev.view(), m1, base@);
            }
        }
        return (Err(e), g);
    }
    let ghost s2 = dev.view();
    // Step 8: the commit of the new root.
    let (res, Ghost(ct)) = commit_traced(dev, &plan.checkpoint);
    let ghost s3 = dev.view();
    let ghost old_base = base@;
    let ghost mut fin = g@;
    proof {
        if h {
            fin = lemma_root_committed(l, m0, s0, p, g@.0, g@.1, s2, stores, ct, s3, res is Ok);
        }
    }
    match res {
        Ok(()) => {
            let done = Committed {
                epoch: plan.epoch,
                parent: plan.parent,
                blocks_written: plan.writes.len() as u64,
            };
            *base = Snapshot::from_parts(plan.epoch, next);
            proof {
                if h {
                    lemma_end(l, m0, s0, base@, fin.0, fin.1, s3, old_base);
                }
            }
            (Ok(done), Ghost(fin))
        },
        Err(e) => {
            proof {
                if h {
                    lemma_end(l, m0, s0, base@, fin.0, fin.1, s3, old_base);
                }
            }
            (Err(EpochError::Slot(e)), Ghost(fin))
        },
    }
}

} // verus!

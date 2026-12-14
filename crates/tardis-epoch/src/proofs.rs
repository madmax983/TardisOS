//! The invariant is kept by every step (lemma 4), and what follows from it (lemmas 5 to
//! 7).
//!
//! | Lemma | Gives |
//! |---|---|
//! | `retained_epochs_stable` | the spine: every step keeps `inv`, and no step changes what an epoch retained before and after reads as |
//! | `commit_reads_back` | J1 and J2 at the commit point: the new entry reads as the new store, the kept ones as before |
//! | `reads_back_anywhere` | J1 and J3 at every instant of any trace, for every disk and arena a crash or a read can find, a retry after a failed commit included |
//! | `retention_window` | J4 |
//! | `past_boot_extends` | J7 |
//! | `epochs_never_regress`, `acknowledged_epochs_stay_durable` | `tardis-slot`'s lemmas 4 and 5 (`epochs_monotone`, `ack_implies_durable`) for the epoch machine |
use vstd::prelude::*;

#[cfg(verus_only)]
use crate::alloc::{alloc_fits, alloc_is_free_and_total, index_of, lemma_index_of, placement};
#[cfg(verus_only)]
use crate::delta::{delta_apply, lemma_delta_from_empty};
#[cfg(verus_only)]
use crate::machine::*;
#[cfg(verus_only)]
use crate::plan::{lemma_plan_fits, Config, Plan};
#[cfg(verus_only)]
use crate::retain::{
    is_max, last_k, lemma_last_k_basic, lemma_last_k_window, lemma_max_exists, lemma_max_is,
    lemma_retain_tracks, max_of,
};
#[cfg(verus_only)]
use crate::root::*;
#[cfg(verus_only)]
use tardis_slot::algebra::{apply, CellId};
#[cfg(verus_only)]
use tardis_slot::model::{
    commit_pre, commit_step, epoch_of, get, history, other, recover, run_history, run_step,
    Checkpoint, Disk, Run, Slot, Which,
};
#[cfg(verus_only)]
use tardis_slot::proofs::{
    ack_implies_durable, commit_step_recovers, epochs_monotone, recover_is_max,
};
#[cfg(verus_only)]
use tardis_slot::refine::commit_outcome;

verus! {

// ---------------------------------------------------------------------------------------
// Facts about one state
// ---------------------------------------------------------------------------------------
/// The newest epoch of a sound root is the largest epoch that reached its commit point,
/// and the epoch `tardis-slot` recovers.
pub proof fn lemma_sound_newest(cfg: Config, m: Machine, r: Root, reached: Set<nat>)
    requires
        cfg.wf(),
        sound(cfg, m, r, reached),
    ensures
        reached.len() > 0,
        newest(r) == max_of(reached),
        reached.contains(newest(r)),
        r.entries.dom().contains(newest(r)),
        forall|x: nat| #[trigger] reached.contains(x) ==> x <= newest(r),
        forall|ep: nat| #[trigger] r.entries.dom().contains(ep) ==> reached.contains(ep),
{
    lemma_last_k_basic(reached, cfg.k);
    if reached.len() == 0 {
        assert(r.entries.dom().len() == 0);
    }
    lemma_max_exists(reached);
    let m0 = max_of(reached);
    assert(is_max(r.entries.dom(), m0));
    lemma_max_is(r.entries.dom(), m0);
}

/// The good root's newest epoch is what `tardis-slot` recovers from the durable disk.
pub proof fn lemma_good_epoch(cfg: Config, m: Machine)
    requires
        inv(cfg, m),
    ensures
        good(cfg, m) matches Some(g) ==> epoch_of(recover(durable(m.slots))) == newest(g),
        good(cfg, m) is None ==> epoch_of(recover(durable(m.slots))) == 0,
        forall|x: nat| #[trigger]
            m.reached.contains(x) ==> x <= epoch_of(recover(durable(m.slots))),
        m.acked <= epoch_of(recover(durable(m.slots))),
{
    if good(cfg, m) is Some {
        let g = good(cfg, m).unwrap();
        lemma_root_of_shape(cfg.codec, recover(durable(m.slots)).unwrap());
        lemma_sound_newest(cfg, m, g, m.reached);
        if m.acked != 0 {
            assert(m.reached.contains(m.acked));
        }
    } else {
        if m.acked != 0 {
            assert(m.reached.contains(m.acked));
        }
    }
}

/// A root stays sound in a machine whose arena agrees on the root's blocks, whose
/// stores agree on its epochs, and which has no write pending to its blocks.
pub proof fn lemma_sound_frame(cfg: Config, m: Machine, m2: Machine, r: Root, reached: Set<nat>)
    requires
        sound(cfg, m, r, reached),
        agree_on(m.arena, m2.arena, referenced(r)),
        forall|ep: nat| #[trigger]
            r.entries.dom().contains(ep) ==> m2.stores.dom().contains(ep) && m2.stores[ep]
                == m.stores[ep],
        referenced(r).disjoint(m2.dirty),
    ensures
        sound(cfg, m2, r, reached),
{
    block_write_frames_root(r, m.arena, m2.arena);
}

/// Whether recovering from the disk `d` in machine `m` gives a root that is sound once
/// `d` is durable, holds the good root's entries for the epochs they share, and keeps
/// the acknowledged epochs among those that reached their commit point.
pub open spec fn resolves(cfg: Config, m: Machine, d: Disk) -> bool {
    &&& match rec_root(cfg.codec, d) {
        None => recover(d) is None && reach(cfg, m.reached, d) == Set::<nat>::empty(),
        Some(r) => {
            &&& sound(cfg, m, r, reach(cfg, m.reached, d))
            &&& reach(cfg, m.reached, d).len() > 0
            &&& forall|ep: nat| #[trigger]
                r.entries.dom().contains(ep) ==> (good(cfg, m) matches Some(g) ==> (
                g.entries.dom().contains(ep) ==> r.entries[ep] == g.entries[ep]))
        },
    }
    &&& m.acks.subset_of(reach(cfg, m.reached, d))
    &&& m.reached.subset_of(reach(cfg, m.reached, d))
}

/// Every disk a crash can leave, and the disk reads return, recover the good root or,
/// after a failed slot commit, the root it was committing; either is sound.
pub proof fn lemma_resolve(cfg: Config, m: Machine, d: Disk)
    requires
        inv(cfg, m),
        slot_outcome(m.slots, d) || d == view(m.slots),
    ensures
        resolves(cfg, m, d),
        recover(d) == recover(durable(m.slots)) || (m.slots matches Slots::Pending { next, .. }
            && recover(d) == Some(next)),
{
    match m.slots {
        Slots::Quiet { disk } => {
            assert(d == disk);
            if let Some(g) = good(cfg, m) {
                lemma_sound_newest(cfg, m, g, m.reached);
                assert(reach(cfg, m.reached, d) =~= m.reached);
            }
        },
        Slots::Pending { from, next, view } => {
            assert(commit_outcome(from, d, next));
            let alt = root_of(cfg.codec, next).unwrap();
            if d != from {
                let t = choose|t: Which| #[trigger]
                    commit_pre(from, t, next) && commit_step(from, d, t, next);
                commit_step_recovers(from, d, t, next);
            }
            if recover(d) == recover(from) {
                if let Some(g) = good(cfg, m) {
                    lemma_sound_newest(cfg, m, g, m.reached);
                    assert(reach(cfg, m.reached, d) =~= m.reached);
                }
            } else {
                assert(recover(d) == Some(next));
                lemma_root_of_shape(cfg.codec, next);
                assert(reach(cfg, m.reached, d) == m.reached.insert(next.epoch));
                assert forall|ep: nat| #[trigger] alt.entries.dom().contains(ep) implies (good(
                    cfg,
                    m,
                ) matches Some(g) ==> (g.entries.dom().contains(ep) ==> alt.entries[ep]
                    == g.entries[ep])) by {
                    if ep == next.epoch {
                        if let Some(g) = good(cfg, m) {
                            lemma_sound_newest(cfg, m, g, m.reached);
                            if g.entries.dom().contains(ep) {
                                assert(m.reached.contains(ep));
                            }
                        }
                    }
                }
            }
        },
    }
}

/// The writes of a planned commit go to distinct blocks inside the arena that the good
/// root does not refer to, one per changed cell.
pub proof fn lemma_plan_writes(cfg: Config, m: Machine, p: Plan)
    requires
        inv(cfg, m),
        plan_ok(cfg, m, p),
    ensures
        alloc_fits(p.good_root(), p.delta(), cfg.blocks),
        p.writes(cfg).len() == p.delta().dom().len(),
        forall|i: int|
            0 <= i < p.writes(cfg).len() ==> #[trigger] p.writes(cfg)[i].0 < cfg.blocks
                && !referenced(p.good_root()).contains(p.writes(cfg)[i].0),
        forall|i: int, j: int|
            #![trigger p.writes(cfg)[i], p.writes(cfg)[j]]
            0 <= i < p.writes(cfg).len() && 0 <= j < p.writes(cfg).len() && i != j ==> p.writes(
                cfg,
            )[i].0 != p.writes(cfg)[j].0,
        forall|c: CellId| #[trigger]
            p.delta().dom().contains(c) ==> 0 <= index_of(p.delta(), c) < p.writes(cfg).len()
                && p.writes(cfg)[index_of(p.delta(), c)] == (
                placement(p.good_root(), p.delta(), cfg.blocks, c),
                p.delta()[c],
            ),
{
    if let Some(g) = p.good {
        assert(p.good_root() == g);
    } else {
        assert(p.good_root().entries.dom() =~= Set::<nat>::empty());
    }
    lemma_plan_fits(cfg, p);
    alloc_is_free_and_total(p.good_root(), p.delta(), cfg.blocks, cfg.k, cfg.cells.len());
}

/// The epochs of the good root, or none, are the last K that reached their commit
/// point; the new epoch is above every one of those.
pub proof fn lemma_plan_epochs(cfg: Config, m: Machine, p: Plan)
    requires
        inv(cfg, m),
        plan_ok(cfg, m, p),
    ensures
        p.good_root().entries.dom() == last_k(m.reached, cfg.k),
        forall|x: nat| #[trigger] m.reached.contains(x) ==> x < p.epoch(),
        p.kept(cfg) == last_k(m.reached.insert(p.epoch()), cfg.k),
        p.kept(cfg).contains(p.epoch()),
        p.kept(cfg).len() <= cfg.k,
        forall|ep: nat| #[trigger]
            p.kept(cfg).contains(ep) && ep != p.epoch() ==> p.good_root().entries.dom().contains(
                ep,
            ),
        newest(p.root(cfg)) == p.epoch(),
        p.epoch() > epoch_of(recover(durable(m.slots))),
        p.epoch() >= 1,
        p.resumed < p.epoch(),
{
    let n = p.epoch();
    if let Some(g) = p.good {
        lemma_sound_newest(cfg, m, g, m.reached);
        lemma_good_epoch(cfg, m);
    } else {
        assert(p.good_root().entries.dom() =~= Set::<nat>::empty());
        assert(m.reached.len() == 0);
    }
    lemma_retain_tracks(m.reached, cfg.k, n);
    let s = m.reached.insert(n);
    lemma_last_k_basic(s, cfg.k);
    assert(is_max(s, n));
    lemma_max_is(s, n);
    lemma_last_k_basic(p.good_root().entries.dom().insert(n), cfg.k);
    let r2 = p.root(cfg);
    assert(r2.entries.dom() == p.kept(cfg));
    assert(is_max(r2.entries.dom(), n));
    lemma_max_is(r2.entries.dom(), n);
}

/// The core of the commit: once the blocks of a plan are durable, the plan's root is
/// sound with its epoch counted as reached, its new entry reads as the new store, the
/// new store is the resumed store with the delta applied, its kept entries are the
/// good root's, and its checkpoint decodes back to it.
pub proof fn lemma_plan_root(cfg: Config, m: Machine, p: Plan)
    requires
        inv(cfg, m),
        m.phase == (Phase::Written { plan: p }),
    ensures
        sound(cfg, m, p.root(cfg), m.reached.insert(p.epoch())),
        forall|x: nat| #[trigger] m.reached.contains(x) ==> x < p.epoch(),
        p.root(cfg).entries.dom().contains(p.epoch()),
        p.root(cfg).entries[p.epoch()] == p.entry(cfg),
        read(m.arena, p.entry(cfg)) == Some(p.store),
        p.store == apply(p.base, p.delta()),
        forall|ep: nat| #[trigger]
            p.root(cfg).entries.dom().contains(ep) && ep != p.epoch() ==> (good(
                cfg,
                m,
            ) matches Some(g) && g.entries.dom().contains(ep) && p.root(cfg).entries[ep]
                == g.entries[ep]),
        root_of(cfg.codec, p.checkpoint(cfg)) == Some(p.root(cfg)),
        p.checkpoint(cfg).epoch == p.epoch(),
        p.epoch() > epoch_of(recover(durable(m.slots))),
{
    let n = p.epoch();
    let r2 = p.root(cfg);
    let g = p.good_root();
    let d = p.delta();
    let e = p.entry(cfg);
    lemma_plan_epochs(cfg, m, p);
    lemma_plan_writes(cfg, m, p);
    // The delta, and why an unchanged cell holds the resumed store's value.
    if p.good is Some && g.entries.dom().contains(p.resumed) {
        assert(g == good(cfg, m).unwrap());
        assert(p.base.dom() == cfg.cells);
        delta_apply(p.base, p.store);
    } else {
        lemma_delta_from_empty(p.store);
    }
    // The new entry reads as the new store.
    assert forall|c: CellId| #[trigger] e.cells.dom().contains(c) implies ref_ok(
        m.arena,
        e.cells[c],
    ) && m.arena[e.cells[c].block as int] == p.store[c] && e.cells[c].block < cfg.blocks by {
        if d.dom().contains(c) {
            let i = index_of(d, c);
            assert(p.writes(cfg)[i] == (placement(g, d, cfg.blocks, c), d[c]));
            assert(m.arena[p.writes(cfg)[i].0 as int] == p.writes(cfg)[i].1);
        } else {
            let gr = g.entries[p.resumed];
            assert(read(m.arena, gr) == Some(p.base));
            assert(gr.cells.dom().contains(c));
            assert(ref_ok(m.arena, gr.cells[c]));
            assert(Map::new(gr.cells.dom(), |c2: CellId| m.arena[gr.cells[c2].block as int])[c]
                == m.arena[gr.cells[c].block as int]);
        }
    }
    assert(read(m.arena, e).unwrap() =~= p.store);
    // The root's shape.
    assert forall|ep: nat| #[trigger] r2.entries.dom().contains(ep) implies {
        &&& ep >= 1
        &&& r2.entries[ep].parent < ep
        &&& r2.entries[ep].epoch == ep
        &&& r2.entries[ep].cells.dom() == cfg.cells
        &&& forall|c: CellId| #[trigger]
            r2.entries[ep].cells.dom().contains(c) ==> r2.entries[ep].cells[c].block < cfg.blocks
        &&& m.stores.dom().contains(ep)
        &&& m.stores[ep].dom() == cfg.cells
        &&& read(m.arena, r2.entries[ep]) == Some(m.stores[ep])
    } by {
        if ep != n {
            assert(g.entries.dom().contains(ep));
            assert(r2.entries[ep] == g.entries[ep]);
        }
    }
    assert(referenced(r2).disjoint(m.dirty));
    assert(r2.entries.dom().len() > 0);
    lemma_root_decodes(cfg.codec, r2);
}

// ---------------------------------------------------------------------------------------
// Each step keeps the invariant
// ---------------------------------------------------------------------------------------
/// `Step::Abort` keeps the invariant.
pub proof fn lemma_step_abort(cfg: Config, m: Machine, m2: Machine)
    requires
        inv(cfg, m),
        step(cfg, m, m2, Step::Abort),
    ensures
        inv(cfg, m2),
{
    assert(good(cfg, m2) == good(cfg, m));
}

/// `Step::Start` keeps the invariant: the flush makes the root that reads return
/// durable before anything is planned on it.
pub proof fn lemma_step_start(cfg: Config, m: Machine, m2: Machine, p: Plan)
    requires
        inv(cfg, m),
        step(cfg, m, m2, Step::Start(p)),
    ensures
        inv(cfg, m2),
        good(cfg, m2) == rec_root(cfg.codec, view(m.slots)),
        p.good == good(cfg, m2),
{
    let d = view(m.slots);
    lemma_resolve(cfg, m, d);
    assert(good(cfg, m2) == rec_root(cfg.codec, d));
    let n = p.epoch();
    if let Some(r) = rec_root(cfg.codec, d) {
        lemma_sound_newest(cfg, m, r, m2.reached);
        assert forall|b: nat| #[trigger]
            referenced(r).contains(b) && b < m.arena.len() implies m2.arena[b as int]
            == m.arena[b as int] by {
            assert(!m.dirty.contains(b));
        }
        assert forall|ep: nat| #[trigger]
            r.entries.dom().contains(ep) implies m2.stores.dom().contains(ep) && m2.stores[ep]
            == m.stores[ep] by {
            assert(m2.reached.contains(ep));
            assert(ep != n);
        }
        lemma_sound_frame(cfg, m, m2, r, m2.reached);
        assert(p.resumed != n);
    }
    assert(m2.acks.subset_of(m2.reached));
}

/// `Step::WriteOk` and `Step::WriteFailed` keep the invariant: the block written is free
/// in the good root.
pub proof fn lemma_step_write(cfg: Config, m: Machine, m2: Machine, s: Step)
    requires
        inv(cfg, m),
        s is WriteOk || s is WriteFailed,
        step(cfg, m, m2, s),
    ensures
        inv(cfg, m2),
        good(cfg, m2) == good(cfg, m),
{
    let p = m.phase->Writing_plan;
    let done = m.phase->Writing_done;
    lemma_plan_writes(cfg, m, p);
    let w = p.writes(cfg);
    let b = w[done as int].0;
    assert(good(cfg, m2) == good(cfg, m));
    if let Some(g) = good(cfg, m) {
        assert(g == p.good_root());
        assert(!referenced(g).contains(b));
        assert(referenced(g).disjoint(m2.dirty));
    }
    if s is WriteOk {
        assert forall|b2: nat| #[trigger] m2.dirty.contains(b2) implies exists|i: int|
            0 <= i < done + 1 && #[trigger] w[i].0 == b2 by {
            if b2 != b {
                let i = choose|i: int| 0 <= i < done && #[trigger] w[i].0 == b2;
            }
        }
        assert forall|i: int| 0 <= i < done + 1 implies m2.cur[#[trigger] w[i].0 as int]
            == w[i].1 by {
            if i < done {
                assert(w[i].0 != w[done as int].0);
            }
        }
    }
}

/// `Step::FlushBlocks` keeps the invariant.
pub proof fn lemma_step_flush_blocks(cfg: Config, m: Machine, m2: Machine)
    requires
        inv(cfg, m),
        step(cfg, m, m2, Step::FlushBlocks),
    ensures
        inv(cfg, m2),
        good(cfg, m2) == good(cfg, m),
{
    let p = m.phase->Writing_plan;
    lemma_plan_writes(cfg, m, p);
    assert(good(cfg, m2) == good(cfg, m));
    if let Some(g) = good(cfg, m) {
        assert forall|b: nat| #[trigger]
            referenced(g).contains(b) && b < m.arena.len() implies m2.arena[b as int]
            == m.arena[b as int] by {
            assert(!m.dirty.contains(b));
        }
        lemma_sound_frame(cfg, m, m2, g, m.reached);
    }
}

/// `Step::SlotOk` keeps the invariant: the plan's root becomes the good root.
pub proof fn lemma_step_slot_ok(cfg: Config, m: Machine, m2: Machine, d: Disk)
    requires
        inv(cfg, m),
        step(cfg, m, m2, Step::SlotOk(d)),
    ensures
        inv(cfg, m2),
        good(cfg, m2) == Some(m.phase->Written_plan.root(cfg)),
{
    let p = m.phase->Written_plan;
    lemma_plan_root(cfg, m, p);
    assert(good(cfg, m2) == Some(p.root(cfg)));
    lemma_sound_frame(cfg, m, m2, p.root(cfg), m2.reached);
    lemma_sound_newest(cfg, m2, p.root(cfg), m2.reached);
}

/// `Step::SlotFailed` keeps the invariant: both the good root and the plan's root are
/// sound, and either may be what the next reader finds.
pub proof fn lemma_step_slot_failed(cfg: Config, m: Machine, m2: Machine, v: Disk)
    requires
        inv(cfg, m),
        step(cfg, m, m2, Step::SlotFailed(v)),
    ensures
        inv(cfg, m2),
        good(cfg, m2) == good(cfg, m),
{
    let p = m.phase->Written_plan;
    lemma_plan_root(cfg, m, p);
    assert(good(cfg, m2) == good(cfg, m));
    lemma_sound_frame(cfg, m, m2, p.root(cfg), m.reached.insert(p.epoch()));
    if let Some(g) = good(cfg, m) {
        lemma_sound_frame(cfg, m, m2, g, m.reached);
    }
}

/// `Step::Crash` keeps the invariant: the disk found recovers a sound root, and the
/// arena found differs from the durable one only in blocks no observable root refers
/// to.
pub proof fn lemma_step_crash(
    cfg: Config,
    m: Machine,
    m2: Machine,
    d: Disk,
    a: Seq<tardis_slot::algebra::Value>,
)
    requires
        inv(cfg, m),
        step(cfg, m, m2, Step::Crash(d, a)),
    ensures
        inv(cfg, m2),
        resolves(cfg, m, d),
        good(cfg, m2) == rec_root(cfg.codec, d),
{
    lemma_resolve(cfg, m, d);
    assert(good(cfg, m2) == rec_root(cfg.codec, d));
    if let Some(r) = rec_root(cfg.codec, d) {
        assert forall|b: nat| #[trigger]
            referenced(r).contains(b) && b < m.arena.len() implies m2.arena[b as int]
            == m.arena[b as int] by {
            assert(!m.dirty.contains(b));
        }
        lemma_sound_frame(cfg, m, m2, r, m2.reached);
    }
    assert forall|b: nat|
        b < cfg.blocks && !(#[trigger] m2.dirty.contains(b)) implies m2.cur[b as int]
        == m2.arena[b as int] by {}
}

// ---------------------------------------------------------------------------------------
// Lemma 4: the spine
// ---------------------------------------------------------------------------------------
/// The initial machine of a blank device satisfies the invariant.
pub proof fn lemma_init_inv(cfg: Config, m: Machine)
    requires
        init(cfg, m),
    ensures
        inv(cfg, m),
{
    assert(good(cfg, m) is None);
}

/// Every step keeps the invariant, never forgets an epoch that reached its commit point,
/// and never changes the store committed under an epoch the good root retains.
pub proof fn lemma_step_inv(cfg: Config, m: Machine, m2: Machine, s: Step)
    requires
        inv(cfg, m),
        step(cfg, m, m2, s),
    ensures
        inv(cfg, m2),
        m.reached.subset_of(m2.reached),
        m.acks.subset_of(m2.acks),
        forall|ep: nat|
            #![trigger m2.stores[ep]]
            m.stores.dom().contains(ep) && (good(cfg, m) matches Some(g)
                && g.entries.dom().contains(ep)) ==> m2.stores.dom().contains(ep) && m2.stores[ep]
                == m.stores[ep],
        good(cfg, m2) matches Some(g2) ==> forall|ep: nat| #[trigger]
            g2.entries.dom().contains(ep) ==> (good(cfg, m) matches Some(g) ==> (
            g.entries.dom().contains(ep) ==> g2.entries[ep] == g.entries[ep])),
{
    match s {
        Step::Abort => lemma_step_abort(cfg, m, m2),
        Step::Start(p) => {
            lemma_step_start(cfg, m, m2, p);
            lemma_resolve(cfg, m, view(m.slots));
            if let Some(g) = good(cfg, m) {
                lemma_sound_newest(cfg, m, g, m.reached);
                lemma_plan_epochs(cfg, m2, p);
                assert forall|ep: nat|
                    #![trigger m2.stores[ep]]
                    m.stores.dom().contains(ep) && g.entries.dom().contains(
                        ep,
                    ) implies m2.stores.dom().contains(ep) && m2.stores[ep] == m.stores[ep] by {
                    assert(m.reached.contains(ep));
                    assert(m2.reached.contains(ep));
                }
            }
        },
        Step::WriteOk => lemma_step_write(cfg, m, m2, s),
        Step::WriteFailed(_) => lemma_step_write(cfg, m, m2, s),
        Step::FlushBlocks => lemma_step_flush_blocks(cfg, m, m2),
        Step::SlotOk(d) => {
            lemma_step_slot_ok(cfg, m, m2, d);
            lemma_plan_root(cfg, m, m.phase->Written_plan);
            if let Some(g) = good(cfg, m) {
                lemma_sound_newest(cfg, m, g, m.reached);
            }
        },
        Step::SlotFailed(v) => lemma_step_slot_failed(cfg, m, m2, v),
        Step::Crash(d, a) => lemma_step_crash(cfg, m, m2, d, a),
    }
}

/// Lemma 4, `retained_epochs_stable`: the spine.
///
/// Every step keeps the invariant. An epoch that the good root retains before and after
/// the step has the same entry in both, and reads as the same store, the one committed
/// under it: no step changes what a retained epoch reads as. What the new entry reads as
/// is stated by `commit_reads_back` for the step that commits it, and by `resolves` for
/// a crash or a flush that finds the root of a failed slot commit.
pub proof fn retained_epochs_stable(cfg: Config, m: Machine, m2: Machine, s: Step)
    requires
        inv(cfg, m),
        step(cfg, m, m2, s),
    ensures
        inv(cfg, m2),
        forall|ep: nat|
            #![trigger good(cfg, m2).unwrap().entries[ep]]
            good(cfg, m) is Some && good(cfg, m2) is Some && good(
                cfg,
                m,
            ).unwrap().entries.dom().contains(ep) && good(cfg, m2).unwrap().entries.dom().contains(
                ep,
            ) ==> {
                &&& good(cfg, m2).unwrap().entries[ep] == good(cfg, m).unwrap().entries[ep]
                &&& read(m2.arena, good(cfg, m2).unwrap().entries[ep]) == read(
                    m.arena,
                    good(cfg, m).unwrap().entries[ep],
                )
                &&& read(m.arena, good(cfg, m).unwrap().entries[ep]) == Some(m.stores[ep])
            },
{
    lemma_step_inv(cfg, m, m2, s);
    if good(cfg, m) is Some && good(cfg, m2) is Some {
        let g = good(cfg, m).unwrap();
        let g2 = good(cfg, m2).unwrap();
        assert forall|ep: nat|
            #![trigger g2.entries[ep]]
            g.entries.dom().contains(ep) && g2.entries.dom().contains(ep) implies {
            &&& g2.entries[ep] == g.entries[ep]
            &&& read(m2.arena, g2.entries[ep]) == read(m.arena, g.entries[ep])
            &&& read(m.arena, g.entries[ep]) == Some(m.stores[ep])
        } by {
            assert(m2.stores[ep] == m.stores[ep]);
        }
    }
}

/// The invariant holds at every state of a trace that starts in it.
pub proof fn lemma_trace_inv(cfg: Config, tr: Seq<Machine>, steps: Seq<Step>, i: int)
    requires
        trace(cfg, tr, steps),
        inv(cfg, tr[0]),
        0 <= i < tr.len(),
    ensures
        inv(cfg, tr[i]),
    decreases i,
{
    if i > 0 {
        lemma_trace_inv(cfg, tr, steps, i - 1);
        assert(step(cfg, tr[i - 1], tr[i - 1 + 1], steps[i - 1]));
        lemma_step_inv(cfg, tr[i - 1], tr[i], steps[i - 1]);
    }
}

// ---------------------------------------------------------------------------------------
// Lemma 5: a commit reads back
// ---------------------------------------------------------------------------------------
/// The store of the resumed epoch, from which the delta is computed, is what the live
/// image reads for that epoch: the plan is a function of the live image.
pub proof fn lemma_base_is_live(cfg: Config, m: Machine, p: Plan)
    requires
        inv(cfg, m),
        plan_ok(cfg, m, p),
        p.good is Some,
        p.good.unwrap().entries.dom().contains(p.resumed),
    ensures
        read(m.arena, p.good.unwrap().entries[p.resumed]) == Some(p.base),
{
}

/// J3 while blocks are written: every block a commit has written, or will write, is
/// outside every root a crash or a read could find.
pub proof fn commit_writes_only_free(cfg: Config, m: Machine, d: Disk)
    requires
        inv(cfg, m),
        m.phase is Writing,
        slot_outcome(m.slots, d) || d == view(m.slots),
    ensures
        rec_root(cfg.codec, d) == good(cfg, m),
        good(cfg, m) matches Some(g) ==> forall|i: int|
            0 <= i < m.phase->Writing_plan.writes(cfg).len() ==> !referenced(g).contains(
                #[trigger] m.phase->Writing_plan.writes(cfg)[i].0,
            ),
{
    lemma_plan_writes(cfg, m, m.phase->Writing_plan);
}

/// Lemma 5, `commit_reads_back`, at the commit point.
///
/// When the slot commit of a plan is acknowledged, the good root is the plan's root:
/// the epochs the retention policy keeps, each with the entry the good root had, plus
/// the new entry. The new entry reads as the new store, which is the resumed epoch's
/// store with the delta applied, and the kept entries read as before (J1, J2). The
/// commit wrote one block per changed cell and nothing else (J2), and only blocks the
/// old good root did not refer to (J3).
pub proof fn commit_reads_back(cfg: Config, m: Machine, m2: Machine, d: Disk)
    requires
        inv(cfg, m),
        m.phase is Written,
        step(cfg, m, m2, Step::SlotOk(d)),
    ensures
        inv(cfg, m2),
        good(cfg, m2) == Some(m.phase->Written_plan.root(cfg)),
        m.phase->Written_plan.root(cfg).entries.dom() == crate::retain::retain(
            cfg.k,
            m.phase->Written_plan.good_root().entries.dom(),
            m.phase->Written_plan.epoch(),
        ),
        read(m2.arena, m.phase->Written_plan.root(cfg).entries[m.phase->Written_plan.epoch()])
            == Some(m.phase->Written_plan.store),
        m.phase->Written_plan.store == apply(
            m.phase->Written_plan.base,
            m.phase->Written_plan.delta(),
        ),
        forall|ep: nat| #[trigger]
            m.phase->Written_plan.root(cfg).entries.dom().contains(ep) && ep
                != m.phase->Written_plan.epoch() ==> (good(cfg, m) matches Some(g)
                && g.entries.dom().contains(ep) && read(
                m2.arena,
                m.phase->Written_plan.root(cfg).entries[ep],
            ) == read(m.arena, g.entries[ep]) && read(m.arena, g.entries[ep]) == Some(
                m.stores[ep],
            )),
        m.phase->Written_plan.writes(cfg).len() == m.phase->Written_plan.delta().dom().len(),
        forall|i: int|
            0 <= i < m.phase->Written_plan.writes(cfg).len() ==> !referenced(
                m.phase->Written_plan.good_root(),
            ).contains(#[trigger] m.phase->Written_plan.writes(cfg)[i].0),
        m2.acked == m.phase->Written_plan.epoch(),
{
    let p = m.phase->Written_plan;
    lemma_plan_root(cfg, m, p);
    lemma_plan_writes(cfg, m, p);
    lemma_step_slot_ok(cfg, m, m2, d);
    assert(m2.arena == m.arena);
}

/// Lemma 5 with a crash anywhere: at every state of any trace from a state of the
/// invariant, and so after every step of any number of commits, failed ones and their
/// retries in the same boot included, every disk a crash can leave or a read can
/// return recovers either nothing (only on a device that never had a valid checkpoint)
/// or a root whose every entry reads, in every arena a crash can leave or a read can
/// return, as the store committed under its epoch (J1).
pub proof fn reads_back_anywhere(
    cfg: Config,
    tr: Seq<Machine>,
    steps: Seq<Step>,
    i: int,
    d: Disk,
    a: Seq<tardis_slot::algebra::Value>,
)
    requires
        trace(cfg, tr, steps),
        inv(cfg, tr[0]),
        0 <= i < tr.len(),
        slot_outcome(tr[i].slots, d) || d == view(tr[i].slots),
        a == tr[i].cur || (a.len() == tr[i].arena.len() && forall|b: nat| #[trigger]
            tr[i].dirty.contains(b) || b >= a.len() || a[b as int] == tr[i].arena[b as int]),
    ensures
        inv(cfg, tr[i]),
        rec_root(cfg.codec, d) is None ==> recover(d) is None && tr[i].reached.len() == 0,
        rec_root(cfg.codec, d) matches Some(r) ==> forall|ep: nat| #[trigger]
            r.entries.dom().contains(ep) ==> read(a, r.entries[ep]) == Some(tr[i].stores[ep]),
{
    lemma_trace_inv(cfg, tr, steps, i);
    let m = tr[i];
    lemma_resolve(cfg, m, d);
    if let Some(r) = rec_root(cfg.codec, d) {
        assert forall|b: nat| #[trigger]
            referenced(r).contains(b) && b < m.arena.len() implies a[b as int]
            == m.arena[b as int] by {
            assert(!m.dirty.contains(b));
        }
        block_write_frames_root(r, m.arena, a);
    } else {
        assert(m.reached.subset_of(reach(cfg, m.reached, d)));
        assert(m.reached =~= Set::<nat>::empty());
    }
}

/// A retry in the same boot plans only on a durable root: after `Step::Start` from a
/// failed slot commit, the only disk a crash can leave is the one the plan read, so no
/// block the plan writes is referenced by a root a crash could bring back.
pub proof fn retry_plans_on_durable(cfg: Config, m: Machine, m2: Machine, p: Plan, d: Disk)
    requires
        inv(cfg, m),
        m.slots is Pending,
        step(cfg, m, m2, Step::Start(p)),
        slot_outcome(m2.slots, d),
    ensures
        d == view(m.slots),
        rec_root(cfg.codec, d) == p.good,
        p.good matches Some(g) ==> forall|i: int|
            0 <= i < p.writes(cfg).len() ==> !referenced(g).contains(#[trigger] p.writes(cfg)[i].0),
{
    lemma_step_start(cfg, m, m2, p);
    lemma_plan_writes(cfg, m2, p);
}

// ---------------------------------------------------------------------------------------
// The machine seen by tardis-slot's run model
// ---------------------------------------------------------------------------------------
/// Every step of the machine is one `run_step` of `tardis-slot`'s run model, with the
/// durable disk and the last acknowledged epoch.
pub proof fn lemma_step_is_run_step(cfg: Config, m: Machine, m2: Machine, s: Step)
    requires
        inv(cfg, m),
        step(cfg, m, m2, s),
    ensures
        run_step(run_of(m), run_of(m2)),
{
    let r = run_of(m);
    let r2 = run_of(m2);
    match s {
        Step::Start(_) => {
            if let Slots::Pending { from, next, view } = m.slots {
                if view != from {
                    let t = choose|t: Which| #[trigger]
                        commit_pre(from, t, next) && commit_step(from, view, t, next);
                    assert(commit_step(r.disk, r2.disk, t, next));
                } else {
                    assert(r2 == r);
                }
            } else {
                assert(r2 == r);
            }
        },
        Step::Crash(d, _) => {
            if let Slots::Pending { from, next, view } = m.slots {
                if d != from {
                    let t = choose|t: Which| #[trigger]
                        commit_pre(from, t, next) && commit_step(from, d, t, next);
                    assert(commit_step(r.disk, r2.disk, t, next));
                } else {
                    assert(r2 == r);
                }
            } else {
                assert(r2 == r);
            }
        },
        Step::SlotOk(d) => {
            let p = m.phase->Written_plan;
            let ck = p.checkpoint(cfg);
            let d0 = durable(m.slots);
            lemma_plan_root(cfg, m, p);
            assert(d != d0);
            let t = choose|t: Which| #[trigger] commit_pre(d0, t, ck) && commit_step(d0, d, t, ck);
            recover_is_max(d);
            recover_is_max(d0);
            let w = choose|w: Which| #[trigger] get(d, w) == Slot::Valid(recover(d).unwrap());
            if w != t {
                assert(w == other(t));
                assert(get(d0, other(t)) == Slot::Valid(ck));
            }
            assert(get(r2.disk, t) == Slot::Valid(ck));
            assert(commit_step(r.disk, r2.disk, t, ck));
        },
        _ => {
            assert(r2 == r);
        },
    }
}

/// The durable disks and acknowledged epochs of a trace form a run history of
/// `tardis-slot`.
pub proof fn lemma_trace_is_run_history(cfg: Config, tr: Seq<Machine>, steps: Seq<Step>)
    requires
        trace(cfg, tr, steps),
        inv(cfg, tr[0]),
    ensures
        run_history(Seq::new(tr.len(), |k: int| run_of(tr[k]))),
        history(Seq::new(tr.len(), |k: int| durable(tr[k].slots))),
{
    let h = Seq::new(tr.len(), |k: int| run_of(tr[k]));
    let hd = Seq::new(tr.len(), |k: int| durable(tr[k].slots));
    lemma_good_epoch(cfg, tr[0]);
    assert forall|k: int| 0 <= k < h.len() - 1 implies run_step(#[trigger] h[k], h[k + 1]) by {
        lemma_trace_inv(cfg, tr, steps, k);
        assert(step(cfg, tr[k], tr[k + 1], steps[k]));
        lemma_step_is_run_step(cfg, tr[k], tr[k + 1], steps[k]);
    }
    assert forall|k: int| 0 <= k < hd.len() - 1 implies (#[trigger] hd[k]) == hd[k + 1]
        || tardis_slot::model::attempt(hd[k], hd[k + 1]) by {
        assert(run_step(h[k], h[k + 1]));
        if h[k] != h[k + 1] {
            let (t, next) = choose|t: Which, next: Checkpoint|
                #![trigger commit_step(h[k].disk, h[k + 1].disk, t, next)]
                commit_pre(h[k].disk, t, next) && commit_step(h[k].disk, h[k + 1].disk, t, next)
                    && {
                    ||| h[k + 1].acked == h[k].acked
                    ||| (get(h[k + 1].disk, t) == Slot::Valid(next) && h[k + 1].acked == next.epoch)
                };
            assert(commit_step(hd[k], hd[k + 1], t, next));
        }
    }
}

/// `tardis-slot`'s lemma 4 (`epochs_monotone`) for the epoch machine: across any trace,
/// commits, failed commits, retries and crashes included, the epoch recovered from the
/// durable disk, which is the newest epoch of the good root, never goes backward.
pub proof fn epochs_never_regress(cfg: Config, tr: Seq<Machine>, steps: Seq<Step>, i: int, j: int)
    requires
        trace(cfg, tr, steps),
        inv(cfg, tr[0]),
        0 <= i <= j < tr.len(),
    ensures
        epoch_of(recover(durable(tr[i].slots))) <= epoch_of(recover(durable(tr[j].slots))),
        good(cfg, tr[i]) matches Some(gi) ==> (good(cfg, tr[j]) matches Some(gj) && newest(gi)
            <= newest(gj)),
{
    lemma_trace_is_run_history(cfg, tr, steps);
    let hd = Seq::new(tr.len(), |k: int| durable(tr[k].slots));
    epochs_monotone(hd, i, j);
    lemma_trace_inv(cfg, tr, steps, i);
    lemma_trace_inv(cfg, tr, steps, j);
    lemma_good_epoch(cfg, tr[i]);
    lemma_good_epoch(cfg, tr[j]);
    if let Some(gi) = good(cfg, tr[i]) {
        lemma_sound_newest(cfg, tr[i], gi, tr[i].reached);
    }
}

/// `tardis-slot`'s lemma 5 (`ack_implies_durable`) for the epoch machine: once an epoch
/// is acknowledged, the good root's newest epoch is never below it again, whatever
/// steps and crashes follow.
pub proof fn acknowledged_epochs_stay_durable(
    cfg: Config,
    tr: Seq<Machine>,
    steps: Seq<Step>,
    i: int,
    j: int,
)
    requires
        trace(cfg, tr, steps),
        inv(cfg, tr[0]),
        0 <= i <= j < tr.len(),
    ensures
        epoch_of(recover(durable(tr[j].slots))) >= tr[i].acked,
        tr[i].acked > 0 ==> (good(cfg, tr[j]) matches Some(g) && newest(g) >= tr[i].acked),
{
    lemma_trace_is_run_history(cfg, tr, steps);
    let h = Seq::new(tr.len(), |k: int| run_of(tr[k]));
    ack_implies_durable(h, i, j);
    lemma_trace_inv(cfg, tr, steps, j);
    lemma_good_epoch(cfg, tr[j]);
}

// ---------------------------------------------------------------------------------------
// Lemma 6: the retention window
// ---------------------------------------------------------------------------------------
/// The set of epochs that reached their commit point only grows along a trace.
pub proof fn lemma_trace_reached_grows(
    cfg: Config,
    tr: Seq<Machine>,
    steps: Seq<Step>,
    i: int,
    j: int,
)
    requires
        trace(cfg, tr, steps),
        inv(cfg, tr[0]),
        0 <= i <= j < tr.len(),
    ensures
        tr[i].reached.subset_of(tr[j].reached),
        tr[i].acks.subset_of(tr[j].acks),
    decreases j - i,
{
    if i < j {
        lemma_trace_reached_grows(cfg, tr, steps, i, j - 1);
        lemma_trace_inv(cfg, tr, steps, j - 1);
        assert(step(cfg, tr[j - 1], tr[j - 1 + 1], steps[j - 1]));
        lemma_step_inv(cfg, tr[j - 1], tr[j], steps[j - 1]);
    }
}

/// Lemma 6, `retention_window`: J4.
///
/// At every state of a trace, so after any crash: the recovered root holds exactly the
/// last K of the epochs that reached their commit point (became the durable root), an
/// unacknowledged one among them taking its place like any other. Every acknowledged
/// epoch is among the epochs that reached their commit point, and every acknowledged
/// epoch at least as new as some retained epoch is retained. An acknowledged epoch is
/// never newer than the good root (`ack_implies_durable`).
pub proof fn retention_window(cfg: Config, tr: Seq<Machine>, steps: Seq<Step>, i: int, j: int)
    requires
        trace(cfg, tr, steps),
        inv(cfg, tr[0]),
        0 <= i <= j < tr.len(),
    ensures
        good(cfg, tr[j]) matches Some(g) ==> g.entries.dom() == last_k(tr[j].reached, cfg.k),
        good(cfg, tr[j]) is None ==> tr[j].reached.len() == 0 && tr[j].acks.len() == 0,
        tr[i].reached.subset_of(tr[j].reached),
        tr[i].acks.subset_of(tr[j].acks),
        tr[j].acks.subset_of(tr[j].reached),
        good(cfg, tr[j]) matches Some(g) ==> forall|a: nat, y: nat|
            #![trigger tr[j].acks.contains(a), g.entries.dom().contains(y)]
            tr[j].acks.contains(a) && g.entries.dom().contains(y) && y <= a
                ==> g.entries.dom().contains(a),
        tr[i].acked > 0 ==> (good(cfg, tr[j]) matches Some(g) && newest(g) >= tr[i].acked),
{
    lemma_trace_inv(cfg, tr, steps, j);
    lemma_trace_reached_grows(cfg, tr, steps, i, j);
    acknowledged_epochs_stay_durable(cfg, tr, steps, i, j);
    let m = tr[j];
    if let Some(g) = good(cfg, m) {
        assert forall|a: nat, y: nat|
            #![trigger m.acks.contains(a), g.entries.dom().contains(y)]
            m.acks.contains(a) && g.entries.dom().contains(y) && y
                <= a implies g.entries.dom().contains(a) by {
            lemma_last_k_window(m.reached, cfg.k, a, y);
        }
    } else {
        vstd::set_lib::lemma_len_subset(m.acks, m.reached);
    }
}

// ---------------------------------------------------------------------------------------
// Lemma 7: booting into the past
// ---------------------------------------------------------------------------------------
/// Lemma 7, `past_boot_extends`: J7.
///
/// A commit after a boot into a retained epoch `E` (any retained epoch; the newest is
/// the ordinary case) gets an epoch above every epoch of the root and above every epoch
/// that ever reached its commit point, so epoch numbers never repeat; its entry has
/// parent `E`; and its first step keeps the good root and what each retained epoch reads
/// as. The remaining steps change what no retained epoch reads as either
/// (`retained_epochs_stable`), and the newest epoch never regresses
/// (`epochs_never_regress`).
pub proof fn past_boot_extends(cfg: Config, m: Machine, m2: Machine, p: Plan)
    requires
        inv(cfg, m),
        step(cfg, m, m2, Step::Start(p)),
        p.good is Some,
        p.good.unwrap().entries.dom().contains(p.resumed),
    ensures
        inv(cfg, m2),
        good(cfg, m2) == p.good,
        forall|ep: nat| #[trigger] p.good.unwrap().entries.dom().contains(ep) ==> ep < p.epoch(),
        forall|x: nat| #[trigger] m2.reached.contains(x) ==> x < p.epoch(),
        p.root(cfg).entries.dom().contains(p.epoch()),
        p.root(cfg).entries[p.epoch()].parent == p.resumed,
        p.root(cfg).entries[p.epoch()].epoch == p.epoch(),
        p.epoch() > epoch_of(recover(durable(m2.slots))),
        forall|ep: nat| #[trigger]
            p.good.unwrap().entries.dom().contains(ep) ==> read(
                m2.arena,
                p.good.unwrap().entries[ep],
            ) == Some(m2.stores[ep]) && m2.stores[ep] == m.stores[ep],
{
    lemma_step_start(cfg, m, m2, p);
    lemma_plan_epochs(cfg, m2, p);
    let g = p.good.unwrap();
    lemma_sound_newest(cfg, m2, g, m2.reached);
    assert forall|ep: nat| #[trigger] g.entries.dom().contains(ep) implies read(
        m2.arena,
        g.entries[ep],
    ) == Some(m2.stores[ep]) && m2.stores[ep] == m.stores[ep] by {
        assert(m2.reached.contains(ep));
    }
}

} // verus!

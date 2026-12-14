//! The two points a run of commits starts from, and why `commit_hyp` holds at both.
//!
//! Every guarantee of `commit::commit_epoch_traced` is stated under `commit_hyp`: the
//! device refines a machine state that satisfies the invariant, is between commits, and
//! committed the caller's parent store. A commit leaves a device that meets the
//! hypothesis again (`steps::lemma_finished`), so commits chain. This module discharges
//! the hypothesis where a chain starts:
//!
//! - `lemma_blank_hyp`: a quiescent device whose slots hold no valid checkpoint (a blank
//!   device, say) refines the initial machine (`machine::init`), with the empty parent.
//! - `lemma_boot_hyp`: after power is cut anywhere in a commit, the device a boot finds
//!   refines the crashed machine state, with the parent store recovery resumed (or the
//!   empty parent when it resumed nothing). Its precondition on the parent is what the
//!   postcondition of `recover::recover_epoch` gives for `Recovery::Resumed`.
//!
//! `witness_blank_device` shows the first lemma's precondition is met by a concrete
//! all-zero device, so the chain does not start from nothing.
use vstd::prelude::*;

#[cfg(verus_only)]
use crate::arena::{arena_of, dev_fits};
#[cfg(verus_only)]
use crate::commit::commit_hyp;
#[cfg(verus_only)]
use crate::image::{snapshot_store, SnapshotParts};
#[cfg(verus_only)]
use crate::layout::LayoutView;
#[cfg(verus_only)]
use crate::machine::{init, inv, Machine, Phase, Slots};
#[cfg(verus_only)]
use crate::plan::Config;
#[cfg(verus_only)]
use crate::refinement::{
    boot_state, bytes_refine_epochs, crashed, dirty_sector, lemma_quiet_obs, obs_refines, reachable,
};
#[cfg(verus_only)]
use crate::root::{read, rec_root};
#[cfg(verus_only)]
use tardis_slot::axioms::{lemma_quiescent_reads_intact, sector, DevState};
#[cfg(verus_only)]
use tardis_slot::codec::{decode, decode_checkpoint, slot_bytes, zeros};
#[cfg(verus_only)]
use tardis_slot::model::{recover, Which};
#[cfg(verus_only)]
use tardis_slot::refine::{
    lemma_valid_slot_has_header, lemma_zero_sector_is_no_header, observable,
};
#[cfg(verus_only)]
use tardis_slot::Epoch;

verus! {

/// The machine state a device starts as before any commit: quiet slots holding the disk
/// the device reads back, its arena, nothing pending and no history.
pub open spec fn blank_machine(l: LayoutView, s: DevState) -> Machine {
    Machine {
        slots: Slots::Quiet { disk: decode(s.current, l.slot_sectors) },
        arena: arena_of(s.current, l),
        cur: arena_of(s.current, l),
        dirty: Set::empty(),
        phase: Phase::Idle,
        stores: Map::empty(),
        reached: Set::empty(),
        acks: Set::empty(),
        acked: 0,
    }
}

/// The empty parent: no epoch, no cells. What a commit on a device with no valid
/// checkpoint starts from.
pub open spec fn no_parent() -> SnapshotParts {
    (Epoch(0), Seq::empty())
}

/// A quiescent device of the layout whose slots hold no valid checkpoint refines the
/// initial machine, which satisfies `commit_hyp` with the empty parent.
pub proof fn lemma_blank_hyp(l: LayoutView, s: DevState)
    requires
        dev_fits(s, l),
        s.pending.len() == 0,
        s.current == s.persisted,
        recover(decode(s.current, l.slot_sectors)) is None,
    ensures
        init(l.config(), blank_machine(l, s)),
        commit_hyp(l, s, blank_machine(l, s), no_parent()),
{
    let m = blank_machine(l, s);
    crate::planner::lemma_config_wf(l);
    assert(forall|lba: nat| #[trigger] s.in_flight(lba) ==> dirty_sector(l, m, lba)) by {
        assert forall|lba: nat| #[trigger] s.in_flight(lba) implies dirty_sector(l, m, lba) by {
            let k = choose|k: int| 0 <= k < s.pending.len() && (#[trigger] s.pending[k]).0 == lba;
        }
    }
    lemma_quiet_obs(l, s, m);
    crate::proofs::lemma_init_inv(l.config(), m);
}

/// After power is cut leaving the image `c` of a device state that `obs_refines` a
/// machine state reachable from one satisfying the invariant (every state of a commit
/// does, by `commit_epoch_traced`'s postcondition), the device a boot finds satisfies
/// `commit_hyp` for the crashed machine state and the parent `base`, when `base` is the
/// empty parent or a retained epoch of the recovered root that reads back as `base`'s
/// store. `recover_epoch` returns exactly such a parent when it resumes.
pub proof fn lemma_boot_hyp(
    cfg: Config,
    l: LayoutView,
    m0: Machine,
    m: Machine,
    s: DevState,
    c: Seq<u8>,
    base: SnapshotParts,
)
    requires
        cfg == l.config(),
        inv(cfg, m0),
        reachable(cfg, m0, m),
        obs_refines(l, s, m),
        observable(s, c),
        s.wf(),
        base.0.0 == 0 || (rec_root(cfg.codec, decode(c, l.slot_sectors)) matches Some(r) && (
        r.entries.dom().contains(base.0.0 as nat) && read(
            arena_of(c, l),
            r.entries[base.0.0 as nat],
        ) == Some(snapshot_store(base)))),
    ensures
        reachable(cfg, m0, crashed(cfg, l, m, c)),
        commit_hyp(l, boot_state(s, c), crashed(cfg, l, m, c), base),
{
    let m2 = crashed(cfg, l, m, c);
    let s2 = boot_state(s, c);
    bytes_refine_epochs(cfg, l, m0, m, s, c);
    tardis_slot::refine::lemma_observable_obeys_model(s, c);
    lemma_quiescent_reads_intact(s2, 0);
    lemma_quiescent_reads_intact(s2, s2.slot_sectors);
    assert forall|lba: nat| lba < s2.sectors() && !s2.in_flight(lba) implies #[trigger] sector(
        s2.current,
        lba,
    ) == sector(s2.persisted, lba) by {}
    assert(s2.wf());
    if base.0.0 != 0 {
        let ep = base.0.0 as nat;
        let r = rec_root(cfg.codec, decode(c, l.slot_sectors)).unwrap();
        assert(crate::machine::good(cfg, m2) == Some(r));
        assert(crate::machine::reads_back(cfg, m2, r));
        assert(m2.stores.dom().contains(ep));
        assert(read(arena_of(c, l), r.entries[ep]) == Some(m.stores[ep]));
        assert(m2.stores[ep] == m.stores[ep]);
    }
}

/// A concrete layout: two sectors per slot (the fewest that hold a root of one entry of
/// one cell), two blocks, K = 1, one cell.
pub open spec fn witness_layout() -> LayoutView {
    LayoutView { slot_sectors: 2, blocks: 2, k: 1, ids: seq![0nat] }
}

/// An all-zero device of the witness layout, nothing pending.
pub open spec fn witness_device() -> DevState {
    DevState {
        slot_sectors: 2,
        arena_sectors: 16,
        persisted: zeros(20 * 512),
        current: zeros(20 * 512),
        pending: Seq::empty(),
    }
}

/// The hypothesis of `lemma_blank_hyp` is met by a concrete all-zero device, so the
/// hypothesis of the commit's refinement is satisfiable at its start.
pub proof fn witness_blank_device()
    ensures
        commit_hyp(
            witness_layout(),
            witness_device(),
            blank_machine(witness_layout(), witness_device()),
            no_parent(),
        ),
{
    let l = witness_layout();
    let s = witness_device();
    let z = zeros(20 * 512);
    assert(l.wf()) by {
        assert(l.ids.len() == 1);
        assert(l.ids[0] == 0);
        assert((l.k + 1) * l.ids.len() == 2) by (nonlinear_arith)
            requires
                l.k == 1,
                l.ids.len() == 1,
        ;
        assert(l.slot_sectors * 512 >= crate::layout::root_slot_bytes(l.k, l.ids.len()));
    }
    assert(s.wf()) by {
        lemma_quiescent_reads_intact(s, 0);
        lemma_quiescent_reads_intact(s, s.slot_sectors);
        assert forall|k: nat| k < s.sectors() && !s.in_flight(k) implies #[trigger] sector(
            s.current,
            k,
        ) == sector(s.persisted, k) by {}
    }
    lemma_zero_sector_is_no_header();
    let ba = slot_bytes(z, 2, Which::A);
    let bb = slot_bytes(z, 2, Which::B);
    assert(ba.subrange(0, 512) =~= zeros(512));
    assert(bb.subrange(0, 512) =~= zeros(512));
    if decode_checkpoint(ba) is Some {
        lemma_valid_slot_has_header(ba);
    }
    if decode_checkpoint(bb) is Some {
        lemma_valid_slot_has_header(bb);
    }
    assert(recover(decode(z, 2)) is None);
    lemma_blank_hyp(l, s);
}

} // verus!

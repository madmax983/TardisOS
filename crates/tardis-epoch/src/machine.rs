//! The abstract machine: `tardis-slot`'s disk of two slots, whose checkpoints decode to
//! roots, and the arena; the commit protocol as atomic steps; and the invariant.
//!
//! # What is pending and what is durable
//!
//! The arena is modelled as `tardis-slot` models sectors, one level up: `arena` is what
//! the last successful flush made durable, `cur` is what reads return, and `dirty` is the
//! set of blocks with a write pending. A crash keeps every block outside `dirty` as
//! durable and may leave anything in a dirty block.
//!
//! The slots are modelled by what the contract of `commit_exec` (`refine::commit_post`)
//! says, and by nothing more. `Slots::Quiet` is a device with nothing pending to the
//! slots. `Slots::Pending` is what a slot commit that returned an error leaves: its
//! contract says only that everything observable, after a crash or by reading back, is a
//! `commit_outcome` of the disk it started from, and that it wrote no arena block. The
//! next successful flush makes the disk that reads return durable.
//!
//! # The commit as steps
//!
//! | Step | Protocol step (ADR 0002) | Effect |
//! |---|---|---|
//! | `Step::Start` | 1, 2, then 3 to 5 | read the root from what reads return, flush, plan |
//! | `Step::WriteOk`, `Step::WriteFailed` | 6 | one block write; a failed one ends the commit |
//! | `Step::FlushBlocks` | 7 | the block writes become durable |
//! | `Step::SlotOk`, `Step::SlotFailed` | 8 | `commit_exec` of the new root, acknowledged or not |
//! | `Step::Abort` | any | a request that failed and changed nothing ends the commit |
//! | `Step::Crash` | any | power is cut; the next boot finds a crash outcome |
//!
//! `Step::Start` reads the root from what reads return and plans on it only after its
//! flush succeeded. That flush is what makes a retry after a failed commit safe: before
//! it, the root read may exist only in pending writes, and a crash could bring back an
//! older root whose oldest epoch the plan would free and overwrite. A failed flush
//! changes nothing and is `Step::Abort`.
use vstd::prelude::*;

#[cfg(verus_only)]
use crate::alloc::alloc_fits;
#[cfg(verus_only)]
use crate::plan::Config;
use crate::plan::Plan;
#[cfg(verus_only)]
use crate::retain::{last_k, max_of};
#[cfg(verus_only)]
use crate::root::{codec_inverts, keyed, newest, read, rec_root, referenced, root_of, Root};
use tardis_slot::algebra::{Store, Value};
#[cfg(verus_only)]
use tardis_slot::model::{epoch_of, recover, Run};
use tardis_slot::model::{Checkpoint, Disk};
#[cfg(verus_only)]
use tardis_slot::refine::commit_outcome;

verus! {

/// The slots, as far as the epoch layer needs to know.
pub enum Slots {
    /// Nothing is pending to the slots: reads return the durable disk.
    Quiet {
        /// The durable disk.
        disk: Disk,
    },
    /// A slot commit of `next`, started from the durable disk `from`, returned an error.
    /// Every disk observable now, after a crash or by reading back, is a
    /// `commit_outcome` of `from`; `view` is the one reads return.
    Pending {
        /// The disk the failed slot commit started from.
        from: Disk,
        /// The checkpoint it was asked to commit.
        next: Checkpoint,
        /// The disk reads return now.
        view: Disk,
    },
}

/// Where the current commit is.
pub enum Phase {
    /// No commit is in progress.
    Idle,
    /// Writing the blocks of `plan`; the first `done` writes have returned.
    Writing {
        /// The plan of the commit.
        plan: Plan,
        /// How many block writes have returned successfully.
        done: nat,
    },
    /// The blocks of `plan` are durable; the slot commit is next.
    Written {
        /// The plan of the commit.
        plan: Plan,
    },
}

/// The abstract machine: slots, arena, the commit in progress, and ghost history.
pub struct Machine {
    /// The slots.
    pub slots: Slots,
    /// The arena as of the last successful flush.
    pub arena: Seq<Value>,
    /// The arena as reads return it.
    pub cur: Seq<Value>,
    /// The blocks with a write pending.
    pub dirty: Set<nat>,
    /// The commit in progress.
    pub phase: Phase,
    /// Ghost: the store committed under each epoch that was ever planned.
    pub stores: Map<nat, Store>,
    /// Ghost: the epochs that reached their commit point, that is, whose root became
    /// the durable root.
    pub reached: Set<nat>,
    /// Ghost: the epochs that were acknowledged.
    pub acks: Set<nat>,
    /// Ghost: the last acknowledged epoch, 0 if none.
    pub acked: nat,
}

/// One atomic step of the machine, with the choices the device makes in it.
pub enum Step {
    /// A request failed and changed nothing; the commit in progress, if any, ends.
    Abort,
    /// Steps 1 to 5: read the root, flush successfully, plan.
    Start(Plan),
    /// A block write returned successfully.
    WriteOk,
    /// A block write returned an error and left the given bytes; the commit ends.
    WriteFailed(Value),
    /// The flush after the block writes returned successfully.
    FlushBlocks,
    /// The slot commit returned `Ok`; the disk it left.
    SlotOk(Disk),
    /// The slot commit returned an error; the disk reads return afterwards.
    SlotFailed(Disk),
    /// A crash, and the disk and arena the next boot finds.
    Crash(Disk, Seq<Value>),
}

/// The disk reads return.
pub open spec fn view(s: Slots) -> Disk {
    match s {
        Slots::Quiet { disk } => disk,
        Slots::Pending { view, .. } => view,
    }
}

/// The durable disk, as far as the slot contract tells: for a failed slot commit, the
/// disk it started from. This is the disk of `tardis-slot`'s run model.
pub open spec fn durable(s: Slots) -> Disk {
    match s {
        Slots::Quiet { disk } => disk,
        Slots::Pending { from, .. } => from,
    }
}

/// Whether a crash can leave the slots holding the disk `d`.
pub open spec fn slot_outcome(s: Slots, d: Disk) -> bool {
    match s {
        Slots::Quiet { disk } => d == disk,
        Slots::Pending { from, next, .. } => commit_outcome(from, d, next),
    }
}

/// The good root: what recovery returns from the durable disk.
pub open spec fn good(cfg: Config, m: Machine) -> Option<Root> {
    rec_root(cfg.codec, durable(m.slots))
}

/// `reached` after the disk `d` became durable: its root's newest epoch reached its
/// commit point.
pub open spec fn reach(cfg: Config, reached: Set<nat>, d: Disk) -> Set<nat> {
    match rec_root(cfg.codec, d) {
        Some(r) => reached.insert(newest(r)),
        None => reached,
    }
}

/// The machine as `tardis-slot`'s run model sees it.
pub open spec fn run_of(m: Machine) -> Run {
    Run { disk: durable(m.slots), acked: m.acked }
}

/// The initial machine of a blank device: no valid checkpoint, nothing pending, no
/// history.
pub open spec fn init(cfg: Config, m: Machine) -> bool {
    &&& cfg.wf()
    &&& m.slots is Quiet
    &&& recover(durable(m.slots)) is None
    &&& m.arena.len() == cfg.blocks
    &&& m.cur == m.arena
    &&& m.dirty == Set::<nat>::empty()
    &&& m.phase is Idle
    &&& m.reached == Set::<nat>::empty()
    &&& m.acks == Set::<nat>::empty()
    &&& m.acked == 0
}

/// Whether `p` is a plan the machine `m` may start: it plans on the root read from what
/// reads return, resumes a retained epoch with that epoch's store (or nothing on a blank
/// device), commits a store with the image's cells, and the codec inverts on its root.
pub open spec fn start_ok(cfg: Config, m: Machine, p: Plan) -> bool {
    &&& m.phase is Idle
    &&& p.good == rec_root(cfg.codec, view(m.slots))
    &&& match p.good {
        Some(r) => p.resumed < p.epoch() && if r.entries.dom().contains(p.resumed) {
            p.base == m.stores[p.resumed]
        } else {
            p.base == Map::<tardis_slot::algebra::CellId, Value>::empty()
        },
        None => p.resumed == 0 && p.base == Map::<tardis_slot::algebra::CellId, Value>::empty(),
    }
    &&& p.store.dom() == cfg.cells
    &&& codec_inverts(cfg.codec, p.root(cfg))
}

/// One atomic step of the machine.
pub open spec fn step(cfg: Config, m: Machine, m2: Machine, s: Step) -> bool {
    match s {
        Step::Abort => m2 == Machine { phase: Phase::Idle, ..m },
        Step::Start(p) => {
            &&& start_ok(cfg, m, p)
            &&& m2 == Machine {
                slots: Slots::Quiet { disk: view(m.slots) },
                arena: m.cur,
                dirty: Set::empty(),
                phase: Phase::Writing { plan: p, done: 0 },
                stores: m.stores.insert(p.epoch(), p.store),
                reached: reach(cfg, m.reached, view(m.slots)),
                ..m
            }
        },
        Step::WriteOk => match m.phase {
            Phase::Writing { plan, done } => {
                &&& done < plan.writes(cfg).len()
                &&& m2 == Machine {
                    cur: m.cur.update(
                        plan.writes(cfg)[done as int].0 as int,
                        plan.writes(cfg)[done as int].1,
                    ),
                    dirty: m.dirty.insert(plan.writes(cfg)[done as int].0),
                    phase: Phase::Writing { plan, done: done + 1 },
                    ..m
                }
            },
            _ => false,
        },
        Step::WriteFailed(junk) => match m.phase {
            Phase::Writing { plan, done } => {
                &&& done < plan.writes(cfg).len()
                &&& m2 == Machine {
                    cur: m.cur.update(plan.writes(cfg)[done as int].0 as int, junk),
                    dirty: m.dirty.insert(plan.writes(cfg)[done as int].0),
                    phase: Phase::Idle,
                    ..m
                }
            },
            _ => false,
        },
        Step::FlushBlocks => match m.phase {
            Phase::Writing { plan, done } => {
                &&& done == plan.writes(cfg).len()
                &&& m2 == Machine {
                    arena: m.cur,
                    dirty: Set::empty(),
                    phase: Phase::Written { plan },
                    ..m
                }
            },
            _ => false,
        },
        Step::SlotOk(d) => match (m.phase, m.slots) {
            (Phase::Written { plan }, Slots::Quiet { disk }) => {
                &&& commit_outcome(disk, d, plan.checkpoint(cfg))
                &&& recover(d) == Some(plan.checkpoint(cfg))
                &&& m2 == Machine {
                    slots: Slots::Quiet { disk: d },
                    phase: Phase::Idle,
                    reached: m.reached.insert(plan.epoch()),
                    acks: m.acks.insert(plan.epoch()),
                    acked: plan.epoch(),
                    ..m
                }
            },
            _ => false,
        },
        Step::SlotFailed(v) => match (m.phase, m.slots) {
            (Phase::Written { plan }, Slots::Quiet { disk }) => {
                &&& commit_outcome(disk, v, plan.checkpoint(cfg))
                &&& m2 == Machine {
                    slots: Slots::Pending { from: disk, next: plan.checkpoint(cfg), view: v },
                    phase: Phase::Idle,
                    ..m
                }
            },
            _ => false,
        },
        Step::Crash(d, a) => {
            &&& slot_outcome(m.slots, d)
            &&& a.len() == m.arena.len()
            &&& forall|b: nat| #[trigger]
                m.dirty.contains(b) || b >= a.len() || a[b as int] == m.arena[b as int]
            &&& m2 == Machine {
                slots: Slots::Quiet { disk: d },
                arena: a,
                cur: a,
                dirty: Set::empty(),
                phase: Phase::Idle,
                reached: reach(cfg, m.reached, d),
                ..m
            }
        },
    }
}

/// A sequence of machine states, each one step from the one before.
pub open spec fn trace(cfg: Config, tr: Seq<Machine>, steps: Seq<Step>) -> bool {
    &&& tr.len() == steps.len() + 1
    &&& forall|i: int| 0 <= i < steps.len() ==> step(cfg, #[trigger] tr[i], tr[i + 1], steps[i])
}

// ---------------------------------------------------------------------------------------
// The invariant
// ---------------------------------------------------------------------------------------
/// The shape of a root in an image of `cfg`: entries keyed by epoch, between 1 and K of
/// them, every entry over the image's cells, every block inside the arena, every parent
/// below its epoch.
pub open spec fn root_wf(cfg: Config, r: Root) -> bool {
    &&& keyed(r)
    &&& r.entries.dom().len() > 0
    &&& r.entries.dom().len() <= cfg.k
    &&& forall|ep: nat| #[trigger]
        r.entries.dom().contains(ep) ==> {
            &&& ep >= 1
            &&& r.entries[ep].parent < ep
            &&& r.entries[ep].cells.dom() == cfg.cells
            &&& forall|c: tardis_slot::algebra::CellId| #[trigger]
                r.entries[ep].cells.dom().contains(c) ==> r.entries[ep].cells[c].block < cfg.blocks
        }
}

/// J1 for one root: every entry reads back, in the durable arena, as the store committed
/// under its epoch, and no block it refers to has a write pending.
pub open spec fn reads_back(cfg: Config, m: Machine, r: Root) -> bool {
    &&& forall|ep: nat| #[trigger]
        r.entries.dom().contains(ep) ==> {
            &&& m.stores.dom().contains(ep)
            &&& m.stores[ep].dom() == cfg.cells
            &&& read(m.arena, r.entries[ep]) == Some(m.stores[ep])
        }
    &&& referenced(r).disjoint(m.dirty)
}

/// Everything the invariant asks of a root that some observable disk recovers, with the
/// set of epochs that have reached their commit point once it is durable.
pub open spec fn sound(cfg: Config, m: Machine, r: Root, reached: Set<nat>) -> bool {
    &&& root_wf(cfg, r)
    &&& codec_inverts(cfg.codec, r)
    &&& reads_back(cfg, m, r)
    &&& r.entries.dom() == last_k(reached, cfg.k)
}

/// The good root is sound, and it is `None` only on a device that never had a valid
/// checkpoint.
pub open spec fn good_ok(cfg: Config, m: Machine) -> bool {
    match good(cfg, m) {
        None => recover(durable(m.slots)) is None && m.reached == Set::<nat>::empty(),
        Some(r) => sound(cfg, m, r, m.reached) && m.reached.len() > 0,
    }
}

/// After a failed slot commit, the root it was committing is sound too, holds the good
/// root's entries for the epochs they share, and nothing is pending to the arena.
pub open spec fn pending_ok(cfg: Config, m: Machine) -> bool {
    match m.slots {
        Slots::Quiet { .. } => true,
        Slots::Pending { from, next, view } => {
            &&& commit_outcome(from, view, next)
            &&& next.epoch > epoch_of(recover(from))
            &&& forall|x: nat| #[trigger] m.reached.contains(x) ==> x < next.epoch
            &&& root_of(cfg.codec, next) matches Some(alt) && {
                &&& sound(cfg, m, alt, m.reached.insert(next.epoch))
                &&& forall|ep: nat| #[trigger]
                    alt.entries.dom().contains(ep) && ep != next.epoch ==> (good(
                        cfg,
                        m,
                    ) matches Some(g) && g.entries.dom().contains(ep) && alt.entries[ep]
                        == g.entries[ep])
            }
            &&& m.dirty == Set::<nat>::empty()
            &&& m.phase is Idle
        },
    }
}

/// What a commit in progress has done so far.
pub open spec fn plan_ok(cfg: Config, m: Machine, p: Plan) -> bool {
    &&& m.slots is Quiet
    &&& p.good == good(cfg, m)
    &&& match p.good {
        Some(r) => p.resumed < p.epoch() && if r.entries.dom().contains(p.resumed) {
            p.base == m.stores[p.resumed]
        } else {
            p.base == Map::<tardis_slot::algebra::CellId, Value>::empty()
        },
        None => p.resumed == 0 && p.base == Map::<tardis_slot::algebra::CellId, Value>::empty(),
    }
    &&& p.store.dom() == cfg.cells
    &&& m.stores.dom().contains(p.epoch())
    &&& m.stores[p.epoch()] == p.store
    &&& codec_inverts(cfg.codec, p.root(cfg))
}

/// The commit in progress.
pub open spec fn phase_ok(cfg: Config, m: Machine) -> bool {
    match m.phase {
        Phase::Idle => true,
        Phase::Writing { plan, done } => {
            &&& plan_ok(cfg, m, plan)
            &&& done <= plan.writes(cfg).len()
            &&& forall|b: nat| #[trigger]
                m.dirty.contains(b) ==> exists|i: int|
                    0 <= i < done && #[trigger] plan.writes(cfg)[i].0 == b
            &&& forall|i: int|
                0 <= i < done ==> m.cur[#[trigger] plan.writes(cfg)[i].0 as int] == plan.writes(
                    cfg,
                )[i].1
        },
        Phase::Written { plan } => {
            &&& plan_ok(cfg, m, plan)
            &&& m.dirty == Set::<nat>::empty()
            &&& forall|i: int|
                0 <= i < plan.writes(cfg).len() ==> m.arena[#[trigger] plan.writes(cfg)[i].0 as int]
                    == plan.writes(cfg)[i].1
        },
    }
}

/// The invariant of the machine.
pub open spec fn inv(cfg: Config, m: Machine) -> bool {
    &&& cfg.wf()
    &&& m.arena.len() == cfg.blocks
    &&& m.cur.len() == cfg.blocks
    &&& forall|b: nat|
        b < cfg.blocks && !(#[trigger] m.dirty.contains(b)) ==> m.cur[b as int] == m.arena[b as int]
    &&& good_ok(cfg, m)
    &&& pending_ok(cfg, m)
    &&& phase_ok(cfg, m)
    &&& m.acks.subset_of(m.reached)
    &&& (m.acked == 0 || m.acks.contains(m.acked))
}

} // verus!

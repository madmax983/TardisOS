//! The abstract slot model: two slots, recovery, and the commit step relation.
//!
//! This is the layer where invariants I1 to I4 live. It knows nothing about bytes. The
//! byte layer in [`crate::codec`] and the device contract in [`crate::device`] refine it.
//!
//! # The commit step, generalised
//!
//! The design document's step relation allowed the target slot to be only `Invalid` or
//! `Valid(next)` after a step. That is too strong for a real device. Until the header
//! sector is replaced, the target still carries its old header, and it decodes as a
//! valid *stale* checkpoint whenever the payload bytes under that header happen to match
//! it: before the first payload sector is written, after a torn write that left the old
//! bytes in place, and (rarely) when torn writes from two interrupted commits recombine
//! into an older payload.
//!
//! `commit_step` therefore allows three outcomes for the target: `Invalid`,
//! `Valid(next)`, or a valid checkpoint that recovery still does not choose. The third
//! case is exactly the precondition of a commit ("the target is the slot recovery would
//! not choose") carried through the commit, so it costs nothing in the proofs and loses
//! nothing in the invariants: I1 to I4 are proved as the document states them.
use vstd::prelude::*;

use crate::algebra::Store;

verus! {

/// A store stamped with the epoch at which it was committed.
pub struct Checkpoint {
    /// Commit epoch. Epoch 0 is the initial state and is never written to disk.
    pub epoch: nat,
    /// The durable state at that epoch.
    pub store: Store,
}

/// What one slot of the device decodes to.
pub enum Slot {
    /// Both hashes check and the payload decodes.
    Valid(Checkpoint),
    /// Anything else: blank, foreign, torn or damaged.
    Invalid,
}

/// Names one of the two slots.
pub enum Which {
    /// The first slot on the device.
    A,
    /// The second slot on the device.
    B,
}

/// The abstract disk: two slots and nothing else.
pub struct Disk {
    /// Slot A.
    pub a: Slot,
    /// Slot B.
    pub b: Slot,
}

/// The slot named `w`.
pub open spec fn get(d: Disk, w: Which) -> Slot {
    match w {
        Which::A => d.a,
        Which::B => d.b,
    }
}

/// The slot that is not `w`.
pub open spec fn other(w: Which) -> Which {
    match w {
        Which::A => Which::B,
        Which::B => Which::A,
    }
}

/// The slot recovery chooses, if any: the valid slot with the higher epoch, slot A on a
/// tie.
pub open spec fn latest(d: Disk) -> Option<Which> {
    match (d.a, d.b) {
        (Slot::Valid(x), Slot::Valid(y)) => Some(
            if x.epoch >= y.epoch {
                Which::A
            } else {
                Which::B
            },
        ),
        (Slot::Valid(_), Slot::Invalid) => Some(Which::A),
        (Slot::Invalid, Slot::Valid(_)) => Some(Which::B),
        (Slot::Invalid, Slot::Invalid) => None,
    }
}

/// Recovery: the checkpoint in the slot `latest` chooses. `None` means no valid
/// checkpoint exists and the machine starts from epoch 0.
pub open spec fn recover(d: Disk) -> Option<Checkpoint> {
    match latest(d) {
        Some(w) => match get(d, w) {
            Slot::Valid(c) => Some(c),
            Slot::Invalid => None,
        },
        None => None,
    }
}

/// The epoch a recovery result stands for. No checkpoint means epoch 0.
pub open spec fn epoch_of(r: Option<Checkpoint>) -> nat {
    match r {
        Some(c) => c.epoch,
        None => 0,
    }
}

/// Precondition of a commit of `next` into target `t`.
///
/// The target is the slot recovery would not choose (either slot when neither is valid),
/// and the new epoch is later than the recovered one.
pub open spec fn commit_pre(d: Disk, t: Which, next: Checkpoint) -> bool {
    &&& latest(d) != Some(t)
    &&& next.epoch > epoch_of(recover(d))
}

/// One device-visible step while committing `next` into target `t`. A crash may stop the
/// machine after any step, so `post` ranges over every disk a crash could leave behind.
///
/// See the module documentation for why the target may also hold a stale checkpoint.
pub open spec fn commit_step(pre: Disk, post: Disk, t: Which, next: Checkpoint) -> bool {
    // The good slot is never touched.
    &&& get(post, other(t)) == get(
        pre,
        other(t),
    )
    // The target is torn, fully committed, or stale and still not chosen by recovery.
    &&& match get(post, t) {
        Slot::Invalid => true,
        Slot::Valid(c) => c == next || latest(post) == Some(other(t)),
    }
}

/// The step relation exactly as the design document wrote it: the target is torn or
/// fully committed. Kept to show that `commit_step` only adds behaviours.
pub open spec fn commit_step_strict(pre: Disk, post: Disk, t: Which, next: Checkpoint) -> bool {
    &&& get(post, other(t)) == get(pre, other(t))
    &&& (get(post, t) == Slot::Invalid || get(post, t) == Slot::Valid(next))
}

/// The three-outcome step relation: the target keeps its pre-commit value, is torn, or
/// is fully committed.
pub open spec fn commit_step_keep(pre: Disk, post: Disk, t: Which, next: Checkpoint) -> bool {
    &&& get(post, other(t)) == get(pre, other(t))
    &&& (get(post, t) == get(pre, t) || get(post, t) == Slot::Invalid || get(post, t)
        == Slot::Valid(next))
}

/// A whole commit seen from the device: the disk before the commit followed by the disk
/// after each step. A crash truncates the trace at any point.
pub open spec fn commit_trace(tr: Seq<Disk>, t: Which, next: Checkpoint) -> bool {
    &&& tr.len() >= 1
    &&& commit_pre(tr[0], t, next)
    &&& forall|i: int| 0 <= i < tr.len() - 1 ==> commit_step(#[trigger] tr[i], tr[i + 1], t, next)
}

/// One commit attempt from start to wherever it stopped: completed, or cut short by a
/// crash after any step. `post` is the disk the next boot finds.
pub open spec fn attempt(pre: Disk, post: Disk) -> bool {
    exists|t: Which, next: Checkpoint|
        #![trigger commit_step(pre, post, t, next)]
        commit_pre(pre, t, next) && commit_step(pre, post, t, next)
}

/// A sequence of disks as successive boots find them, across any number of commits and
/// crashes. Consecutive disks are equal (nothing was committed) or related by one
/// commit attempt.
pub open spec fn history(h: Seq<Disk>) -> bool {
    forall|i: int| 0 <= i < h.len() - 1 ==> (#[trigger] h[i]) == h[i + 1] || attempt(h[i], h[i + 1])
}

/// The disk together with the last epoch the kernel acknowledged.
pub struct Run {
    /// The durable disk.
    pub disk: Disk,
    /// The epoch of the last acknowledged commit, 0 if none was ever acknowledged.
    pub acked: nat,
}

/// One event in the life of the machine.
///
/// - Nothing durable happens (the task runs, the machine reboots).
/// - A commit attempt stops before it is acknowledged; the acknowledged epoch stays.
/// - A commit attempt completes with `next` in the target and is acknowledged.
pub open spec fn run_step(pre: Run, post: Run) -> bool {
    ||| post == pre
    ||| exists|t: Which, next: Checkpoint|
        #![trigger commit_step(pre.disk, post.disk, t, next)]
        commit_pre(pre.disk, t, next) && commit_step(pre.disk, post.disk, t, next) && {
            ||| post.acked == pre.acked
            ||| (get(post.disk, t) == Slot::Valid(next) && post.acked == next.epoch)
        }
}

/// A sequence of machine states linked by `run_step`, starting from a state whose
/// acknowledged epoch is already durable.
pub open spec fn run_history(h: Seq<Run>) -> bool {
    &&& h.len() >= 1
    &&& h[0].acked <= epoch_of(recover(h[0].disk))
    &&& forall|i: int| 0 <= i < h.len() - 1 ==> run_step(#[trigger] h[i], h[i + 1])
}

} // verus!

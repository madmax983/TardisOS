//! Proofs of the slot invariants over the abstract model (lemmas 1 to 5).
//!
//! | Lemma | Gives |
//! |---|---|
//! | `commit_step_safe` | I1 and I3 for a single step |
//! | `recover_is_max` | I2 |
//! | `commit_trace_safe` | I1 and I3 for a whole commit with a crash anywhere |
//! | `epochs_monotone` | recovered epochs never go backward |
//! | `ack_implies_durable` | I4 |
//!
//! Lemma 6 (`encode_canonical`, I5) is in [`crate::codec`].
//!
//! # How these reach the executable code
//!
//! The lemmas here are about the abstract model only. [`crate::refine`] carries them
//! to `commit_exec`:
//!
//! | Here | For `commit_exec`, in `refine` |
//! |---|---|
//! | `commit_step_recovers` (lemma 1 under the commit precondition), `recover_is_max` | `lemma_crash_safe_recovers`, `commit_exec_recovers_old_or_new`: I1 and I3 for every device state of a commit |
//! | `epochs_monotone` | `recovered_epochs_never_decrease` |
//! | `ack_implies_durable` | `acknowledged_commits_stay_durable` |
//!
//! `commit_step_safe`, `commit_step_safe_first` and `commit_trace_safe` are model-only:
//! they state lemmas 1 and 3 in the words of the design document and are not called by
//! the refinement. A whole executable commit with a crash anywhere is covered instead
//! by the phase invariant of `refine` with lemma 7, which shows every device state of
//! a commit to be one `commit_step` from the disk before it, and `commit_step_recovers`
//! then gives what lemma 3 gives for a trace.
use vstd::prelude::*;

#[cfg(verus_only)]
use crate::model::{
    attempt, commit_pre, commit_step, commit_step_keep, commit_step_strict, commit_trace, epoch_of,
    get, history, latest, other, recover, run_history, run_step, Checkpoint, Disk, Run, Slot,
    Which,
};

verus! {

/// Lemma 1, the spine lemma, as the design document states it.
///
/// With a good checkpoint in the slot that is not the target, any step of a commit of a
/// later epoch leaves the good slot untouched (I1), and recovery returns exactly the
/// good checkpoint or exactly the new one (I3), never an earlier epoch.
pub proof fn commit_step_safe(pre: Disk, post: Disk, t: Which, next: Checkpoint, good: Checkpoint)
    requires
        get(pre, other(t)) == Slot::Valid(good),
        next.epoch > good.epoch,
        commit_step(pre, post, t, next),
    ensures
        get(post, other(t)) == Slot::Valid(good),
        recover(post) == Some(good) || recover(post) == Some(next),
        recover(post).unwrap().epoch >= good.epoch,
{
}

/// Lemma 1 for the first commits ever, when the slot that is not the target holds no
/// checkpoint. Recovery finds nothing or exactly the new checkpoint.
pub proof fn commit_step_safe_first(pre: Disk, post: Disk, t: Which, next: Checkpoint)
    requires
        get(pre, other(t)) == Slot::Invalid,
        commit_step(pre, post, t, next),
    ensures
        get(post, other(t)) == Slot::Invalid,
        recover(post) is None || recover(post) == Some(next),
{
}

/// Lemma 1 in the form the trace lemmas use: under the commit precondition a step
/// leaves recovery at its pre-commit result or moves it to exactly the new checkpoint.
pub proof fn commit_step_recovers(pre: Disk, post: Disk, t: Which, next: Checkpoint)
    requires
        commit_pre(pre, t, next),
        commit_step(pre, post, t, next),
    ensures
        get(post, other(t)) == get(pre, other(t)),
        recover(post) == recover(pre) || recover(post) == Some(next),
        get(post, t) == Slot::Valid(next) ==> recover(post) == Some(next),
        epoch_of(recover(post)) >= epoch_of(recover(pre)),
{
}

/// The design document's two-outcome step relation is a special case of
/// `commit_step`.
pub proof fn lemma_strict_step_is_step(pre: Disk, post: Disk, t: Which, next: Checkpoint)
    requires
        commit_step_strict(pre, post, t, next),
    ensures
        commit_step(pre, post, t, next),
{
}

/// The three-outcome step relation (target keeps its pre-commit value, is torn, or is
/// committed) is a special case of `commit_step` when the target is the slot recovery
/// would not choose.
pub proof fn lemma_keep_step_is_step(pre: Disk, post: Disk, t: Which, next: Checkpoint)
    requires
        latest(pre) != Some(t),
        commit_step_keep(pre, post, t, next),
    ensures
        commit_step(pre, post, t, next),
{
}

/// Under the commit precondition the step relation is reflexive: a crash before the
/// first write leaves a disk that is a legal outcome of the commit.
pub proof fn lemma_step_reflexive(pre: Disk, t: Which, next: Checkpoint)
    requires
        latest(pre) != Some(t),
    ensures
        commit_step(pre, pre, t, next),
{
}

/// Lemma 2: recovery is maximal (I2).
///
/// `recover` is a spec function of the disk, so it is pure by construction. It returns
/// a checkpoint that some slot validly holds, no valid slot has a higher epoch, and it
/// returns nothing only when neither slot is valid.
pub proof fn recover_is_max(d: Disk)
    ensures
        forall|w: Which|
            (#[trigger] get(d, w)) matches Slot::Valid(c) ==> recover(d) is Some && recover(
                d,
            ).unwrap().epoch >= c.epoch,
        recover(d) is Some ==> exists|w: Which| #[trigger]
            get(d, w) == Slot::Valid(recover(d).unwrap()),
        recover(d) is None <==> (d.a is Invalid && d.b is Invalid),
{
    if recover(d) is Some {
        let w = latest(d).unwrap();
        assert(get(d, w) == Slot::Valid(recover(d).unwrap()));
    }
}

/// Lemma 3: a whole commit is safe with a crash anywhere.
///
/// At every point `i` of a commit trace the slot that is not the target still holds
/// what it held before the commit (I1), and recovery returns exactly the pre-commit
/// result or exactly the new checkpoint (I3). The prefix of the trace up to `i` is
/// itself summarised by one `commit_step`, which is what lets a crashed commit count
/// as a single `attempt`.
pub proof fn commit_trace_safe(tr: Seq<Disk>, t: Which, next: Checkpoint, i: int)
    requires
        commit_trace(tr, t, next),
        0 <= i < tr.len(),
    ensures
        get(tr[i], other(t)) == get(tr[0], other(t)),
        recover(tr[i]) == recover(tr[0]) || recover(tr[i]) == Some(next),
        recover(tr[0]) is Some ==> {
            ||| get(tr[i], other(t)) == Slot::Valid(recover(tr[0]).unwrap())
            ||| get(tr[i], t) == Slot::Valid(next)
        },
        epoch_of(recover(tr[i])) >= epoch_of(recover(tr[0])),
        commit_step(tr[0], tr[i], t, next),
    decreases i,
{
    if i == 0 {
        lemma_step_reflexive(tr[0], t, next);
    } else {
        commit_trace_safe(tr, t, next, i - 1);
        assert(commit_step(tr[i - 1], tr[i - 1 + 1], t, next));
        assert(commit_step(tr[0], tr[i], t, next));
        commit_step_recovers(tr[0], tr[i], t, next);
    }
}

/// One commit attempt never lowers the recovered epoch.
pub proof fn lemma_attempt_monotone(pre: Disk, post: Disk)
    requires
        attempt(pre, post),
    ensures
        epoch_of(recover(pre)) <= epoch_of(recover(post)),
{
    let (t, next) = choose|t: Which, next: Checkpoint|
        #![trigger commit_step(pre, post, t, next)]
        commit_pre(pre, t, next) && commit_step(pre, post, t, next);
    commit_step_recovers(pre, post, t, next);
}

/// Lemma 4: across any sequence of commits and crashes the recovered epoch never goes
/// backward.
pub proof fn epochs_monotone(h: Seq<Disk>, i: int, j: int)
    requires
        history(h),
        0 <= i <= j < h.len(),
    ensures
        epoch_of(recover(h[i])) <= epoch_of(recover(h[j])),
    decreases j - i,
{
    if i < j {
        epochs_monotone(h, i, j - 1);
        assert(h[j - 1] == h[j - 1 + 1] || attempt(h[j - 1], h[j - 1 + 1]));
        if h[j - 1] != h[j] {
            lemma_attempt_monotone(h[j - 1], h[j]);
        }
    }
}

/// One machine event keeps the acknowledged epoch durable and never lowers either the
/// acknowledged or the recovered epoch.
pub proof fn lemma_run_step_safe(pre: Run, post: Run)
    requires
        run_step(pre, post),
        pre.acked <= epoch_of(recover(pre.disk)),
    ensures
        post.acked <= epoch_of(recover(post.disk)),
        pre.acked <= post.acked,
        epoch_of(recover(pre.disk)) <= epoch_of(recover(post.disk)),
{
    if post != pre {
        let (t, next) = choose|t: Which, next: Checkpoint|
            #![trigger commit_step(pre.disk, post.disk, t, next)]
            commit_pre(pre.disk, t, next) && commit_step(pre.disk, post.disk, t, next) && {
                ||| post.acked == pre.acked
                ||| (get(post.disk, t) == Slot::Valid(next) && post.acked == next.epoch)
            };
        commit_step_recovers(pre.disk, post.disk, t, next);
    }
}

/// Every state of a run history has its acknowledged epoch durable.
pub proof fn lemma_run_history_acked_durable(h: Seq<Run>, j: int)
    requires
        run_history(h),
        0 <= j < h.len(),
    ensures
        h[j].acked <= epoch_of(recover(h[j].disk)),
    decreases j,
{
    if j > 0 {
        lemma_run_history_acked_durable(h, j - 1);
        assert(run_step(h[j - 1], h[j - 1 + 1]));
        lemma_run_step_safe(h[j - 1], h[j]);
    }
}

/// Lemma 5: an acknowledged commit is durable (I4).
///
/// Once an epoch has been acknowledged at point `i`, recovery at any later point `j`,
/// after any further commits and crashes, returns an epoch at least that high. Since a
/// commit stops the task, at most one checkpoint interval of work is lost.
pub proof fn ack_implies_durable(h: Seq<Run>, i: int, j: int)
    requires
        run_history(h),
        0 <= i <= j < h.len(),
    ensures
        epoch_of(recover(h[j].disk)) >= h[i].acked,
    decreases j - i,
{
    if i == j {
        lemma_run_history_acked_durable(h, j);
    } else {
        ack_implies_durable(h, i, j - 1);
        lemma_run_history_acked_durable(h, j - 1);
        assert(run_step(h[j - 1], h[j - 1 + 1]));
        lemma_run_step_safe(h[j - 1], h[j]);
    }
}

} // verus!

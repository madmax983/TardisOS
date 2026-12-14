//! The retention policy: the last K epochs.
//!
//! `retain(k, old, new)` is the one pure function from the old retained set and the new
//! epoch to the new retained set (design doc, "Retention"). It keeps the `k` largest
//! epochs of `old` with `new` added. A later milestone can swap it; the proofs use only
//! the lemmas of this module.
use vstd::prelude::*;

verus! {

/// Whether `m` is the largest element of `s`.
pub open spec fn is_max(s: Set<nat>, m: nat) -> bool {
    s.contains(m) && forall|x: nat| s.contains(x) ==> x <= m
}

/// The largest element of a finite, non-empty set of epochs.
pub open spec fn max_of(s: Set<nat>) -> nat {
    choose|m: nat| is_max(s, m)
}

/// A finite, non-empty set of epochs has a largest element.
pub proof fn lemma_max_exists(s: Set<nat>)
    requires
        s.len() > 0,
    ensures
        is_max(s, max_of(s)),
    decreases s.len(),
{
    let x = s.choose();
    let rest = s.remove(x);
    if rest.len() == 0 {
        assert forall|j: nat| s.contains(j) implies j <= x by {
            if j != x {
                assert(rest.contains(j));
            }
        }
        assert(is_max(s, x));
    } else {
        lemma_max_exists(rest);
        let m = max_of(rest);
        let k = if x >= m {
            x
        } else {
            m
        };
        assert forall|j: nat| s.contains(j) implies j <= k by {
            if j != x {
                assert(rest.contains(j));
            }
        }
        assert(is_max(s, k));
    }
}

/// The largest element is unique.
pub proof fn lemma_max_is(s: Set<nat>, m: nat)
    requires
        is_max(s, m),
    ensures
        max_of(s) == m,
{
    assert(s.contains(m));
    lemma_max_exists(s);
}

/// The `k` largest elements of `s` (all of `s` when it has fewer than `k`).
pub open spec fn last_k(s: Set<nat>, k: nat) -> Set<nat>
    decreases k,
{
    if k == 0 || s.len() == 0 {
        Set::empty()
    } else {
        last_k(s.remove(max_of(s)), (k - 1) as nat).insert(max_of(s))
    }
}

/// The retention policy: the epochs kept when epoch `new` is committed on top of the
/// retained set `old`. The last `k` of them.
pub open spec fn retain(k: nat, old: Set<nat>, new: nat) -> Set<nat> {
    last_k(old.insert(new), k)
}

/// `last_k` keeps a subset, of exactly `min(|s|, k)` elements, and it keeps the
/// largest element whenever it keeps anything.
pub proof fn lemma_last_k_basic(s: Set<nat>, k: nat)
    ensures
        last_k(s, k).subset_of(s),
        last_k(s, k).len() == if s.len() < k {
            s.len()
        } else {
            k
        },
        k >= 1 && s.len() > 0 ==> last_k(s, k).contains(max_of(s)),
    decreases k,
{
    if k != 0 && s.len() != 0 {
        lemma_max_exists(s);
        let m = max_of(s);
        let rest = s.remove(m);
        lemma_last_k_basic(rest, (k - 1) as nat);
        assert(!last_k(rest, (k - 1) as nat).contains(m));
    }
}

/// Adding an epoch above every element of `s` puts it in the window and pushes the
/// window of `s` down by one place.
pub proof fn lemma_last_k_insert_top(s: Set<nat>, n: nat, k: nat)
    requires
        k >= 1,
        forall|x: nat| s.contains(x) ==> x < n,
    ensures
        last_k(s.insert(n), k) == last_k(s, (k - 1) as nat).insert(n),
{
    let t = s.insert(n);
    assert(is_max(t, n));
    lemma_max_is(t, n);
    assert(t.remove(n) =~= s);
    assert(t.len() > 0);
}

/// A window of a window is the smaller window.
pub proof fn lemma_last_k_last_k(s: Set<nat>, a: nat, b: nat)
    requires
        b <= a,
    ensures
        last_k(last_k(s, a), b) == last_k(s, b),
    decreases a,
{
    if b == 0 {
    } else if s.len() == 0 {
        assert(last_k(s, a) == Set::<nat>::empty());
    } else {
        lemma_max_exists(s);
        let m = max_of(s);
        let rest = s.remove(m);
        let inner = last_k(rest, (a - 1) as nat);
        lemma_last_k_basic(rest, (a - 1) as nat);
        assert forall|x: nat| inner.contains(x) implies x < m by {
            assert(rest.contains(x));
        }
        lemma_last_k_insert_top(inner, m, b);
        lemma_last_k_last_k(rest, (a - 1) as nat, (b - 1) as nat);
    }
}

/// The window is closed upwards in `s`: an element of `s` at least as large as an
/// element of the window is in the window.
pub proof fn lemma_last_k_window(s: Set<nat>, k: nat, x: nat, y: nat)
    requires
        s.contains(x),
        last_k(s, k).contains(y),
        y <= x,
    ensures
        last_k(s, k).contains(x),
    decreases k,
{
    lemma_max_exists(s);
    let m = max_of(s);
    if x != m {
        let rest = s.remove(m);
        lemma_last_k_basic(rest, (k - 1) as nat);
        if y == m {
            assert(x <= m);
        } else {
            lemma_last_k_window(rest, (k - 1) as nat, x, y);
        }
    }
}

/// The retention policy keeps the window of everything that ever reached its commit
/// point: if the old retained set is the last `k` of `reached`, the new one is the last
/// `k` of `reached` with the new epoch, when that epoch is above all of `reached`.
pub proof fn lemma_retain_tracks(reached: Set<nat>, k: nat, n: nat)
    requires
        k >= 1,
        forall|x: nat| reached.contains(x) ==> x < n,
    ensures
        retain(k, last_k(reached, k), n) == last_k(reached.insert(n), k),
{
    let w = last_k(reached, k);
    lemma_last_k_basic(reached, k);
    assert forall|x: nat| w.contains(x) implies x < n by {
        assert(reached.contains(x));
    }
    lemma_last_k_insert_top(w, n, k);
    lemma_last_k_last_k(reached, k, (k - 1) as nat);
    lemma_last_k_insert_top(reached, n, k);
}

} // verus!

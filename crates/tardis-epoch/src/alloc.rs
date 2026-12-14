//! The block allocator as a pure function (proof order, lemma 2).
//!
//! A block is free when no entry of the good root refers to it. The free set is a
//! function of the root and is never stored. A commit takes the lowest-numbered free
//! blocks, one per cell of its delta, in ascending cell id order (ADR 0002, decision
//! 4). Nothing in the choice depends on what the arena holds, so placement is
//! deterministic even though free blocks may hold stale bytes of abandoned commits.
use vstd::prelude::*;

#[cfg(verus_only)]
use crate::root::{referenced, Root};
#[cfg(verus_only)]
use tardis_slot::algebra::{CellId, Delta, Store, Value};
#[cfg(verus_only)]
use tardis_slot::codec::{
    ascending, cells_of, has_id, lemma_cells_of_store, lemma_min_exists, lemma_store_of_dom,
    min_key, store_of,
};

verus! {

/// The blocks below `n` that `r` does not refer to, in ascending order.
pub open spec fn free_below(r: Root, n: nat) -> Seq<nat>
    decreases n,
{
    if n == 0 {
        Seq::empty()
    } else {
        let prev = free_below(r, (n - 1) as nat);
        if referenced(r).contains((n - 1) as nat) {
            prev
        } else {
            prev.push((n - 1) as nat)
        }
    }
}

/// The writes of a commit with delta `d` against the good root `r` in an arena of `n`
/// blocks: the `i`-th cell of the delta, in ascending id order, goes to the `i`-th free
/// block.
pub open spec fn alloc_writes(r: Root, d: Delta, n: nat) -> Seq<(nat, Value)> {
    Seq::new(cells_of(d).len(), |i: int| (free_below(r, n)[i], cells_of(d)[i].1))
}

/// Where cell `c` of the delta `d` is placed: its position in ascending id order.
pub open spec fn index_of(d: Delta, c: CellId) -> int {
    choose|i: int| 0 <= i < cells_of(d).len() && (#[trigger] cells_of(d)[i]).0 == c
}

/// The block cell `c` of the delta `d` is written to.
pub open spec fn placement(r: Root, d: Delta, n: nat, c: CellId) -> nat {
    free_below(r, n)[index_of(d, c)]
}

/// Whether there are enough free blocks for the delta.
pub open spec fn alloc_fits(r: Root, d: Delta, n: nat) -> bool {
    d.dom().len() <= free_below(r, n).len()
}

/// The referenced blocks below `n`.
pub open spec fn referenced_below(r: Root, n: nat) -> Set<nat> {
    referenced(r).filter(|b: nat| b < n)
}

/// The free list is ascending, holds exactly the free blocks below `n`, and together
/// with the referenced blocks below `n` accounts for every block below `n`.
pub proof fn lemma_free_below(r: Root, n: nat)
    ensures
        forall|i: int|
            0 <= i < free_below(r, n).len() ==> #[trigger] free_below(r, n)[i] < n && !referenced(
                r,
            ).contains(free_below(r, n)[i]),
        forall|i: int, j: int|
            #![trigger free_below(r, n)[i], free_below(r, n)[j]]
            0 <= i < j < free_below(r, n).len() ==> free_below(r, n)[i] < free_below(r, n)[j],
        forall|b: nat|
            b < n && !(#[trigger] referenced(r).contains(b)) ==> exists|i: int|
                0 <= i < free_below(r, n).len() && free_below(r, n)[i] == b,
        free_below(r, n).len() + referenced_below(r, n).len() == n,
    decreases n,
{
    if n == 0 {
        assert(referenced_below(r, 0) =~= Set::<nat>::empty());
    } else {
        let m = (n - 1) as nat;
        lemma_free_below(r, m);
        let prev = free_below(r, m);
        let cur = free_below(r, n);
        if referenced(r).contains(m) {
            assert(referenced_below(r, n) =~= referenced_below(r, m).insert(m));
            assert(!referenced_below(r, m).contains(m));
        } else {
            assert(referenced_below(r, n) =~= referenced_below(r, m));
            assert forall|i: int| 0 <= i < cur.len() implies #[trigger] cur[i] < n && !referenced(
                r,
            ).contains(cur[i]) by {
                if i < prev.len() {
                    assert(cur[i] == prev[i]);
                }
            }
            assert forall|i: int, j: int|
                #![trigger cur[i], cur[j]]
                0 <= i < j < cur.len() implies cur[i] < cur[j] by {
                assert(cur[i] == prev[i]);
                if j < prev.len() {
                    assert(cur[j] == prev[j]);
                }
            }
            assert forall|b: nat| b < n && !(#[trigger] referenced(r).contains(b)) implies exists|
                i: int,
            |
                0 <= i < cur.len() && cur[i] == b by {
                if b == m {
                    assert(cur[prev.len() as int] == b);
                } else {
                    let i = choose|i: int| 0 <= i < prev.len() && prev[i] == b;
                    assert(cur[i] == b);
                }
            }
        }
    }
}

/// The value at each position of the ascending cell list of a store is the store's.
pub proof fn lemma_cells_of_index(s: Store, i: int)
    requires
        0 <= i < cells_of(s).len(),
    ensures
        s.dom().contains(cells_of(s)[i].0),
        s[cells_of(s)[i].0] == cells_of(s)[i].1,
    decreases s.dom().len(),
{
    lemma_cells_of_store(s);
    if s.dom().len() != 0 {
        lemma_min_exists(s.dom());
        let k = min_key(s.dom());
        let rest = s.remove(k);
        if i > 0 {
            lemma_cells_of_index(rest, i - 1);
            assert(cells_of(s)[i] == cells_of(rest)[i - 1]);
        }
    }
}

/// Every cell of a delta has a position in its ascending cell list, and only one.
pub proof fn lemma_index_of(d: Delta, c: CellId)
    requires
        d.dom().contains(c),
    ensures
        0 <= index_of(d, c) < cells_of(d).len(),
        cells_of(d)[index_of(d, c)] == (c, d[c]),
        forall|j: int|
            0 <= j < cells_of(d).len() && (#[trigger] cells_of(d)[j]).0 == c ==> j == index_of(
                d,
                c,
            ),
{
    lemma_cells_of_store(d);
    lemma_store_of_dom(cells_of(d));
    assert(store_of(cells_of(d)).dom().contains(c));
    assert(has_id(cells_of(d), c));
    let i = index_of(d, c);
    lemma_cells_of_index(d, i);
    let l = cells_of(d);
    assert forall|j: int| 0 <= j < l.len() && (#[trigger] l[j]).0 == c implies j == i by {
        if j < i {
            assert(l[j].0 < l[i].0);
        } else if j > i {
            assert(l[i].0 < l[j].0);
        }
    }
}

/// Lemma 2, `alloc_is_free_and_total`.
///
/// When the delta fits, the writes go to distinct blocks inside the arena, none of
/// them referenced by the good root (J3), each cell of the delta to its `placement`
/// with its value, and there is one write per cell of the delta and no other (J2).
/// The blocks are the lowest free ones: a free block below a block written is written
/// too, by an earlier write.
///
/// The delta fits whenever the root has at most `k` entries of at most `s` cells, the
/// delta at most `s` cells, and the arena at least `(k + 1) * s` blocks (J5).
pub proof fn alloc_is_free_and_total(r: Root, d: Delta, n: nat, k: nat, s: nat)
    ensures
        alloc_writes(r, d, n).len() == d.dom().len(),
        alloc_fits(r, d, n) ==> {
            &&& forall|i: int|
                0 <= i < alloc_writes(r, d, n).len() ==> #[trigger] alloc_writes(r, d, n)[i].0 < n
                    && !referenced(r).contains(alloc_writes(r, d, n)[i].0)
            &&& forall|i: int, j: int|
                #![trigger alloc_writes(r, d, n)[i], alloc_writes(r, d, n)[j]]
                0 <= i < alloc_writes(r, d, n).len() && 0 <= j < alloc_writes(r, d, n).len() && i
                    != j ==> alloc_writes(r, d, n)[i].0 != alloc_writes(r, d, n)[j].0
            &&& forall|c: CellId| #[trigger]
                d.dom().contains(c) ==> 0 <= index_of(d, c) < alloc_writes(r, d, n).len()
                    && alloc_writes(r, d, n)[index_of(d, c)] == (placement(r, d, n, c), d[c])
            &&& forall|i: int, b: nat|
                #![trigger alloc_writes(r, d, n)[i], referenced(r).contains(b)]
                0 <= i < alloc_writes(r, d, n).len() && b < alloc_writes(r, d, n)[i].0
                    && !referenced(r).contains(b) ==> exists|j: int|
                    0 <= j < i && #[trigger] alloc_writes(r, d, n)[j].0 == b
        },
        r.entries.dom().len() <= k && (forall|ep: nat| #[trigger]
            r.entries.dom().contains(ep) ==> r.entries[ep].cells.dom().len() <= s) && d.dom().len()
            <= s && n >= (k + 1) * s ==> alloc_fits(r, d, n),
{
    lemma_cells_of_store(d);
    lemma_free_below(r, n);
    let w = alloc_writes(r, d, n);
    let f = free_below(r, n);
    if alloc_fits(r, d, n) {
        assert forall|i: int| 0 <= i < w.len() implies #[trigger] w[i].0 < n && !referenced(
            r,
        ).contains(w[i].0) by {
            assert(w[i].0 == f[i]);
        }
        assert forall|i: int, j: int|
            #![trigger w[i], w[j]]
            0 <= i < w.len() && 0 <= j < w.len() && i != j implies w[i].0 != w[j].0 by {
            assert(w[i].0 == f[i] && w[j].0 == f[j]);
            if i < j {
                assert(f[i] < f[j]);
            } else {
                assert(f[j] < f[i]);
            }
        }
        assert forall|c: CellId| #[trigger] d.dom().contains(c) implies 0 <= index_of(d, c)
            < w.len() && w[index_of(d, c)] == (placement(r, d, n, c), d[c]) by {
            lemma_index_of(d, c);
        }
        assert forall|i: int, b: nat|
            #![trigger w[i], referenced(r).contains(b)]
            0 <= i < w.len() && b < w[i].0 && !referenced(r).contains(b) implies exists|j: int|
            0 <= j < i && #[trigger] w[j].0 == b by {
            assert(w[i].0 == f[i]);
            assert(b < n);
            let j = choose|j: int| 0 <= j < f.len() && f[j] == b;
            if j >= i {
                if j > i {
                    assert(f[i] < f[j]);
                }
            }
            assert(w[j].0 == f[j]);
        }
    }
    if r.entries.dom().len() <= k && (forall|ep: nat| #[trigger]
        r.entries.dom().contains(ep) ==> r.entries[ep].cells.dom().len() <= s) && d.dom().len() <= s
        && n >= (k + 1) * s {
        crate::root::lemma_referenced_len(r, s);
        vstd::set_lib::lemma_len_subset(referenced_below(r, n), referenced(r));
        assert(r.entries.dom().len() * s <= k * s) by (nonlinear_arith)
            requires
                r.entries.dom().len() <= k,
        ;
        assert((k + 1) * s == k * s + s) by (nonlinear_arith);
    }
}

} // verus!

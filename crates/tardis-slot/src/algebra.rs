//! The cell and delta algebra.
//!
//! A `Store` maps cell ids to values. A `Delta` is the partial map of cells one epoch
//! wrote. Two operations combine deltas:
//!
//! - **Sequencing** (`compose`, `apply`): the later write overrides the earlier one.
//!   Deltas under `compose` form a monoid with `empty_delta` as identity, and `apply`
//!   is the action of that monoid on stores.
//! - **Landing within one epoch** (`join`): defined only for deltas with disjoint
//!   footprints. Deltas under `join` form a partial commutative monoid, again with
//!   `empty_delta` as unit.
//!
//! Milestone 0 has one writer and commits a full image, so `join` is specified and its
//! laws are proved, but the executable code only ever exercises the trivial case.
use vstd::prelude::*;

verus! {

/// Abstract cell identifier.
pub type CellId = nat;

/// Abstract cell contents.
pub type Value = Seq<u8>;

/// The durable state of the machine: a map from cell ids to values.
pub type Store = Map<CellId, Value>;

/// The cells one epoch wrote.
pub type Delta = Map<CellId, Value>;

/// The delta that writes nothing. Identity of `compose` and unit of `join`.
pub open spec fn empty_delta() -> Delta {
    Map::empty()
}

/// Sequencing of a delta after a store: a later write overrides an earlier one.
pub open spec fn apply(s: Store, d: Delta) -> Store {
    s.union_prefer_right(d)
}

/// Sequencing of two deltas: `d2` happens after `d1` and overrides it.
pub open spec fn compose(d1: Delta, d2: Delta) -> Delta {
    d1.union_prefer_right(d2)
}

/// Whether two deltas have disjoint footprints.
pub open spec fn disjoint(a: Delta, b: Delta) -> bool {
    a.dom().disjoint(b.dom())
}

/// Landing of two deltas within one epoch. `None` when the footprints overlap, so the
/// operation is partial.
pub open spec fn join(a: Delta, b: Delta) -> Option<Delta> {
    if disjoint(a, b) {
        Some(a.union_prefer_right(b))
    } else {
        None
    }
}

/// `join` lifted to an already-partial left operand, used to state associativity.
pub open spec fn join_opt(a: Option<Delta>, b: Delta) -> Option<Delta> {
    match a {
        Some(x) => join(x, b),
        None => None,
    }
}

/// Monoid law: the empty delta is a left and right identity of `compose`.
pub proof fn lemma_compose_identity(d: Delta)
    ensures
        compose(empty_delta(), d) == d,
        compose(d, empty_delta()) == d,
{
    assert(compose(empty_delta(), d) =~= d);
    assert(compose(d, empty_delta()) =~= d);
}

/// Monoid law: `compose` is associative.
pub proof fn lemma_compose_associative(d1: Delta, d2: Delta, d3: Delta)
    ensures
        compose(compose(d1, d2), d3) == compose(d1, compose(d2, d3)),
{
    assert(compose(compose(d1, d2), d3) =~= compose(d1, compose(d2, d3)));
}

/// Action law: applying the empty delta changes nothing.
pub proof fn lemma_apply_identity(s: Store)
    ensures
        apply(s, empty_delta()) == s,
{
    assert(apply(s, empty_delta()) =~= s);
}

/// Action law: applying two deltas in turn equals applying their composition.
pub proof fn lemma_apply_compose(s: Store, d1: Delta, d2: Delta)
    ensures
        apply(apply(s, d1), d2) == apply(s, compose(d1, d2)),
{
    assert(apply(apply(s, d1), d2) =~= apply(s, compose(d1, d2)));
}

/// A full image is the delta applied to the empty store.
pub proof fn lemma_full_image_is_delta_on_empty(d: Delta)
    ensures
        apply(Map::empty(), d) == d,
{
    assert(apply(Map::empty(), d) =~= d);
}

/// Partial commutative monoid law: the empty delta is the unit of `join`, and joining
/// with it is always defined.
pub proof fn lemma_join_unit(a: Delta)
    ensures
        join(a, empty_delta()) == Some(a),
        join(empty_delta(), a) == Some(a),
{
    assert(a.union_prefer_right(empty_delta()) =~= a);
    assert(empty_delta().union_prefer_right(a) =~= a);
}

/// Partial commutative monoid law: `join` is commutative, including in whether it is
/// defined.
pub proof fn lemma_join_commutative(a: Delta, b: Delta)
    ensures
        join(a, b) == join(b, a),
{
    if disjoint(a, b) {
        assert(a.union_prefer_right(b) =~= b.union_prefer_right(a));
    }
}

/// Partial commutative monoid law: `join` is associative, including in whether it is
/// defined. Either both groupings are undefined or both are defined and equal.
pub proof fn lemma_join_associative(a: Delta, b: Delta, c: Delta)
    ensures
        join_opt(join(a, b), c) == join_opt(join(b, c), a),
{
    let left = join_opt(join(a, b), c);
    let right = join_opt(join(b, c), a);
    if disjoint(a, b) && disjoint(a.union_prefer_right(b), c) {
        assert(disjoint(b, c));
        assert(disjoint(b.union_prefer_right(c), a));
        assert(a.union_prefer_right(b).union_prefer_right(c) =~= b.union_prefer_right(
            c,
        ).union_prefer_right(a));
    } else if disjoint(b, c) && disjoint(b.union_prefer_right(c), a) {
        assert(disjoint(a, b));
        assert(disjoint(a.union_prefer_right(b), c));
    } else {
        assert(left is None);
        assert(right is None);
    }
}

/// Where `join` is defined it agrees with `compose` in either order, so writes with
/// disjoint footprints may land in any order within an epoch.
pub proof fn lemma_join_is_order_independent(s: Store, a: Delta, b: Delta)
    requires
        disjoint(a, b),
    ensures
        join(a, b) == Some(compose(a, b)),
        compose(a, b) == compose(b, a),
        apply(apply(s, a), b) == apply(apply(s, b), a),
        apply(s, join(a, b).unwrap()) == apply(apply(s, a), b),
{
    assert(compose(a, b) =~= compose(b, a));
    assert(apply(apply(s, a), b) =~= apply(apply(s, b), a));
    assert(apply(s, compose(a, b)) =~= apply(apply(s, a), b));
}

} // verus!

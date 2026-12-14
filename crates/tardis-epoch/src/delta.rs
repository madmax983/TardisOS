//! Deltas as a function of two stores (proof order, lemma 1).
//!
//! The delta of a commit is the set of cells whose value differs from the parent's,
//! with their new values. It is decided by comparing values (ADR 0002, decision 3), so
//! it is a function of the two stores and of nothing else. The set of cell ids is fixed
//! for the life of an image, so the stores compared always have the same cells, except
//! at the first commit of a blank device, whose parent is the empty store.
use vstd::prelude::*;

#[cfg(verus_only)]
use tardis_slot::algebra::{apply, empty_delta, lemma_full_image_is_delta_on_empty};
#[cfg(verus_only)]
use tardis_slot::algebra::{CellId, Delta, Store};

verus! {

/// The cells of `next` whose value differs from the one in `parent`, or that `parent`
/// lacks.
pub open spec fn changed(parent: Store, next: Store) -> Set<CellId> {
    next.dom().filter(|c: CellId| !parent.dom().contains(c) || parent[c] != next[c])
}

/// The delta that takes `parent` to `next`.
pub open spec fn delta_of(parent: Store, next: Store) -> Delta {
    next.restrict(changed(parent, next))
}

/// Lemma 1, `delta_apply`.
///
/// For stores with the same cells, applying the delta to the parent gives the next
/// store, and the delta is empty exactly when the two stores are equal. Its cells are
/// cells of the store, each with the next store's value.
pub proof fn delta_apply(parent: Store, next: Store)
    requires
        parent.dom() == next.dom(),
    ensures
        apply(parent, delta_of(parent, next)) == next,
        delta_of(parent, next) == empty_delta() <==> parent == next,
        delta_of(parent, next).dom().subset_of(next.dom()),
        forall|c: CellId| #[trigger]
            delta_of(parent, next).dom().contains(c) ==> delta_of(parent, next)[c] == next[c],
        forall|c: CellId|
            next.dom().contains(c) && !(#[trigger] delta_of(parent, next).dom().contains(c))
                ==> parent[c] == next[c],
{
    let d = delta_of(parent, next);
    assert(apply(parent, d) =~= next);
    if parent == next {
        assert(d =~= empty_delta());
    }
    if d == empty_delta() {
        assert forall|c: CellId| #[trigger] parent.dom().contains(c) implies parent[c]
            == next[c] by {
            assert(!d.dom().contains(c));
        }
        assert(parent =~= next);
    }
}

/// The first commit of a blank device has the empty store as parent: its delta is the
/// whole store.
pub proof fn lemma_delta_from_empty(next: Store)
    ensures
        delta_of(Map::empty(), next) == next,
        apply(Map::empty(), delta_of(Map::empty(), next)) == next,
{
    assert(delta_of(Map::empty(), next) =~= next);
    lemma_full_image_is_delta_on_empty(next);
}

} // verus!

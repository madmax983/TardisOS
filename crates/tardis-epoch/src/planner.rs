//! The plan of a commit, computed: the delta by comparing bytes, the free blocks, the
//! block writes, the new entry and the new root's checkpoint.
//!
//! `plan_commit` is pure: it reads nothing from the device. Its result is verified to be
//! the abstract `Plan` of the model (`plan_of`) for the root read back, the caller's
//! parent store and the next store: the writes are `Plan::writes` and the checkpoint is
//! `Plan::checkpoint`. That is what lets the commit's steps refine the machine's.
use heap::vec::Vec;
use vstd::prelude::*;

#[cfg(verus_only)]
use crate::alloc::{alloc_is_free_and_total, free_below, index_of, lemma_index_of};
#[cfg(verus_only)]
use crate::delta::delta_of;
#[cfg(verus_only)]
use crate::entry::{
    dec_entry, enc_entry, entry_codec, lemma_dec_enc, lemma_enc_dec, lemma_list_at, lemma_list_has,
    lemma_parse_ref_bytes, ref_bytes, representable, shadow,
};
use crate::error::EpochError;
use crate::image::{encode_entry, BlockRef, EntryImage, RootImage, Snapshot};
#[cfg(verus_only)]
use crate::image::{lemma_root_view, ref_list, root_view, root_wf, snapshot_store};
#[cfg(verus_only)]
use crate::layout::{
    root_slot_bytes, LayoutView, ENTRY_CELL, ENTRY_FIXED, MAX_SECTORS, SLOT_CELL_OVERHEAD,
};
use crate::layout::{Layout, BLOCK_BYTES};
#[cfg(verus_only)]
use crate::plan::{Config, Plan};
#[cfg(verus_only)]
use crate::recover::{lemma_entry_at, lemma_entry_has};
#[cfg(verus_only)]
use crate::retain::{is_max, last_k, lemma_last_k_basic, lemma_last_k_insert_top, lemma_max_is};
#[cfg(verus_only)]
use crate::root::{cell_ref, codec_inverts, referenced, Entry, Root};
use crate::types::BlockNo;
#[cfg(verus_only)]
use tardis_slot::algebra::{Store, Value};
use tardis_slot::axioms::hash_exec;
#[cfg(verus_only)]
use tardis_slot::axioms::{hash, lemma_hash_len};
#[cfg(verus_only)]
use tardis_slot::codec::{
    ascending, cells_of, has_id, lemma_cells_of_store, lemma_cells_of_store_of, lemma_store_of_dom,
    store_of, CellList,
};
#[cfg(verus_only)]
use tardis_slot::codec::{encode, encode_cells, encode_header, encode_store, header_fields};
#[cfg(verus_only)]
use tardis_slot::image::cells_view;
use tardis_slot::{CellId, CheckpointImage, Epoch};
#[cfg(verus_only)]
use vstd::bytes::lemma_auto_spec_u64_to_from_le_bytes;

verus! {

// ---------------------------------------------------------------------------------------
// Specification
// ---------------------------------------------------------------------------------------
/// The abstract root of a root read back, if any.
pub open spec fn good_of(root: Option<RootImage>) -> Option<Root> {
    match root {
        Some(r) => Some(root_view(r@)),
        None => None,
    }
}

/// The abstract plan of a commit on the good root `good`, from the parent store `base`
/// of epoch `base_epoch`, of the store `next`. A parent the root no longer retains
/// (it aged out, or a commit after it failed) is planned on as the empty store: every
/// cell is written.
pub open spec fn plan_of(good: Option<Root>, base_epoch: nat, base: Store, next: Store) -> Plan {
    match good {
        None => Plan { good: None, resumed: 0, base: Map::empty(), store: next },
        Some(r) => Plan {
            good,
            resumed: base_epoch,
            base: if r.entries.dom().contains(base_epoch) {
                base
            } else {
                Map::empty()
            },
            store: next,
        },
    }
}

/// The block writes of a plan as the model sees them.
pub open spec fn writes_view(w: Seq<(u64, Vec<u8>)>) -> Seq<(nat, Value)> {
    Seq::new(w.len(), |i: int| (w[i].0 as nat, w[i].1@))
}

/// Whether `cl` has exactly the layout's cell ids, in order.
pub open spec fn has_layout_ids(cl: CellList, l: LayoutView) -> bool {
    &&& cl.len() == l.ids.len()
    &&& forall|i: int| 0 <= i < cl.len() ==> (#[trigger] cl[i]).0 == l.ids[i]
}

/// The cells of `cl` whose flag in `f` is set, among the first `j`, in order.
pub open spec fn flagged(f: Seq<bool>, cl: CellList, j: nat) -> CellList
    decreases j,
{
    if j == 0 {
        Seq::empty()
    } else {
        let p = flagged(f, cl, (j - 1) as nat);
        if f[j - 1] {
            p.push(cl[j - 1])
        } else {
            p
        }
    }
}

/// The ids of a list.
pub open spec fn ids_of(cl: CellList) -> Seq<nat> {
    Seq::new(cl.len(), |i: int| cl[i].0)
}

// ---------------------------------------------------------------------------------------
// Lemmas
// ---------------------------------------------------------------------------------------
/// A list with the layout's ids is ascending and its store has the layout's cells.
pub proof fn lemma_layout_store(cl: CellList, l: LayoutView)
    requires
        l.wf(),
        has_layout_ids(cl, l),
    ensures
        ascending(cl),
        store_of(cl).dom() == l.config().cells,
{
    assert(ascending(cl)) by {
        assert forall|i: int, j: int| #![trigger cl[i], cl[j]] 0 <= i < j < cl.len() implies cl[i].0
            < cl[j].0 by {
            assert(l.ids[i] < l.ids[j]);
        }
    }
    lemma_store_of_dom(cl);
    assert forall|c: nat| #[trigger]
        store_of(cl).dom().contains(c) <==> l.config().cells.contains(c) by {
        if store_of(cl).dom().contains(c) {
            assert(has_id(cl, c));
            let i = choose|i: int| 0 <= i < cl.len() && (#[trigger] cl[i]).0 == c;
            assert(l.ids.contains(c));
        }
        if l.config().cells.contains(c) {
            assert(l.ids.contains(c));
            let i = choose|i: int| 0 <= i < l.ids.len() && l.ids[i] == c;
            assert(cl[i].0 == c);
        }
    }
    assert(store_of(cl).dom() =~= l.config().cells);
}

/// Where element `t` of `flagged` comes from: a flagged position below `j`.
pub proof fn lemma_flagged_src(f: Seq<bool>, cl: CellList, j: nat, t: int) -> (i: int)
    requires
        j <= cl.len(),
        j <= f.len(),
        0 <= t < flagged(f, cl, j).len(),
    ensures
        0 <= i < j,
        f[i],
        flagged(f, cl, j)[t] == cl[i],
    decreases j,
{
    let k = (j - 1) as nat;
    let p = flagged(f, cl, k);
    if f[k as int] && t == p.len() {
        k as int
    } else {
        lemma_flagged_src(f, cl, k, t)
    }
}

/// Where a flagged position below `j` sits in `flagged`.
pub proof fn lemma_flagged_dst(f: Seq<bool>, cl: CellList, j: nat, i: int) -> (t: int)
    requires
        j <= cl.len(),
        j <= f.len(),
        0 <= i < j,
        f[i],
    ensures
        0 <= t < flagged(f, cl, j).len(),
        flagged(f, cl, j)[t] == cl[i],
    decreases j,
{
    let k = (j - 1) as nat;
    let p = flagged(f, cl, k);
    if i == k {
        p.len() as int
    } else {
        let t = lemma_flagged_dst(f, cl, k, i);
        if f[k as int] {
            assert(flagged(f, cl, j)[t] == p[t]);
        }
        t
    }
}

/// `flagged` of an ascending list is ascending.
pub proof fn lemma_flagged_ascending(f: Seq<bool>, cl: CellList, j: nat)
    requires
        j <= cl.len(),
        j <= f.len(),
        ascending(cl),
    ensures
        ascending(flagged(f, cl, j)),
    decreases j,
{
    if j > 0 {
        let k = (j - 1) as nat;
        lemma_flagged_ascending(f, cl, k);
        let p = flagged(f, cl, k);
        let q = flagged(f, cl, j);
        if f[k as int] {
            assert forall|a: int, b: int| #![trigger q[a], q[b]] 0 <= a < b < q.len() implies q[a].0
                < q[b].0 by {
                assert(q[a] == p[a]);
                if b == p.len() {
                    let i = lemma_flagged_src(f, cl, k, a);
                    assert(cl[i].0 < cl[k as int].0);
                } else {
                    assert(q[b] == p[b]);
                }
            }
        }
    }
}

/// What `flagged` holds: ascending, at most one cell per position, and every flagged
/// position below `j` in it. `lemma_flagged_src` says where an element comes from.
pub proof fn lemma_flagged(f: Seq<bool>, cl: CellList, j: nat)
    requires
        j <= cl.len(),
        j <= f.len(),
        ascending(cl),
    ensures
        ascending(flagged(f, cl, j)),
        flagged(f, cl, j).len() <= j,
        forall|i: int|
            0 <= i < j && f[i] ==> exists|t: int|
                0 <= t < flagged(f, cl, j).len() && #[trigger] flagged(f, cl, j)[t] == cl[i],
{
    lemma_flagged_ascending(f, cl, j);
    lemma_flagged_len(f, cl, j);
    assert forall|i: int| 0 <= i < j && f[i] implies exists|t: int|
        0 <= t < flagged(f, cl, j).len() && #[trigger] flagged(f, cl, j)[t] == cl[i] by {
        let t = lemma_flagged_dst(f, cl, j, i);
    }
}

/// `flagged` takes at most one cell per position.
pub proof fn lemma_flagged_len(f: Seq<bool>, cl: CellList, j: nat)
    ensures
        flagged(f, cl, j).len() <= j,
    decreases j,
{
    if j > 0 {
        lemma_flagged_len(f, cl, (j - 1) as nat);
    }
}

/// The flagged cells among the first `a` are a prefix of those among the first `b`.
pub proof fn lemma_flagged_prefix(f: Seq<bool>, cl: CellList, a: nat, b: nat)
    requires
        a <= b,
    ensures
        flagged(f, cl, a).len() <= flagged(f, cl, b).len(),
        forall|t: int|
            0 <= t < flagged(f, cl, a).len() ==> #[trigger] flagged(f, cl, b)[t] == flagged(
                f,
                cl,
                a,
            )[t],
    decreases b,
{
    if a < b {
        lemma_flagged_prefix(f, cl, a, (b - 1) as nat);
    }
}

/// The free blocks below `a` are a prefix of those below `b`.
pub proof fn lemma_free_prefix(r: Root, a: nat, b: nat)
    requires
        a <= b,
    ensures
        free_below(r, a).len() <= free_below(r, b).len(),
        forall|t: int|
            0 <= t < free_below(r, a).len() ==> #[trigger] free_below(r, b)[t] == free_below(
                r,
                a,
            )[t],
    decreases b,
{
    if a < b {
        lemma_free_prefix(r, a, (b - 1) as nat);
    }
}

/// The `k` largest of a strictly ascending sequence are its last `min(k, len)`.
pub proof fn lemma_last_k_suffix(s: Seq<nat>, k: nat)
    requires
        forall|i: int, j: int| #![trigger s[i], s[j]] 0 <= i < j < s.len() ==> s[i] < s[j],
    ensures
        last_k(s.to_set(), k) == s.subrange(
            s.len() - if k < s.len() {
                k as int
            } else {
                s.len() as int
            },
            s.len() as int,
        ).to_set(),
    decreases k,
{
    let n = s.len() as int;
    let m = if k < s.len() {
        k as int
    } else {
        n
    };
    if n == 0 {
        assert(s.to_set() =~= Set::empty());
        assert(s.subrange(n - m, n).to_set() =~= Set::empty());
        assert(s.to_set().len() == 0);
    } else if k == 0 {
        assert(s.subrange(n, n).to_set() =~= Set::empty());
    } else {
        let set = s.to_set();
        let top = s[n - 1];
        assert(set.contains(top));
        assert(set.len() > 0) by {
            assert(set.remove(top).len() + 1 == set.len());
        }
        assert(is_max(set, top)) by {
            assert forall|x: nat| set.contains(x) implies x <= top by {
                let i = choose|i: int| 0 <= i < n && s[i] == x;
                if i < n - 1 {
                    assert(s[i] < s[n - 1]);
                }
            }
        }
        lemma_max_is(set, top);
        let d = s.drop_last();
        assert(set.remove(top) =~= d.to_set()) by {
            assert forall|x: nat| #[trigger]
                set.remove(top).contains(x) <==> d.to_set().contains(x) by {
                if set.remove(top).contains(x) {
                    let i = choose|i: int| 0 <= i < n && s[i] == x;
                    assert(i != n - 1);
                    assert(d[i] == x);
                }
                if d.to_set().contains(x) {
                    let i = choose|i: int| 0 <= i < d.len() && d[i] == x;
                    assert(s[i] == x);
                    assert(s[i] < s[n - 1]);
                }
            }
        }
        lemma_last_k_suffix(d, (k - 1) as nat);
        let m1 = if ((k - 1) as nat) < d.len() {
            (k - 1) as int
        } else {
            d.len() as int
        };
        assert(m1 + 1 == m);
        assert(s.subrange(n - m, n).to_set() =~= d.subrange(
            d.len() - m1,
            d.len() as int,
        ).to_set().insert(top)) by {
            let lhs = s.subrange(n - m, n);
            let rhs = d.subrange(d.len() - m1, d.len() as int);
            assert forall|x: nat| #[trigger]
                lhs.to_set().contains(x) <==> rhs.to_set().insert(top).contains(x) by {
                if lhs.to_set().contains(x) {
                    let i = choose|i: int| 0 <= i < lhs.len() && lhs[i] == x;
                    if i < m - 1 {
                        assert(rhs[i] == x);
                    }
                }
                if rhs.to_set().contains(x) {
                    let i = choose|i: int| 0 <= i < rhs.len() && rhs[i] == x;
                    assert(lhs[i] == x);
                }
                if x == top {
                    assert(lhs[m - 1] == top);
                }
            }
        }
    }
}

/// The ids of a list are the domain of its store.
pub proof fn lemma_ids_of(cl: CellList)
    ensures
        store_of(cl).dom() == ids_of(cl).to_set(),
{
    lemma_store_of_dom(cl);
    assert forall|c: nat| #[trigger]
        store_of(cl).dom().contains(c) <==> ids_of(cl).to_set().contains(c) by {
        if store_of(cl).dom().contains(c) {
            assert(has_id(cl, c));
            let i = choose|i: int| 0 <= i < cl.len() && (#[trigger] cl[i]).0 == c;
            assert(ids_of(cl)[i] == c);
        }
        if ids_of(cl).to_set().contains(c) {
            let i = choose|i: int| 0 <= i < cl.len() && ids_of(cl)[i] == c;
            assert(cl[i].0 == c);
        }
    }
    assert(store_of(cl).dom() =~= ids_of(cl).to_set());
}

/// An executable entry fits its encoding.
pub proof fn lemma_entry_representable(e: EntryImage)
    requires
        e.wf(),
        e.cells@.len() <= u64::MAX,
    ensures
        representable(e@),
{
    let l = ref_list(e.cells@);
    lemma_cells_of_store_of(l);
    lemma_cells_of_store(store_of(l));
    assert(e@.cells.dom() =~= store_of(l).dom());
    assert(e@.cells.dom().len() == l.len());
    assert forall|c: nat| #[trigger] e@.cells.dom().contains(c) implies c <= u64::MAX
        && crate::entry::ref_representable(e@.cells[c]) by {
        let j = lemma_entry_has(e, c);
        vstd::array::array_len_matches_n(&e.cells@[j].1.hash);
    }
}

/// Flags that agree below `j` flag the same cells below `j`.
pub proof fn lemma_flagged_agree(f1: Seq<bool>, f2: Seq<bool>, cl: CellList, j: nat)
    requires
        j <= f1.len(),
        j <= f2.len(),
        forall|x: int| 0 <= x < j ==> f1[x] == f2[x],
    ensures
        flagged(f1, cl, j) == flagged(f2, cl, j),
    decreases j,
{
    if j > 0 {
        lemma_flagged_agree(f1, f2, cl, (j - 1) as nat);
    }
}

/// The layout's configuration is well formed.
pub proof fn lemma_config_wf(l: LayoutView)
    requires
        l.wf(),
    ensures
        l.config().wf(),
        l.config().cells.len() == l.ids.len(),
{
    assert(l.ids.no_duplicates()) by {
        assert forall|i: int, j: int|
            0 <= i < l.ids.len() && 0 <= j < l.ids.len() && i != j implies l.ids[i] != l.ids[j] by {
            if i < j {
                assert(l.ids[i] < l.ids[j]);
            } else {
                assert(l.ids[j] < l.ids[i]);
            }
        }
    }
    l.ids.unique_seq_to_set();
}

/// The preconditions of the delta lemmas: the plan's stores are the lists `nv` (next)
/// and, when `use_base`, `bv` (parent), and `f` flags the cells whose bytes differ.
pub open spec fn flags_ok(
    l: LayoutView,
    p: Plan,
    f: Seq<bool>,
    nv: CellList,
    bv: CellList,
    use_base: bool,
) -> bool {
    &&& has_layout_ids(nv, l)
    &&& ascending(nv)
    &&& p.store == store_of(nv)
    &&& f.len() == nv.len()
    &&& use_base ==> has_layout_ids(bv, l) && ascending(bv) && p.base == store_of(bv)
    &&& !use_base ==> p.base == Map::<nat, Value>::empty()
    &&& forall|x: int| 0 <= x < f.len() ==> #[trigger] f[x] == (!use_base || bv[x].1 != nv[x].1)
}

/// Cell `i` is flagged exactly when it is in the delta, with its next value.
pub proof fn lemma_flag_at(
    l: LayoutView,
    p: Plan,
    f: Seq<bool>,
    nv: CellList,
    bv: CellList,
    use_base: bool,
    i: int,
)
    requires
        flags_ok(l, p, f, nv, bv, use_base),
        0 <= i < nv.len(),
    ensures
        f[i] <==> p.delta().dom().contains(nv[i].0),
        p.delta().dom().contains(nv[i].0) ==> p.delta()[nv[i].0] == nv[i].1,
{
    lemma_list_at(nv, i);
    if use_base {
        lemma_list_at(bv, i);
        assert(bv[i].0 == nv[i].0);
    }
    assert(f[i] == (!use_base || bv[i].1 != nv[i].1));
}

/// A cell of the flagged list is in the delta, with the same value.
pub proof fn lemma_flagged_in_delta(
    l: LayoutView,
    p: Plan,
    f: Seq<bool>,
    nv: CellList,
    bv: CellList,
    use_base: bool,
    c: nat,
)
    requires
        flags_ok(l, p, f, nv, bv, use_base),
        store_of(flagged(f, nv, nv.len())).dom().contains(c),
    ensures
        p.delta().dom().contains(c),
        store_of(flagged(f, nv, nv.len()))[c] == p.delta()[c],
{
    let dl = flagged(f, nv, nv.len());
    lemma_flagged(f, nv, nv.len());
    let t = lemma_list_has(dl, c);
    let i = lemma_flagged_src(f, nv, nv.len(), t);
    lemma_flag_at(l, p, f, nv, bv, use_base, i);
}

/// A cell of the delta is in the flagged list.
pub proof fn lemma_delta_in_flagged(
    l: LayoutView,
    p: Plan,
    f: Seq<bool>,
    nv: CellList,
    bv: CellList,
    use_base: bool,
    c: nat,
)
    requires
        flags_ok(l, p, f, nv, bv, use_base),
        p.delta().dom().contains(c),
    ensures
        store_of(flagged(f, nv, nv.len())).dom().contains(c),
{
    let dl = flagged(f, nv, nv.len());
    lemma_flagged(f, nv, nv.len());
    let i = lemma_list_has(nv, c);
    lemma_flag_at(l, p, f, nv, bv, use_base, i);
    let t = choose|t: int| 0 <= t < dl.len() && #[trigger] dl[t] == nv[i];
    lemma_list_at(dl, t);
}

/// The delta of the plan is the list of flagged cells: those whose bytes differ from
/// the parent's, or all of them when the plan has no parent store.
pub proof fn lemma_delta_is_flagged(
    l: LayoutView,
    p: Plan,
    f: Seq<bool>,
    nv: CellList,
    bv: CellList,
    use_base: bool,
)
    requires
        flags_ok(l, p, f, nv, bv, use_base),
    ensures
        store_of(flagged(f, nv, nv.len())) == p.delta(),
        ascending(flagged(f, nv, nv.len())),
        cells_of(p.delta()) == flagged(f, nv, nv.len()),
{
    let dl = flagged(f, nv, nv.len());
    let d = p.delta();
    assert forall|c: nat| #[trigger] store_of(dl).dom().contains(c) <==> d.dom().contains(c) by {
        if store_of(dl).dom().contains(c) {
            lemma_flagged_in_delta(l, p, f, nv, bv, use_base, c);
        }
        if d.dom().contains(c) {
            lemma_delta_in_flagged(l, p, f, nv, bv, use_base, c);
        }
    }
    assert forall|c: nat| #[trigger] store_of(dl).dom().contains(c) implies store_of(dl)[c]
        == d[c] by {
        lemma_flagged_in_delta(l, p, f, nv, bv, use_base, c);
    }
    assert(store_of(dl) =~= d);
    lemma_flagged(f, nv, nv.len());
    lemma_cells_of_store_of(dl);
}

/// The good root of a plan fits the layout: at most K entries, each with the layout's
/// cells.
pub proof fn lemma_root_fits(l: LayoutView, p: Plan, root: Option<RootImage>)
    requires
        l.wf(),
        root matches Some(rt) ==> root_wf(rt@, l),
        p.good == good_of(root),
    ensures
        l.config().wf(),
        p.good_root().entries.dom().len() <= l.k,
        forall|ep: nat| #[trigger]
            p.good_root().entries.dom().contains(ep) ==> p.good_root().entries[ep].cells.dom()
                == l.config().cells,
{
    lemma_config_wf(l);
    if let Some(rt) = root {
        lemma_root_view(rt@, l);
        assert forall|ep: nat| #[trigger]
            p.good_root().entries.dom().contains(ep) implies p.good_root().entries[ep].cells.dom()
            == l.config().cells by {
            let x = choose|x: int| 0 <= x < rt@.1.len() && rt@.1[x].epoch.0 as nat == ep;
            let e = rt@.1[x];
            assert forall|c: nat| #[trigger]
                e@.cells.dom().contains(c) <==> l.config().cells.contains(c) by {
                if e@.cells.dom().contains(c) {
                    let j = lemma_entry_has(e, c);
                    assert(e.cells@[j].0.0 as nat == l.ids[j]);
                }
                if l.config().cells.contains(c) {
                    let j = choose|j: int| 0 <= j < l.ids.len() && l.ids[j] == c;
                    assert(e.cells@[j].0.0 as nat == l.ids[j]);
                    lemma_entry_at(e, j);
                }
            }
            assert(e@.cells.dom() =~= l.config().cells);
        }
    } else {
        assert(p.good_root().entries.dom() =~= Set::empty());
    }
}

/// A cell list whose values all have `v` bytes encodes to `16 + v` bytes per cell.
pub proof fn lemma_encode_cells_len(l: CellList, v: nat)
    requires
        forall|i: int| 0 <= i < l.len() ==> (#[trigger] l[i]).1.len() == v,
    ensures
        encode_cells(l).len() == l.len() * (SLOT_CELL_OVERHEAD as nat + v),
    decreases l.len(),
{
    lemma_auto_spec_u64_to_from_le_bytes();
    if l.len() > 0 {
        let t = l.skip(1);
        assert forall|i: int| 0 <= i < t.len() implies (#[trigger] t[i]).1.len() == v by {
            assert(t[i] == l[i + 1]);
        }
        lemma_encode_cells_len(t, v);
        let n = l.len();
        assert(n * (16 + v) == (16 + v) + (n - 1) * (16 + v)) by (nonlinear_arith)
            requires
                n >= 1,
        ;
    }
}

/// An entry encodes to its fixed fields and 56 bytes for each of its cells.
pub proof fn lemma_enc_entry_len(e: Entry)
    ensures
        enc_entry(e).len() == ENTRY_FIXED as nat + ENTRY_CELL as nat * e.cells.dom().len(),
{
    lemma_auto_spec_u64_to_from_le_bytes();
    lemma_cells_of_store(shadow(e));
    assert(shadow(e).dom() == e.cells.dom());
}

/// J5, the slot half: the checkpoint of every plan on a good root of the layout fits a
/// slot of the layout. The new root has at most K entries, each over the layout's
/// cells, so its encoding is at most `root_slot_bytes(K, S)` bytes, which
/// `LayoutView::wf` bounds by the slot size.
pub proof fn lemma_checkpoint_fits_slot(l: LayoutView, p: Plan, root: Option<RootImage>)
    requires
        l.wf(),
        root matches Some(rt) ==> root_wf(rt@, l),
        p.good == good_of(root),
        p.store.dom() == l.config().cells,
    ensures
        encode(p.checkpoint(l.config())).len() <= l.slot_sectors * 512,
{
    let cfg = l.config();
    lemma_root_fits(l, p, root);
    lemma_config_wf(l);
    let g = p.good_root();
    let r = p.root(cfg);
    let c = p.checkpoint(cfg);
    let s = l.ids.len();
    let v = ENTRY_FIXED as nat + ENTRY_CELL as nat * s;
    // At most K entries.
    lemma_last_k_basic(g.entries.dom().insert(p.epoch()), cfg.k);
    assert(r.entries.dom() == p.kept(cfg));
    assert(c.store.dom() == p.kept(cfg));
    let m = c.store.dom().len();
    assert(m <= l.k);
    // Each of them over the layout's cells.
    assert forall|ep: nat| #[trigger] c.store.dom().contains(ep) implies c.store[ep].len() == v by {
        lemma_enc_entry_len(r.entries[ep]);
        if ep != p.epoch() {
            assert(r.entries[ep] == g.entries[ep]);
            assert(g.entries[ep].cells.dom() == cfg.cells);
        } else {
            assert(r.entries[ep] == p.entry(cfg));
            assert(p.entry(cfg).cells.dom() == p.store.dom());
        }
    }
    let cl = cells_of(c.store);
    lemma_cells_of_store(c.store);
    assert forall|i: int| 0 <= i < cl.len() implies (#[trigger] cl[i]).1.len() == v by {
        crate::alloc::lemma_cells_of_index(c.store, i);
    }
    lemma_encode_cells_len(cl, v);
    // The header sector.
    let payload = encode_store(c.store);
    let fields = header_fields(c.epoch as u64, payload.len() as u64, hash(payload));
    lemma_auto_spec_u64_to_from_le_bytes();
    lemma_hash_len(payload);
    lemma_hash_len(fields);
    assert(encode_header(c.epoch as u64, payload).len() == 512);
    assert(m * (16 + v) <= l.k * (16 + v)) by (nonlinear_arith)
        requires
            m <= l.k,
    ;
    assert(l.slot_sectors * 512 >= root_slot_bytes(l.k, s));
}

/// An empty root references no block.
pub proof fn lemma_empty_unreferenced(b: nat)
    ensures
        !referenced(Root { entries: Map::empty() }).contains(b),
{
    if referenced(Root { entries: Map::empty() }).contains(b) {
        let w = crate::root::lemma_referenced_has_ref(Root { entries: Map::empty() }, b);
    }
}

// ---------------------------------------------------------------------------------------
// Executable parts
// ---------------------------------------------------------------------------------------
/// Whether two byte strings are equal.
pub(crate) fn bytes_eq(a: &[u8], b: &[u8]) -> (r: bool)
    ensures
        r == (a@ == b@),
{
    if a.len() != b.len() {
        return false;
    }
    let mut i: usize = 0;
    while i < a.len()
        invariant
            a@.len() == b@.len(),
            i <= a@.len(),
            forall|k: int| 0 <= k < i ==> a@[k] == b@[k],
        decreases a@.len() - i,
    {
        if a[i] != b[i] {
            return false;
        }
        i += 1;
    }
    assert(a@ =~= b@);
    true
}

/// A copy of a byte string.
pub(crate) fn copy_bytes(a: &[u8]) -> (r: Vec<u8>)
    ensures
        r@ == a@,
{
    let mut out: Vec<u8> = Vec::with_capacity(a.len());
    let mut i: usize = 0;
    while i < a.len()
        invariant
            i <= a@.len(),
            out@ == a@.subrange(0, i as int),
        decreases a@.len() - i,
    {
        out.push(a[i]);
        proof {
            assert(out@ =~= a@.subrange(0, i + 1));
        }
        i += 1;
    }
    proof {
        assert(a@.subrange(0, a@.len() as int) =~= a@);
    }
    out
}

/// Checks that `cells` has exactly the layout's cell ids, in order.
fn check_ids(layout: &Layout, cells: &[(CellId, Vec<u8>)]) -> (r: bool)
    ensures
        r == has_layout_ids(cells_view(cells@), layout@),
{
    let ids = layout.cells();
    if cells.len() != ids.len() {
        return false;
    }
    let mut j: usize = 0;
    while j < ids.len()
        invariant
            cells@.len() == ids@.len(),
            ids@.len() == layout@.ids.len(),
            forall|x: int| 0 <= x < ids@.len() ==> #[trigger] ids@[x].0 as nat == layout@.ids[x],
            j <= ids@.len(),
            forall|x: int| 0 <= x < j ==> (#[trigger] cells@[x]).0.0 as nat == layout@.ids[x],
        decreases ids@.len() - j,
    {
        if cells[j].0.0 != ids[j].0 {
            proof {
                assert(cells_view(cells@)[j as int].0 != layout@.ids[j as int]);
            }
            return false;
        }
        j += 1;
    }
    proof {
        assert forall|i: int| 0 <= i < cells_view(cells@).len() implies (#[trigger] cells_view(
            cells@,
        )[i]).0 == layout@.ids[i] by {
            assert(cells@[i].0.0 as nat == layout@.ids[i]);
        }
    }
    true
}

/// Whether block `b` is referenced by the good root.
// The root is borrowed as an `Option` because the specs match on it directly.
#[allow(clippy::ref_option)]
fn is_referenced(_layout: &Layout, root: &Option<RootImage>, b: u64) -> (r: bool)
    requires
        _layout@.wf(),
        root matches Some(rt) ==> root_wf(rt@, _layout@),
    ensures
        r == referenced(
            plan_of(good_of(*root), 0, Map::empty(), Map::empty()).good_root(),
        ).contains(b as nat),
{
    let Some(rt) = root else {
        proof {
            lemma_empty_unreferenced(b as nat);
        }
        return false;
    };
    let ghost rv = root_view(rt@);
    proof {
        lemma_root_view(rt@, _layout@);
        assert(plan_of(good_of(*root), 0, Map::empty(), Map::empty()).good_root() == rv);
    }
    let entries = rt.entries();
    let mut i: usize = 0;
    while i < entries.len()
        invariant
            entries@ == rt@.1,
            _layout@.wf(),
            root_wf(rt@, _layout@),
            rv == root_view(rt@),
            plan_of(good_of(*root), 0, Map::empty(), Map::empty()).good_root() == rv,
            i <= entries@.len(),
            forall|x: int, y: int|
                0 <= x < i && 0 <= y < entries@[x].cells@.len() ==> (
                #[trigger] entries@[x].cells@[y]).1.block.0 != b,
        decreases entries@.len() - i,
    {
        let e = &entries[i];
        let mut j: usize = 0;
        while j < e.cells.len()
            invariant
                i < entries@.len(),
                *e == entries@[i as int],
                entries@ == rt@.1,
                _layout@.wf(),
                root_wf(rt@, _layout@),
                rv == root_view(rt@),
                plan_of(good_of(*root), 0, Map::empty(), Map::empty()).good_root() == rv,
                j <= e.cells@.len(),
                forall|y: int| 0 <= y < j ==> (#[trigger] e.cells@[y]).1.block.0 != b,
            decreases e.cells@.len() - j,
        {
            if e.cells[j].1.block.0 == b {
                proof {
                    lemma_root_view(rt@, _layout@);
                    assert(rt@.1[i as int] == *e);
                    assert(rv.entries.dom().contains(e.epoch.0 as nat));
                    assert(rv.entries[e.epoch.0 as nat] == e@);
                    lemma_entry_at(*e, j as int);
                    crate::root::lemma_in_referenced(
                        rv,
                        e.epoch.0 as nat,
                        e.cells@[j as int].0.0 as nat,
                    );
                }
                return true;
            }
            j += 1;
        }
        i += 1;
    }
    proof {
        if referenced(rv).contains(b as nat) {
            let w = crate::root::lemma_referenced_has_ref(rv, b as nat);
            lemma_root_view(rt@, _layout@);
            let x = choose|x: int| 0 <= x < rt@.1.len() && rt@.1[x].epoch.0 as nat == w.0;
            let y = lemma_entry_has(rt@.1[x], w.1);
            assert(entries@[x].cells@[y].1.block.0 == b);
        }
    }
    false
}

/// The first `need` free blocks of the good root, lowest first.
// The root is borrowed as an `Option` because the specs match on it directly.
#[allow(clippy::ref_option)]
fn free_blocks(layout: &Layout, root: &Option<RootImage>, need: usize) -> (r: Vec<u64>)
    requires
        layout@.wf(),
        root matches Some(rt) ==> root_wf(rt@, layout@),
        need <= free_below(
            plan_of(good_of(*root), 0, Map::empty(), Map::empty()).good_root(),
            layout@.blocks,
        ).len(),
    ensures
        r@.len() == need,
        forall|t: int|
            0 <= t < need ==> #[trigger] r@[t] as nat == free_below(
                plan_of(good_of(*root), 0, Map::empty(), Map::empty()).good_root(),
                layout@.blocks,
            )[t],
{
    let ghost g = plan_of(good_of(*root), 0, Map::empty(), Map::empty()).good_root();
    let blocks = layout.blocks();
    let mut out: Vec<u64> = Vec::new();
    let mut b: u64 = 0;
    while b < blocks && out.len() < need
        invariant
            layout@.wf(),
            root matches Some(rt) ==> root_wf(rt@, layout@),
            g == plan_of(good_of(*root), 0, Map::empty(), Map::empty()).good_root(),
            blocks as nat == layout@.blocks,
            b <= blocks,
            out@.len() <= need,
            out@.len() == free_below(g, b as nat).len(),
            forall|t: int|
                0 <= t < out@.len() ==> #[trigger] out@[t] as nat == free_below(g, b as nat)[t],
        decreases blocks - b,
    {
        let used = is_referenced(layout, root, b);
        if !used {
            out.push(b);
        }
        proof {
            let fb = free_below(g, (b + 1) as nat);
            assert forall|t: int| 0 <= t < out@.len() implies #[trigger] out@[t] as nat
                == fb[t] by {
                if t < free_below(g, b as nat).len() {
                    assert(fb[t] == free_below(g, b as nat)[t]);
                }
            }
        }
        b += 1;
    }
    proof {
        lemma_free_prefix(g, b as nat, layout@.blocks);
    }
    out
}

/// Block writes in the order they are issued: block number and the block's bytes.
pub(crate) type BlockWrites = Vec<(u64, Vec<u8>)>;

/// A computed plan: the epoch, its parent, the block writes in order, the new entry and
/// the checkpoint of the new root.
pub(crate) struct PlanImage {
    /// The epoch the commit creates.
    pub(crate) epoch: Epoch,
    /// Its parent.
    pub(crate) parent: Epoch,
    /// The block writes, in order: block number and value.
    pub(crate) writes: Vec<(u64, Vec<u8>)>,
    /// The checkpoint of the new root.
    pub(crate) checkpoint: CheckpointImage,
}

/// What a computed plan is in the model, for the root read back, the parent store and
/// the next store.
pub(crate) open spec fn plan_matches(
    l: LayoutView,
    root: Option<RootImage>,
    base: Snapshot,
    next: Seq<(CellId, Vec<u8>)>,
    pi: PlanImage,
) -> bool {
    let p = plan_of(
        good_of(root),
        base@.0.0 as nat,
        snapshot_store(base@),
        store_of(cells_view(next)),
    );
    let cfg = l.config();
    &&& p.store.dom() == cfg.cells
    &&& p.epoch() == pi.epoch.0 as nat
    &&& p.resumed == pi.parent.0 as nat
    &&& p.resumed < p.epoch()
    &&& base@.0.0 < pi.epoch.0
    &&& writes_view(pi.writes@) == p.writes(cfg)
    &&& pi.checkpoint@ == p.checkpoint(cfg)
    &&& codec_inverts(cfg.codec, p.root(cfg))
    &&& forall|i: int|
        0 <= i < pi.writes@.len() ==> (#[trigger] pi.writes@[i]).0 < l.blocks
            && pi.writes@[i].1@.len() == BLOCK_BYTES
}

// ---------------------------------------------------------------------------------------
// The plan's parts in the model
// ---------------------------------------------------------------------------------------
/// The computed writes are the plan's writes.
pub proof fn lemma_writes(
    l: LayoutView,
    p: Plan,
    dl: CellList,
    free: Seq<u64>,
    w: Seq<(u64, Vec<u8>)>,
)
    requires
        cells_of(p.delta()) == dl,
        free.len() == dl.len(),
        forall|x: int|
            0 <= x < free.len() ==> #[trigger] free[x] as nat == free_below(
                p.good_root(),
                l.blocks,
            )[x],
        w.len() == dl.len(),
        forall|x: int| 0 <= x < w.len() ==> (#[trigger] w[x]).0 == free[x] && w[x].1@ == dl[x].1,
    ensures
        writes_view(w) == p.writes(l.config()),
{
    assert(writes_view(w) =~= p.writes(l.config()));
}

/// What the computed entry is made of: the plan's epoch and parent, and for each cell
/// either a reference to the next free block or the parent's reference.
pub open spec fn entry_ok(
    l: LayoutView,
    p: Plan,
    f: Seq<bool>,
    nv: CellList,
    bv: CellList,
    res: Option<EntryImage>,
    free: Seq<u64>,
    e: EntryImage,
) -> bool {
    &&& l.wf()
    &&& flags_ok(l, p, f, nv, bv, res is Some)
    &&& cells_of(p.delta()) == flagged(f, nv, nv.len())
    &&& free.len() == flagged(f, nv, nv.len()).len()
    &&& forall|x: int|
        0 <= x < free.len() ==> #[trigger] free[x] as nat == free_below(p.good_root(), l.blocks)[x]
    &&& e.epoch.0 as nat == p.epoch()
    &&& e.parent.0 as nat == p.resumed
    &&& e.cells@.len() == nv.len()
    &&& forall|x: int|
        0 <= x < nv.len() ==> (#[trigger] e.cells@[x]).0.0 as nat == nv[x].0 && (if f[x] {
            e.cells@[x].1@ == cell_ref(nv[x].1, free[flagged(f, nv, x as nat).len() as int] as nat)
        } else {
            res matches Some(r) && e.cells@[x].1 == r.cells@[x].1
        })
    &&& res matches Some(r) ==> {
        &&& r.wf()
        &&& r.cells@.len() == nv.len()
        &&& forall|x: int| 0 <= x < nv.len() ==> (#[trigger] r.cells@[x]).0.0 as nat == nv[x].0
        &&& p.good_root().entries.dom().contains(p.resumed)
        &&& p.good_root().entries[p.resumed] == r@
    }
}

/// The computed entry is well formed.
pub proof fn lemma_entry_wf(
    l: LayoutView,
    p: Plan,
    f: Seq<bool>,
    nv: CellList,
    bv: CellList,
    res: Option<EntryImage>,
    free: Seq<u64>,
    e: EntryImage,
)
    requires
        entry_ok(l, p, f, nv, bv, res, free, e),
    ensures
        e.wf(),
{
    let rl = ref_list(e.cells@);
    assert forall|a: int, b: int| #![trigger rl[a], rl[b]] 0 <= a < b < rl.len() implies rl[a].0
        < rl[b].0 by {
        assert(e.cells@[a].0.0 as nat == nv[a].0);
        assert(e.cells@[b].0.0 as nat == nv[b].0);
    }
}

/// One cell of the computed entry is the plan's.
pub proof fn lemma_entry_cell(
    l: LayoutView,
    p: Plan,
    f: Seq<bool>,
    nv: CellList,
    bv: CellList,
    res: Option<EntryImage>,
    free: Seq<u64>,
    e: EntryImage,
    x: int,
)
    requires
        entry_ok(l, p, f, nv, bv, res, free, e),
        e.wf(),
        0 <= x < nv.len(),
    ensures
        e@.cells.dom().contains(nv[x].0),
        p.entry(l.config()).cells.dom().contains(nv[x].0),
        e@.cells[nv[x].0] == p.entry(l.config()).cells[nv[x].0],
{
    let c = nv[x].0;
    let dl = flagged(f, nv, nv.len());
    let d = p.delta();
    lemma_entry_at(e, x);
    lemma_list_at(nv, x);
    lemma_flag_at(l, p, f, nv, bv, res is Some, x);
    if f[x] {
        let t = flagged(f, nv, x as nat).len() as int;
        lemma_flagged_prefix(f, nv, (x + 1) as nat, nv.len());
        assert(flagged(f, nv, (x + 1) as nat) == flagged(f, nv, x as nat).push(nv[x]));
        assert(dl[t] == nv[x]);
        lemma_index_of(d, c);
        assert(cells_of(d)[t].0 == c);
    } else {
        let r = res.unwrap();
        lemma_entry_at(r, x);
    }
}

/// The computed entry is the plan's entry.
pub proof fn lemma_entry(
    l: LayoutView,
    p: Plan,
    f: Seq<bool>,
    nv: CellList,
    bv: CellList,
    res: Option<EntryImage>,
    free: Seq<u64>,
    e: EntryImage,
)
    requires
        entry_ok(l, p, f, nv, bv, res, free, e),
    ensures
        e.wf(),
        e@ == p.entry(l.config()),
{
    lemma_entry_wf(l, p, f, nv, bv, res, free, e);
    let pe = p.entry(l.config());
    assert forall|c: nat| #[trigger] e@.cells.dom().contains(c) <==> pe.cells.dom().contains(c) by {
        if e@.cells.dom().contains(c) {
            let x = lemma_entry_has(e, c);
            lemma_entry_cell(l, p, f, nv, bv, res, free, e, x);
        }
        if pe.cells.dom().contains(c) {
            let x = lemma_list_has(nv, c);
            lemma_entry_cell(l, p, f, nv, bv, res, free, e, x);
        }
    }
    assert forall|c: nat| #[trigger] e@.cells.dom().contains(c) implies e@.cells[c]
        == pe.cells[c] by {
        let x = lemma_entry_has(e, c);
        lemma_entry_cell(l, p, f, nv, bv, res, free, e, x);
    }
    assert(e@.cells =~= pe.cells);
}

/// The computed checkpoint is the plan's, and decoding inverts encoding on the new root.
pub proof fn lemma_checkpoint(
    l: LayoutView,
    p: Plan,
    root: Option<RootImage>,
    ck: CellList,
    e: Entry,
    keep: int,
)
    requires
        l.wf(),
        root matches Some(rt) ==> root_wf(rt@, l),
        p.good == good_of(root),
        e == p.entry(l.config()),
        representable(e),
        e.epoch == p.epoch(),
        p.epoch() <= u64::MAX,
        match root {
            None => ck == seq![(1nat, enc_entry(e))],
            Some(rt) => {
                let cl = rt@.0.cell_list();
                &&& keep == if l.k - 1 < cl.len() {
                    l.k - 1
                } else {
                    cl.len() as int
                }
                &&& ck == cl.subrange(cl.len() - keep, cl.len() as int).push(
                    (p.epoch(), enc_entry(e)),
                )
            },
        },
    ensures
        ascending(ck),
        ck[ck.len() - 1].0 == p.epoch(),
        p.checkpoint(l.config()).epoch == p.epoch(),
        p.checkpoint(l.config()).store == store_of(ck),
        codec_inverts(l.config().codec, p.root(l.config())),
{
    let cfg = l.config();
    let n1 = p.epoch();
    let g = p.good_root();
    let kept = p.kept(cfg);
    let pr = p.root(cfg);
    lemma_dec_enc(e);
    if let Some(rt) = root {
        let cl = rt@.0.cell_list();
        let n = cl.len() as int;
        lemma_root_view(rt@, l);
        lemma_ids_of(cl);
        crate::retain::lemma_max_exists(g.entries.dom());
        assert forall|x: nat| g.entries.dom().contains(x) implies x < n1 by {}
        lemma_last_k_insert_top(g.entries.dom(), n1, l.k);
        let ids = ids_of(cl);
        lemma_last_k_suffix(ids, (l.k - 1) as nat);
        let sub = cl.subrange(n - keep, n);
        assert(ids.subrange(n - keep, n) =~= ids_of(sub));
        lemma_ids_of(ck);
        assert(ids_of(ck) =~= ids_of(sub).push(n1));
        assert(ids_of(sub).push(n1).to_set() =~= ids_of(sub).to_set().insert(n1)) by {
            assert forall|x: nat| #[trigger]
                ids_of(sub).push(n1).to_set().contains(x) <==> ids_of(sub).to_set().insert(
                    n1,
                ).contains(x) by {
                if ids_of(sub).push(n1).to_set().contains(x) {
                    let i = choose|i: int|
                        0 <= i < ids_of(sub).len() + 1 && ids_of(sub).push(n1)[i] == x;
                    if i < ids_of(sub).len() {
                        assert(ids_of(sub)[i] == x);
                    }
                }
                if ids_of(sub).to_set().contains(x) {
                    let i = choose|i: int| 0 <= i < ids_of(sub).len() && ids_of(sub)[i] == x;
                    assert(ids_of(sub).push(n1)[i] == x);
                }
                if x == n1 {
                    assert(ids_of(sub).push(n1)[ids_of(sub).len() as int] == x);
                }
            }
        }
        assert(store_of(ck).dom() == kept);
        // Every old epoch of the window sits at position n - keep + j of the checkpoint.
        assert forall|j: int| 0 <= j < keep implies #[trigger] ck[j].0 < n1 && ck[j] == cl[n - keep
            + j] by {
            assert(ck[j] == sub[j]);
            assert(rt@.1[n - keep + j].epoch.0 as nat == cl[n - keep + j].0);
            assert(g.entries.dom().contains(cl[n - keep + j].0));
        }
        assert(ascending(ck)) by {
            assert forall|a: int, b: int|
                #![trigger ck[a], ck[b]]
                0 <= a < b < ck.len() implies ck[a].0 < ck[b].0 by {
                assert(ck[a] == cl[n - keep + a]);
                if b < keep {
                    assert(ck[b] == cl[n - keep + b]);
                }
            }
        }
        assert forall|ep: nat| #[trigger] kept.contains(ep) implies store_of(ck)[ep] == (
        cfg.codec.enc)(pr.entries[ep]) && (cfg.codec.dec)((cfg.codec.enc)(pr.entries[ep])) == Some(
            pr.entries[ep],
        ) by {
            let j = lemma_list_has(ck, ep);
            if j < keep {
                let i = n - keep + j;
                assert(ck[j] == cl[i]);
                assert(rt@.1[i].epoch.0 as nat == cl[i].0);
                lemma_enc_dec(cl[i].1);
            }
        }
        lemma_last_k_basic(g.entries.dom().insert(n1), l.k);
        assert(is_max(kept, n1)) by {
            assert(kept.contains(n1));
        }
        lemma_max_is(kept, n1);
    } else {
        assert(g.entries.dom() =~= Set::<nat>::empty());
        lemma_last_k_insert_top(g.entries.dom(), n1, l.k);
        assert(kept =~= Set::<nat>::empty().insert(1nat));
        lemma_store_of_dom(ck);
        assert(store_of(ck).dom() =~= kept) by {
            assert(ck[0].0 == 1nat);
            assert(has_id(ck, 1nat));
        }
        assert(is_max(kept, n1));
        lemma_max_is(kept, n1);
        lemma_list_at(ck, 0);
    }
    assert(store_of(ck) =~= p.checkpoint(cfg).store);
}

// ---------------------------------------------------------------------------------------
// Computing the plan
// ---------------------------------------------------------------------------------------
/// Whether every value is exactly one block.
fn check_lengths(next: &[(CellId, Vec<u8>)]) -> (r: bool)
    ensures
        r == forall|x: int| 0 <= x < next@.len() ==> (#[trigger] next@[x]).1@.len() == BLOCK_BYTES,
{
    let mut j: usize = 0;
    while j < next.len()
        invariant
            j <= next@.len(),
            forall|x: int| 0 <= x < j ==> (#[trigger] next@[x]).1@.len() == BLOCK_BYTES,
        decreases next@.len() - j,
    {
        if next[j].1.len() != BLOCK_BYTES {
            return false;
        }
        j += 1;
    }
    true
}

/// Flags the cells whose bytes differ from the parent's (all of them without one) and
/// counts them.
fn compute_flags(res: Option<&EntryImage>, base: &Snapshot, next: &[(CellId, Vec<u8>)]) -> (r: (
    Vec<bool>,
    usize,
))
    requires
        res is Some ==> base@.1.len() == next@.len(),
    ensures
        r.0@.len() == next@.len(),
        r.1 as nat == flagged(r.0@, cells_view(next@), next@.len()).len(),
        forall|x: int|
            0 <= x < next@.len() ==> #[trigger] r.0@[x] == (res is None || base@.1[x].1@
                != next@[x].1@),
{
    let ghost nv = cells_view(next@);
    let mut flags: Vec<bool> = Vec::new();
    let mut need: usize = 0;
    let mut j: usize = 0;
    while j < next.len()
        invariant
            j <= next@.len(),
            flags@.len() == j,
            need as nat == flagged(flags@, nv, j as nat).len(),
            res is Some ==> base@.1.len() == next@.len(),
            forall|x: int|
                0 <= x < j ==> #[trigger] flags@[x] == (res is None || base@.1[x].1@
                    != next@[x].1@),
        decreases next@.len() - j,
    {
        let f = match res {
            None => true,
            Some(_) => !bytes_eq(base.cells()[j].1.as_slice(), next[j].1.as_slice()),
        };
        let ghost before = flags@;
        flags.push(f);
        proof {
            lemma_flagged_agree(flags@, before, nv, j as nat);
            lemma_flagged_len(flags@, nv, j as nat);
            assert(flagged(flags@, nv, (j + 1) as nat).len() == flagged(flags@, nv, j as nat).len()
                + if f {
                1nat
            } else {
                0nat
            });
        }
        if f {
            need += 1;
        }
        j += 1;
    }
    (flags, need)
}

/// The writes and the cells of the new entry: a flagged cell goes to the next free
/// block, any other keeps the parent's reference.
// `s`, `t`, `j` follow the names of the specs the loop invariant is stated in.
#[allow(clippy::many_single_char_names)]
fn build_entry(
    free: &[u64],
    flags: &[bool],
    res: Option<&EntryImage>,
    next: &[(CellId, Vec<u8>)],
) -> (r: (BlockWrites, Vec<(CellId, BlockRef)>))
    requires
        flags@.len() == next@.len(),
        free@.len() == flagged(flags@, cells_view(next@), next@.len()).len(),
        res is None ==> forall|x: int| 0 <= x < flags@.len() ==> #[trigger] flags@[x],
        res matches Some(e) ==> e.cells@.len() == next@.len(),
        forall|x: int| 0 <= x < next@.len() ==> (#[trigger] next@[x]).1@.len() == BLOCK_BYTES,
    ensures
        r.0@.len() == free@.len(),
        forall|x: int|
            0 <= x < free@.len() ==> (#[trigger] r.0@[x]).0 == free@[x] && r.0@[x].1@ == flagged(
                flags@,
                cells_view(next@),
                next@.len(),
            )[x].1,
        r.1@.len() == next@.len(),
        forall|x: int|
            0 <= x < next@.len() ==> (#[trigger] r.1@[x]).0 == next@[x].0 && (if flags@[x] {
                r.1@[x].1@ == cell_ref(
                    next@[x].1@,
                    free@[flagged(flags@, cells_view(next@), x as nat).len() as int] as nat,
                )
            } else {
                res matches Some(e) && r.1@[x].1 == e.cells@[x].1
            }),
{
    let ghost nv = cells_view(next@);
    let ghost dl = flagged(flags@, nv, next@.len());
    let s = next.len();
    let mut writes: Vec<(u64, Vec<u8>)> = Vec::new();
    let mut cells: Vec<(CellId, BlockRef)> = Vec::new();
    let mut t: usize = 0;
    let mut j: usize = 0;
    while j < s
        invariant
            s == next@.len(),
            j <= s,
            flags@.len() == s,
            free@.len() == dl.len(),
            nv == cells_view(next@),
            dl == flagged(flags@, nv, s as nat),
            t as nat == flagged(flags@, nv, j as nat).len(),
            writes@.len() == t,
            cells@.len() == j,
            res is None ==> forall|x: int| 0 <= x < flags@.len() ==> #[trigger] flags@[x],
            res matches Some(e) ==> e.cells@.len() == s,
            forall|x: int| 0 <= x < s ==> (#[trigger] next@[x]).1@.len() == BLOCK_BYTES,
            forall|x: int|
                0 <= x < t ==> (#[trigger] writes@[x]).0 == free@[x] && writes@[x].1@ == dl[x].1,
            forall|x: int|
                0 <= x < j ==> (#[trigger] cells@[x]).0 == next@[x].0 && (if flags@[x] {
                    cells@[x].1@ == cell_ref(
                        next@[x].1@,
                        free@[flagged(flags@, nv, x as nat).len() as int] as nat,
                    )
                } else {
                    res matches Some(e) && cells@[x].1 == e.cells@[x].1
                }),
        decreases s - j,
    {
        proof {
            lemma_flagged_prefix(flags@, nv, (j + 1) as nat, s as nat);
            lemma_flagged_len(flags@, nv, j as nat);
        }
        let take_old = match res {
            Some(_) => !flags[j],
            None => false,
        };
        if take_old {
            if let Some(e) = res {
                cells.push((next[j].0, e.cells[j].1));
            }
        } else {
            proof {
                assert(flags@[j as int]);
                assert(flagged(flags@, nv, (j + 1) as nat) == flagged(flags@, nv, j as nat).push(
                    nv[j as int],
                ));
                assert(dl[t as int] == nv[j as int]);
            }
            let b = free[t];
            writes.push((b, copy_bytes(next[j].1.as_slice())));
            let h = hash_exec(next[j].1.as_slice());
            cells.push(
                (next[j].0, BlockRef { block: BlockNo(b), len: BLOCK_BYTES as u64, hash: h }),
            );
            t += 1;
        }
        j += 1;
    }
    proof {
        lemma_flagged_len(flags@, nv, s as nat);
    }
    (writes, cells)
}

/// The cells of the new root's checkpoint: the last `K - 1` retained entries, their
/// bytes unchanged, then the new entry.
// The root is borrowed as an `Option` because the specs match on it directly.
#[allow(clippy::ref_option)]
// `km1 as usize` only when `km1 < n`, a length.
#[allow(clippy::cast_possible_truncation)]
fn build_checkpoint(k: u64, root: &Option<RootImage>, epoch: u64, enc: Vec<u8>) -> (r: (
    Vec<(CellId, Vec<u8>)>,
    Ghost<int>,
))
    requires
        k >= 1,
    ensures
        match *root {
            None => cells_view(r.0@) == seq![(epoch as nat, enc@)],
            Some(rt) => {
                let cl = rt@.0.cell_list();
                &&& r.1@ == if k - 1 < cl.len() {
                    k - 1
                } else {
                    cl.len() as int
                }
                &&& cells_view(r.0@) == cl.subrange(cl.len() - r.1@, cl.len() as int).push(
                    (epoch as nat, enc@),
                )
            },
        },
{
    let mut ck: Vec<(CellId, Vec<u8>)> = Vec::new();
    let ghost mut keep_g: int = 0;
    if let Some(rt) = root {
        let old = &rt.checkpoint().cells;
        let ghost cl = rt@.0.cell_list();
        let n = old.len();
        let km1 = k - 1;
        let keep = if km1 < n as u64 {
            km1 as usize
        } else {
            n
        };
        let start = n - keep;
        proof {
            keep_g = keep as int;
        }
        let mut i = start;
        while i < n
            invariant
                start <= i <= n,
                n == old@.len(),
                cl == rt@.0.cell_list(),
                *old == rt@.0.cells,
                cells_view(ck@) == cl.subrange(start as int, i as int),
            decreases n - i,
        {
            let ghost prev = ck@;
            ck.push((old[i].0, copy_bytes(old[i].1.as_slice())));
            proof {
                assert(cl[i as int] == (old@[i as int].0.0 as nat, old@[i as int].1@));
                assert(cells_view(ck@) =~= cells_view(prev).push(cl[i as int]));
                assert(cells_view(ck@) =~= cl.subrange(start as int, i + 1));
            }
            i += 1;
        }
    }
    let ghost before = ck@;
    ck.push((CellId(epoch), enc));
    proof {
        assert(cells_view(ck@) =~= cells_view(before).push((epoch as nat, enc@)));
    }
    (ck, Ghost(keep_g))
}

/// Computes the plan of a commit of `next` on the root read back, from the parent store
/// `base`. Pure: touches no device.
///
/// # Errors
///
/// [`EpochError::CellsMismatch`] when `next`, or a `base` the root retains, does not
/// have the layout's cells in order; [`EpochError::BadCellLength`] when a value of
/// `next` is not exactly one block; [`EpochError::EpochsExhausted`] when the newest
/// epoch is `u64::MAX`; [`EpochError::BaseTooNew`] when `base` is not older than the
/// epoch the commit would create.
// The root is borrowed as an `Option` because the specs match on it directly.
#[allow(clippy::ref_option)]
// Most of the length is proof; the steps are in order and short.
#[allow(clippy::too_many_lines)]
pub(crate) fn plan_commit(
    layout: &Layout,
    root: &Option<RootImage>,
    base: &Snapshot,
    next: &[(CellId, Vec<u8>)],
) -> (r: Result<PlanImage, EpochError>)
    requires
        layout@.wf(),
        root matches Some(rt) ==> root_wf(rt@, layout@),
    ensures
        r matches Ok(pi) ==> plan_matches(layout@, *root, *base, next@, pi),
        r matches Err(e) ==> e == EpochError::CellsMismatch || e == EpochError::BadCellLength || e
            == EpochError::EpochsExhausted || e == EpochError::BaseTooNew || e
            == EpochError::CellsNotAscending,
{
    let ghost l = layout@;
    let ghost cfg = l.config();
    let ghost nv = cells_view(next@);
    let ghost nstore = store_of(nv);
    if !check_ids(layout, next) {
        return Err(EpochError::CellsMismatch);
    }
    if !check_lengths(next) {
        return Err(EpochError::BadCellLength);
    }
    proof {
        lemma_layout_store(nv, l);
        lemma_config_wf(l);
    }
    // The epoch, the parent, and the entry of the parent if the root retains it.
    let mut epoch: u64 = 1;
    let mut parent: u64 = 0;
    let mut res: Option<&EntryImage> = None;
    if let Some(rt) = root {
        proof {
            lemma_root_view(rt@, l);
        }
        let newest_epoch = rt.newest().0;
        if newest_epoch == u64::MAX {
            return Err(EpochError::EpochsExhausted);
        }
        epoch = newest_epoch + 1;
        parent = base.epoch().0;
        if let Some(i) = rt.position(base.epoch()) {
            if !check_ids(layout, base.cells()) {
                return Err(EpochError::CellsMismatch);
            }
            res = Some(&rt.entries()[i]);
        }
    }
    if base.epoch().0 >= epoch {
        return Err(EpochError::BaseTooNew);
    }
    let ghost good = good_of(*root);
    let ghost p = plan_of(good, base@.0.0 as nat, snapshot_store(base@), nstore);
    let ghost g = p.good_root();
    let ghost bv = cells_view(base@.1);
    let ghost res_v: Option<EntryImage> = match res {
        Some(e) => Some(*e),
        None => None,
    };
    proof {
        assert(p.epoch() == epoch as nat);
        assert(p.resumed == parent as nat);
        assert(g == plan_of(good, 0, Map::empty(), Map::empty()).good_root());
        if let Some(rt) = root {
            if let Some(e) = res {
                assert(g.entries.dom().contains(parent as nat));
                lemma_layout_store(bv, l);
                assert(e.cells@.len() == next@.len());
            } else {
                assert(!g.entries.dom().contains(parent as nat)) by {
                    if g.entries.dom().contains(parent as nat) {
                        let i = choose|i: int|
                            0 <= i < rt@.1.len() && rt@.1[i].epoch.0 as nat == parent as nat;
                        assert(rt@.1[i].epoch == base@.0);
                    }
                }
            }
        }
    }
    let (flags, need) = compute_flags(res, base, next);
    let ghost dl = flagged(flags@, nv, next@.len());
    proof {
        assert(flags_ok(l, p, flags@, nv, bv, res is Some)) by {
            assert forall|x: int| 0 <= x < flags@.len() implies #[trigger] flags@[x] == (!(
            res is Some) || bv[x].1 != nv[x].1) by {
                assert(flags@[x] == (res is None || base@.1[x].1@ != next@[x].1@));
            }
        }
        lemma_delta_is_flagged(l, p, flags@, nv, bv, res is Some);
        lemma_root_fits(l, p, *root);
        crate::plan::lemma_plan_fits(cfg, p);
        vstd::set_lib::lemma_len_subset(p.delta().dom(), cfg.cells);
        lemma_cells_of_store(p.delta());
        crate::alloc::lemma_free_below(g, l.blocks);
    }
    let free = free_blocks(layout, root, need);
    let (writes, cells) = build_entry(free.as_slice(), flags.as_slice(), res, next);
    let entry = EntryImage { epoch: Epoch(epoch), parent: Epoch(parent), cells };
    proof {
        lemma_writes(l, p, dl, free@, writes@);
        lemma_entry(l, p, flags@, nv, bv, res_v, free@, entry);
        assert(MAX_SECTORS == 36028797018963967u64);
        assert(l.ids.len() <= u64::MAX) by (nonlinear_arith)
            requires
                l.blocks >= (l.k + 1) * l.ids.len(),
                l.k >= 1,
                2 * l.slot_sectors + 8 * l.blocks <= 36028797018963967,
        ;
        lemma_entry_representable(entry);
    }
    let enc = match encode_entry(&entry) {
        Ok(enc) => enc,
        Err(e) => {
            return Err(e);
        },
    };
    let (ck, _keep) = build_checkpoint(layout.retention().get(), root, epoch, enc);
    let checkpoint = CheckpointImage { epoch: Epoch(epoch), cells: ck };
    proof {
        lemma_checkpoint(l, p, *root, cells_view(checkpoint.cells@), entry@, _keep@);
        assert(checkpoint.cell_list() =~= cells_view(checkpoint.cells@));
        assert forall|i: int| 0 <= i < writes@.len() implies (#[trigger] writes@[i]).0 < l.blocks
            && writes@[i].1@.len() == BLOCK_BYTES by {
            let x = lemma_flagged_src(flags@, nv, next@.len(), i);
            assert(nv[x].1 == next@[x].1@);
            assert(writes@[i].0 == free@[i]);
            assert(free@[i] as nat == free_below(g, l.blocks)[i]);
        }
    }
    Ok(PlanImage { epoch: Epoch(epoch), parent: Epoch(parent), writes, checkpoint })
}

} // verus!

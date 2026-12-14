//! The byte encoding of an entry, as specifications, and lemma 8 at the byte level:
//! decoding inverts encoding in both directions (`lemma_dec_enc`, `lemma_enc_dec`).
//!
//! # Entry layout
//!
//! | Bytes | Field | Encoding |
//! |---|---|---|
//! | 0..8 | Epoch | `u64` little-endian |
//! | 8..16 | Parent epoch | `u64` little-endian |
//! | 16..24 | Cell count `n` | `u64` little-endian |
//! | 24..24 + 56 n | Cells, ascending id | per cell: id, block, length (each `u64` little-endian), then the 32-byte hash |
//!
//! There is nothing after the last cell. The decoder accepts only what the encoder
//! produces: the length must be exactly `24 + 56 n` and the ids strictly ascending.
//!
//! # How the cell map is ordered
//!
//! An entry's cells are a map. To fix their order the specification reuses
//! `tardis-slot`'s `cells_of`, which lists a store in ascending id order: the *shadow*
//! of an entry is the store that maps each cell id to the 48 bytes of its reference
//! (block, length, hash), and the encoded cells are the shadow's cells, each prefixed by
//! its id. The canonical-order lemmas of `tardis-slot` then carry over unchanged.
use vstd::prelude::*;

#[cfg(verus_only)]
use crate::alloc::lemma_cells_of_index;
#[cfg(verus_only)]
use crate::root::{CellRef, Codec, Entry};
#[cfg(verus_only)]
use tardis_slot::algebra::{CellId, Store, Value};
#[cfg(verus_only)]
use tardis_slot::codec::{
    ascending, cells_of, lemma_cells_of_store, lemma_cells_of_store_of, store_of, CellList,
};
#[cfg(verus_only)]
use vstd::arithmetic::div_mod::{
    lemma_fundamental_div_mod, lemma_fundamental_div_mod_converse, lemma_mod_pos_bound,
};
#[cfg(verus_only)]
use vstd::bytes::{
    lemma_auto_spec_u64_to_from_le_bytes, spec_u64_from_le_bytes, spec_u64_to_le_bytes,
};

verus! {

/// `x` as eight little-endian bytes.
pub open spec fn le(x: nat) -> Seq<u8> {
    spec_u64_to_le_bytes(x as u64)
}

/// The little-endian `u64` at byte offset `at` of `b`.
pub open spec fn get(b: Seq<u8>, at: int) -> nat {
    spec_u64_from_le_bytes(b.subrange(at, at + 8)) as nat
}

/// The 48 bytes of a cell reference: block, length, hash.
pub open spec fn ref_bytes(r: CellRef) -> Value {
    le(r.block) + le(r.len) + r.hash
}

/// The cell reference in the 48 bytes `v`.
pub open spec fn parse_ref(v: Value) -> CellRef {
    CellRef { block: get(v, 0), len: get(v, 8), hash: v.subrange(16, 48) }
}

/// The store mapping each cell of `e` to the bytes of its reference.
pub open spec fn shadow(e: Entry) -> Store {
    Map::new(e.cells.dom(), |c: CellId| ref_bytes(e.cells[c]))
}

/// One encoded cell: its id, then the bytes of its reference.
pub open spec fn record(p: (CellId, Value)) -> Seq<u8> {
    le(p.0) + p.1
}

/// The encoded cells of a list, 56 bytes each, one after another.
pub open spec fn records(l: CellList) -> Seq<u8> {
    Seq::new(56 * l.len(), |i: int| record(l[i / 56])[i % 56])
}

/// The encoding of an entry.
pub open spec fn enc_entry(e: Entry) -> Value {
    let l = cells_of(shadow(e));
    le(e.epoch) + le(e.parent) + le(l.len()) + records(l)
}

/// The `n` cells encoded in `b` after the fixed fields, as a list of id and reference
/// bytes.
pub open spec fn rec_list(b: Seq<u8>, n: nat) -> CellList {
    Seq::new(n, |i: int| (get(b, 24 + 56 * i), b.subrange(24 + 56 * i + 8, 24 + 56 * i + 56)))
}

/// The entry with the given epoch and parent whose cells are the list `l`.
pub open spec fn entry_of_list(epoch: nat, parent: nat, l: CellList) -> Entry {
    Entry {
        epoch,
        parent,
        cells: Map::new(store_of(l).dom(), |c: CellId| parse_ref(store_of(l)[c])),
    }
}

/// The entry decoder: `None` unless `b` is exactly the fixed fields and `n` cells, with
/// strictly ascending ids.
pub open spec fn dec_entry(b: Seq<u8>) -> Option<Entry> {
    if b.len() >= 24 && b.len() == 24 + 56 * get(b, 16) && ascending(rec_list(b, get(b, 16))) {
        Some(entry_of_list(get(b, 0), get(b, 8), rec_list(b, get(b, 16))))
    } else {
        None
    }
}

/// The entry codec of this crate, as the abstract model's `Codec` parameter.
pub open spec fn entry_codec() -> Codec {
    Codec { enc: |e: Entry| enc_entry(e), dec: |v: Value| dec_entry(v) }
}

/// Whether a reference fits its encoding: block and length are `u64`s, the hash is
/// 32 bytes.
pub open spec fn ref_representable(r: CellRef) -> bool {
    r.block <= u64::MAX && r.len <= u64::MAX && r.hash.len() == 32
}

/// Whether an entry fits its encoding.
pub open spec fn representable(e: Entry) -> bool {
    &&& e.epoch <= u64::MAX
    &&& e.parent <= u64::MAX
    &&& e.cells.dom().len() <= u64::MAX
    &&& forall|c: CellId| #[trigger]
        e.cells.dom().contains(c) ==> c <= u64::MAX && ref_representable(e.cells[c])
}

// ---------------------------------------------------------------------------------------
// Lemmas
// ---------------------------------------------------------------------------------------
/// The bytes of a reference parse back to it.
pub proof fn lemma_parse_ref_bytes(r: CellRef)
    requires
        ref_representable(r),
    ensures
        parse_ref(ref_bytes(r)) == r,
        ref_bytes(r).len() == 48,
{
    lemma_auto_spec_u64_to_from_le_bytes();
    let v = ref_bytes(r);
    assert(v.subrange(0, 8) =~= le(r.block));
    assert(v.subrange(8, 16) =~= le(r.len));
    assert(v.subrange(16, 48) =~= r.hash);
}

/// 48 bytes are the bytes of the reference they parse to.
pub proof fn lemma_ref_bytes_parse(v: Value)
    requires
        v.len() == 48,
    ensures
        ref_bytes(parse_ref(v)) == v,
        ref_representable(parse_ref(v)),
{
    lemma_auto_spec_u64_to_from_le_bytes();
    assert(le(get(v, 0)) =~= v.subrange(0, 8));
    assert(le(get(v, 8)) =~= v.subrange(8, 16));
    assert(ref_bytes(parse_ref(v)) =~= v);
}

/// The value a list's store holds for one of its ids is the value of some cell of the
/// list with that id.
pub proof fn lemma_store_of_value(l: CellList, c: CellId) -> (i: int)
    requires
        store_of(l).dom().contains(c),
    ensures
        0 <= i < l.len(),
        l[i].0 == c,
        store_of(l)[c] == l[i].1,
    decreases l.len(),
{
    if l[0].0 == c {
        0
    } else {
        let j = lemma_store_of_value(l.skip(1), c);
        assert(l[j + 1] == l.skip(1)[j]);
        j + 1
    }
}

/// In a strictly ascending list, the store holds each cell's value under its id, and
/// every id of the store is the id of some cell.
pub proof fn lemma_list_at(l: CellList, j: int)
    requires
        ascending(l),
        0 <= j < l.len(),
    ensures
        store_of(l).dom().contains(l[j].0),
        store_of(l)[l[j].0] == l[j].1,
{
    tardis_slot::codec::lemma_store_of_dom(l);
    assert(tardis_slot::codec::has_id(l, l[j].0));
    let i = lemma_store_of_value(l, l[j].0);
    if i < j {
        assert(l[i].0 < l[j].0);
    } else if i > j {
        assert(l[j].0 < l[i].0);
    }
}

/// Every id of the store of a list is the id of a cell of the list.
pub proof fn lemma_list_has(l: CellList, c: CellId) -> (j: int)
    requires
        ascending(l),
        store_of(l).dom().contains(c),
    ensures
        0 <= j < l.len(),
        l[j].0 == c,
        store_of(l)[c] == l[j].1,
{
    lemma_store_of_value(l, c)
}

/// Bytes `56 i .. 56 i + 56` of the encoded cells are the `i`-th cell.
pub proof fn lemma_records_at(l: CellList, i: int)
    requires
        0 <= i < l.len(),
        forall|k: int| 0 <= k < l.len() ==> (#[trigger] l[k]).1.len() == 48,
    ensures
        records(l).subrange(56 * i, 56 * i + 56) == record(l[i]),
        records(l).len() == 56 * l.len(),
{
    lemma_auto_spec_u64_to_from_le_bytes();
    assert(record(l[i]).len() == 56) by {
        assert(l[i].1.len() == 48);
    }
    assert forall|k: int| 0 <= k < 56 implies records(l)[56 * i + k] == record(l[i])[k] by {
        lemma_fundamental_div_mod_converse(56 * i + k, 56, i, k);
        assert(56 * i + k < 56 * l.len()) by (nonlinear_arith)
            requires
                0 <= k < 56,
                0 <= i < l.len(),
        ;
    }
    assert(records(l).subrange(56 * i, 56 * i + 56) =~= record(l[i]));
}

/// The encoded cells of a list with one more cell end with that cell's encoding.
pub proof fn lemma_records_push(l: CellList, p: (CellId, Value))
    requires
        forall|k: int| 0 <= k < l.len() ==> (#[trigger] l[k]).1.len() == 48,
        p.1.len() == 48,
    ensures
        records(l.push(p)) == records(l) + record(p),
{
    lemma_auto_spec_u64_to_from_le_bytes();
    let l2 = l.push(p);
    let n = l.len() as int;
    assert(record(p).len() == 56);
    assert forall|j: int| 0 <= j < 56 * (n + 1) implies #[trigger] records(l2)[j] == (records(l)
        + record(p))[j] by {
        let q = j / 56;
        let r = j % 56;
        lemma_fundamental_div_mod(j, 56);
        lemma_mod_pos_bound(j, 56);
        assert(0 <= q <= n) by (nonlinear_arith)
            requires
                j == 56 * q + r,
                0 <= r < 56,
                0 <= j < 56 * (n + 1),
        ;
        if q < n {
            assert(j < 56 * n) by (nonlinear_arith)
                requires
                    j == 56 * q + r,
                    0 <= r < 56,
                    q < n,
            ;
            assert(l2[q] == l[q]);
        } else {
            assert(j - 56 * n == r);
        }
    }
    assert(records(l2) =~= records(l) + record(p));
}

/// Lemma 8 at the byte level, first half: decoding inverts encoding for every entry
/// that fits its encoding.
pub proof fn lemma_dec_enc(e: Entry)
    requires
        representable(e),
    ensures
        dec_entry(enc_entry(e)) == Some(e),
{
    lemma_auto_spec_u64_to_from_le_bytes();
    let s = shadow(e);
    let l = cells_of(s);
    lemma_cells_of_store(s);
    assert(s.dom() == e.cells.dom());
    assert forall|k: int| 0 <= k < l.len() implies (#[trigger] l[k]).1.len() == 48 && l[k].1
        == ref_bytes(e.cells[l[k].0]) && l[k].0 <= u64::MAX by {
        lemma_cells_of_index(s, k);
        lemma_parse_ref_bytes(e.cells[l[k].0]);
    }
    let b = enc_entry(e);
    let n = l.len();
    let recs = records(l);
    if n > 0 {
        lemma_records_at(l, 0);
    }
    assert(recs.len() == 56 * n);
    assert(b.subrange(0, 8) =~= le(e.epoch));
    assert(b.subrange(8, 16) =~= le(e.parent));
    assert(b.subrange(16, 24) =~= le(n));
    assert(get(b, 16) == n);
    let rl = rec_list(b, n);
    assert forall|i: int| 0 <= i < n implies #[trigger] rl[i] == l[i] by {
        lemma_records_at(l, i);
        assert(56 * i + 56 <= 56 * n) by (nonlinear_arith)
            requires
                0 <= i < n,
        ;
        assert(b.subrange(24 + 56 * i, 24 + 56 * i + 56) =~= recs.subrange(56 * i, 56 * i + 56));
        let rec = record(l[i]);
        assert(b.subrange(24 + 56 * i, 24 + 56 * i + 8) =~= rec.subrange(0, 8));
        assert(rec.subrange(0, 8) =~= le(l[i].0));
        assert(b.subrange(24 + 56 * i + 8, 24 + 56 * i + 56) =~= rec.subrange(8, 56));
        assert(rec.subrange(8, 56) =~= l[i].1);
    }
    assert(rl =~= l);
    let d = entry_of_list(e.epoch, e.parent, l);
    assert(store_of(l) == s);
    assert forall|c: CellId| #[trigger] d.cells.dom().contains(c) implies d.cells[c]
        == e.cells[c] by {
        lemma_parse_ref_bytes(e.cells[c]);
    }
    assert(d.cells =~= e.cells);
}

/// Lemma 8 at the byte level, second half: whatever decodes is the encoding of what it
/// decodes to, and that entry fits its encoding. So decoding is canonical, and decoding
/// inverts encoding on every decoded entry.
pub proof fn lemma_enc_dec(b: Seq<u8>)
    requires
        dec_entry(b) is Some,
    ensures
        enc_entry(dec_entry(b).unwrap()) == b,
        representable(dec_entry(b).unwrap()),
        dec_entry(enc_entry(dec_entry(b).unwrap())) == dec_entry(b),
{
    lemma_auto_spec_u64_to_from_le_bytes();
    let n = get(b, 16);
    let l = rec_list(b, n);
    let e = dec_entry(b).unwrap();
    let st = store_of(l);
    assert forall|k: int| 0 <= k < l.len() implies (#[trigger] l[k]).1.len() == 48 by {}
    lemma_cells_of_store_of(l);
    lemma_cells_of_store(st);
    assert forall|c: CellId| #[trigger] st.dom().contains(c) implies ref_bytes(parse_ref(st[c]))
        == st[c] && ref_representable(parse_ref(st[c])) && c <= u64::MAX by {
        let i = lemma_store_of_value(l, c);
        lemma_ref_bytes_parse(l[i].1);
    }
    assert(shadow(e) =~= st);
    assert(cells_of(shadow(e)) == l);
    let recs = records(l);
    if n > 0 {
        lemma_records_at(l, 0);
    }
    assert(recs.len() == 56 * n);
    let enc = enc_entry(e);
    assert(le(e.epoch) =~= b.subrange(0, 8));
    assert(le(e.parent) =~= b.subrange(8, 16));
    assert(le(n) =~= b.subrange(16, 24));
    assert forall|j: int| 0 <= j < 56 * n implies recs[j] == b[24 + j] by {
        let q = j / 56;
        let r = j % 56;
        lemma_fundamental_div_mod(j, 56);
        lemma_mod_pos_bound(j, 56);
        assert(0 <= q < n) by (nonlinear_arith)
            requires
                j == 56 * q + r,
                0 <= r < 56,
                0 <= j < 56 * n,
        ;
        assert(recs[j] == record(l[q])[r]);
        assert(le(l[q].0) =~= b.subrange(24 + 56 * q, 24 + 56 * q + 8));
        if r < 8 {
            assert(b.subrange(24 + 56 * q, 24 + 56 * q + 8)[r] == b[24 + j]);
        } else {
            assert(l[q].1[r - 8] == b[24 + j]);
        }
    }
    assert(enc =~= b);
    assert(st.dom().len() == l.len());
}

/// The codec of this crate inverts on every entry that fits its encoding and on every
/// decoded entry.
pub proof fn lemma_codec_inverts_entry(e: Entry)
    requires
        representable(e),
    ensures
        ((entry_codec().dec)((entry_codec().enc)(e))) == Some(e),
{
    lemma_dec_enc(e);
}

} // verus!

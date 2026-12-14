//! Roots, entries, the arena, and what an entry reads as (proof order, lemma 3).
//!
//! A slot of `tardis-slot` holds a checkpoint. In Milestone 1 that checkpoint is a
//! *root*: one cell per retained epoch, the epoch as cell id and the encoded entry as
//! value. An entry names, for every cell of the store, the arena block that holds its
//! value, with the value's length and hash.
//!
//! # Deviations from the sketch in the design document
//!
//! - A root is a map from epoch to entry, not a sequence ordered by epoch. The
//!   checkpoint it is stored in is already a map from cell id to value, so ordering and
//!   uniqueness of epochs hold by construction, and the newest epoch is the largest key.
//! - The arena is a sequence of block values, so "refers outside the arena" is an index
//!   bound.
//! - `read` checks every block it reads against the length and hash in the entry, as
//!   recovery does. It returns the bytes found in the arena, never the bytes the hash was
//!   computed from: the proofs show the bytes found are the bytes committed by showing
//!   that nothing wrote them (framing), so the hash check passes because equal values
//!   have equal hashes. Nothing assumes that a hash identifies its value.
//! - The entry codec is a parameter (`Codec`), not a byte format. The byte-level codec
//!   is the next build step; the proofs here need only that decoding inverts encoding on
//!   the roots that are committed (`codec_inverts`), which a codec with `Codec::wf`
//!   gives for every root.
use vstd::prelude::*;

#[cfg(verus_only)]
use crate::retain::{lemma_max_exists, max_of};
#[cfg(verus_only)]
use tardis_slot::algebra::Store;
use tardis_slot::algebra::{CellId, Value};
#[cfg(verus_only)]
use tardis_slot::axioms::hash;
#[cfg(verus_only)]
use tardis_slot::model::{recover, Checkpoint, Disk};

verus! {

/// Where the value of one cell lives: an arena block, with the value's length and hash.
pub struct CellRef {
    /// The arena block that holds the value.
    pub block: nat,
    /// The length of the value in bytes.
    pub len: nat,
    /// The hash of the value. It detects damage the crash model does not contain; the
    /// proofs never infer a value from it.
    pub hash: Seq<u8>,
}

/// One retained epoch: its number, its parent, and where each cell's value lives.
pub struct Entry {
    /// The epoch this entry commits.
    pub epoch: nat,
    /// The epoch this store was derived from; 0 for the first commit of a device.
    pub parent: nat,
    /// For each cell id, where its value lives.
    pub cells: Map<CellId, CellRef>,
}

/// What a slot holds: one entry per retained epoch, keyed by epoch.
pub struct Root {
    /// The retained epochs.
    pub entries: Map<nat, Entry>,
}

/// The encoding of entries as checkpoint cell values, as a pair of specification
/// functions. The byte-level codec of the next build step instantiates it.
pub struct Codec {
    /// Encodes an entry as the value of a checkpoint cell.
    pub enc: spec_fn(Entry) -> Value,
    /// Decodes the value of a checkpoint cell; `None` if it is not an entry.
    pub dec: spec_fn(Value) -> Option<Entry>,
}

impl Codec {
    /// Decoding inverts encoding for every entry.
    pub open spec fn wf(self) -> bool {
        forall|e: Entry| #[trigger] (self.dec)((self.enc)(e)) == Some(e)
    }
}

/// The reference to a value `v` stored in block `b`.
pub open spec fn cell_ref(v: Value, b: nat) -> CellRef {
    CellRef { block: b, len: v.len(), hash: hash(v) }
}

/// Whether the block `r` refers to exists and passes the length and hash checks.
pub open spec fn ref_ok(a: Seq<Value>, r: CellRef) -> bool {
    &&& r.block < a.len()
    &&& a[r.block as int].len() == r.len
    &&& hash(a[r.block as int]) == r.hash
}

/// What entry `e` reads as in the arena `a`: the values its blocks hold, when every one
/// of them passes its checks; `None` otherwise.
pub open spec fn read(a: Seq<Value>, e: Entry) -> Option<Store> {
    if forall|c: CellId| #[trigger] e.cells.dom().contains(c) ==> ref_ok(a, e.cells[c]) {
        Some(Map::new(e.cells.dom(), |c: CellId| a[e.cells[c].block as int]))
    } else {
        None
    }
}

/// The blocks entry `e` refers to.
pub open spec fn blocks_of(e: Entry) -> Set<nat> {
    e.cells.dom().map(|c: CellId| e.cells[c].block)
}

/// The blocks some entry of `r` refers to. A block outside this set is free.
pub open spec fn referenced(r: Root) -> Set<nat> {
    r.entries.dom().map(|ep: nat| blocks_of(r.entries[ep])).flatten()
}

/// The newest epoch of a root: its largest key.
pub open spec fn newest(r: Root) -> nat {
    max_of(r.entries.dom())
}

/// The checkpoint a root is committed as: the newest epoch, and one cell per retained
/// epoch holding the encoded entry.
pub open spec fn ckpt_of(codec: Codec, r: Root) -> Checkpoint {
    Checkpoint {
        epoch: newest(r),
        store: Map::new(r.entries.dom(), |ep: nat| (codec.enc)(r.entries[ep])),
    }
}

/// Whether checkpoint `c` decodes to a root: it has a cell, its epoch is its largest
/// cell id, and every cell decodes to an entry of the epoch it is stored under.
pub open spec fn decodes(codec: Codec, c: Checkpoint) -> bool {
    &&& c.store.dom().len() > 0
    &&& c.epoch == max_of(c.store.dom())
    &&& forall|ep: nat| #[trigger]
        c.store.dom().contains(ep) ==> (codec.dec)(c.store[ep]) is Some && (codec.dec)(
            c.store[ep],
        ).unwrap().epoch == ep
}

/// The root a checkpoint holds, if it decodes to one.
pub open spec fn root_of(codec: Codec, c: Checkpoint) -> Option<Root> {
    if decodes(codec, c) {
        Some(Root { entries: Map::new(c.store.dom(), |ep: nat| (codec.dec)(c.store[ep]).unwrap()) })
    } else {
        None
    }
}

/// The root recovery finds on the disk `d`: the checkpoint `tardis-slot` recovers,
/// decoded. `None` when there is no valid checkpoint or it is not a root.
pub open spec fn rec_root(codec: Codec, d: Disk) -> Option<Root> {
    match recover(d) {
        Some(c) => root_of(codec, c),
        None => None,
    }
}

/// Whether decoding inverts encoding for every entry of `r`.
pub open spec fn codec_inverts(codec: Codec, r: Root) -> bool {
    forall|ep: nat| #[trigger]
        r.entries.dom().contains(ep) ==> (codec.dec)((codec.enc)(r.entries[ep])) == Some(
            r.entries[ep],
        )
}

/// Whether each entry of `r` is stored under its own epoch.
pub open spec fn keyed(r: Root) -> bool {
    forall|ep: nat| #[trigger] r.entries.dom().contains(ep) ==> r.entries[ep].epoch == ep
}

/// Whether two arenas have the same size and agree on every block of `bs`.
pub open spec fn agree_on(a1: Seq<Value>, a2: Seq<Value>, bs: Set<nat>) -> bool {
    &&& a1.len() == a2.len()
    &&& forall|b: nat| #[trigger] bs.contains(b) && b < a1.len() ==> a1[b as int] == a2[b as int]
}

/// A block an entry of `r` refers to is referenced by `r`.
pub proof fn lemma_in_referenced(r: Root, ep: nat, c: CellId)
    requires
        r.entries.dom().contains(ep),
        r.entries[ep].cells.dom().contains(c),
    ensures
        referenced(r).contains(r.entries[ep].cells[c].block),
        blocks_of(r.entries[ep]).contains(r.entries[ep].cells[c].block),
{
    let f = |x: nat| blocks_of(r.entries[x]);
    let e = r.entries[ep];
    assert(blocks_of(e).contains(e.cells[c].block));
    assert(r.entries.dom().map(f).contains(f(ep)));
    r.entries.dom().map(f).lemma_flatten_contains(e.cells[c].block);
}

/// A referenced block is referred to by some cell of some entry.
pub proof fn lemma_referenced_has_ref(r: Root, b: nat) -> (w: (nat, CellId))
    requires
        referenced(r).contains(b),
    ensures
        r.entries.dom().contains(w.0),
        r.entries[w.0].cells.dom().contains(w.1),
        r.entries[w.0].cells[w.1].block == b,
{
    let f = |x: nat| blocks_of(r.entries[x]);
    r.entries.dom().map(f).lemma_flatten_contains(b);
    let s = choose|s: Set<nat>| #[trigger] r.entries.dom().map(f).contains(s) && s.contains(b);
    let ep = choose|x: nat| r.entries.dom().contains(x) && s == f(x);
    let c = choose|c: CellId| #[trigger]
        r.entries[ep].cells.dom().contains(c) && b == r.entries[ep].cells[c].block;
    (ep, c)
}

/// Lemma 3, `block_write_frames_root`, for one entry: an arena that agrees on every
/// block the entry refers to reads the entry the same way.
pub proof fn lemma_read_frame(e: Entry, a1: Seq<Value>, a2: Seq<Value>)
    requires
        agree_on(a1, a2, blocks_of(e)),
    ensures
        read(a2, e) == read(a1, e),
{
    assert forall|c: CellId| #[trigger]
        e.cells.dom().contains(c) && e.cells[c].block < a1.len() implies a1[e.cells[c].block as int]
        == a2[e.cells[c].block as int] by {
        assert(blocks_of(e).contains(e.cells[c].block));
    }
    assert(read(a2, e) =~= read(a1, e));
    if read(a1, e) is Some {
        assert(read(a2, e).unwrap() =~= read(a1, e).unwrap());
    }
}

/// Lemma 3, `block_write_frames_root`.
///
/// An arena that agrees with another on every block `r` refers to, whatever it holds
/// elsewhere, reads every entry of `r` the same way. A write to a block outside
/// `referenced(r)`, whole or torn into any bytes, is such a change.
pub proof fn block_write_frames_root(r: Root, a1: Seq<Value>, a2: Seq<Value>)
    requires
        agree_on(a1, a2, referenced(r)),
    ensures
        forall|ep: nat| #[trigger]
            r.entries.dom().contains(ep) ==> read(a2, r.entries[ep]) == read(a1, r.entries[ep]),
{
    assert forall|ep: nat| #[trigger] r.entries.dom().contains(ep) implies read(a2, r.entries[ep])
        == read(a1, r.entries[ep]) by {
        let e = r.entries[ep];
        assert forall|b: nat| #[trigger]
            blocks_of(e).contains(b) && b < a1.len() implies a1[b as int] == a2[b as int] by {
            let c = choose|c: CellId| #[trigger] e.cells.dom().contains(c) && b == e.cells[c].block;
            lemma_in_referenced(r, ep, c);
        }
        lemma_read_frame(e, a1, a2);
    }
}

/// Lemma 3 for a single block write: writing any value, whole or torn, to a block that
/// `r` does not refer to changes what no entry of `r` reads as.
pub proof fn lemma_write_frames_root(r: Root, a: Seq<Value>, b: nat, v: Value)
    requires
        !referenced(r).contains(b),
        b < a.len(),
    ensures
        forall|ep: nat| #[trigger]
            r.entries.dom().contains(ep) ==> read(a.update(b as int, v), r.entries[ep]) == read(
                a,
                r.entries[ep],
            ),
{
    block_write_frames_root(r, a, a.update(b as int, v));
}

/// Decoding inverts encoding for a root whose entries are keyed by epoch and survive
/// the codec.
pub proof fn lemma_root_decodes(codec: Codec, r: Root)
    requires
        r.entries.dom().len() > 0,
        keyed(r),
        codec_inverts(codec, r),
    ensures
        root_of(codec, ckpt_of(codec, r)) == Some(r),
        ckpt_of(codec, r).epoch == newest(r),
{
    let c = ckpt_of(codec, r);
    assert(c.store.dom() == r.entries.dom());
    assert(root_of(codec, c).unwrap().entries =~= r.entries);
}

/// A codec whose decoding inverts encoding everywhere inverts it on every root.
pub proof fn lemma_wf_codec_inverts(codec: Codec, r: Root)
    requires
        codec.wf(),
    ensures
        codec_inverts(codec, r),
{
}

/// A root that decodes from a checkpoint is keyed by epoch, non-empty, and its newest
/// epoch is the checkpoint's epoch.
pub proof fn lemma_root_of_shape(codec: Codec, c: Checkpoint)
    requires
        root_of(codec, c) is Some,
    ensures
        keyed(root_of(codec, c).unwrap()),
        root_of(codec, c).unwrap().entries.dom() == c.store.dom(),
        root_of(codec, c).unwrap().entries.dom().len() > 0,
        newest(root_of(codec, c).unwrap()) == c.epoch,
{
}

/// The newest epoch of a non-empty root is one of its epochs and the largest.
pub proof fn lemma_newest(r: Root)
    requires
        r.entries.dom().len() > 0,
    ensures
        r.entries.dom().contains(newest(r)),
        forall|ep: nat| #[trigger] r.entries.dom().contains(ep) ==> ep <= newest(r),
{
    lemma_max_exists(r.entries.dom());
}

/// A set of sets, each of at most `s` elements, flattens to at most `|f| * s`
/// elements.
pub proof fn lemma_flatten_len(f: Set<Set<nat>>, s: nat)
    requires
        forall|x: Set<nat>| #[trigger] f.contains(x) ==> x.len() <= s,
    ensures
        f.flatten().len() <= f.len() * s,
    decreases f.len(),
{
    if f.len() == 0 {
        assert forall|b: nat| !f.flatten().contains(b) by {
            f.lemma_flatten_contains(b);
            if f.flatten().contains(b) {
                let x = choose|x: Set<nat>| #[trigger] f.contains(x) && x.contains(b);
                assert(f.contains(x));
            }
        }
        assert(f.flatten() =~= Set::<nat>::empty());
    } else {
        let x = f.choose();
        let rest = f.remove(x);
        lemma_flatten_len(rest, s);
        rest.flatten_insert_union_commute(x);
        assert(rest.insert(x) =~= f);
        vstd::set_lib::lemma_len_union(rest.flatten(), x);
        assert(rest.len() * s + s == f.len() * s) by (nonlinear_arith)
            requires
                rest.len() + 1 == f.len(),
        ;
    }
}

/// A root of `n` entries with at most `s` cells each refers to at most `n * s` blocks.
pub proof fn lemma_referenced_len(r: Root, s: nat)
    requires
        forall|ep: nat| #[trigger]
            r.entries.dom().contains(ep) ==> r.entries[ep].cells.dom().len() <= s,
    ensures
        referenced(r).len() <= r.entries.dom().len() * s,
{
    let f = |x: nat| blocks_of(r.entries[x]);
    let fam = r.entries.dom().map(f);
    vstd::set_lib::lemma_map_size_bound(r.entries.dom(), fam, f);
    assert forall|x: Set<nat>| #[trigger] fam.contains(x) implies x.len() <= s by {
        let ep = choose|ep: nat| r.entries.dom().contains(ep) && x == f(ep);
        let e = r.entries[ep];
        vstd::set_lib::lemma_map_size_bound(
            e.cells.dom(),
            blocks_of(e),
            |c: CellId| e.cells[c].block,
        );
    }
    lemma_flatten_len(fam, s);
    assert(fam.len() * s <= r.entries.dom().len() * s) by (nonlinear_arith)
        requires
            fam.len() <= r.entries.dom().len(),
    ;
}

} // verus!

//! The executable entry codec and root decoder, verified against `entry`, and the
//! executable forms of an entry, a root and a store.
//!
//! [`encode_entry`] computes exactly `entry::enc_entry` and [`decode_entry`] exactly
//! `entry::dec_entry`. [`RootImage::decode`] accepts a checkpoint exactly when it is a
//! root (`root::root_of`) of the layout's shape: between 1 and K entries, each stored
//! under its own epoch, with the layout's cells in order, blocks inside the arena, and a
//! parent older than its epoch.
use heap::vec::Vec;
use vstd::prelude::*;

#[cfg(verus_only)]
use crate::entry::lemma_store_of_value;
#[cfg(verus_only)]
use crate::entry::{
    dec_entry, enc_entry, entry_codec, entry_of_list, get, le, lemma_records_push, rec_list,
    record, records, ref_bytes, shadow,
};
use crate::error::EpochError;
#[cfg(verus_only)]
use crate::layout::LayoutView;
use crate::layout::{Layout, ENTRY_CELL, ENTRY_FIXED};
#[cfg(verus_only)]
use crate::retain::{is_max, lemma_max_is, max_of};
#[cfg(verus_only)]
use crate::root::{newest, root_of, Root};
use crate::root::{CellRef, Entry};
use crate::types::BlockNo;
#[cfg(verus_only)]
use tardis_slot::algebra::{CellId as SpecCellId, Store};
#[cfg(verus_only)]
use tardis_slot::codec::{
    ascending, cells_of, has_id, lemma_cells_of_store, lemma_cells_of_store_of, lemma_store_of_dom,
    store_of, CellList,
};
#[cfg(verus_only)]
use tardis_slot::image::cells_view;
use tardis_slot::{CellId, CheckpointImage, Epoch};
#[cfg(verus_only)]
use vstd::arithmetic::div_mod::lemma_fundamental_div_mod_converse;
#[cfg(verus_only)]
use vstd::bytes::{
    lemma_auto_spec_u64_to_from_le_bytes, spec_u64_from_le_bytes, spec_u64_to_le_bytes,
    spec_u64_to_le_bytes_to_open,
};

verus! {

// ---------------------------------------------------------------------------------------
// Byte helpers
// ---------------------------------------------------------------------------------------
/// Appends `x` in little-endian order.
pub(crate) fn put_u64(out: &mut Vec<u8>, x: u64)
    ensures
        final(out)@ == old(out)@ + spec_u64_to_le_bytes(x),
{
    out.push((x & 0xff) as u8);
    out.push(((x >> 8) & 0xff) as u8);
    out.push(((x >> 16) & 0xff) as u8);
    out.push(((x >> 24) & 0xff) as u8);
    out.push(((x >> 32) & 0xff) as u8);
    out.push(((x >> 40) & 0xff) as u8);
    out.push(((x >> 48) & 0xff) as u8);
    out.push(((x >> 56) & 0xff) as u8);
    assert(out@ =~= old(out)@ + spec_u64_to_le_bytes(x)) by {
        spec_u64_to_le_bytes_to_open(x);
    };
}

/// Reads the little-endian `u64` at byte offset `at`.
pub(crate) fn get_u64(bytes: &[u8], at: usize) -> (x: u64)
    requires
        at + 8 <= bytes@.len(),
    ensures
        x == spec_u64_from_le_bytes(bytes@.subrange(at as int, at + 8)),
{
    let raw = [
        bytes[at],
        bytes[at + 1],
        bytes[at + 2],
        bytes[at + 3],
        bytes[at + 4],
        bytes[at + 5],
        bytes[at + 6],
        bytes[at + 7],
    ];
    proof {
        assert(raw@ =~= bytes@.subrange(at as int, at + 8));
    }
    u64::from_le_bytes(raw)
}

// ---------------------------------------------------------------------------------------
// Entries
// ---------------------------------------------------------------------------------------
/// Where the value of one cell lives: an arena block, with the value's length and hash.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BlockRef {
    /// The arena block that holds the value.
    pub block: BlockNo,
    /// The length of the value in bytes.
    pub len: u64,
    /// The BLAKE3 hash of the value.
    pub hash: [u8; 32],
}

impl View for BlockRef {
    type V = CellRef;

    open spec fn view(&self) -> CellRef {
        CellRef { block: self.block.0 as nat, len: self.len as nat, hash: self.hash@ }
    }
}

/// One retained epoch in executable form: its number, its parent, and for each cell,
/// in strictly ascending id order, where its value lives.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EntryImage {
    /// The epoch this entry commits.
    pub epoch: Epoch,
    /// The epoch its store was derived from; `Epoch(0)` for the first commit.
    pub parent: Epoch,
    /// The cells, in strictly ascending id order.
    pub cells: Vec<(CellId, BlockRef)>,
}

/// The cells of an executable entry as the list the specification encodes: id and the
/// 48 bytes of the reference.
pub open spec fn ref_list(cells: Seq<(CellId, BlockRef)>) -> CellList {
    Seq::new(cells.len(), |i: int| (cells[i].0.0 as nat, ref_bytes(cells[i].1@)))
}

impl EntryImage {
    /// Whether the cell ids are strictly ascending.
    pub open spec fn wf(&self) -> bool {
        ascending(ref_list(self.cells@))
    }
}

impl View for EntryImage {
    type V = Entry;

    open spec fn view(&self) -> Entry {
        entry_of_list(self.epoch.0 as nat, self.parent.0 as nat, ref_list(self.cells@))
    }
}

/// Every reference of an executable entry is 48 bytes.
pub proof fn lemma_ref_list_lens(cells: Seq<(CellId, BlockRef)>)
    ensures
        forall|k: int|
            0 <= k < ref_list(cells).len() ==> (#[trigger] ref_list(cells)[k]).1.len() == 48,
{
    lemma_auto_spec_u64_to_from_le_bytes();
    assert forall|k: int| 0 <= k < ref_list(cells).len() implies (#[trigger] ref_list(
        cells,
    )[k]).1.len() == 48 by {
        vstd::array::array_len_matches_n(&cells[k].1.hash);
    }
}

/// Whether the cell ids of `cells` are strictly ascending.
fn refs_ascending(cells: &[(CellId, BlockRef)]) -> (r: bool)
    ensures
        r == ascending(ref_list(cells@)),
{
    let ghost l = ref_list(cells@);
    let mut i: usize = 1;
    while i < cells.len()
        invariant
            1 <= i,
            l == ref_list(cells@),
            forall|a: int, b: int|
                #![trigger l[a], l[b]]
                0 <= a < b < i && b < l.len() ==> l[a].0 < l[b].0,
        decreases cells@.len() - i,
    {
        if cells[i - 1].0.0 >= cells[i].0.0 {
            proof {
                assert(!(l[i - 1].0 < l[i as int].0));
            }
            return false;
        }
        proof {
            assert forall|a: int, b: int|
                #![trigger l[a], l[b]]
                0 <= a < b < i + 1 && b < l.len() implies l[a].0 < l[b].0 by {
                if b == i && a < i - 1 {
                    assert(l[a].0 < l[i - 1].0);
                }
            }
        }
        i += 1;
    }
    true
}

/// The encoding of an executable entry is the specification encoding of its view.
pub proof fn lemma_entry_shadow(e: EntryImage)
    requires
        e.wf(),
    ensures
        cells_of(shadow(e@)) == ref_list(e.cells@),
        cells_of(shadow(e@)).len() == e.cells@.len(),
{
    let l = ref_list(e.cells@);
    let st = store_of(l);
    lemma_ref_list_lens(e.cells@);
    lemma_cells_of_store_of(l);
    assert forall|c: SpecCellId| #[trigger] st.dom().contains(c) implies ref_bytes(
        crate::entry::parse_ref(st[c]),
    ) == st[c] by {
        let i = lemma_store_of_value(l, c);
        crate::entry::lemma_ref_bytes_parse(l[i].1);
    }
    assert(shadow(e@) =~= st);
}

/// Encodes an entry: the bytes of `entry::enc_entry` of its view.
///
/// # Errors
///
/// [`EpochError::CellsNotAscending`] when the cell ids are not strictly ascending.
pub fn encode_entry(e: &EntryImage) -> (r: Result<Vec<u8>, EpochError>)
    ensures
        match r {
            Ok(bytes) => e.wf() && bytes@ == enc_entry(e@),
            Err(err) => !e.wf() && err == EpochError::CellsNotAscending,
        },
{
    if !refs_ascending(e.cells.as_slice()) {
        return Err(EpochError::CellsNotAscending);
    }
    let ghost l = ref_list(e.cells@);
    let mut out: Vec<u8> = Vec::new();
    put_u64(&mut out, e.epoch.0);
    put_u64(&mut out, e.parent.0);
    put_u64(&mut out, e.cells.len() as u64);
    let ghost head = out@;
    proof {
        lemma_ref_list_lens(e.cells@);
        assert(l.take(0) =~= Seq::<(SpecCellId, Seq<u8>)>::empty());
        assert(records(l.take(0)) =~= Seq::<u8>::empty());
        assert(out@ =~= head + records(l.take(0)));
    }
    let mut i: usize = 0;
    while i < e.cells.len()
        invariant
            i <= e.cells@.len(),
            l == ref_list(e.cells@),
            out@ == head + records(l.take(i as int)),
            forall|k: int| 0 <= k < l.len() ==> (#[trigger] l[k]).1.len() == 48,
        decreases e.cells@.len() - i,
    {
        let ghost before = out@;
        let (id, r) = e.cells[i];
        put_u64(&mut out, id.0);
        put_u64(&mut out, r.block.0);
        put_u64(&mut out, r.len);
        out.extend_from_slice(r.hash.as_slice());
        proof {
            let t = l.take(i as int);
            assert forall|k: int| 0 <= k < t.len() implies (#[trigger] t[k]).1.len() == 48 by {
                assert(t[k] == l[k]);
            }
            lemma_records_push(t, l[i as int]);
            assert(l.take(i + 1) =~= t.push(l[i as int]));
            assert(out@ =~= before + record(l[i as int]));
        }
        i += 1;
    }
    proof {
        lemma_entry_shadow(*e);
        assert(l.take(e.cells@.len() as int) =~= l);
        assert(out@ =~= enc_entry(e@));
    }
    Ok(out)
}

/// Decodes an entry: `Some` exactly when `entry::dec_entry` accepts the bytes, and then
/// the view of the result is what it decodes to.
#[must_use]
// Most of the length is proof; the short names follow `entry::dec_entry`.
#[allow(clippy::too_many_lines, clippy::many_single_char_names)]
pub fn decode_entry(bytes: &[u8]) -> (r: Option<EntryImage>)
    ensures
        match r {
            Some(e) => dec_entry(bytes@) == Some(e@) && e.wf(),
            None => dec_entry(bytes@) is None,
        },
{
    let ghost b = bytes@;
    if bytes.len() < ENTRY_FIXED {
        return None;
    }
    let n = get_u64(bytes, 16);
    let rest = bytes.len() - ENTRY_FIXED;
    let q = rest / ENTRY_CELL;
    if q * ENTRY_CELL != rest || q as u64 != n {
        proof {
            if b.len() == 24 + 56 * get(b, 16) {
                lemma_fundamental_div_mod_converse(rest as int, 56, get(b, 16) as int, 0);
            }
        }
        return None;
    }
    let ghost rl = rec_list(b, n as nat);
    let epoch = get_u64(bytes, 0);
    let parent = get_u64(bytes, 8);
    let mut cells: Vec<(CellId, BlockRef)> = Vec::new();
    let mut i: usize = 0;
    while i < q
        invariant
            b == bytes@,
            q * 56 == rest,
            rest == b.len() - 24,
            q == n,
            rl == rec_list(b, n as nat),
            i <= q,
            cells@.len() == i,
            ref_list(cells@) == rl.take(i as int),
            ascending(rl.take(i as int)),
        decreases q - i,
    {
        let at = ENTRY_FIXED + ENTRY_CELL * i;
        assert(at + 56 <= b.len()) by (nonlinear_arith)
            requires
                at == 24 + 56 * i,
                i < q,
                q * 56 == b.len() - 24,
        ;
        let id = get_u64(bytes, at);
        let block = get_u64(bytes, at + 8);
        let len = get_u64(bytes, at + 16);
        let mut hash = [0u8;32];
        let mut k: usize = 0;
        let _len_now = bytes.len();
        while k < 32
            invariant
                at + 56 <= bytes@.len(),
                _len_now == bytes@.len(),
                k <= 32,
                forall|j: int| 0 <= j < k ==> hash@[j] == bytes@[at + 24 + j],
            decreases 32 - k,
        {
            hash[k] = bytes[at + 24 + k];
            k += 1;
        }
        let r = BlockRef { block: BlockNo(block), len, hash };
        proof {
            lemma_auto_spec_u64_to_from_le_bytes();
            assert(hash@ =~= b.subrange(at + 24, at + 56));
            assert(le(block as nat) =~= b.subrange(at + 8, at + 16));
            assert(le(len as nat) =~= b.subrange(at + 16, at + 24));
            assert(ref_bytes(r@) =~= b.subrange(at + 8, at + 56));
            assert(rl[i as int] == (id as nat, ref_bytes(r@)));
        }
        if i > 0 && cells[i - 1].0.0 >= id {
            proof {
                assert(ref_list(cells@)[i - 1] == rl[i - 1]);
                assert(!(rl[i - 1].0 < rl[i as int].0));
            }
            return None;
        }
        let ghost before = cells@;
        cells.push((CellId(id), r));
        proof {
            assert(ref_list(cells@) =~= rl.take(i + 1)) by {
                assert forall|j: int| 0 <= j < i + 1 implies #[trigger] ref_list(cells@)[j]
                    == rl.take(i + 1)[j] by {
                    if j < i {
                        assert(cells@[j] == before[j]);
                        assert(ref_list(before)[j] == rl.take(i as int)[j]);
                    }
                }
            }
            let t = rl.take(i + 1);
            assert forall|x: int, y: int| #![trigger t[x], t[y]] 0 <= x < y < t.len() implies t[x].0
                < t[y].0 by {
                if y < i {
                    assert(t[x] == rl.take(i as int)[x]);
                    assert(t[y] == rl.take(i as int)[y]);
                } else if x < i - 1 {
                    assert(t[x] == rl.take(i as int)[x]);
                    assert(t[i - 1] == rl.take(i as int)[i - 1]);
                    assert(rl.take(i as int)[x].0 < rl.take(i as int)[i - 1].0);
                }
            }
        }
        i += 1;
    }
    let e = EntryImage { epoch: Epoch(epoch), parent: Epoch(parent), cells };
    proof {
        assert(rl.take(q as int) =~= rl);
        assert(b.len() == 24 + 56 * get(b, 16)) by (nonlinear_arith)
            requires
                q * 56 == b.len() - 24,
                q == get(b, 16),
                b.len() >= 24,
        ;
    }
    Some(e)
}

// ---------------------------------------------------------------------------------------
// Roots
// ---------------------------------------------------------------------------------------
/// The parts of a decoded root: the checkpoint it came from and its entries, in the
/// checkpoint's order (ascending epoch).
pub type RootParts = (CheckpointImage, Seq<EntryImage>);

/// Whether `v` is a root of the layout `l`: its checkpoint is well formed, every cell
/// decodes to the entry beside it, stored under its own epoch; there are between 1 and
/// K entries; the checkpoint's epoch is the newest; every entry has the layout's cells
/// in order, blocks inside the arena, and a parent older than its epoch.
pub open spec fn root_wf(v: RootParts, l: LayoutView) -> bool {
    let c = v.0;
    let es = v.1;
    let cl = c.cell_list();
    &&& c.wf()
    &&& cl.len() == es.len()
    &&& 1 <= es.len() <= l.k
    &&& c.epoch.0 as nat == cl[cl.len() - 1].0
    &&& forall|i: int|
        0 <= i < es.len() ==> {
            &&& (#[trigger] es[i]).epoch.0 as nat == cl[i].0
            &&& dec_entry(cl[i].1) == Some(es[i]@)
            &&& es[i].wf()
            &&& es[i].parent.0 < es[i].epoch.0
            &&& es[i].cells@.len() == l.ids.len()
            &&& forall|j: int|
                0 <= j < l.ids.len() ==> (#[trigger] es[i].cells@[j]).0.0 as nat == l.ids[j] && (
                es[i].cells@[j].1.block.0 as nat) < l.blocks
        }
}

/// The abstract root of a decoded root.
pub open spec fn root_view(v: RootParts) -> Root {
    root_of(entry_codec(), v.0@).unwrap()
}

/// What a well-formed root is in the model: `root_of` its checkpoint is `Some`, its
/// epochs are the checkpoint's cell ids, entry `i` is the view of the `i`-th entry, and
/// the newest epoch is the checkpoint's.
pub proof fn lemma_root_view(v: RootParts, l: LayoutView)
    requires
        root_wf(v, l),
    ensures
        root_of(entry_codec(), v.0@) is Some,
        root_view(v).entries.dom() == v.0@.store.dom(),
        forall|i: int|
            0 <= i < v.1.len() ==> root_view(v).entries.dom().contains(
                (#[trigger] v.1[i]).epoch.0 as nat,
            ) && root_view(v).entries[v.1[i].epoch.0 as nat] == v.1[i]@
                && v.0@.store[v.1[i].epoch.0 as nat] == v.0.cell_list()[i].1,
        forall|ep: nat| #[trigger]
            root_view(v).entries.dom().contains(ep) ==> exists|i: int|
                0 <= i < v.1.len() && v.1[i].epoch.0 as nat == ep,
        newest(root_view(v)) == v.0.epoch.0 as nat,
        v.0@.store.dom().len() == v.1.len(),
{
    let c = v.0;
    let es = v.1;
    let cl = c.cell_list();
    let st = c@.store;
    assert(st == store_of(cl));
    lemma_cells_of_store_of(cl);
    lemma_cells_of_store(st);
    lemma_store_of_dom(cl);
    assert forall|i: int| 0 <= i < cl.len() implies st.dom().contains(#[trigger] cl[i].0)
        && st[cl[i].0] == cl[i].1 by {
        assert(has_id(cl, cl[i].0));
        crate::alloc::lemma_cells_of_index(st, i);
    }
    assert forall|ep: nat| #[trigger] st.dom().contains(ep) implies exists|i: int|
        0 <= i < es.len() && es[i].epoch.0 as nat == ep by {
        assert(has_id(cl, ep));
        let i = choose|i: int| 0 <= i < cl.len() && (#[trigger] cl[i]).0 == ep;
        assert(es[i].epoch.0 as nat == ep);
    }
    // The checkpoint's epoch is its largest cell id.
    let last = cl.len() - 1;
    assert(is_max(st.dom(), cl[last].0)) by {
        assert forall|x: nat| st.dom().contains(x) implies x <= cl[last].0 by {
            let i = choose|i: int| 0 <= i < es.len() && es[i].epoch.0 as nat == x;
            if i < last {
                assert(cl[i].0 < cl[last].0);
            }
        }
    }
    lemma_max_is(st.dom(), cl[last].0);
    assert(crate::root::decodes(entry_codec(), c@)) by {
        assert(st.dom().len() > 0) by {
            assert(st.dom().contains(cl[last].0));
        }
        assert forall|ep: nat| #[trigger] st.dom().contains(ep) implies (entry_codec().dec)(
            st[ep],
        ) is Some && (entry_codec().dec)(st[ep]).unwrap().epoch == ep by {
            let i = choose|i: int| 0 <= i < es.len() && es[i].epoch.0 as nat == ep;
            assert(cl[i].0 == ep);
        }
    }
    crate::root::lemma_root_of_shape(entry_codec(), c@);
}

/// A root decoded from a checkpoint: the checkpoint itself and its entries, checked
/// against a layout. Built only by [`RootImage::decode`] and by this crate's
/// operations.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RootImage {
    checkpoint: CheckpointImage,
    entries: Vec<EntryImage>,
}

impl View for RootImage {
    type V = RootParts;

    closed spec fn view(&self) -> RootParts {
        (self.checkpoint, self.entries@)
    }
}

/// Whether the cells of a checkpoint image are strictly ascending.
fn checkpoint_ascending(cells: &[(CellId, Vec<u8>)]) -> (r: bool)
    ensures
        r == ascending(cells_view(cells@)),
{
    let ghost l = cells_view(cells@);
    let mut i: usize = 1;
    while i < cells.len()
        invariant
            1 <= i,
            l == cells_view(cells@),
            forall|a: int, b: int|
                #![trigger l[a], l[b]]
                0 <= a < b < i && b < l.len() ==> l[a].0 < l[b].0,
        decreases cells@.len() - i,
    {
        if cells[i - 1].0.0 >= cells[i].0.0 {
            proof {
                assert(!(l[i - 1].0 < l[i as int].0));
            }
            return false;
        }
        proof {
            assert forall|a: int, b: int|
                #![trigger l[a], l[b]]
                0 <= a < b < i + 1 && b < l.len() implies l[a].0 < l[b].0 by {
                if b == i && a < i - 1 {
                    assert(l[a].0 < l[i - 1].0);
                }
            }
        }
        i += 1;
    }
    true
}

/// Whether an entry has the layout's cells in order and blocks inside the arena.
fn entry_fits(e: &EntryImage, layout: &Layout) -> (r: bool)
    ensures
        r == (e.cells@.len() == layout@.ids.len() && forall|j: int|
            0 <= j < layout@.ids.len() ==> (#[trigger] e.cells@[j]).0.0 as nat == layout@.ids[j]
                && (e.cells@[j].1.block.0 as nat) < layout@.blocks),
{
    let ids = layout.cells();
    let blocks = layout.blocks();
    if e.cells.len() != ids.len() {
        return false;
    }
    let mut j: usize = 0;
    while j < ids.len()
        invariant
            e.cells@.len() == ids@.len(),
            ids@.len() == layout@.ids.len(),
            forall|x: int| 0 <= x < ids@.len() ==> #[trigger] ids@[x].0 as nat == layout@.ids[x],
            blocks as nat == layout@.blocks,
            j <= ids@.len(),
            forall|x: int|
                0 <= x < j ==> (#[trigger] e.cells@[x]).0.0 as nat == layout@.ids[x] && (
                e.cells@[x].1.block.0 as nat) < layout@.blocks,
        decreases ids@.len() - j,
    {
        if e.cells[j].0.0 != ids[j].0 || e.cells[j].1.block.0 >= blocks {
            return false;
        }
        j += 1;
    }
    true
}

impl RootImage {
    /// Decodes the checkpoint `tardis-slot` recovered into a root of `layout`.
    ///
    /// # Errors
    ///
    /// [`EpochError::ForeignRoot`] unless the checkpoint is a root of the layout's shape:
    /// strictly ascending cells, between 1 and K of them, each the encoding of an entry
    /// stored under its own epoch, the checkpoint's epoch the newest, and every entry
    /// with the layout's cells in order, blocks inside the arena and a parent older
    /// than its epoch.
    pub fn decode(layout: &Layout, checkpoint: CheckpointImage) -> (r: Result<Self, EpochError>)
        ensures
            match r {
                Ok(root) => root@.0 == checkpoint && root_wf(root@, layout@),
                Err(e) => e == EpochError::ForeignRoot,
            },
    {
        let n = checkpoint.cells.len();
        if n == 0 || n as u64 > layout.retention().get() || !checkpoint_ascending(
            checkpoint.cells.as_slice(),
        ) {
            return Err(EpochError::ForeignRoot);
        }
        if checkpoint.epoch.0 != checkpoint.cells[n - 1].0.0 {
            return Err(EpochError::ForeignRoot);
        }
        let ghost cl = checkpoint.cell_list();
        let mut entries: Vec<EntryImage> = Vec::new();
        let mut i: usize = 0;
        while i < n
            invariant
                n == checkpoint.cells@.len(),
                cl == checkpoint.cell_list(),
                i <= n,
                entries@.len() == i,
                forall|x: int|
                    0 <= x < i ==> {
                        &&& (#[trigger] entries@[x]).epoch.0 as nat == cl[x].0
                        &&& dec_entry(cl[x].1) == Some(entries@[x]@)
                        &&& entries@[x].wf()
                        &&& entries@[x].parent.0 < entries@[x].epoch.0
                        &&& entries@[x].cells@.len() == layout@.ids.len()
                        &&& forall|j: int|
                            0 <= j < layout@.ids.len() ==> (
                            #[trigger] entries@[x].cells@[j]).0.0 as nat == layout@.ids[j] && (
                            entries@[x].cells@[j].1.block.0 as nat) < layout@.blocks
                    },
            decreases n - i,
        {
            let Some(e) = decode_entry(checkpoint.cells[i].1.as_slice()) else {
                return Err(EpochError::ForeignRoot);
            };
            if e.epoch.0 != checkpoint.cells[i].0.0 || e.parent.0 >= e.epoch.0 || !entry_fits(
                &e,
                layout,
            ) {
                return Err(EpochError::ForeignRoot);
            }
            entries.push(e);
            i += 1;
        }
        let root = Self { checkpoint, entries };
        proof {
            assert(root@.0.wf()) by {
                assert(cl =~= cells_view(root@.0.cells@));
            }
        }
        Ok(root)
    }

    /// The checkpoint the root was decoded from or is committed as.
    #[must_use]
    pub const fn checkpoint(&self) -> (c: &CheckpointImage)
        ensures
            *c == self@.0,
    {
        &self.checkpoint
    }

    /// The retained epochs, oldest first.
    #[must_use]
    pub const fn entries(&self) -> (e: &[EntryImage])
        ensures
            e@ == self@.1,
    {
        self.entries.as_slice()
    }

    /// The newest retained epoch.
    #[must_use]
    pub const fn newest(&self) -> (e: Epoch)
        ensures
            e == self@.0.epoch,
    {
        self.checkpoint.epoch
    }

    /// The entry of `epoch`, if the root retains it.
    #[must_use]
    // A closure would need its own spec; the match states it directly.
    #[allow(clippy::option_if_let_else)]
    pub fn entry(&self, epoch: Epoch) -> (r: Option<&EntryImage>)
        ensures
            match r {
                Some(e) => exists|i: int|
                    0 <= i < self@.1.len() && self@.1[i] == *e && e.epoch == epoch,
                None => forall|i: int|
                    0 <= i < self@.1.len() ==> (#[trigger] self@.1[i]).epoch != epoch,
            },
    {
        match self.position(epoch) {
            Some(i) => Some(&self.entries[i]),
            None => None,
        }
    }

    /// The position of the entry of `epoch`, if the root retains it.
    #[must_use]
    pub(crate) fn position(&self, epoch: Epoch) -> (r: Option<usize>)
        ensures
            match r {
                Some(i) => i < self@.1.len() && self@.1[i as int].epoch == epoch,
                None => forall|i: int|
                    0 <= i < self@.1.len() ==> (#[trigger] self@.1[i]).epoch != epoch,
            },
    {
        let mut i: usize = 0;
        while i < self.entries.len()
            invariant
                i <= self.entries@.len(),
                forall|x: int| 0 <= x < i ==> (#[trigger] self.entries@[x]).epoch != epoch,
            decreases self.entries@.len() - i,
        {
            if self.entries[i].epoch.0 == epoch.0 {
                return Some(i);
            }
            i += 1;
        }
        None
    }
}

// ---------------------------------------------------------------------------------------
// Stores
// ---------------------------------------------------------------------------------------
/// The parts of a snapshot: its epoch and its cells.
pub type SnapshotParts = (Epoch, Seq<(CellId, Vec<u8>)>);

/// The store of a snapshot.
pub open spec fn snapshot_store(v: SnapshotParts) -> Store {
    store_of(cells_view(v.1))
}

/// The store of one epoch, read back and checked, or the store just committed: what a
/// commit compares the next store with, byte by byte, to find the cells that changed.
///
/// Built only by this crate: by recovery, by [`Snapshot::blank`] for a device with no
/// checkpoint, and by a successful commit, which replaces the snapshot it was given
/// with the store it committed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snapshot {
    epoch: Epoch,
    cells: Vec<(CellId, Vec<u8>)>,
}

impl View for Snapshot {
    type V = SnapshotParts;

    closed spec fn view(&self) -> SnapshotParts {
        (self.epoch, self.cells@)
    }
}

impl Snapshot {
    /// The snapshot of a device with no checkpoint: epoch 0 and no cells. The first
    /// commit writes every cell.
    #[must_use]
    pub const fn blank() -> (r: Self)
        ensures
            r@.0 == Epoch(0),
            r@.1.len() == 0,
    {
        Self { epoch: Epoch(0), cells: Vec::new() }
    }

    /// The epoch this is the store of.
    #[must_use]
    pub const fn epoch(&self) -> (e: Epoch)
        ensures
            e == self@.0,
    {
        self.epoch
    }

    /// The cells, in the layout's order.
    #[must_use]
    pub const fn cells(&self) -> (c: &[(CellId, Vec<u8>)])
        ensures
            c@ == self@.1,
    {
        self.cells.as_slice()
    }

    /// The cells, by value.
    #[must_use]
    pub fn into_cells(self) -> (c: Vec<(CellId, Vec<u8>)>)
        ensures
            c@ == self@.1,
    {
        self.cells
    }

    /// Builds a snapshot from parts already known to be one.
    pub(crate) const fn from_parts(epoch: Epoch, cells: Vec<(CellId, Vec<u8>)>) -> (r: Self)
        ensures
            r@ == (epoch, cells@),
    {
        Self { epoch, cells }
    }
}

} // verus!

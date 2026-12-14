//! Recovery: the root `tardis-slot` recovers, decoded, and the store of a retained
//! epoch, read from the arena and checked against the hashes in its entry.
//!
//! Every function here only reads, and each is verified against the model: the root is
//! `rec_root` of the disk the device reads back, and a store is `read` of the arena the
//! device reads back (lemma 9, recovery half). A hash that fails is damage outside the
//! crash model; the proofs never infer a value from a hash that matched.
use heap::vec::Vec;
use vstd::prelude::*;

#[cfg(verus_only)]
use crate::arena::{arena_of, block_bytes, dev_fits};
use crate::arena::{check_geometry, read_block};
#[cfg(verus_only)]
use crate::entry::{entry_codec, lemma_list_at, lemma_list_has, lemma_parse_ref_bytes, parse_ref};
use crate::error::{Damage, EpochError};
#[cfg(verus_only)]
use crate::image::{lemma_root_view, ref_list, root_view, root_wf, snapshot_store};
use crate::image::{EntryImage, RootImage, Snapshot};
use crate::layout::Layout;
#[cfg(verus_only)]
use crate::root::{read, rec_root, ref_ok, Entry};
#[cfg(verus_only)]
use tardis_slot::algebra::{Store, Value};
#[cfg(verus_only)]
use tardis_slot::axioms::hash;
use tardis_slot::axioms::hash_exec;
#[cfg(verus_only)]
use tardis_slot::codec::{ascending, decode, store_of};
#[cfg(verus_only)]
use tardis_slot::image::cells_view;
#[cfg(verus_only)]
use tardis_slot::model::recover;
use tardis_slot::{recover_exec, BlockDevice, CellId, Epoch};

verus! {

/// What recovery found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Recovery {
    /// Neither slot holds a valid checkpoint. The caller tells blank from damaged by
    /// reading the device, as in Milestone 0.
    NoCheckpoint,
    /// The epoch to resume, read back whole.
    Resumed {
        /// The root recovered.
        root: RootImage,
        /// The store of the epoch resumed.
        snapshot: Snapshot,
        /// Newer epochs skipped because a block of theirs failed its check, newest
        /// first. Empty when the boot named its epoch.
        skipped: Vec<Damage>,
    },
    /// The boot named an epoch the root does not retain. Nothing is resumed.
    NotRetained {
        /// The root recovered.
        root: RootImage,
        /// The epoch the boot named.
        wanted: Epoch,
    },
    /// No epoch can be resumed: the named epoch, or every retained epoch when none was
    /// named, has a block that fails its check.
    Damaged {
        /// The root recovered.
        root: RootImage,
        /// The damage found, newest epoch first.
        damage: Vec<Damage>,
    },
}

/// Whether two hashes are equal.
const fn hash_eq(a: &[u8; 32], b: &[u8; 32]) -> (r: bool)
    ensures
        r == (a@ == b@),
{
    let mut i: usize = 0;
    while i < 32
        invariant
            i <= 32,
            forall|k: int| 0 <= k < i ==> a@[k] == b@[k],
        decreases 32 - i,
    {
        if a[i] != b[i] {
            return false;
        }
        i += 1;
    }
    assert(a@ =~= b@);
    true
}

/// Cell `j` of an executable entry is in its view, with its reference.
pub proof fn lemma_entry_at(e: EntryImage, j: int)
    requires
        e.wf(),
        0 <= j < e.cells@.len(),
    ensures
        e@.cells.dom().contains(e.cells@[j].0.0 as nat),
        e@.cells[e.cells@[j].0.0 as nat] == e.cells@[j].1@,
{
    lemma_list_at(ref_list(e.cells@), j);
    vstd::array::array_len_matches_n(&e.cells@[j].1.hash);
    lemma_parse_ref_bytes(e.cells@[j].1@);
}

/// Every cell of the view of an executable entry is one of its cells.
pub proof fn lemma_entry_has(e: EntryImage, c: nat) -> (j: int)
    requires
        e.wf(),
        e@.cells.dom().contains(c),
    ensures
        0 <= j < e.cells@.len(),
        e.cells@[j].0.0 as nat == c,
        e@.cells[c] == e.cells@[j].1@,
{
    let j = lemma_list_has(ref_list(e.cells@), c);
    lemma_entry_at(e, j);
    j
}

/// An entry whose blocks all pass their checks reads as the store holding their values.
pub proof fn lemma_read_is(a: Seq<Value>, e: Entry, st: Store)
    requires
        forall|c: nat| #[trigger] e.cells.dom().contains(c) ==> ref_ok(a, e.cells[c]),
        forall|c: nat|
            e.cells.dom().contains(c) ==> #[trigger] st.dom().contains(c) && st[c]
                == a[e.cells[c].block as int],
        forall|c: nat| #[trigger] st.dom().contains(c) ==> e.cells.dom().contains(c),
    ensures
        read(a, e) == Some(st),
{
    assert(Map::new(e.cells.dom(), |c: nat| a[e.cells[c].block as int]) =~= st);
}

/// Reads the root: what `tardis-slot` recovers from what the device reads back,
/// decoded. Only reads.
///
/// # Errors
///
/// [`EpochError::GeometryMismatch`] for a device that is not the layout's,
/// [`EpochError::Slot`] when `tardis-slot`'s recovery fails, and
/// [`EpochError::ForeignRoot`] when the slots hold a valid checkpoint that is not a
/// root of the layout.
pub fn read_root<D: BlockDevice>(dev: &mut D, layout: &Layout) -> (r: Result<
    Option<RootImage>,
    EpochError,
>)
    requires
        old(dev).view().wf(),
        layout@.wf(),
    ensures
        final(dev).view() == old(dev).view(),
        r is Ok ==> dev_fits(old(dev).view(), layout@),
        r matches Ok(None) ==> recover(
            decode(old(dev).view().current, layout@.slot_sectors),
        ) is None,
        r matches Ok(Some(root)) ==> {
            &&& root_wf(root@, layout@)
            &&& recover(decode(old(dev).view().current, layout@.slot_sectors)) == Some(root@.0@)
            &&& rec_root(entry_codec(), decode(old(dev).view().current, layout@.slot_sectors))
                == Some(root_view(root@))
        },
        r matches Err(e) ==> e is Slot || e == EpochError::ForeignRoot || e
            == EpochError::GeometryMismatch,
        r matches Err(EpochError::Slot(e)) ==> e is Device,
{
    check_geometry(dev, layout)?;
    match recover_exec(dev) {
        Err(e) => Err(EpochError::Slot(e)),
        Ok(None) => Ok(None),
        Ok(Some((_, checkpoint))) => match RootImage::decode(layout, checkpoint) {
            Ok(root) => {
                proof {
                    lemma_root_view(root@, layout@);
                }
                Ok(Some(root))
            },
            Err(e) => Err(e),
        },
    }
}

/// Reads the store of `epoch`: the value of every cell, from the block its entry names,
/// checked against the length and hash the entry gives. Only reads.
///
/// # Errors
///
/// [`EpochError::NotRetained`] when the root does not retain `epoch`,
/// [`EpochError::Damaged`] for the first cell whose block fails its check,
/// [`EpochError::Device`] when a read fails, and [`EpochError::GeometryMismatch`] for a
/// device that is not the layout's.
// Most of the length is proof.
#[allow(clippy::too_many_lines)]
pub fn read_epoch<D: BlockDevice>(
    dev: &mut D,
    layout: &Layout,
    root: &RootImage,
    epoch: Epoch,
) -> (r: Result<Snapshot, EpochError>)
    requires
        old(dev).view().wf(),
        layout@.wf(),
        root_wf(root@, layout@),
    ensures
        final(dev).view() == old(dev).view(),
        ({
            let a = arena_of(old(dev).view().current, layout@);
            let rv = root_view(root@);
            &&& r matches Ok(s) ==> {
                &&& s@.0 == epoch
                &&& rv.entries.dom().contains(epoch.0 as nat)
                &&& read(a, rv.entries[epoch.0 as nat]) == Some(snapshot_store(s@))
                &&& ascending(cells_view(s@.1))
                &&& s@.1.len() == layout@.ids.len()
                &&& forall|j: int|
                    0 <= j < s@.1.len() ==> (#[trigger] s@.1[j]).0.0 as nat == layout@.ids[j]
            }
            &&& r matches Err(EpochError::NotRetained(e)) ==> e == epoch
                && !rv.entries.dom().contains(epoch.0 as nat)
            &&& r matches Err(EpochError::Damaged(d)) ==> {
                &&& d.epoch == epoch
                &&& rv.entries.dom().contains(epoch.0 as nat)
                &&& read(a, rv.entries[epoch.0 as nat]) is None
            }
            &&& r matches Err(e) ==> e is NotRetained || e is Damaged || e is Device || e
                == EpochError::GeometryMismatch
        }),
{
    let ghost l = layout@;
    let ghost cur = dev.view().current;
    let ghost a = arena_of(cur, l);
    let ghost rv = root_view(root@);
    proof {
        lemma_root_view(root@, l);
    }
    check_geometry(dev, layout)?;
    let Some(pos) = root.position(epoch) else {
        proof {
            if rv.entries.dom().contains(epoch.0 as nat) {
                let i = choose|i: int|
                    0 <= i < root@.1.len() && root@.1[i].epoch.0 as nat == epoch.0 as nat;
                assert(root@.1[i].epoch == epoch);
            }
        }
        return Err(EpochError::NotRetained(epoch));
    };
    let entries = root.entries();
    let e: &EntryImage = &entries[pos];
    let ghost ev = e@;
    proof {
        assert(rv.entries[epoch.0 as nat] == ev);
    }
    let mut cells: Vec<(CellId, Vec<u8>)> = Vec::new();
    let mut j: usize = 0;
    while j < e.cells.len()
        invariant
            dev.view() == old(dev).view(),
            dev_fits(dev.view(), l),
            cur == dev.view().current,
            a == arena_of(cur, l),
            l == layout@,
            ev == e@,
            rv == root_view(root@),
            rv.entries.dom().contains(epoch.0 as nat),
            rv.entries[epoch.0 as nat] == ev,
            e.wf(),
            e.cells@.len() == l.ids.len(),
            forall|x: int|
                0 <= x < l.ids.len() ==> (#[trigger] e.cells@[x]).0.0 as nat == l.ids[x] && (
                e.cells@[x].1.block.0 as nat) < l.blocks,
            j <= e.cells@.len(),
            cells@.len() == j,
            forall|x: int|
                0 <= x < j ==> {
                    &&& (#[trigger] cells@[x]).0 == e.cells@[x].0
                    &&& cells@[x].1@ == block_bytes(cur, l, e.cells@[x].1.block.0 as nat)
                    &&& ref_ok(a, e.cells@[x].1@)
                },
        decreases e.cells@.len() - j,
    {
        let (id, r) = e.cells[j];
        let ghost rr = r@;
        proof {
            lemma_entry_at(*e, j as int);
        }
        let value = match read_block(dev, layout, r.block.0) {
            Ok(v) => v,
            Err(err) => {
                return Err(err);
            },
        };
        proof {
            assert(a[rr.block as int] == value@);
        }
        if value.len() as u64 != r.len {
            proof {
                assert(!ref_ok(a, rr));
                assert(ev.cells.dom().contains(id.0 as nat));
                assert(ev.cells[id.0 as nat] == rr);
                assert(!ref_ok(a, ev.cells[id.0 as nat]));
            }
            return Err(EpochError::Damaged(Damage { epoch, cell: id, block: r.block }));
        }
        let found = hash_exec(value.as_slice());
        if !hash_eq(&found, &r.hash) {
            proof {
                assert(!ref_ok(a, rr));
                assert(ev.cells.dom().contains(id.0 as nat));
                assert(ev.cells[id.0 as nat] == rr);
                assert(!ref_ok(a, ev.cells[id.0 as nat]));
            }
            return Err(EpochError::Damaged(Damage { epoch, cell: id, block: r.block }));
        }
        proof {
            assert(ref_ok(a, rr));
        }
        cells.push((id, value));
        j += 1;
    }
    let ghost cv = cells_view(cells@);
    proof {
        assert(ascending(cv)) by {
            assert forall|x: int, y: int|
                #![trigger cv[x], cv[y]]
                0 <= x < y < cv.len() implies cv[x].0 < cv[y].0 by {
                assert(cells@[x].0 == e.cells@[x].0);
                assert(cells@[y].0 == e.cells@[y].0);
            }
        }
        assert forall|c: nat| #[trigger] ev.cells.dom().contains(c) implies ref_ok(
            a,
            ev.cells[c],
        ) by {
            let x = lemma_entry_has(*e, c);
            assert(cells@[x].0 == e.cells@[x].0);
        }
        let st = store_of(cv);
        assert forall|c: nat| ev.cells.dom().contains(c) implies #[trigger] st.dom().contains(c)
            && st[c] == a[ev.cells[c].block as int] by {
            let x = lemma_entry_has(*e, c);
            assert(cells@[x].0 == e.cells@[x].0);
            lemma_list_at(cv, x);
        }
        assert forall|c: nat| #[trigger] st.dom().contains(c) implies ev.cells.dom().contains(
            c,
        ) by {
            let x = lemma_list_has(cv, c);
            assert(cells@[x].0 == e.cells@[x].0);
            lemma_entry_at(*e, x);
        }
        lemma_read_is(a, ev, st);
    }
    Ok(Snapshot::from_parts(epoch, cells))
}

/// Recovers the epoch to resume: the one the boot named, or else the newest epoch that
/// reads back whole. Only reads.
///
/// - No valid checkpoint: [`Recovery::NoCheckpoint`].
/// - A named epoch the root does not retain: [`Recovery::NotRetained`].
/// - A named epoch with a damaged block gets no substitute: [`Recovery::Damaged`] with
///   that one damage.
/// - With no epoch named, the newest epoch whose blocks all pass their checks is
///   resumed, and every newer epoch skipped is reported in `skipped`. When none passes:
///   [`Recovery::Damaged`] with the damage of every epoch.
///
/// # Errors
///
/// As [`read_root`] and [`read_epoch`], except that damage and a named epoch that is
/// not retained are results, not errors.
pub fn recover_epoch<D: BlockDevice>(dev: &mut D, layout: &Layout, wanted: Option<Epoch>) -> (r:
    Result<Recovery, EpochError>)
    requires
        old(dev).view().wf(),
        layout@.wf(),
    ensures
        final(dev).view() == old(dev).view(),
        ({
            let d = decode(old(dev).view().current, layout@.slot_sectors);
            let a = arena_of(old(dev).view().current, layout@);
            &&& r matches Ok(Recovery::NoCheckpoint) ==> recover(d) is None
            &&& r matches Ok(Recovery::Resumed { root, snapshot, .. }) ==> {
                let rv = root_view(root@);
                &&& root_wf(root@, layout@)
                &&& rec_root(entry_codec(), d) == Some(rv)
                &&& rv.entries.dom().contains(snapshot@.0.0 as nat)
                &&& read(a, rv.entries[snapshot@.0.0 as nat]) == Some(snapshot_store(snapshot@))
                &&& wanted matches Some(w) ==> snapshot@.0 == w
                &&& wanted is None ==> forall|ep: nat| #[trigger]
                    rv.entries.dom().contains(ep) && ep > snapshot@.0.0 ==> read(
                        a,
                        rv.entries[ep],
                    ) is None
            }
            &&& r matches Ok(Recovery::NotRetained { root, wanted: w }) ==> {
                &&& root_wf(root@, layout@)
                &&& rec_root(entry_codec(), d) == Some(root_view(root@))
                &&& wanted == Some(w)
                &&& !root_view(root@).entries.dom().contains(w.0 as nat)
            }
            &&& r matches Ok(Recovery::Damaged { root, .. }) ==> {
                let rv = root_view(root@);
                &&& root_wf(root@, layout@)
                &&& rec_root(entry_codec(), d) == Some(rv)
                &&& wanted matches Some(w) ==> rv.entries.dom().contains(w.0 as nat) && read(
                    a,
                    rv.entries[w.0 as nat],
                ) is None
                &&& wanted is None ==> forall|ep: nat| #[trigger]
                    rv.entries.dom().contains(ep) ==> read(a, rv.entries[ep]) is None
            }
        }),
{
    let ghost l = layout@;
    let ghost a = arena_of(dev.view().current, l);
    let root = match read_root(dev, layout) {
        Ok(Some(root)) => root,
        Ok(None) => {
            return Ok(Recovery::NoCheckpoint);
        },
        Err(e) => {
            return Err(e);
        },
    };
    let ghost rv = root_view(root@);
    proof {
        lemma_root_view(root@, l);
    }
    if let Some(w) = wanted {
        return match read_epoch(dev, layout, &root, w) {
            Ok(snapshot) => Ok(Recovery::Resumed { root, snapshot, skipped: Vec::new() }),
            Err(EpochError::NotRetained(_)) => Ok(Recovery::NotRetained { root, wanted: w }),
            Err(EpochError::Damaged(d)) => { Ok(Recovery::Damaged { root, damage: heap::vec![d] })
            },
            Err(e) => Err(e),
        };
    }
    let n = root.entries().len();
    let mut skipped: Vec<Damage> = Vec::new();
    let mut i = n;
    while i > 0
        invariant
            dev.view() == old(dev).view(),
            dev.view().wf(),
            a == arena_of(dev.view().current, l),
            l == layout@,
            l.wf(),
            root_wf(root@, l),
            rv == root_view(root@),
            rec_root(entry_codec(), decode(old(dev).view().current, l.slot_sectors)) == Some(rv),
            n == root@.1.len(),
            wanted is None,
            i <= n,
            forall|x: int|
                i <= x < n ==> rv.entries.dom().contains((#[trigger] root@.1[x]).epoch.0 as nat)
                    && read(a, rv.entries[root@.1[x].epoch.0 as nat]) is None,
        decreases i,
    {
        i -= 1;
        let ep = root.entries()[i].epoch;
        match read_epoch(dev, layout, &root, ep) {
            Ok(snapshot) => {
                proof {
                    lemma_root_view(root@, l);
                    assert forall|e2: nat| #[trigger]
                        rv.entries.dom().contains(e2) && e2 > snapshot@.0.0 implies read(
                        a,
                        rv.entries[e2],
                    ) is None by {
                        let x = choose|x: int|
                            0 <= x < root@.1.len() && root@.1[x].epoch.0 as nat == e2;
                        let cl = root@.0.cell_list();
                        assert(root@.1[x].epoch.0 as nat == cl[x].0);
                        assert(root@.1[i as int].epoch.0 as nat == cl[i as int].0);
                        if x < i {
                            assert(cl[x].0 < cl[i as int].0);
                        }
                    }
                }
                return Ok(Recovery::Resumed { root, snapshot, skipped });
            },
            Err(EpochError::Damaged(d)) => {
                skipped.push(d);
            },
            Err(e) => {
                return Err(e);
            },
        }
    }
    proof {
        lemma_root_view(root@, l);
        assert forall|ep: nat| #[trigger] rv.entries.dom().contains(ep) implies read(
            a,
            rv.entries[ep],
        ) is None by {
            let x = choose|x: int| 0 <= x < root@.1.len() && root@.1[x].epoch.0 as nat == ep;
        }
    }
    Ok(Recovery::Damaged { root, damage: skipped })
}

} // verus!

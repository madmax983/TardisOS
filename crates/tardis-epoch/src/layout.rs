//! The geometry of an image: block size, the cells of the store, K, and the build-time
//! check that K retained stores and one delta in flight always fit (design, "Space").
//!
//! # Device layout
//!
//! Slot A, slot B, then the arena. Block `b` of the arena is the [`BLOCK_SECTORS`]
//! sectors from LBA `2 * slot_sectors + BLOCK_SECTORS * b`. A block holds one cell value
//! and nothing else. Every cell value is exactly one block, [`BLOCK_BYTES`] bytes: the
//! cells of a store are pages (ADR 0002, decision 4, and ADR 0002's note on lemma 9).
//! Sectors of the arena past the last whole block are never read or written.
use heap::vec::Vec;
use vstd::prelude::*;

#[cfg(verus_only)]
use crate::entry::entry_codec;
use crate::error::EpochError;
#[cfg(verus_only)]
use crate::plan::Config;
use crate::types::Retention;
use tardis_slot::{CellId, Geometry};

verus! {

/// Sectors in one arena block.
pub const BLOCK_SECTORS: u64 = 8;

/// Bytes in one arena block, and in every cell value.
pub const BLOCK_BYTES: usize = 4096;

/// Bytes of the fixed fields of an encoded entry: epoch, parent, cell count.
pub const ENTRY_FIXED: usize = 24;

/// Bytes of one cell of an encoded entry: id, block, length, hash.
pub const ENTRY_CELL: usize = 56;

/// Bytes `tardis-slot` adds to every cell of a checkpoint: its id and its length.
pub const SLOT_CELL_OVERHEAD: u64 = 16;

/// The largest number of sectors a device may have, so that every byte offset fits a
/// `u64` (the bound of `tardis-slot`'s `DevState::wf`).
pub const MAX_SECTORS: u64 = u64::MAX / 512;

/// Bytes the encoding of a root of `k` entries of `cells` cells takes in a slot: the
/// header sector, then for each entry `tardis-slot`'s id and length, the entry's fixed
/// fields and its cells.
pub open spec fn root_slot_bytes(k: nat, cells: nat) -> nat {
    512 + k * (SLOT_CELL_OVERHEAD as nat + ENTRY_FIXED as nat + ENTRY_CELL as nat * cells)
}

/// A layout as the specifications see it.
pub struct LayoutView {
    /// Sectors in one slot.
    pub slot_sectors: nat,
    /// Blocks in the arena.
    pub blocks: nat,
    /// K, the number of epochs a root retains.
    pub k: nat,
    /// The cell ids of every store, ascending.
    pub ids: Seq<nat>,
}

impl LayoutView {
    /// The geometry check: at least one epoch retained and one cell, strictly ascending
    /// cell ids, an arena of at least `(K + 1) * S` blocks for `S` cells, slots that hold
    /// a root of K entries of `S` cells, and a device whose byte offsets fit a `u64`.
    pub open spec fn wf(self) -> bool {
        &&& self.k >= 1
        &&& self.ids.len() >= 1
        &&& forall|i: int, j: int|
            #![trigger self.ids[i], self.ids[j]]
            0 <= i < j < self.ids.len() ==> self.ids[i] < self.ids[j]
        &&& forall|i: int| 0 <= i < self.ids.len() ==> #[trigger] self.ids[i] <= u64::MAX
        &&& self.blocks >= (self.k + 1) * self.ids.len()
        &&& self.slot_sectors >= 1
        &&& self.slot_sectors * 512 >= root_slot_bytes(self.k, self.ids.len())
        &&& 2 * self.slot_sectors + BLOCK_SECTORS as nat * self.blocks <= MAX_SECTORS as nat
    }

    /// The parameters of the abstract model for this layout.
    pub open spec fn config(self) -> Config {
        Config { k: self.k, cells: self.ids.to_set(), blocks: self.blocks, codec: entry_codec() }
    }

    /// The first LBA of block `b`.
    pub open spec fn block_lba(self, b: nat) -> nat {
        2 * self.slot_sectors + BLOCK_SECTORS as nat * b
    }
}

/// The fixed geometry of an image: slot size, arena blocks, K, and the cell ids of the
/// store. Built only by [`Layout::new`], which checks it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Layout {
    slot_sectors: u64,
    blocks: u64,
    k: Retention,
    cells: Vec<CellId>,
}

impl View for Layout {
    type V = LayoutView;

    closed spec fn view(&self) -> LayoutView {
        LayoutView {
            slot_sectors: self.slot_sectors as nat,
            blocks: self.blocks as nat,
            k: self.k@,
            ids: Seq::new(self.cells@.len(), |i: int| self.cells@[i].0 as nat),
        }
    }
}

/// `a * b` when it fits a `u64`.
const fn mul(a: u64, b: u64) -> (r: Option<u64>)
    ensures
        r matches Some(x) ==> x as nat == a as nat * b as nat,
        r is None ==> a as nat * b as nat > u64::MAX,
{
    a.checked_mul(b)
}

impl Layout {
    /// Arena sectors the smallest accepted arena has for `k` epochs of `cells` cells:
    /// `(k + 1) * cells` blocks. `None` when that does not fit a `u64`.
    #[must_use]
    pub fn required_arena_sectors(k: u64, cells: u64) -> (r: Option<u64>)
        ensures
            r matches Some(n) ==> n as nat == (k as nat + 1) * cells as nat * BLOCK_SECTORS as nat,
    {
        let k1 = k.checked_add(1)?;
        let blocks = mul(k1, cells)?;
        mul(blocks, BLOCK_SECTORS)
    }

    /// Slot sectors a root of `k` entries of `cells` cells needs: the header sector and
    /// the payload, each entry `16 + 24 + 56 * cells` bytes. `None` when that does not
    /// fit a `u64`. The fewest sectors that hold those bytes.
    #[must_use]
    pub fn required_slot_sectors(k: u64, cells: u64) -> (r: Option<u64>)
        ensures
            r matches Some(n) ==> {
                &&& n >= 1
                &&& n as nat * 512 >= root_slot_bytes(k as nat, cells as nat)
                &&& (n as nat - 1) * 512 < root_slot_bytes(k as nat, cells as nat)
            },
    {
        let per_cell = mul(cells, ENTRY_CELL as u64)?;
        let per_entry = per_cell.checked_add(ENTRY_FIXED as u64 + SLOT_CELL_OVERHEAD)?;
        let payload = mul(k, per_entry)?;
        let bytes = payload.checked_add(512 + 511)?;
        let n = bytes / 512;
        proof {
            vstd::arithmetic::div_mod::lemma_fundamental_div_mod(bytes as int, 512);
            assert(root_slot_bytes(k as nat, cells as nat) == payload as nat + 512);
        }
        Some(n)
    }

    /// Checks a geometry against K and the cells of the store.
    ///
    /// The arena is the whole run of blocks after slot B, `arena_sectors / 8` of them.
    ///
    /// # Errors
    ///
    /// [`EpochError::NoCells`] for an empty cell list, [`EpochError::CellsNotAscending`]
    /// when the ids are not strictly ascending, [`EpochError::ArenaTooSmall`] when the
    /// arena has fewer than `(K + 1) * S` blocks, [`EpochError::SlotTooSmall`] when a
    /// root of K entries of `S` cells does not fit a slot, and
    /// [`EpochError::GeometryTooLarge`] when the device has more sectors than a `u64`
    /// byte offset can address.
    // A closure would need its own spec; the match states it directly.
    #[allow(clippy::option_if_let_else)]
    pub fn new(geometry: Geometry, k: Retention, cells: Vec<CellId>) -> (r: Result<
        Self,
        EpochError,
    >)
        ensures
            r matches Ok(l) ==> {
                &&& l@.wf()
                &&& l@.slot_sectors == geometry.slot_sectors as nat
                &&& l@.blocks == geometry.arena_sectors as nat / BLOCK_SECTORS as nat
                &&& l@.k == k@
                &&& l@.ids == Seq::new(cells@.len(), |i: int| cells@[i].0 as nat)
            },
    {
        if cells.is_empty() {
            return Err(EpochError::NoCells);
        }
        if k.get() == 0 {
            // `Retention::new` refuses 0; this keeps the check local.
            return Err(EpochError::ZeroRetention);
        }
        let mut i: usize = 1;
        while i < cells.len()
            invariant
                1 <= i,
                forall|a: int, b: int|
                    #![trigger cells@[a], cells@[b]]
                    0 <= a < b < i && b < cells@.len() ==> cells@[a].0 < cells@[b].0,
            decreases cells@.len() - i,
        {
            if cells[i - 1].0 >= cells[i].0 {
                return Err(EpochError::CellsNotAscending);
            }
            proof {
                assert forall|a: int, b: int|
                    #![trigger cells@[a], cells@[b]]
                    0 <= a < b < i + 1 && b < cells@.len() implies cells@[a].0 < cells@[b].0 by {
                    if b == i && a < i - 1 {
                        assert(cells@[a].0 < cells@[i - 1].0);
                    }
                }
            }
            i += 1;
        }
        let n = cells.len() as u64;
        let ss = geometry.slot_sectors;
        let blocks = geometry.arena_sectors / BLOCK_SECTORS;
        let needed_blocks = match k.get().checked_add(1) {
            Some(k1) => mul(k1, n),
            None => None,
        };
        match needed_blocks {
            Some(needed) => if blocks < needed {
                return Err(
                    EpochError::ArenaTooSmall {
                        needed: needed.saturating_mul(BLOCK_SECTORS),
                        available: geometry.arena_sectors,
                    },
                );
            },
            None => {
                return Err(
                    EpochError::ArenaTooSmall {
                        needed: u64::MAX,
                        available: geometry.arena_sectors,
                    },
                );
            },
        }
        let Some(slot_needed) = Self::required_slot_sectors(k.get(), n) else {
            return Err(EpochError::SlotTooSmall { needed: u64::MAX, available: ss });
        };
        if ss < slot_needed {
            return Err(EpochError::SlotTooSmall { needed: slot_needed, available: ss });
        }
        if ss > MAX_SECTORS / 4 || blocks > MAX_SECTORS / 2 / BLOCK_SECTORS {
            return Err(EpochError::GeometryTooLarge);
        }
        let l = Self { slot_sectors: ss, blocks, k, cells };
        proof {
            let v = l@;
            assert(v.ids.len() == n);
            assert forall|a: int, b: int|
                #![trigger v.ids[a], v.ids[b]]
                0 <= a < b < v.ids.len() implies v.ids[a] < v.ids[b] by {
                assert(cells@[a].0 < cells@[b].0);
            }
            assert(blocks as nat >= (k@ + 1) * n);
            assert(v.k >= 1);
            assert(v.slot_sectors >= 1);
            assert(v.slot_sectors * 512 >= root_slot_bytes(v.k, v.ids.len())) by (nonlinear_arith)
                requires
                    v.slot_sectors >= slot_needed,
                    slot_needed as nat * 512 >= root_slot_bytes(v.k, v.ids.len()),
            ;
            assert(2 * v.slot_sectors <= MAX_SECTORS as nat / 2);
            assert(BLOCK_SECTORS as nat * v.blocks <= MAX_SECTORS as nat / 2);
            assert(forall|i: int| 0 <= i < v.ids.len() ==> #[trigger] v.ids[i] <= u64::MAX);
        }
        Ok(l)
    }

    /// Sectors in one slot.
    #[must_use]
    pub const fn slot_sectors(&self) -> (n: u64)
        ensures
            n as nat == self@.slot_sectors,
    {
        self.slot_sectors
    }

    /// Blocks in the arena.
    #[must_use]
    pub const fn blocks(&self) -> (n: u64)
        ensures
            n as nat == self@.blocks,
    {
        self.blocks
    }

    /// K, the number of epochs a root retains.
    #[must_use]
    pub const fn retention(&self) -> (k: Retention)
        ensures
            k@ == self@.k,
    {
        self.k
    }

    /// The cell ids of every store, strictly ascending.
    #[must_use]
    pub const fn cells(&self) -> (c: &[CellId])
        ensures
            c@.len() == self@.ids.len(),
            forall|i: int| 0 <= i < c@.len() ==> #[trigger] c@[i].0 as nat == self@.ids[i],
    {
        self.cells.as_slice()
    }
}

} // verus!

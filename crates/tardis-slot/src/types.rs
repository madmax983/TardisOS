//! The executable types of the public API and their views into the abstract model.
//!
//! Epochs, sector addresses, slot names and cell ids each have their own type, so one
//! cannot be passed for another. Counts of sectors and of bytes (`Geometry`,
//! `HeaderFields::payload_len`, `SlotError::TooLarge`) are plain `u64`s: they are sizes,
//! not names of things, and the house rule lists only the four types above.
use alloc::vec::Vec;
use core::fmt;
use vstd::prelude::*;

#[cfg(verus_only)]
use crate::codec::{ascending, store_of, CellList};
use crate::model::{Checkpoint, Which};

verus! {

/// A commit epoch. Epoch 0 is the initial state and is never written to disk; the first
/// commit is epoch 1.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Epoch(pub u64);

/// A logical block address: the index of a 512-byte sector on the device.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Lba(pub u64);

/// The identifier of a cell of the store.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CellId(pub u64);

/// Names one of the two checkpoint slots.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SlotId {
    /// The first slot, starting at LBA 0.
    A,
    /// The second slot, starting right after slot A.
    B,
}

impl View for SlotId {
    type V = Which;

    open spec fn view(&self) -> Which {
        match self {
            SlotId::A => Which::A,
            SlotId::B => Which::B,
        }
    }
}

impl SlotId {
    /// The slot that is not this one.
    #[must_use]
    pub const fn other(self) -> (r: Self)
        ensures
            r@ == crate::model::other(self@),
    {
        match self {
            Self::A => Self::B,
            Self::B => Self::A,
        }
    }
}

/// The geometry of a device, fixed when its image is built.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Geometry {
    /// Sectors in one slot: one header sector plus the payload sectors.
    pub slot_sectors: u64,
    /// Sectors in the arena that follows slot B, to the end of the device. 0 for a
    /// device that is exactly two slots long, as in Milestone 0. The slot code never
    /// reads or writes the arena.
    pub arena_sectors: u64,
}

/// A checkpoint in executable form: an epoch and the cells of the store.
///
/// `cells` must be in strictly ascending [`CellId`] order, with no id repeated. The
/// functions that take an image check this and reject an image that is not.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckpointImage {
    /// The epoch this checkpoint commits.
    pub epoch: Epoch,
    /// The cells of the store, in strictly ascending id order.
    pub cells: Vec<(CellId, Vec<u8>)>,
}

impl CheckpointImage {
    /// The cells as a specification list.
    pub open spec fn cell_list(self) -> CellList {
        Seq::new(self.cells@.len(), |i: int| (self.cells@[i].0.0 as nat, self.cells@[i].1@))
    }

    /// Whether the cells are in strictly ascending id order.
    pub open spec fn wf(self) -> bool {
        ascending(self.cell_list())
    }
}

impl View for CheckpointImage {
    type V = Checkpoint;

    open spec fn view(&self) -> Checkpoint {
        Checkpoint { epoch: self.epoch.0 as nat, store: store_of(self.cell_list()) }
    }
}

} // verus!
impl fmt::Display for Epoch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl fmt::Display for Lba {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

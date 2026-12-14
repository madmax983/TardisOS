//! Error types of the public API.
//!
//! The enums are defined inside `verus!` so that verified code can return them, without
//! a `thiserror` derive: this crate admits no Verus attribute at all (not even
//! `external_derive`, which a derive of `thiserror::Error` inside `verus!` needs), so
//! `Display` and `core::error::Error` are written out by hand below, outside `verus!`.
use core::fmt;
use vstd::prelude::*;

use crate::types::BlockNo;
use tardis_slot::{CellId, DevError, Epoch, SlotError};

verus! {

/// A block that failed its check: its length or hash is not what the root says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Damage {
    /// The epoch whose entry refers to the block.
    pub epoch: Epoch,
    /// The cell whose value the block holds.
    pub cell: CellId,
    /// The damaged block.
    pub block: BlockNo,
}

/// A failure of an epoch operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EpochError {
    /// A slot operation of `tardis-slot` failed: recovery of the root or the commit of
    /// the new root.
    Slot(SlotError),
    /// A read, write or flush of the arena failed.
    Device(DevError),
    /// The layout has no cells.
    NoCells,
    /// The layout retains no epoch.
    ZeroRetention,
    /// The cell ids of a layout or an entry are not strictly ascending.
    CellsNotAscending,
    /// The arena has fewer than `(K + 1) * S` blocks.
    ArenaTooSmall {
        /// Arena sectors the layout needs.
        needed: u64,
        /// Arena sectors the device has.
        available: u64,
    },
    /// A root of K entries of `S` cells does not fit a slot.
    SlotTooSmall {
        /// Slot sectors the layout needs.
        needed: u64,
        /// Slot sectors the device has.
        available: u64,
    },
    /// The device has more sectors than a `u64` byte offset can address.
    GeometryTooLarge,
    /// The device's geometry is not the layout's.
    GeometryMismatch,
    /// The slots hold a valid checkpoint that is not a root of this layout.
    ForeignRoot,
    /// The store to commit does not have exactly the layout's cells, in order.
    CellsMismatch,
    /// A cell value is not exactly one block long.
    BadCellLength,
    /// Fewer free blocks than changed cells. An accepted layout never runs out.
    NoSpace,
    /// The newest epoch on the device is `u64::MAX`; no later epoch exists.
    EpochsExhausted,
    /// The epoch to resume from is not older than the epoch the commit would get.
    BaseTooNew,
    /// The root does not retain this epoch.
    NotRetained(Epoch),
    /// A block of the epoch failed its check.
    Damaged(Damage),
}

} // verus!
impl fmt::Display for Damage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "epoch {}: cell {} in block {} fails its check",
            self.epoch, self.cell.0, self.block
        )
    }
}

impl fmt::Display for EpochError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Slot(e) => write!(f, "slot operation failed: {e}"),
            Self::Device(e) => write!(f, "arena access failed: {e}"),
            Self::NoCells => f.write_str("the layout has no cells"),
            Self::ZeroRetention => f.write_str("the layout retains no epoch"),
            Self::CellsNotAscending => f.write_str("cell ids are not strictly ascending"),
            Self::ArenaTooSmall { needed, available } => write!(
                f,
                "the arena needs {needed} sectors but the device has {available}"
            ),
            Self::SlotTooSmall { needed, available } => write!(
                f,
                "a root needs {needed} sectors per slot but a slot has {available}"
            ),
            Self::GeometryTooLarge => f.write_str("the device is too large to address"),
            Self::GeometryMismatch => f.write_str("the device geometry is not the layout's"),
            Self::ForeignRoot => {
                f.write_str("the slots hold a checkpoint that is not a root of this layout")
            }
            Self::CellsMismatch => f.write_str("the store does not have the layout's cells"),
            Self::BadCellLength => f.write_str("a cell value is not exactly one block long"),
            Self::NoSpace => f.write_str("fewer free blocks than changed cells"),
            Self::EpochsExhausted => f.write_str("no epoch after u64::MAX"),
            Self::BaseTooNew => {
                f.write_str("the epoch resumed from is not older than the next epoch")
            }
            Self::NotRetained(e) => write!(f, "epoch {e} is not retained"),
            Self::Damaged(d) => write!(f, "damaged block: {d}"),
        }
    }
}

impl core::error::Error for EpochError {}

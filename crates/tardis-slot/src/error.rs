//! Error types of the public API.
use vstd::prelude::*;

use crate::types::{Epoch, Geometry, Lba};

verus! {

/// A failure reported by a block device.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[verifier::external_derive]
pub enum DevError {
    /// The sector address is outside the device.
    #[error("sector {0} is outside the device")]
    OutOfRange(Lba),
    /// The device reported an I/O failure.
    #[error("the block device reported an I/O failure")]
    Io,
}

/// Why slot bytes do not decode to a checkpoint.
///
/// The decoder reports the first check that fails, in the order of the variants.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[verifier::external_derive]
pub enum DecodeError {
    /// Fewer bytes than one header sector.
    #[error("slot is shorter than one header sector")]
    TooShort,
    /// The magic or format version does not match.
    #[error("bad magic or format version")]
    BadMagic,
    /// The header hash does not match the header fields.
    #[error("header hash mismatch")]
    BadHeaderHash,
    /// A reserved header byte is not zero.
    #[error("reserved header bytes are not zero")]
    NonZeroReserved,
    /// The header carries epoch 0, which is never written.
    #[error("header carries epoch 0")]
    ZeroEpoch,
    /// The payload length reaches past the end of the slot.
    #[error("payload length reaches past the end of the slot")]
    PayloadOutOfBounds,
    /// The payload hash does not match the payload bytes.
    #[error("payload hash mismatch")]
    BadPayloadHash,
    /// The payload is not a canonical cell list: a cell is cut short, or cell ids are
    /// not strictly ascending.
    #[error("payload is not a canonical cell list")]
    MalformedPayload,
}

/// A failure of a slot operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[verifier::external_derive]
pub enum SlotError {
    /// The block device failed.
    #[error("block device error: {0}")]
    Device(
        #[from]
        DevError,
    ),
    /// The cells of the image are not in strictly ascending id order.
    #[error("checkpoint cells are not in strictly ascending id order")]
    CellsNotAscending,
    /// The image carries epoch 0, which is never written.
    #[error("epoch 0 cannot be committed")]
    ZeroEpoch,
    /// The epoch to commit is not later than the epoch recovery returns.
    #[error("epoch {requested} is not later than the recovered epoch {recovered}")]
    EpochNotNewer {
        /// The epoch recovery returns now, `Epoch(0)` when there is no checkpoint.
        recovered: Epoch,
        /// The epoch the caller asked to commit.
        requested: Epoch,
    },
    /// The device reports a geometry this crate cannot address: no sector per slot, or
    /// so many that the byte offsets of the two slots do not fit a `u64`.
    #[error("the device reports {} sectors per slot, which cannot be addressed", .0.slot_sectors)]
    BadGeometry(Geometry),
    /// The encoded checkpoint does not fit a slot.
    #[error("checkpoint needs {needed} bytes but a slot holds {available}")]
    TooLarge {
        /// Bytes the encoded checkpoint needs, header sector included.
        needed: u64,
        /// Bytes in one slot.
        available: u64,
    },
}

} // verus!

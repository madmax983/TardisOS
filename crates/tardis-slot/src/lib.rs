//! Verified two-slot checkpoint storage for TardisOS.
//!
//! The block device holds two checkpoint slots, A and B, and nothing else. A commit
//! writes the slot that recovery would not choose, so at every instant at least one slot
//! holds a complete, valid checkpoint. Recovery is a pure function of the two slots and
//! picks the valid one with the highest epoch.
//!
//! The crate is `no_std` with `alloc` and is consumed in two ways:
//!
//! - `scripts/verify.sh` (which runs `cargo verus verify -p tardis-slot`) checks the
//!   specifications and proofs with Verus.
//! - A plain `cargo build`, on the host or for `x86_64-unknown-none`, erases all ghost
//!   code and compiles the executable part as ordinary Rust.
//!
//! The design is described in `docs/milestone-0.md`, and the decisions behind it in
//! `docs/adr/0001-milestone-0-decisions.md`.
//!
//! # Modules
//!
//! | Module | Contents |
//! |---|---|
//! | [`algebra`] | Stores and deltas, with the monoid and partial commutative monoid laws |
//! | [`model`] | The abstract disk of two slots, recovery, and the commit step relation |
//! | [`proofs`] | Lemmas 1 to 5: invariants I1 to I4 over the abstract model |
//! | [`codec`] | The byte layout as specifications, and lemma 6: invariant I5 |
//! | [`axioms`] | Everything trusted: the hash binding and the crash model of the device |
//! | [`device`] | The [`BlockDevice`] trait and its contract |
//! | [`refine`] | Lemma 7: the device refines the abstract model; the link to lemma 5 |
//! | [`image`] | [`encode_checkpoint`] and [`decode_slot`], verified against [`codec`] |
//! | [`slot`] | [`recover_exec`] and [`commit_exec`], verified against [`refine`] |
//! | [`types`], [`error`] | The executable types and errors of the public API |
//! | [`witness`] | Proofs that the lemmas and axioms are not vacuous |
//!
//! # Executable API
//!
//! ```text
//! pub fn encode_checkpoint(image: &CheckpointImage) -> Result<Vec<u8>, SlotError>;
//! pub fn decode_slot(bytes: &[u8]) -> Result<CheckpointImage, DecodeError>;
//! pub fn recover_exec<D: BlockDevice>(
//!     dev: &mut D,
//! ) -> Result<Option<(SlotId, CheckpointImage)>, SlotError>;
//! pub fn commit_exec<D: BlockDevice>(dev: &mut D, next: &CheckpointImage) -> Result<(), SlotError>;
//! ```
//!
//! **`encode_checkpoint`** returns the header sector followed by exactly the payload:
//! `512 + payload length` bytes, not padded to a sector boundary, equal to the
//! specification `codec::encode` of the image. It fails with
//! [`SlotError::CellsNotAscending`] when the cell ids are not strictly ascending and
//! with [`SlotError::ZeroEpoch`] when the epoch is 0. It is a pure function: equal
//! images give equal bytes.
//!
//! **`decode_slot`** takes the bytes of a slot, or any prefix that holds the header
//! sector and the payload, and ignores bytes past the payload. It returns `Ok(image)`
//! exactly when the specification `codec::decode_checkpoint` accepts the bytes, and
//! then `encode_checkpoint(&image)` is a prefix of the input. Otherwise it returns the
//! [`DecodeError`] of the first check that fails, in the order of that enum's variants.
//! It never panics, whatever the input.
//!
//! **`recover_exec`** reads both slots and never writes. `Ok(Some((slot, image)))` is
//! the valid slot with the higher epoch (slot A on a tie) and its checkpoint.
//! `Ok(None)` means neither slot holds a valid checkpoint: the caller must report it
//! and start from epoch 0. `Err(SlotError::Device(_))` means a read failed.
//!
//! **`commit_exec`** makes `next` durable. Before writing anything it rejects an image
//! that is not strictly ascending ([`SlotError::CellsNotAscending`]), has epoch 0
//! ([`SlotError::ZeroEpoch`]), does not fit a slot ([`SlotError::TooLarge`]), or whose
//! epoch is not later than the recovered one ([`SlotError::EpochNotNewer`]). The target
//! is the slot recovery would not choose, slot A when neither is valid. If the target
//! is invalid but its header sector still passes the header checks, that header is
//! first overwritten with zeros and flushed. Then the payload sectors are written (the
//! last one zero-padded) and flushed, and the header sector is written and flushed.
//! `Ok(())` is the acknowledgement: the target holds `next` durably. Whatever it
//! returns and wherever a crash stops it, the other slot is never written, and the
//! next `recover_exec` returns the pre-commit result or exactly `next`. After
//! `Err(SlotError::Device(_))` the device must be treated as crashed: reboot and
//! recover before committing again. [`commit_traced`] is the same function returning
//! the ghost trace of device states its proof talks about.
//!
//! A slot occupies `Geometry::slot_sectors` sectors: slot A starts at LBA 0 and slot B
//! at LBA `slot_sectors`. In a slot, the header is the first sector and the payload
//! starts in the second.
#![no_std]
// Verus generates undocumented `is_*` and `get_*` helpers for public enums. They exist
// only while verifying, so the lint is switched off only then.
#![cfg_attr(verus_only, allow(missing_docs))]

// Verus requires the prelude import in the crate root; an ordinary build does not use it.
#[allow(unused_imports)]
use vstd::prelude::*;

extern crate alloc;

pub mod algebra;
pub mod axioms;
pub mod codec;
pub mod device;
pub mod error;
pub mod image;
pub mod model;
pub mod proofs;
pub mod refine;
pub mod slot;
pub mod types;
pub mod witness;

pub use device::BlockDevice;
pub use error::{DecodeError, DevError, SlotError};
pub use image::{decode_slot, encode_checkpoint};
pub use slot::{commit_exec, commit_traced, recover_exec};
pub use types::{CellId, CheckpointImage, Epoch, Geometry, Lba, SlotId};

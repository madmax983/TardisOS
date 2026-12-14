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
//! | [`refine`] | Lemma 7: the device refines the abstract model; I1, I3, lemma 4 and lemma 5 for `commit_exec` |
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
//! and start from epoch 0. `Err(SlotError::Device(_))` means a read failed. The result
//! describes what the device reads back, unflushed writes included.
//!
//! **`commit_exec`** makes `next` durable. Before writing or flushing anything it
//! rejects an image that is not strictly ascending ([`SlotError::CellsNotAscending`]),
//! has epoch 0 ([`SlotError::ZeroEpoch`]), does not fit a slot
//! ([`SlotError::TooLarge`]), or whose epoch is not later than the recovered one
//! ([`SlotError::EpochNotNewer`]). The target is the slot recovery would not choose,
//! slot A when neither is valid. Then:
//!
//! 1. Flush, so that what was just read is durable, whatever an earlier call left
//!    unflushed.
//! 2. Only if the target is invalid but its header sector still passes the header
//!    checks: overwrite that header with zeros and flush.
//! 3. Overwrite the target's header sector with zeros, unless it holds zeros already,
//!    and write the payload sectors (the last one zero-padded).
//! 4. Flush.
//! 5. Write the header sector, over zeros. This is the commit point.
//! 6. Flush.
//!
//! `Ok(())` is the acknowledgement: the target holds `next` durably. Whatever the call
//! returns and wherever a crash stops it, the other slot is never written, and the next
//! `recover_exec`, after a reboot or without one, returns what it would have returned
//! after step 1 or exactly `next`. On a device with nothing unflushed, which is the
//! case at boot and after every call that returned without a device error, step 1
//! changes nothing and that is the pre-commit result.
//!
//! After `Err(SlotError::Device(_))` the commit is not acknowledged and writes may be
//! left unflushed. The caller may reboot and recover, or carry on and commit again:
//! step 1 of the next commit makes the leftovers durable before anything is planned on
//! them, or fails. No acknowledged checkpoint is lost either way.
//!
//! Any later epoch is accepted, not only the next one, so `u64::MAX` is terminal.
//! [`commit_traced`] is the same function returning the ghost trace of device states
//! its proof talks about.
//!
//! Both functions return [`SlotError::BadGeometry`] for a device that reports a slot
//! size of 0 or more than `u64::MAX / 1024` sectors.
//!
//! A slot occupies `Geometry::slot_sectors` sectors: slot A starts at LBA 0 and slot B
//! at LBA `slot_sectors`. In a slot, the header is the first sector and the payload
//! starts in the second.
//!
//! After slot B the device may hold an arena of `Geometry::arena_sectors` sectors, which
//! belongs to the layer above (Milestone 1's epoch store); 0 is the device of
//! Milestone 0. The device model and the crash assumptions cover the arena, and the
//! proofs show that neither function writes an arena sector, that a crash during a
//! commit leaves the arena as it was persisted before the commit, and that what both
//! functions return does not depend on the arena's contents (`refine::arena_kept`,
//! `refine::spares_arena`, `refine::lemma_decode_ignores_arena`).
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

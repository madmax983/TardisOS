//! Verified epoch model for TardisOS: retained roots and incremental deltas.
//!
//! Milestone 1 keeps the last K committed states across a pulled plug, and a commit
//! writes only the cells that changed. The device holds `tardis-slot`'s two slots and,
//! after them, an arena of cell blocks with no metadata. A slot holds a *root*: one
//! entry per retained epoch, naming for each cell the block that holds its value. Two
//! epochs that hold the same value for a cell share its block.
//!
//! This build step is the abstract layer only: specifications and proofs over a model
//! of the machine, lemmas 1 to 8 of the design's proof order. The executable commit and
//! recovery, the byte-level entry codec and the refinement proof (lemma 9) are the next
//! steps. The crate is `no_std` and is consumed like `tardis-slot`: `scripts/verify.sh`
//! verifies it with Verus, and a plain `cargo build` erases the ghost code.
//!
//! The design is in `docs/milestone-1.md` and the decisions in
//! `docs/adr/0002-milestone-1-decisions.md`.
//!
//! # Modules
//!
//! | Module | Contents |
//! |---|---|
//! | [`delta`] | `delta_of`, lemma 1 `delta_apply` |
//! | [`retain`] | The retention policy `retain` (the last K) and its lemmas |
//! | [`root`] | Roots, entries, the arena, `read`, `referenced`, the codec parameter, lemma 3 `block_write_frames_root` |
//! | [`alloc`] | The allocator as a pure function, lemma 2 `alloc_is_free_and_total` |
//! | [`plan`] | The plan of a commit, `Config`, lemma 8 `root_canonical` |
//! | [`machine`] | The machine (slots, arena, pending writes), the commit as atomic steps, the invariant |
//! | [`proofs`] | Lemma 4 `retained_epochs_stable`, 5 `commit_reads_back`, 6 `retention_window`, 7 `past_boot_extends` |
//! | [`witness`] | A concrete trace that meets the lemmas' preconditions, and why the flush before planning is needed |
//! | [`types`] | The executable newtypes [`BlockNo`] and [`Retention`] |
//!
//! # Trusted surface
//!
//! Nothing beyond `tardis-slot`'s. This crate declares no trusted item of its own, no
//! assumption and no Verus attribute at all; `scripts/verify.sh` enforces that. In particular nothing assumes that
//! a hash identifies its value: an entry reads back as its store because no step wrote
//! the blocks it refers to (framing), never because a hash matched.
#![no_std]
// Verus generates undocumented `is_*` and `get_*` helpers for public enums. They exist
// only while verifying, so the lint is switched off only then.
#![cfg_attr(verus_only, allow(missing_docs))]

// Verus requires the prelude import in the crate root; an ordinary build does not use it.
#[allow(unused_imports)]
use vstd::prelude::*;

pub mod alloc;
pub mod delta;
pub mod machine;
pub mod plan;
pub mod proofs;
pub mod retain;
pub mod root;
pub mod types;
pub mod witness;

pub use types::{BlockNo, Retention};

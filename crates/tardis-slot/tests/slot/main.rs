//! Host tests for `tardis-slot`, written before the executable code (the RED step of
//! `docs/milestone-0.md`).
//!
//! | Module | What it holds |
//! |---|---|
//! | `sim` | `SimDevice`: buffers unflushed writes, tears them on a crash, injects I/O errors; may carry an arena after the slots |
//! | `oracle` | A plain-Rust decoder, encoder and `recover`, independent of the crate |
//! | `strategies` | proptest generators for images, crash fates and commit schedules |
//! | `driver` | Runs a commit/crash schedule and records what recovery saw |
//! | `sim_self_test` | Tests of the simulated device itself |
//! | `codec` | `encode_checkpoint` and `decode_slot` |
//! | `commit` | Happy path and boundaries of `commit_exec` and `recover_exec` |
//! | `crash` | Crashes at every step and over random schedules (I1, I3, I4) |
//! | `damage` | Damage to one slot and to both |
//! | `io_errors` | Injected read, write and flush failures |
//! | `regress` | Regression tests for defects found in review |
//! | `arena` | The arena after the slots is never written, survives crashes, and does not affect recovery |
//!
//! Test code may use `unwrap()` and `expect()`; the helper functions here are test code
//! too, but Clippy only recognises `#[test]` functions, hence the crate-level `allow`.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod arena;
mod codec;
mod commit;
mod crash;
mod damage;
mod driver;
mod io_errors;
mod oracle;
mod regress;
mod sim;
mod sim_self_test;
mod strategies;

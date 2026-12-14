//! Host tests of `tardis-epoch` against the simulated tearing device, written before the
//! executable code (the RED step of `docs/milestone-1.md`).
//!
//! | Module | RED rows / what it holds |
//! |---|---|
//! | `sim` | `tardis-slot`'s `SimDevice`, shared with its tests: buffers unflushed writes, tears them on a crash, injects I/O errors; here with an arena |
//! | `rig` | Layouts, stores, the recording oracle and `check_device` |
//! | `types` | The newtypes `BlockNo` and `Retention` |
//! | `codec` | Entry codec round trips both ways; root decoder shape checks |
//! | `delta` | "Delta is small" |
//! | `readback` | "Read back every epoch" |
//! | `retry` | "Retry without a reboot, with an arena" |
//! | `edge` | "Fewer than K commits", "Epoch not retained", "Arena never fills", "Naming the newest epoch", "Abandoned commit" |
//! | `errors` | Every typed error: layouts, commits and recovery refused, and how each prints |
//! | `damage` | "Damaged block", "No epoch is whole" (host), "Damaged slot, with history" |
//!
//! Test code may use `unwrap()` and `expect()`; Clippy only recognises `#[test]`
//! functions, hence the crate-level `allow`.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod codec;
mod damage;
mod delta;
mod edge;
mod errors;
mod readback;
mod retry;
mod rig;
// The device is `tardis-slot`'s test device, used here as is; not every helper is used.
#[allow(dead_code)]
#[path = "../../../tardis-slot/tests/slot/sim.rs"]
mod sim;
mod types;

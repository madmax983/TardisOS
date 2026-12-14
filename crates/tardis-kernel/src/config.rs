//! Build-time settings, compiled in by `build.rs`.
//!
//! - `TARDIS_N` (environment variable at build time): the checkpoint interval in machine
//!   steps. It is a build-time setting on purpose: equal N and equal starting state must
//!   give byte-identical checkpoints, so N cannot be something a boot can vary.
//! - `TARDIS_K` (environment variable at build time, default 8): how many epochs a root
//!   retains. Like N it changes checkpoint bytes, so a boot cannot vary it.
//! - The geometry a blank image is created with: the slot size from
//!   `crates/tardis-harness/slot-sectors.txt` and the arena size from
//!   `crates/tardis-harness/arena-sectors.txt`, the files `scripts/make-disk.sh` and the
//!   harness read as well. `build.rs` checks both against what `tardis_epoch::Layout`
//!   requires for K and the task's cells.

/// A number of machine steps: instructions of the task.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct MachineSteps(pub u64);

/// The checkpoint interval N.
pub const CHECKPOINT_INTERVAL: MachineSteps = MachineSteps(parse_decimal(env!("TARDIS_N")));

/// Sectors per slot. The kernel works with slots of this size on every device; the
/// sectors after slot B are the arena.
pub const SLOT_SECTORS: u64 = parse_decimal(env!("TARDIS_SLOT_SECTORS"));

/// Arena sectors of an image made by `scripts/make-disk.sh`.
///
/// Exactly what K = 8 and the task's cells need. The kernel takes the arena it works
/// with from the device (every sector after slot B) and reports a device whose arena
/// differs on a `# DISK` line.
pub const ARENA_SECTORS: u64 = parse_decimal(env!("TARDIS_ARENA_SECTORS"));

/// K, the number of epochs a root retains: the last K committed.
pub const RETENTION: u64 = parse_decimal(env!("TARDIS_K"));

/// Parses a decimal integer at compile time. `build.rs` has validated both values, so a
/// failure here is a build error, never a run-time panic.
const fn parse_decimal(text: &str) -> u64 {
    let bytes = text.as_bytes();
    assert!(!bytes.is_empty(), "empty build-time integer");
    let mut value = 0u64;
    let mut index = 0;
    while index < bytes.len() {
        let byte = bytes[index];
        assert!(byte.is_ascii_digit(), "build-time integer is not decimal");
        value = value * 10 + (byte - b'0') as u64;
        index += 1;
    }
    value
}

//! Build-time settings, compiled in by `build.rs`.
//!
//! - `TARDIS_N` (environment variable at build time): the checkpoint interval in machine
//!   steps. It is a build-time setting on purpose: equal N and equal starting state must
//!   give byte-identical checkpoints, so N cannot be something a boot can vary.
//! - The slot size a blank image is created with, from
//!   `crates/tardis-harness/slot-sectors.txt`, the file `scripts/make-disk.sh` and the
//!   harness read as well.

/// A number of machine steps: instructions of the task.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct MachineSteps(pub u64);

/// The checkpoint interval N.
pub const CHECKPOINT_INTERVAL: MachineSteps = MachineSteps(parse_decimal(env!("TARDIS_N")));

/// Sectors per slot of an image made by `scripts/make-disk.sh`.
///
/// The kernel takes the geometry it works with from the device (half its capacity, as
/// the design sizes slots at image build time) and reports a device that disagrees with
/// this value on a `# DISK` line.
pub const SLOT_SECTORS: u64 = parse_decimal(env!("TARDIS_SLOT_SECTORS"));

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

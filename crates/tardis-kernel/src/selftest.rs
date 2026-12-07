//! End-to-end check of the block driver through the verified slot code.
//!
//! Compiled only with the `selftest` feature, which is off by default. It exists so that
//! the driver can be exercised before the counter task does it for real (build-order
//! step 6), and goes away with that step.
//!
//! One run commits a checkpoint one epoch after whatever recovery found, reads it back
//! and compares, checks that a stale epoch and an out-of-range sector are refused, and
//! leaves QEMU: status 33 when every check passed, 35 otherwise. All output is on
//! `# SELFTEST` lines, so the harness's line protocol is not disturbed.
use alloc::vec;
use alloc::vec::Vec;

use tardis_slot::{
    commit_exec, recover_exec, BlockDevice, CellId, CheckpointImage, DevError, Epoch, Lba,
    SlotError,
};

use crate::debug_exit::ExitCode;
use crate::framebuffer::TextRow;
use crate::serial_println;
use crate::Booted;

/// Cell holding the counter, eight bytes, little endian.
const COUNTER_CELL: CellId = CellId(0);
/// Cell holding one page of pattern bytes, so that the payload spans several sectors.
const PAGE_CELL: CellId = CellId(1);
const PAGE_SIZE: usize = 4096;
/// What one self-test run adds to the counter.
const COUNTER_STEP: u64 = 1000;

/// Runs the self-test, prints the verdict and returns the exit code to leave QEMU with.
#[must_use]
pub fn run(booted: &mut Booted) -> ExitCode {
    let passed = checks(booted);
    serial_println!("# SELFTEST {}", if passed { "PASS" } else { "FAIL" });
    if passed {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

fn checks(booted: &mut Booted) -> bool {
    let device = &mut booted.device;
    let (previous_epoch, previous_counter) = booted
        .recovered
        .as_ref()
        .map_or((Epoch(0), 0), |(_, image)| (image.epoch, counter_of(image)));
    let Some(epoch) = previous_epoch.0.checked_add(1).map(Epoch) else {
        serial_println!("# SELFTEST epoch {previous_epoch} is terminal");
        return false;
    };
    let counter = previous_counter.wrapping_add(COUNTER_STEP);
    let image = image_for(epoch, counter);

    if let Err(error) = commit_exec(device, &image) {
        serial_println!("# SELFTEST commit failed: {error}");
        return false;
    }
    serial_println!("# SELFTEST COMMIT {epoch} {counter}");

    let mut passed = match recover_exec(device) {
        Ok(Some((slot, read_back))) => {
            let identical = read_back == image;
            serial_println!(
                "# SELFTEST RECOVER slot={slot:?} epoch={} counter={} identical={identical}",
                read_back.epoch,
                counter_of(&read_back)
            );
            identical
        }
        Ok(None) => {
            serial_println!("# SELFTEST RECOVER found no valid checkpoint after a commit");
            false
        }
        Err(error) => {
            serial_println!("# SELFTEST recovery failed: {error}");
            false
        }
    };

    // A commit that is not newer than the device must be refused before any write.
    match commit_exec(device, &image) {
        Err(SlotError::EpochNotNewer {
            recovered,
            requested,
        }) => serial_println!(
            "# SELFTEST STALE-EPOCH refused: requested {requested}, device holds {recovered}"
        ),
        other => {
            serial_println!("# SELFTEST STALE-EPOCH not refused: {other:?}");
            passed = false;
        }
    }

    // The driver checks sector addresses itself and does not rely on the device.
    let beyond = Lba(device.geometry().slot_sectors.saturating_mul(2));
    match device.read_sector(beyond) {
        Err(DevError::OutOfRange(lba)) => {
            serial_println!("# SELFTEST OUT-OF-RANGE refused: sector {lba}");
        }
        other => {
            serial_println!(
                "# SELFTEST OUT-OF-RANGE not refused: {:?}",
                other.map(|_| "a sector")
            );
            passed = false;
        }
    }

    if let Some(framebuffer) = booted.framebuffer.as_mut() {
        framebuffer.draw_labelled_number(TextRow(2), "EPOCH", epoch.0);
        framebuffer.draw_labelled_number(TextRow(3), "COUNTER", counter);
    }
    if booted.halt_after_epoch == Some(epoch) {
        serial_println!("# SELFTEST HALT {epoch}");
    }
    passed
}

fn image_for(epoch: Epoch, counter: u64) -> CheckpointImage {
    let mut page = vec![0u8; PAGE_SIZE];
    for (index, byte) in page.iter_mut().enumerate() {
        // A pattern that differs from sector to sector and from epoch to epoch.
        *byte = (index as u64)
            .wrapping_mul(31)
            .wrapping_add(epoch.0)
            .to_le_bytes()[0];
    }
    let cells: Vec<(CellId, Vec<u8>)> = vec![
        (COUNTER_CELL, counter.to_le_bytes().to_vec()),
        (PAGE_CELL, page),
    ];
    CheckpointImage { epoch, cells }
}

/// The counter stored in `image`, or zero when the image is not one of ours.
fn counter_of(image: &CheckpointImage) -> u64 {
    image
        .cells
        .iter()
        .find(|(id, _)| *id == COUNTER_CELL)
        .and_then(|(_, bytes)| <[u8; 8]>::try_from(bytes.as_slice()).ok())
        .map_or(0, u64::from_le_bytes)
}

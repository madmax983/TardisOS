//! Regression tests for defects found in review. Each test reproduces one defect
//! through the public API and failed before the fix.

use tardis_slot::{
    commit_exec, recover_exec, BlockDevice, CellId, CheckpointImage, DevError, Epoch, Geometry,
    Lba, SlotError, SlotId,
};

use crate::driver::{device_with, patterned, recovered};
use crate::oracle::{self, epoch_of, Recovered};
use crate::sim::{Fate, Fault, Op, SimDevice, SECTOR};

const SLOT_SECTORS: u64 = 4;

fn image_of(epoch: u64, cells: &[(u64, &[u8])]) -> CheckpointImage {
    CheckpointImage {
        epoch: Epoch(epoch),
        cells: cells
            .iter()
            .map(|(id, value)| (CellId(*id), value.to_vec()))
            .collect(),
    }
}

/// Writes and flushes one uninterrupted commit of `next` issues on `dev`.
fn commit_length(dev: &SimDevice, next: &CheckpointImage) -> usize {
    let mut dev = dev.clone();
    dev.clear_ops();
    commit_exec(&mut dev, next).expect("uninterrupted commit");
    dev.mutation_count()
}

/// Commits `next` with the power cut while the header write is in flight, then
/// crashes with `fate` for that write.
fn crash_in_header_write(dev: &SimDevice, next: &CheckpointImage, fate: Fate) -> SimDevice {
    let steps = commit_length(dev, next);
    let mut dev = dev.clone();
    // The header write is the second-to-last write or flush of a commit.
    dev.cut_power_after(steps - 2);
    assert_eq!(
        commit_exec(&mut dev, next),
        Err(SlotError::Device(DevError::Io))
    );
    assert_eq!(dev.pending_len(), 1, "only the header write is pending");
    dev.crash(&[fate])
}

/// Tears of a header write worth trying: at and around every field boundary, as a
/// prefix, a suffix and a window.
fn header_tears() -> Vec<Fate> {
    let edges = [0, 1, 8, 9, 16, 24, 56, 87, 88, SECTOR];
    let mut tears = vec![Fate::Kept, Fate::Dropped];
    for (i, a) in edges.iter().enumerate() {
        tears.push(Fate::TornPrefix(*a));
        tears.push(Fate::TornSuffix(*a));
        for b in &edges[i + 1..] {
            tears.push(Fate::TornWindow(*a, *b));
        }
    }
    tears
}

/// Review finding: two torn header writes resurrect an abandoned checkpoint.
///
/// A commit of `x` is cut while its header write is in flight, and the tear leaves a
/// damaged header. After the reboot, a commit of `y` at the same epoch is cut in its
/// header write too. If the second header were written over the remnant of the first,
/// a tear could reassemble the header of `x`, and `x` would be recovered whenever its
/// payload is a prefix of the payload of `y`: neither the pre-commit checkpoint nor
/// the new one.
fn check_no_resurrection(start: &SimDevice, x: &CheckpointImage, y: &CheckpointImage) {
    let pre = recovered(&mut start.clone());
    let target = pre.as_ref().map_or(SlotId::A, |(slot, _)| slot.other());
    for first in header_tears() {
        let mut after_first = crash_in_header_write(start, x, first);
        let between = recovered(&mut after_first);
        assert!(
            between == pre || between == Some((target, x.clone())),
            "after {first:?}: {between:?}"
        );
        if between != pre {
            continue;
        }
        let steps = commit_length(&after_first, y);
        for cut in 0..steps {
            for second in header_tears() {
                let mut dev = after_first.clone();
                dev.cut_power_after(cut);
                assert!(commit_exec(&mut dev, y).is_err());
                let mut dev = dev.crash(&[second]);
                let post = recovered(&mut dev);
                assert!(
                    post == pre || post == Some((target, y.clone())),
                    "{first:?}, then cut {cut} of {steps} with {second:?}: recovered {post:?}"
                );
                assert_eq!(post, oracle::recover(dev.image(), SLOT_SECTORS));
            }
        }
    }
}

#[test]
fn two_torn_header_writes_do_not_resurrect_an_abandoned_checkpoint() {
    // The reviewer's case: slot A holds epoch 5, x is a prefix of y.
    let start = device_with(SLOT_SECTORS, &[patterned(5)]);
    let x = image_of(6, &[(1, &[8; 8])]);
    let y = image_of(6, &[(1, &[8; 8]), (2, &[100; 20])]);
    check_no_resurrection(&start, &x, &y);

    // On a blank device, with the empty store first.
    let blank = SimDevice::blank(SLOT_SECTORS);
    check_no_resurrection(&blank, &image_of(1, &[]), &image_of(1, &[(1, &[7])]));
}

/// The same defect through a one-byte tear. The stale target holds epoch 3 (epoch
/// bytes `03 00`), and the abandoned commit is the empty store at epoch 256 (`00 01`).
/// A header written straight over the stale one and torn after 9 bytes differs from the
/// abandoned header in one byte, which a later zero would repair.
#[test]
fn a_stale_header_under_a_torn_one_does_not_complete_an_abandoned_header() {
    let start = device_with(
        SLOT_SECTORS,
        &[patterned(1), patterned(2), patterned(3), patterned(4)],
    );
    let x = image_of(256, &[]);
    let y = image_of(256, &[(1, &[1, 2, 3])]);
    check_no_resurrection(&start, &x, &y);
    check_no_resurrection(&start, &x, &image_of(257, &[(9, &[0; 700])]));
}

/// How many requests of one kind an undisturbed commit of `next` issues on `dev`.
fn count(dev: &SimDevice, next: &CheckpointImage, kind: fn(&Op) -> bool) -> usize {
    let mut dev = dev.clone();
    dev.clear_ops();
    commit_exec(&mut dev, next).expect("undisturbed commit");
    dev.ops().iter().filter(|op| kind(op)).count()
}

/// Review finding: a commit retried after a device error, without a reboot, destroyed
/// the only durable checkpoint.
///
/// Slot A holds the acknowledged epoch 1. A commit of epoch 2 fails in its last flush
/// or in its header write, so slot B's new header is readable but not durable. The
/// retry must not plan from contents a crash can still take away: wherever the retry
/// is cut and whatever the crash does, epoch 1 or a later checkpoint is recovered.
#[test]
fn a_retry_without_a_reboot_never_loses_the_acknowledged_checkpoint() {
    let start = device_with(3, &[patterned(1)]);
    let second = patterned(2);
    let flushes = count(&start, &second, |op| matches!(op, Op::Flush));
    let writes = count(&start, &second, |op| matches!(op, Op::Write(_)));
    let fates = [
        vec![Fate::Dropped],
        vec![Fate::Kept],
        vec![Fate::Garbage(1)],
        vec![Fate::Dropped, Fate::Garbage(1), Fate::Garbage(2)],
        vec![Fate::Garbage(3), Fate::Dropped, Fate::Kept],
        vec![Fate::Kept, Fate::Dropped],
        vec![Fate::TornPrefix(8), Fate::Scattered(4)],
        vec![Fate::Dropped, Fate::TornSuffix(8), Fate::TornWindow(8, 16)],
    ];

    for fault in [Fault::Flush(flushes - 1), Fault::Write(writes - 1)] {
        let mut failed = start.clone();
        failed.inject(fault);
        assert_eq!(
            commit_exec(&mut failed, &second),
            Err(SlotError::Device(DevError::Io)),
            "{fault:?}"
        );
        assert!(
            failed.pending_len() > 0,
            "{fault:?}: something is unflushed"
        );

        // Without a reboot, recovery reads the old checkpoint or the unflushed new one.
        let seen = recovered(&mut failed);
        assert!(
            seen == Some((SlotId::A, patterned(1))) || seen == Some((SlotId::B, second.clone())),
            "{fault:?}: read back {seen:?}"
        );
        let retry = patterned(epoch_of(&seen) + 1);

        let steps = commit_length(&failed, &retry);
        for cut in 0..=steps {
            for fates in &fates {
                let case = format!("{fault:?}, retry cut after {cut} of {steps}, {fates:?}");
                let mut dev = failed.clone();
                dev.cut_power_after(cut);
                let result = commit_exec(&mut dev, &retry);
                assert_eq!(result.is_ok(), cut == steps, "{case}");

                let post = recovered(&mut dev.crash(fates));
                assert!(
                    epoch_of(&post) >= 1,
                    "{case}: acknowledged epoch 1 was lost, recovered {post:?}"
                );
                let (_, image) = post.expect("a checkpoint");
                assert!(
                    [patterned(1), second.clone(), retry.clone()].contains(&image),
                    "{case}: recovered an invented checkpoint {image:?}"
                );
                if result.is_ok() {
                    assert_eq!(image, retry, "{case}: an acknowledged retry was lost");
                }
            }
        }
    }
}

/// After a failed commit and no reboot, recovery returns the old checkpoint or the new
/// one for every request that can fail, never anything else.
#[test]
fn recovery_right_after_a_failed_commit_sees_the_old_checkpoint_or_the_new_one() {
    let start = device_with(SLOT_SECTORS, &[patterned(1), patterned(2)]);
    let next = patterned(3);
    let pre: Recovered = Some((SlotId::B, patterned(2)));
    let committed: Recovered = Some((SlotId::A, next.clone()));
    let flushes = count(&start, &next, |op| matches!(op, Op::Flush));
    let writes = count(&start, &next, |op| matches!(op, Op::Write(_)));
    let faults = (0..flushes)
        .map(Fault::Flush)
        .chain((0..writes).map(Fault::Write));
    for fault in faults {
        let mut dev = start.clone();
        dev.inject(fault);
        assert!(commit_exec(&mut dev, &next).is_err(), "{fault:?}");
        let seen = recovered(&mut dev);
        assert!(seen == pre || seen == committed, "{fault:?}: {seen:?}");
    }
}

/// A device that claims any geometry and holds nothing: every sector reads as zeros and
/// writes are discarded. Sized devices this large cannot be allocated.
struct ClaimedGeometry {
    slot_sectors: u64,
    arena_sectors: u64,
}

impl BlockDevice for ClaimedGeometry {
    fn geometry(&self) -> Geometry {
        Geometry {
            slot_sectors: self.slot_sectors,
            arena_sectors: self.arena_sectors,
        }
    }

    fn read_sector(&mut self, lba: Lba) -> Result<[u8; SECTOR], DevError> {
        if self.slot_sectors.checked_mul(2).is_some_and(|n| lba.0 >= n) {
            return Err(DevError::OutOfRange(lba));
        }
        Ok([0; SECTOR])
    }

    fn write_sector(&mut self, _lba: Lba, _data: &[u8; SECTOR]) -> Result<(), DevError> {
        Ok(())
    }

    fn flush(&mut self) -> Result<(), DevError> {
        Ok(())
    }
}

/// Review finding: a geometry of 2^55 sectors per slot or more overflowed the sector
/// arithmetic. A geometry the byte offsets of which do not fit a `u64`, or with no
/// sector at all, is refused by both operations.
#[test]
fn a_geometry_that_does_not_fit_is_refused_not_overflowed() {
    let largest = u64::MAX / 1024;
    for slot_sectors in [0, largest + 1, 1 << 55, u64::MAX] {
        let mut dev = ClaimedGeometry {
            slot_sectors,
            arena_sectors: 0,
        };
        let refused = SlotError::BadGeometry(Geometry {
            slot_sectors,
            arena_sectors: 0,
        });
        assert_eq!(recover_exec(&mut dev), Err(refused), "{slot_sectors:#x}");
        assert_eq!(
            commit_exec(&mut dev, &image_of(1, &[])),
            Err(refused),
            "{slot_sectors:#x}"
        );
        assert!(refused.to_string().contains(&slot_sectors.to_string()));
    }

    for slot_sectors in [1, largest] {
        let mut dev = ClaimedGeometry {
            slot_sectors,
            arena_sectors: 0,
        };
        assert_eq!(recover_exec(&mut dev), Ok(None), "{slot_sectors:#x}");
        assert_eq!(
            commit_exec(&mut dev, &image_of(1, &[])),
            Ok(()),
            "{slot_sectors:#x}"
        );
    }

    // The slot code does no arithmetic with the arena length, so even an arena that
    // could not be addressed does not overflow it.
    for arena_sectors in [1, u64::MAX] {
        let mut dev = ClaimedGeometry {
            slot_sectors: 1,
            arena_sectors,
        };
        assert_eq!(recover_exec(&mut dev), Ok(None), "{arena_sectors:#x}");
        assert_eq!(commit_exec(&mut dev, &image_of(1, &[])), Ok(()));
    }
}

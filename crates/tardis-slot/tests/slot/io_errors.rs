//! Injected I/O failures: every read, write and flush of recovery and of a commit
//! fails in turn. A failure is reported as `SlotError::Device`, is never acknowledged
//! as a commit, and after the reboot the device recovers like after any crash.

use tardis_slot::{
    commit_exec, recover_exec, BlockDevice, CheckpointImage, DevError, SlotError, SlotId,
};

use crate::driver::{device_with, patterned, recovered};
use crate::sim::{Fate, Fault, Op, SimDevice};

const SLOT_SECTORS: u64 = 4;
const IO: SlotError = SlotError::Device(DevError::Io);

/// Slot A holds epoch 1 and slot B epoch 2: the next commit targets slot A.
fn start() -> SimDevice {
    device_with(SLOT_SECTORS, &[patterned(1), patterned(2)])
}

fn pre() -> (SlotId, CheckpointImage) {
    (SlotId::B, patterned(2))
}

fn committed() -> (SlotId, CheckpointImage) {
    (SlotId::A, patterned(3))
}

/// How many requests of one kind an undisturbed run of `action` issues.
fn count(action: impl Fn(&mut SimDevice), kind: fn(&Op) -> bool) -> usize {
    let mut dev = start();
    action(&mut dev);
    dev.ops().iter().filter(|op| kind(op)).count()
}

fn commit_next(dev: &mut SimDevice) {
    commit_exec(dev, &patterned(3)).expect("undisturbed commit");
}

#[test]
fn device_errors_convert_and_display() {
    assert_eq!(SlotError::from(DevError::Io), IO);
    let out_of_range = SlotError::from(DevError::OutOfRange(tardis_slot::Lba(9)));
    assert!(out_of_range.to_string().contains('9'));
    assert!(!IO.to_string().is_empty());
    let not_newer = SlotError::EpochNotNewer {
        recovered: tardis_slot::Epoch(41),
        requested: tardis_slot::Epoch(17),
    };
    let text = not_newer.to_string();
    assert!(text.contains("41") && text.contains("17"), "{text}");
    assert!(!text.contains("Epoch"), "newtypes print as numbers: {text}");
}

#[test]
fn recovery_reports_a_failed_read() {
    let reads = count(
        |dev| drop(recover_exec(dev)),
        |op| matches!(op, Op::Read(_)),
    );
    assert!(reads >= 2, "recovery reads both headers");
    for n in 0..reads {
        let mut dev = start();
        dev.inject(Fault::Read(n));
        assert_eq!(recover_exec(&mut dev), Err(IO), "read {n} of {reads}");
        assert_eq!(dev.mutation_count(), 0);
        // The failure was transient: the next attempt succeeds.
        assert_eq!(recover_exec(&mut dev), Ok(Some(pre())));
    }
}

#[test]
fn recovery_on_a_dead_device_is_an_error_not_an_empty_device() {
    let mut dev = start();
    dev.cut_power_after(0);
    assert_eq!(dev.flush(), Err(DevError::Io));
    assert!(dev.is_dead());
    assert_eq!(recover_exec(&mut dev), Err(IO));
}

#[test]
fn a_commit_reports_a_failed_read() {
    let reads = count(commit_next, |op| matches!(op, Op::Read(_)));
    assert!(reads >= 2, "a commit reads both headers to pick its target");
    for n in 0..reads {
        let mut dev = start();
        dev.inject(Fault::Read(n));
        assert_eq!(
            commit_exec(&mut dev, &patterned(3)),
            Err(IO),
            "read {n} of {reads}"
        );
        let post = recovered(&mut dev.crash(&[Fate::Kept]));
        assert!(
            post == Some(pre()) || post == Some(committed()),
            "read {n}: {post:?}"
        );
    }

    // The reads that pick the target come before every write.
    let mut dev = start();
    dev.inject(Fault::Read(0));
    assert_eq!(commit_exec(&mut dev, &patterned(3)), Err(IO));
    assert_eq!(dev.mutation_count(), 0);
}

#[test]
fn a_commit_reports_a_failed_write_and_recovery_survives_it() {
    let writes = count(commit_next, |op| matches!(op, Op::Write(_)));
    assert!(writes >= 3, "two payload sectors and the header");
    for n in 0..writes {
        for fate in [
            Fate::Kept,
            Fate::Dropped,
            Fate::TornSuffix(64),
            Fate::Garbage(11),
        ] {
            let mut dev = start();
            let good = dev.slot_image(SlotId::B).to_vec();
            dev.inject(Fault::Write(n));
            assert_eq!(
                commit_exec(&mut dev, &patterned(3)),
                Err(IO),
                "write {n} of {writes}"
            );

            // This caller reboots after the device error.
            let mut dev = dev.crash(&[fate]);
            assert_eq!(dev.slot_image(SlotId::B), good);
            let post = recovered(&mut dev);
            assert!(
                post == Some(pre()) || post == Some(committed()),
                "write {n}, {fate:?}: {post:?}"
            );
        }
    }
}

#[test]
fn a_failed_payload_write_never_commits() {
    // Every write but the last zeroes the old header or is a payload write.
    let writes = count(commit_next, |op| matches!(op, Op::Write(_)));
    for n in 0..writes - 1 {
        let mut dev = start();
        dev.inject(Fault::Write(n));
        assert_eq!(commit_exec(&mut dev, &patterned(3)), Err(IO));
        assert_eq!(
            recovered(&mut dev.crash(&[Fate::Kept])),
            Some(pre()),
            "write {n}"
        );
    }
}

#[test]
fn a_commit_is_not_acknowledged_when_a_flush_fails() {
    let flushes = count(commit_next, |op| matches!(op, Op::Flush));
    assert!(
        flushes >= 2,
        "one flush for the payload and one for the header"
    );
    for n in 0..flushes {
        let mut dev = start();
        dev.inject(Fault::Flush(n));
        assert_eq!(
            commit_exec(&mut dev, &patterned(3)),
            Err(IO),
            "flush {n} of {flushes}"
        );

        // Nothing unflushed survives this crash, so the commit did not happen.
        assert_eq!(
            recovered(&mut dev.clone().crash(&[Fate::Dropped])),
            Some(pre()),
            "flush {n}"
        );
        // And whatever survives, recovery returns the old checkpoint or the new one.
        let post = recovered(&mut dev.crash(&[Fate::Kept]));
        assert!(
            post == Some(pre()) || post == Some(committed()),
            "flush {n}: {post:?}"
        );
    }
}

/// The first flush of a commit makes durable whatever an earlier call left unflushed.
/// When it fails, the commit stops before its first write.
#[test]
fn a_failed_first_flush_stops_the_commit_before_any_write() {
    let mut dev = start();
    dev.inject(Fault::Flush(0));
    assert_eq!(commit_exec(&mut dev, &patterned(3)), Err(IO));
    assert_eq!(dev.written_lbas(), Vec::<u64>::new());
    assert_eq!(dev.pending_len(), 0);
    assert_eq!(recovered(&mut dev), Some(pre()));
}

/// The flushes of a commit are: the first one, the payload flush, the header flush.
#[test]
fn a_failed_payload_flush_stops_the_commit_before_the_header() {
    let mut dev = start();
    dev.inject(Fault::Flush(1));
    assert_eq!(commit_exec(&mut dev, &patterned(3)), Err(IO));
    let header_lba = dev.slot_start(SlotId::A);
    assert_eq!(
        dev.written_lbas()
            .iter()
            .filter(|lba| **lba == header_lba)
            .count(),
        1,
        "the header sector is zeroed once and not written again"
    );
    // Even if every unflushed write lands, the header sector holds zeros, not the new
    // header over an unflushed payload.
    let mut dev = dev.crash(&[Fate::Kept]);
    assert!(dev.slot_image(SlotId::A)[..512].iter().all(|b| *b == 0));
    assert_eq!(recovered(&mut dev), Some(pre()));
}

#[test]
fn a_commit_can_be_retried_after_a_device_error_and_a_reboot() {
    let writes = count(commit_next, |op| matches!(op, Op::Write(_)));
    for n in 0..writes {
        let mut dev = start();
        dev.inject(Fault::Write(n));
        assert_eq!(commit_exec(&mut dev, &patterned(3)), Err(IO));
        let mut dev = dev.crash(&[Fate::Dropped]);
        assert_eq!(recovered(&mut dev), Some(pre()));
        assert_eq!(commit_exec(&mut dev, &patterned(3)), Ok(()));
        assert_eq!(recovered(&mut dev.reboot()), Some(committed()));
    }
}

#[test]
fn neither_operation_asks_for_a_sector_outside_the_device() {
    let mut dev = SimDevice::blank(SLOT_SECTORS);
    for epoch in 1..=4 {
        commit_exec(&mut dev, &patterned(epoch)).unwrap();
        recover_exec(&mut dev).unwrap();
    }
    assert_eq!(dev.out_of_range_requests(), 0);
}

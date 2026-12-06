//! Tests of the simulated device and the oracle themselves, so a failure elsewhere
//! points at the crate and not at the test rig.

use tardis_slot::{BlockDevice, CellId, CheckpointImage, DevError, Epoch, Lba, SlotId};

use crate::oracle;
use crate::sim::{garbage, Fate, Fault, Op, SimDevice, SECTOR};

const OLD: [u8; SECTOR] = [0x11; SECTOR];
const NEW: [u8; SECTOR] = [0x22; SECTOR];

/// A two-sector device whose sector 0 durably holds `OLD` and has `NEW` pending.
fn device_with_pending_write() -> SimDevice {
    let mut dev = SimDevice::blank(1);
    dev.write_sector(Lba(0), &OLD).unwrap();
    dev.flush().unwrap();
    dev.write_sector(Lba(0), &NEW).unwrap();
    dev
}

#[test]
fn reads_see_unflushed_writes() {
    let mut dev = device_with_pending_write();
    assert_eq!(dev.read_sector(Lba(0)).unwrap(), NEW);
    assert_eq!(dev.image()[..SECTOR], OLD);
    assert_eq!(dev.pending_len(), 1);
}

#[test]
fn flush_makes_writes_durable() {
    let mut dev = device_with_pending_write();
    dev.flush().unwrap();
    assert_eq!(dev.pending_len(), 0);
    let dev = dev.crash(&[Fate::Dropped]);
    assert_eq!(dev.image()[..SECTOR], NEW);
}

#[test]
fn crash_applies_each_fate() {
    let sector0 = |fate| device_with_pending_write().crash(&[fate]).image()[..SECTOR].to_vec();

    assert_eq!(sector0(Fate::Kept), NEW);
    assert_eq!(sector0(Fate::Dropped), OLD);
    assert_eq!(sector0(Fate::Garbage(7)), garbage(7));

    let torn = sector0(Fate::TornPrefix(100));
    assert_eq!(torn[..100], NEW[..100]);
    assert_eq!(torn[100..], OLD[100..]);

    let torn = sector0(Fate::TornSuffix(100));
    assert_eq!(torn[..100], OLD[..100]);
    assert_eq!(torn[100..], NEW[100..]);

    let torn = sector0(Fate::TornWindow(8, 16));
    assert_eq!(torn[..8], OLD[..8]);
    assert_eq!(torn[8..16], NEW[8..16]);
    assert_eq!(torn[16..], OLD[16..]);
    assert_eq!(sector0(Fate::TornWindow(600, 9)), OLD, "an empty window");

    let mixed = sector0(Fate::Scattered(5));
    assert!(mixed.iter().all(|b| *b == OLD[0] || *b == NEW[0]));
    assert!(mixed.contains(&OLD[0]) && mixed.contains(&NEW[0]));
}

#[test]
fn crash_leaves_other_sectors_alone() {
    let mut dev = SimDevice::blank(1);
    dev.write_sector(Lba(1), &OLD).unwrap();
    dev.flush().unwrap();
    dev.write_sector(Lba(0), &NEW).unwrap();
    let dev = dev.crash(&[Fate::Garbage(1)]);
    assert_eq!(dev.image()[SECTOR..], OLD);
}

#[test]
fn crash_cycles_fates_over_pending_writes_and_defaults_to_dropped() {
    let pending = || {
        let mut dev = SimDevice::blank(2);
        for lba in 0..4 {
            dev.write_sector(Lba(lba), &NEW).unwrap();
        }
        dev
    };
    let kept: Vec<bool> = pending()
        .crash(&[Fate::Kept, Fate::Dropped])
        .image()
        .chunks(SECTOR)
        .map(|sector| sector == NEW)
        .collect();
    assert_eq!(kept, [true, false, true, false]);
    assert!(pending().crash(&[]).image().iter().all(|b| *b == 0));
}

#[test]
fn power_cut_leaves_the_in_flight_write_pending_and_kills_the_device() {
    let mut dev = SimDevice::blank(1);
    dev.cut_power_after(1);
    assert_eq!(dev.write_sector(Lba(0), &OLD), Ok(()));
    assert_eq!(dev.write_sector(Lba(1), &NEW), Err(DevError::Io));
    assert!(dev.is_dead());
    assert_eq!(dev.pending_len(), 2);
    assert_eq!(dev.flush(), Err(DevError::Io));
    assert_eq!(dev.read_sector(Lba(0)), Err(DevError::Io));
    assert_eq!(dev.write_sector(Lba(0), &NEW), Err(DevError::Io));
    assert_eq!(dev.pending_len(), 2, "a dead device accepts nothing");

    let dev = dev.crash(&[Fate::Kept]);
    assert!(!dev.is_dead());
    assert_eq!(dev.image()[..SECTOR], OLD);
    assert_eq!(dev.image()[SECTOR..], NEW);
}

#[test]
fn power_cut_during_a_flush_makes_nothing_durable() {
    let mut dev = SimDevice::blank(1);
    dev.cut_power_after(1);
    dev.write_sector(Lba(0), &NEW).unwrap();
    assert_eq!(dev.flush(), Err(DevError::Io));
    assert!(dev.image().iter().all(|b| *b == 0));
    assert_eq!(dev.pending_len(), 1);
}

#[test]
fn injected_faults_fail_once() {
    let mut dev = SimDevice::blank(1);
    dev.inject(Fault::Read(1));
    dev.inject(Fault::Write(0));
    dev.inject(Fault::Flush(0));

    assert!(dev.read_sector(Lba(0)).is_ok());
    assert_eq!(dev.read_sector(Lba(0)), Err(DevError::Io));
    assert!(dev.read_sector(Lba(0)).is_ok());

    assert_eq!(dev.write_sector(Lba(0), &NEW), Err(DevError::Io));
    assert_eq!(dev.pending_len(), 1, "a failed write is still pending");
    let half = dev.read_sector(Lba(0)).unwrap();
    assert_eq!(half[..SECTOR / 2], NEW[..SECTOR / 2]);
    assert!(half[SECTOR / 2..].iter().all(|b| *b == 0));

    assert_eq!(dev.flush(), Err(DevError::Io));
    assert_eq!(dev.pending_len(), 1, "a failed flush makes nothing durable");
    assert_eq!(dev.flush(), Ok(()));
    assert!(!dev.is_dead());
}

#[test]
fn out_of_range_requests_are_refused_and_counted() {
    let mut dev = SimDevice::blank(2);
    assert_eq!(dev.sectors(), 4);
    assert_eq!(dev.read_sector(Lba(4)), Err(DevError::OutOfRange(Lba(4))));
    assert_eq!(
        dev.write_sector(Lba(9), &NEW),
        Err(DevError::OutOfRange(Lba(9)))
    );
    assert_eq!(dev.out_of_range_requests(), 2);
    assert_eq!(dev.pending_len(), 0);
}

#[test]
fn request_log_records_everything_in_order() {
    let mut dev = SimDevice::blank(2);
    dev.read_sector(Lba(3)).unwrap();
    dev.write_sector(Lba(2), &NEW).unwrap();
    dev.flush().unwrap();
    assert_eq!(dev.ops(), [Op::Read(3), Op::Write(2), Op::Flush]);
    assert_eq!(dev.written_lbas(), [2]);
    assert_eq!(dev.mutation_count(), 2);
    assert_eq!(dev.slot_of(1), SlotId::A);
    assert_eq!(dev.slot_of(2), SlotId::B);
    assert_eq!(dev.slot_start(SlotId::B), 2);
    dev.clear_ops();
    assert!(dev.ops().is_empty());
}

#[test]
fn outside_damage_changes_durable_bytes() {
    let mut dev = SimDevice::blank(1);
    dev.overwrite(10, &[1, 2, 3]);
    dev.flip_bit(0, 7);
    assert_eq!(dev.image()[10..13], [1, 2, 3]);
    assert_eq!(dev.image()[0], 0x80);
    assert_eq!(dev.reboot().image()[0], 0x80);
}

fn sample(epoch: u64) -> CheckpointImage {
    CheckpointImage {
        epoch: Epoch(epoch),
        cells: vec![(CellId(1), vec![0xAA; 3]), (CellId(9), Vec::new())],
    }
}

#[test]
fn oracle_decodes_what_it_encodes() {
    let bytes = oracle::encode(&sample(4));
    assert_eq!(bytes.len(), SECTOR + (16 + 3) + 16);
    assert_eq!(oracle::decode(&bytes), Some(sample(4)));
    assert_eq!(oracle::decode(&bytes[..bytes.len() - 1]), None);
    assert_eq!(oracle::decode(&[0; 2 * SECTOR]), None);
}

#[test]
fn oracle_recover_prefers_the_higher_epoch_and_slot_a_on_a_tie() {
    let device = |a: Option<u64>, b: Option<u64>| {
        let mut image = vec![0u8; 4 * SECTOR];
        for (start, epoch) in [(0, a), (2 * SECTOR, b)] {
            if let Some(epoch) = epoch {
                let bytes = oracle::encode(&sample(epoch));
                image[start..start + bytes.len()].copy_from_slice(&bytes);
            }
        }
        oracle::recover(&image, 2)
    };
    assert_eq!(device(None, None), None);
    assert_eq!(device(Some(3), None), Some((SlotId::A, sample(3))));
    assert_eq!(device(None, Some(3)), Some((SlotId::B, sample(3))));
    assert_eq!(device(Some(3), Some(4)), Some((SlotId::B, sample(4))));
    assert_eq!(device(Some(5), Some(4)), Some((SlotId::A, sample(5))));
    assert_eq!(device(Some(4), Some(4)), Some((SlotId::A, sample(4))));
}

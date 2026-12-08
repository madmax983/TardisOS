//! `commit_exec` and `recover_exec` without crashes: the happy path, the boundaries,
//! the rejected requests and the order of the commit protocol.

use tardis_slot::{
    commit_exec, recover_exec, BlockDevice, CellId, CheckpointImage, Epoch, SlotError, SlotId,
};

use crate::driver::{device_with, patterned, recovered};
use crate::oracle;
use crate::sim::{Op, SimDevice, SECTOR};

const SLOT_SECTORS: u64 = 4;

/// Payload bytes a slot of `SLOT_SECTORS` sectors can hold.
const CAPACITY: usize = 3 * SECTOR;

fn image_of(epoch: u64, cells: Vec<(u64, Vec<u8>)>) -> CheckpointImage {
    CheckpointImage {
        epoch: Epoch(epoch),
        cells: cells
            .into_iter()
            .map(|(id, value)| (CellId(id), value))
            .collect(),
    }
}

/// One cell whose encoding is exactly `payload_len` bytes of payload.
fn image_with_payload_len(epoch: u64, payload_len: usize) -> CheckpointImage {
    image_of(epoch, vec![(1, vec![0x5A; payload_len - 16])])
}

// ---- happy path ----

#[test]
fn blank_device_has_no_valid_checkpoint() {
    let mut dev = SimDevice::blank(SLOT_SECTORS);
    assert_eq!(recover_exec(&mut dev), Ok(None));
}

#[test]
fn first_ever_commit_lands_in_slot_a() {
    let mut dev = SimDevice::blank(SLOT_SECTORS);
    assert_eq!(commit_exec(&mut dev, &patterned(1)), Ok(()));
    assert_eq!(recover_exec(&mut dev), Ok(Some((SlotId::A, patterned(1)))));
    assert!(dev
        .written_lbas()
        .iter()
        .all(|lba| dev.slot_of(*lba) == SlotId::A));

    let mut dev = dev.reboot();
    assert_eq!(recover_exec(&mut dev), Ok(Some((SlotId::A, patterned(1)))));
    assert!(dev.slot_image(SlotId::B).iter().all(|b| *b == 0));
}

#[test]
fn commits_alternate_between_the_slots() {
    let mut dev = SimDevice::blank(SLOT_SECTORS);
    let slots = [SlotId::A, SlotId::B, SlotId::A, SlotId::B, SlotId::A];
    for (epoch, slot) in (1..).zip(slots) {
        assert_eq!(commit_exec(&mut dev, &patterned(epoch)), Ok(()));
        assert_eq!(recovered(&mut dev), Some((slot, patterned(epoch))));
        dev = dev.reboot();
        assert_eq!(recovered(&mut dev), Some((slot, patterned(epoch))));
        if epoch > 1 {
            // The previous checkpoint is still intact in the other slot.
            assert_eq!(
                oracle::decode(dev.slot_image(slot.other())),
                Some(patterned(epoch - 1))
            );
        }
    }
}

#[test]
fn recovery_matches_the_oracle_after_every_commit() {
    let mut dev = SimDevice::blank(SLOT_SECTORS);
    for epoch in 1..=6 {
        commit_exec(&mut dev, &patterned(epoch)).unwrap();
        assert_eq!(
            recovered(&mut dev),
            oracle::recover(dev.image(), SLOT_SECTORS)
        );
    }
}

#[test]
fn recovery_is_read_only_and_repeatable() {
    let mut dev = device_with(SLOT_SECTORS, &[patterned(1), patterned(2)]);
    let before = dev.image().to_vec();
    let first = recover_exec(&mut dev);
    let second = recover_exec(&mut dev);
    assert_eq!(first, Ok(Some((SlotId::B, patterned(2)))));
    assert_eq!(first, second);
    assert!(dev.ops().iter().all(|op| matches!(op, Op::Read(_))));
    assert_eq!(dev.image(), before);
    assert_eq!(dev.out_of_range_requests(), 0);
}

#[test]
fn epochs_may_skip_ahead() {
    let mut dev = device_with(SLOT_SECTORS, &[patterned(1)]);
    assert_eq!(commit_exec(&mut dev, &patterned(40)), Ok(()));
    assert_eq!(recovered(&mut dev), Some((SlotId::B, patterned(40))));
}

#[test]
fn the_same_store_can_be_committed_at_successive_epochs() {
    let store = vec![(1, b"unchanged".to_vec())];
    let mut dev = SimDevice::blank(SLOT_SECTORS);
    for epoch in 1..=4 {
        commit_exec(&mut dev, &image_of(epoch, store.clone())).unwrap();
        dev = dev.reboot();
        assert_eq!(epoch, oracle::epoch_of(&recovered(&mut dev)));
    }
}

/// The storage half of "two runs from the same image produce identical slot bytes".
#[test]
fn equal_commit_sequences_give_byte_identical_devices() {
    let run = || device_with(SLOT_SECTORS, &[patterned(1), patterned(2), patterned(3)]);
    assert_eq!(run().image(), run().image());
}

// ---- protocol ----

/// Flush, payload, flush, header, flush: the header is the last write, it is written
/// only once the payload is durable, and nothing is acknowledged before the final
/// flush.
#[test]
fn commit_follows_the_protocol_order() {
    let mut dev = device_with(SLOT_SECTORS, &[patterned(1), patterned(2)]);
    let next = patterned(3);
    assert_eq!(commit_exec(&mut dev, &next), Ok(()));
    assert_eq!(
        dev.pending_len(),
        0,
        "acknowledged with writes still unflushed"
    );
    assert_eq!(dev.out_of_range_requests(), 0);

    let header_lba = dev.slot_start(SlotId::A);
    assert_eq!(
        dev.ops().iter().find(|op| !matches!(op, Op::Read(_))),
        Some(&Op::Flush),
        "a commit flushes before its first write"
    );
    let mutations: Vec<Op> = dev
        .ops()
        .iter()
        .copied()
        .filter(|op| !matches!(op, Op::Read(_)))
        .collect();
    let [.., before_header, Op::Write(last_write), Op::Flush] = mutations.as_slice() else {
        panic!("commit must end with a write and a flush, got {mutations:?}");
    };
    assert_eq!(
        *last_write, header_lba,
        "the header sector is the commit point"
    );
    assert_eq!(
        *before_header,
        Op::Flush,
        "the payload must be durable before the header"
    );

    // The payload was written to the target's payload sectors: two of them here.
    let payload_lbas: Vec<u64> = dev
        .written_lbas()
        .into_iter()
        .filter(|lba| *lba != header_lba)
        .collect();
    assert!(payload_lbas.contains(&(header_lba + 1)));
    assert!(payload_lbas.contains(&(header_lba + 2)));
    assert_eq!(oracle::decode(dev.slot_image(SlotId::A)), Some(next));
}

/// The exact requests of a commit, by what the target's header sector holds: zeros (a
/// blank device), a stale checkpoint (the usual case), or a header that passes the
/// header checks over a damaged payload. A new header is only ever written over a
/// header sector that durably holds zeros.
#[test]
fn the_header_sector_is_zeroed_before_a_new_header_is_written() {
    let mutations = |dev: &SimDevice| -> Vec<Op> {
        dev.ops()
            .iter()
            .copied()
            .filter(|op| !matches!(op, Op::Read(_)))
            .collect()
    };
    let (w, f) = (Op::Write, Op::Flush);

    let mut blank = SimDevice::blank(SLOT_SECTORS);
    assert_eq!(commit_exec(&mut blank, &patterned(1)), Ok(()));
    assert_eq!(mutations(&blank), [f, w(1), w(2), f, w(0), f]);

    let mut stale = device_with(SLOT_SECTORS, &[patterned(1), patterned(2)]);
    assert_eq!(commit_exec(&mut stale, &patterned(3)), Ok(()));
    assert_eq!(mutations(&stale), [f, w(0), w(1), w(2), f, w(0), f]);

    let mut leftover = device_with(SLOT_SECTORS, &[patterned(1), patterned(2), patterned(3)]);
    leftover.flip_bit(SECTOR + 30, 2);
    assert_eq!(recovered(&mut leftover), Some((SlotId::B, patterned(2))));
    leftover.clear_ops();
    assert_eq!(commit_exec(&mut leftover, &patterned(4)), Ok(()));
    assert_eq!(mutations(&leftover), [f, w(0), f, w(1), w(2), f, w(0), f]);
    assert_eq!(
        recovered(&mut leftover.reboot()),
        Some((SlotId::A, patterned(4)))
    );
}

#[test]
fn commit_never_writes_the_slot_recovery_would_choose() {
    let mut dev = device_with(SLOT_SECTORS, &[patterned(1)]);
    for epoch in 2..=5 {
        let good = recovered(&mut dev).unwrap().0;
        dev.clear_ops();
        commit_exec(&mut dev, &patterned(epoch)).unwrap();
        let written = dev.written_lbas();
        assert!(!written.is_empty());
        assert!(
            written.iter().all(|lba| dev.slot_of(*lba) == good.other()),
            "epoch {epoch}"
        );
    }
}

#[test]
fn the_last_payload_sector_is_zero_padded() {
    // A long checkpoint in slot A, then a short one over it.
    let long = image_with_payload_len(1, CAPACITY);
    let short = image_of(3, vec![(1, b"short".to_vec())]);
    let dev = device_with(SLOT_SECTORS, &[long, patterned(2), short.clone()]);

    let slot = dev.slot_image(SlotId::A);
    let end = oracle::encode(&short).len();
    assert_eq!(slot[..end], oracle::encode(&short));
    assert!(
        slot[end..2 * SECTOR].iter().all(|b| *b == 0),
        "padding after the payload"
    );
    assert_eq!(oracle::decode(slot), Some(short));
}

#[test]
fn stale_bytes_of_a_longer_checkpoint_do_not_leak_into_a_shorter_one() {
    let long = image_with_payload_len(1, CAPACITY);
    let short = image_of(3, vec![(7, vec![1, 2, 3])]);
    let mut dev = device_with(SLOT_SECTORS, &[long, patterned(2), short.clone()]).reboot();
    assert_eq!(recovered(&mut dev), Some((SlotId::A, short)));
}

// ---- boundaries ----

#[test]
fn empty_store_commits_and_recovers() {
    let empty = image_of(1, Vec::new());
    let mut dev = device_with(SLOT_SECTORS, std::slice::from_ref(&empty)).reboot();
    assert_eq!(recovered(&mut dev), Some((SlotId::A, empty)));

    // And over a non-empty checkpoint in the same slot.
    let empty = image_of(3, Vec::new());
    let mut dev = device_with(SLOT_SECTORS, &[patterned(1), patterned(2), empty.clone()]).reboot();
    assert_eq!(recovered(&mut dev), Some((SlotId::A, empty)));
}

#[test]
fn a_payload_that_fills_the_slot_exactly_fits() {
    let full_a = image_with_payload_len(1, CAPACITY);
    let full_b = image_with_payload_len(2, CAPACITY);
    let mut dev = device_with(SLOT_SECTORS, &[full_a, full_b.clone()]).reboot();
    assert_eq!(recovered(&mut dev), Some((SlotId::B, full_b)));
    assert_eq!(dev.out_of_range_requests(), 0);
}

#[test]
fn a_payload_one_byte_too_large_is_rejected_before_any_write() {
    let mut dev = device_with(SLOT_SECTORS, &[patterned(1)]);
    let too_large = image_with_payload_len(2, CAPACITY + 1);
    assert_eq!(
        commit_exec(&mut dev, &too_large),
        Err(SlotError::TooLarge {
            needed: 4 * 512 + 1,
            available: 4 * 512
        })
    );
    assert_eq!(dev.mutation_count(), 0);
    assert_eq!(recovered(&mut dev), Some((SlotId::A, patterned(1))));
}

#[test]
fn the_smallest_device_holds_only_the_empty_store() {
    let mut dev = SimDevice::blank(1);
    assert_eq!(dev.geometry().slot_sectors, 1);
    assert_eq!(recover_exec(&mut dev), Ok(None));
    assert_eq!(
        commit_exec(&mut dev, &image_of(1, vec![(1, Vec::new())])),
        Err(SlotError::TooLarge {
            needed: 512 + 16,
            available: 512
        })
    );
    assert_eq!(dev.mutation_count(), 0);

    for (epoch, slot) in [(1, SlotId::A), (2, SlotId::B), (3, SlotId::A)] {
        let empty = image_of(epoch, Vec::new());
        assert_eq!(commit_exec(&mut dev, &empty), Ok(()));
        assert_eq!(recovered(&mut dev), Some((slot, empty)));
    }
    assert_eq!(dev.out_of_range_requests(), 0);
}

#[test]
fn a_large_device_uses_its_whole_slot() {
    let slot_sectors = 64;
    let payload = 63 * SECTOR;
    let big = image_with_payload_len(2, payload);
    let mut dev = device_with(slot_sectors, &[patterned(1), big.clone()]).reboot();
    assert_eq!(recovered(&mut dev), Some((SlotId::B, big)));
    assert_eq!(
        commit_exec(&mut dev, &image_with_payload_len(3, payload + 1)),
        Err(SlotError::TooLarge {
            needed: 64 * 512 + 1,
            available: 64 * 512
        })
    );
}

/// Epoch jumps are allowed, so `u64::MAX` is terminal: after it every commit is refused
/// and the checkpoint stays recoverable.
#[test]
fn the_highest_epoch_can_be_committed_and_nothing_after_it() {
    let mut dev = device_with(SLOT_SECTORS, &[patterned(1)]);
    assert_eq!(commit_exec(&mut dev, &patterned(u64::MAX)), Ok(()));
    assert_eq!(recovered(&mut dev), Some((SlotId::B, patterned(u64::MAX))));
    dev.clear_ops();
    assert_eq!(
        commit_exec(&mut dev, &patterned(u64::MAX)),
        Err(SlotError::EpochNotNewer {
            recovered: Epoch(u64::MAX),
            requested: Epoch(u64::MAX)
        })
    );
    assert_eq!(
        commit_exec(&mut dev, &patterned(5)),
        Err(SlotError::EpochNotNewer {
            recovered: Epoch(u64::MAX),
            requested: Epoch(5)
        })
    );
    assert_eq!(dev.mutation_count(), 0);
    assert_eq!(
        recovered(&mut dev.reboot()),
        Some((SlotId::B, patterned(u64::MAX)))
    );
}

// ---- rejected requests ----

#[test]
fn an_epoch_that_is_not_newer_is_rejected_before_any_write() {
    let mut dev = device_with(SLOT_SECTORS, &[patterned(1), patterned(5)]);
    for requested in [5, 4, 1] {
        assert_eq!(
            commit_exec(&mut dev, &patterned(requested)),
            Err(SlotError::EpochNotNewer {
                recovered: Epoch(5),
                requested: Epoch(requested)
            })
        );
    }
    assert_eq!(dev.mutation_count(), 0);
    assert_eq!(recovered(&mut dev), Some((SlotId::B, patterned(5))));
}

#[test]
fn epoch_zero_is_rejected_before_any_write() {
    let mut blank = SimDevice::blank(SLOT_SECTORS);
    assert_eq!(
        commit_exec(&mut blank, &patterned(0)),
        Err(SlotError::ZeroEpoch)
    );
    assert_eq!(blank.mutation_count(), 0);

    let mut dev = device_with(SLOT_SECTORS, &[patterned(1)]);
    assert_eq!(
        commit_exec(&mut dev, &patterned(0)),
        Err(SlotError::ZeroEpoch)
    );
    assert_eq!(dev.mutation_count(), 0);
}

#[test]
fn cells_out_of_order_are_rejected_before_any_write() {
    let mut dev = device_with(SLOT_SECTORS, &[patterned(1)]);
    let descending = image_of(2, vec![(2, vec![1]), (1, vec![2])]);
    let duplicate = image_of(2, vec![(2, vec![1]), (2, vec![1])]);
    for image in [descending, duplicate] {
        assert_eq!(
            commit_exec(&mut dev, &image),
            Err(SlotError::CellsNotAscending)
        );
    }
    assert_eq!(dev.mutation_count(), 0);
    assert_eq!(recovered(&mut dev), Some((SlotId::A, patterned(1))));
}

#[test]
fn a_rejected_commit_does_not_block_the_next_one() {
    let mut dev = device_with(SLOT_SECTORS, &[patterned(1)]);
    assert!(commit_exec(&mut dev, &patterned(1)).is_err());
    assert!(commit_exec(&mut dev, &image_with_payload_len(2, CAPACITY + 1)).is_err());
    assert_eq!(commit_exec(&mut dev, &patterned(2)), Ok(()));
    assert_eq!(recovered(&mut dev), Some((SlotId::B, patterned(2))));
}

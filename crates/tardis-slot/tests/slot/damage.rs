//! Damage from outside the crash model: bytes of a slot overwritten or flipped while
//! the machine is off. Damage to one slot must leave the other one usable; damage to
//! both must be reported as "no valid checkpoint", never as invented state.

use proptest::prelude::*;
use tardis_slot::{commit_exec, recover_exec, CheckpointImage, Epoch, SlotId};

use crate::driver::{device_with, patterned, recovered};
use crate::oracle::{self, Recovered};
use crate::sim::{garbage, Fate, SimDevice, SECTOR};

const SLOT_SECTORS: u64 = 4;
const SLOT_BYTES: usize = 4 * SECTOR;

/// Slot A holds epoch 3 and slot B epoch 2, or the other way round.
fn two_checkpoints(newer: SlotId) -> SimDevice {
    match newer {
        SlotId::A => device_with(SLOT_SECTORS, &[patterned(1), patterned(2), patterned(3)]),
        SlotId::B => device_with(SLOT_SECTORS, &[patterned(2), patterned(3)]),
    }
}

const fn slot_offset(slot: SlotId) -> usize {
    match slot {
        SlotId::A => 0,
        SlotId::B => SLOT_BYTES,
    }
}

/// Bytes of a slot that belong to its checkpoint: the header sector and the payload.
fn meaningful_len(image: &CheckpointImage) -> usize {
    oracle::encode(image).len()
}

fn slot_id() -> impl Strategy<Value = SlotId> {
    prop_oneof![Just(SlotId::A), Just(SlotId::B)]
}

/// A run of garbage sectors inside one slot: first sector and seed per sector.
fn sector_damage() -> impl Strategy<Value = (usize, Vec<u64>)> {
    (0usize..4).prop_flat_map(|first| {
        (
            Just(first),
            prop::collection::vec(any::<u64>(), 1..=4 - first),
        )
    })
}

fn damage_sectors(dev: &mut SimDevice, slot: SlotId, first: usize, seeds: &[u64]) {
    for (i, seed) in seeds.iter().enumerate() {
        dev.overwrite(slot_offset(slot) + (first + i) * SECTOR, &garbage(*seed));
    }
}

// ---- one slot damaged ----

#[test]
fn a_zeroed_or_garbage_header_in_the_newer_slot_falls_back_to_the_older() {
    for newer in [SlotId::A, SlotId::B] {
        for header in [[0u8; SECTOR], garbage(3), [0xFF; SECTOR]] {
            let mut dev = two_checkpoints(newer);
            dev.overwrite(slot_offset(newer), &header);
            assert_eq!(
                recover_exec(&mut dev),
                Ok(Some((newer.other(), patterned(2))))
            );
        }
    }
}

#[test]
fn a_damaged_payload_in_the_newer_slot_falls_back_to_the_older() {
    for newer in [SlotId::A, SlotId::B] {
        let last = meaningful_len(&patterned(3)) - 1;
        for at in [SECTOR, SECTOR + 1, 2 * SECTOR, last] {
            let mut dev = two_checkpoints(newer);
            dev.flip_bit(slot_offset(newer) + at, 0);
            assert_eq!(
                recover_exec(&mut dev),
                Ok(Some((newer.other(), patterned(2)))),
                "byte {at}"
            );
        }
    }
}

#[test]
fn damage_past_the_payload_is_ignored() {
    let mut dev = two_checkpoints(SlotId::A);
    let unused = meaningful_len(&patterned(3));
    dev.overwrite(unused, &vec![0xFF; SLOT_BYTES - unused]);
    assert_eq!(recover_exec(&mut dev), Ok(Some((SlotId::A, patterned(3)))));
}

#[test]
fn a_device_with_one_slot_wiped_still_recovers() {
    for wiped in [SlotId::A, SlotId::B] {
        let mut dev = two_checkpoints(SlotId::A);
        dev.overwrite(slot_offset(wiped), &[0; SLOT_BYTES]);
        let survivor = if wiped == SlotId::A {
            patterned(2)
        } else {
            patterned(3)
        };
        assert_eq!(recover_exec(&mut dev), Ok(Some((wiped.other(), survivor))));
    }
}

/// Recovery is a function of the two slots: it follows the checkpoints when the slot
/// contents trade places, and prefers slot A when both hold the same epoch.
#[test]
fn recovery_depends_only_on_slot_contents() {
    let dev = two_checkpoints(SlotId::A);
    let (a, b) = dev.image().split_at(SLOT_BYTES);

    let mut swapped = SimDevice::from_image(SLOT_SECTORS, [b, a].concat());
    assert_eq!(
        recover_exec(&mut swapped),
        Ok(Some((SlotId::B, patterned(3))))
    );

    let mut twins = SimDevice::from_image(SLOT_SECTORS, [a, a].concat());
    assert_eq!(
        recover_exec(&mut twins),
        Ok(Some((SlotId::A, patterned(3))))
    );
}

// ---- both slots damaged ----

#[test]
fn damage_to_both_slots_is_no_valid_checkpoint() {
    let damages: [fn(&mut SimDevice, SlotId); 4] = [
        |dev, slot| dev.overwrite(slot_offset(slot), &[0; SECTOR]),
        |dev, slot| dev.overwrite(slot_offset(slot), &garbage(9)),
        |dev, slot| dev.flip_bit(slot_offset(slot) + 9, 3),
        |dev, slot| dev.flip_bit(slot_offset(slot) + SECTOR + 20, 6),
    ];
    for damage_a in damages {
        for damage_b in damages {
            let mut dev = two_checkpoints(SlotId::B);
            damage_a(&mut dev, SlotId::A);
            damage_b(&mut dev, SlotId::B);
            assert_eq!(recover_exec(&mut dev), Ok(None));
        }
    }
}

#[test]
fn a_device_full_of_garbage_is_no_valid_checkpoint() {
    for fill in [0x00, 0xFF, 0x54] {
        let mut dev = SimDevice::from_image(SLOT_SECTORS, vec![fill; 2 * SLOT_BYTES]);
        assert_eq!(recover_exec(&mut dev), Ok(None));
    }
    let noise: Vec<u8> = (0..8).flat_map(garbage).collect();
    assert_eq!(
        recover_exec(&mut SimDevice::from_image(SLOT_SECTORS, noise)),
        Ok(None)
    );
}

// ---- committing after damage ----

#[test]
fn a_commit_after_damage_to_the_newer_slot_reuses_the_damaged_slot() {
    let mut dev = two_checkpoints(SlotId::A);
    dev.flip_bit(SECTOR + 3, 1);
    assert_eq!(recovered(&mut dev), Some((SlotId::B, patterned(2))));

    assert_eq!(commit_exec(&mut dev, &patterned(3)), Ok(()));
    assert!(dev
        .written_lbas()
        .iter()
        .all(|lba| dev.slot_of(*lba) == SlotId::A));
    assert_eq!(
        recovered(&mut dev.reboot()),
        Some((SlotId::A, patterned(3)))
    );
}

#[test]
fn a_commit_after_damage_to_both_slots_starts_over_in_slot_a() {
    let mut dev = two_checkpoints(SlotId::B);
    dev.flip_bit(10, 0);
    dev.flip_bit(SLOT_BYTES + 10, 0);
    assert_eq!(recover_exec(&mut dev), Ok(None));

    assert_eq!(commit_exec(&mut dev, &patterned(1)), Ok(()));
    assert_eq!(
        recovered(&mut dev.reboot()),
        Some((SlotId::A, patterned(1)))
    );
}

/// A header that passes every header check but announces a payload longer than the
/// slot can hold. Recovery ignores the slot, and the next commit clears that header
/// before it reuses the slot.
#[test]
fn a_valid_header_with_a_payload_length_past_the_slot_is_ignored() {
    let capacity = u64::try_from(SLOT_BYTES - SECTOR).unwrap();
    for (newer, older) in [(SlotId::A, SlotId::B), (SlotId::B, SlotId::A)] {
        for payload_len in [capacity + 1, capacity + 512, u64::MAX] {
            let mut dev = two_checkpoints(newer);
            let header = oracle::header_for(9, payload_len, &[]);
            dev.overwrite(slot_offset(newer), &header);
            assert_eq!(
                oracle::recover(dev.image(), SLOT_SECTORS),
                Some((older, patterned(2)))
            );
            assert_eq!(recovered(&mut dev), Some((older, patterned(2))));
            assert_eq!(dev.out_of_range_requests(), 0);

            dev.clear_ops();
            assert_eq!(commit_exec(&mut dev, &patterned(3)), Ok(()));
            assert!(dev
                .written_lbas()
                .iter()
                .all(|lba| dev.slot_of(*lba) == newer));
            assert_eq!(recovered(&mut dev.reboot()), Some((newer, patterned(3))));
        }
    }
}

/// Regression test for a hazard found while specifying the commit step.
///
/// Slot A's payload is damaged while its header for epoch 3 stays intact, so recovery
/// falls back to slot B at epoch 2. The next commit writes the same store at epoch 4
/// into slot A. Its payload sectors alone would bring the old epoch 3 header back to
/// life, and a crash before the new header lands would then recover epoch 3: neither
/// the pre-commit checkpoint nor the new one. A commit must not let a leftover header
/// validate against the payload it is writing.
#[test]
fn a_leftover_header_is_never_revived_by_the_next_payload() {
    let start = {
        let mut dev = two_checkpoints(SlotId::A);
        dev.flip_bit(SECTOR + 30, 2);
        dev
    };
    let pre: Recovered = Some((SlotId::B, patterned(2)));
    let next = CheckpointImage {
        epoch: Epoch(4),
        cells: patterned(3).cells,
    };
    let committed: Recovered = Some((SlotId::A, next.clone()));
    assert_eq!(recovered(&mut start.clone()), pre);

    let mut uninterrupted = start.clone();
    assert_eq!(commit_exec(&mut uninterrupted, &next), Ok(()));
    let steps = uninterrupted.mutation_count();
    assert_eq!(recovered(&mut uninterrupted.reboot()), committed);

    for cut in 0..steps {
        for fate in [
            Fate::Kept,
            Fate::Dropped,
            Fate::TornPrefix(8),
            Fate::TornPrefix(300),
        ] {
            let mut dev = start.clone();
            dev.cut_power_after(cut);
            assert!(commit_exec(&mut dev, &next).is_err());
            let post = recovered(&mut dev.crash(&[fate]));
            assert!(
                post == pre || post == committed,
                "power cut after {cut} of {steps}, {fate:?}: recovered {post:?}"
            );
        }
    }
}

// ---- properties ----

proptest! {
    /// "Torn target slot": garbage over any sector range of the older slot. Boot
    /// resumes from the newer slot, unchanged.
    #[test]
    fn damage_to_the_older_slot_leaves_the_newer_checkpoint(
        newer in slot_id(),
        (first, seeds) in sector_damage(),
    ) {
        let mut dev = two_checkpoints(newer);
        damage_sectors(&mut dev, newer.other(), first, &seeds);
        prop_assert_eq!(recover_exec(&mut dev), Ok(Some((newer, patterned(3)))));
    }

    /// "Damaged latest slot": any single flipped bit in the header or payload of the
    /// newer slot. Boot resumes from the older slot's epoch.
    #[test]
    fn any_flipped_bit_in_the_newer_slot_falls_back_to_the_older(
        newer in slot_id(),
        at in any::<prop::sample::Index>(),
        bit in 0u8..8,
    ) {
        let mut dev = two_checkpoints(newer);
        let at = at.index(meaningful_len(&patterned(3)));
        dev.flip_bit(slot_offset(newer) + at, bit);
        prop_assert_eq!(
            recover_exec(&mut dev),
            Ok(Some((newer.other(), patterned(2)))),
            "bit {} of slot byte {}", bit, at
        );
    }

    /// Whatever happens to one slot, boot finds a checkpoint, it is one of the two
    /// that were committed, and it is the one the oracle picks.
    #[test]
    fn damage_to_one_slot_never_prevents_recovery(
        newer in slot_id(),
        damaged in slot_id(),
        (first, seeds) in sector_damage(),
        flips in prop::collection::vec((0..SLOT_BYTES, 0u8..8), 0..4),
    ) {
        let mut dev = two_checkpoints(newer);
        damage_sectors(&mut dev, damaged, first, &seeds);
        for (at, bit) in flips {
            dev.flip_bit(slot_offset(damaged) + at, bit);
        }
        let found = recover_exec(&mut dev);
        prop_assert_eq!(&found, &Ok(oracle::recover(dev.image(), SLOT_SECTORS)));
        let (slot, image) = found.unwrap().expect("one slot is intact");
        if slot == damaged {
            // Only possible when the damage missed every byte of the checkpoint.
            prop_assert_eq!(slot, newer);
            prop_assert_eq!(image, patterned(3));
        } else if damaged == newer {
            prop_assert_eq!(image, patterned(2));
        } else {
            prop_assert_eq!(image, patterned(3));
        }
    }

    /// "Both slots damaged": a flipped bit in each checkpoint. Never a resume.
    #[test]
    fn damage_to_both_slots_never_recovers_anything(
        newer in slot_id(),
        at_a in any::<prop::sample::Index>(),
        at_b in any::<prop::sample::Index>(),
        bit in 0u8..8,
    ) {
        let mut dev = two_checkpoints(newer);
        let len = meaningful_len(&patterned(3));
        dev.flip_bit(at_a.index(len), bit);
        dev.flip_bit(SLOT_BYTES + at_b.index(len), bit);
        prop_assert_eq!(recover_exec(&mut dev), Ok(None));
    }
}

//! The arena after the slots: the slot code never writes it, a crash during a commit
//! leaves it as it was, and what recovery returns does not depend on it.
//!
//! These are the test-level counterparts of the frame that `tardis_slot::refine`
//! proves for Milestone 1 (`arena_kept`, `spares_arena`, `lemma_decode_ignores_arena`).

use tardis_slot::{commit_exec, recover_exec, BlockDevice, DevError, Lba, SlotError, SlotId};

use crate::driver::{device_with, patterned};
use crate::oracle::{self, raw_slot, Recovered};
use crate::sim::{garbage, Fate, Fault, SimDevice, SECTOR};

const SLOT_SECTORS: u64 = 4;
const ARENA_SECTORS: u64 = 6;

/// Arena bytes that are not zero and differ from sector to sector.
fn noisy_arena(sectors: u64) -> Vec<u8> {
    (0..sectors).flat_map(|i| garbage(0xA2E4 + i)).collect()
}

/// `dev`, which has no arena, with `arena` appended after its slots.
fn with_arena(dev: &SimDevice, arena: &[u8]) -> SimDevice {
    assert_eq!(dev.pending_len(), 0);
    assert_eq!(arena.len() % SECTOR, 0);
    let mut image = dev.image().to_vec();
    image.extend_from_slice(arena);
    let arena_sectors = u64::try_from(arena.len() / SECTOR).unwrap();
    SimDevice::from_image_with_arena(SLOT_SECTORS, arena_sectors, image)
}

/// The slot part of a device image.
fn slots_of(dev: &SimDevice) -> &[u8] {
    &dev.image()[..2 * dev.slot_bytes()]
}

#[test]
fn the_device_reports_its_arena_in_the_geometry() {
    let dev = SimDevice::blank_with_arena(SLOT_SECTORS, ARENA_SECTORS);
    let geometry = dev.geometry();
    assert_eq!(geometry.slot_sectors, SLOT_SECTORS);
    assert_eq!(geometry.arena_sectors, ARENA_SECTORS);
    assert_eq!(dev.sectors(), 2 * SLOT_SECTORS + ARENA_SECTORS);
    assert_eq!(SimDevice::blank(SLOT_SECTORS).geometry().arena_sectors, 0);
}

#[test]
fn arena_sectors_can_be_read_and_written_and_torn() {
    let mut dev = SimDevice::blank_with_arena(SLOT_SECTORS, ARENA_SECTORS);
    let last = Lba(2 * SLOT_SECTORS + ARENA_SECTORS - 1);
    let data = garbage(5);
    assert_eq!(dev.write_sector(last, &data), Ok(()));
    assert_eq!(dev.read_sector(last), Ok(data));
    assert_eq!(
        dev.read_sector(Lba(last.0 + 1)),
        Err(DevError::OutOfRange(Lba(last.0 + 1)))
    );
    let torn = dev.crash(&[Fate::TornPrefix(100)]);
    let arena = torn.arena_image();
    let at = (usize::try_from(ARENA_SECTORS).unwrap() - 1) * SECTOR;
    assert_eq!(arena[at..at + 100], data[..100]);
    assert!(arena[at + 100..].iter().all(|byte| *byte == 0));
}

/// An arena of length 0 is the device of Milestone 0, and no arena changes what the
/// slot code does: the same requests in the same order, and the same slot bytes.
#[test]
fn the_slot_protocol_does_not_depend_on_the_arena() {
    let images = [patterned(1), patterned(2), patterned(3)];
    let mut plain = SimDevice::blank(SLOT_SECTORS);
    let mut empty = SimDevice::blank_with_arena(SLOT_SECTORS, 0);
    let mut noisy = with_arena(&SimDevice::blank(SLOT_SECTORS), &noisy_arena(ARENA_SECTORS));
    for image in &images {
        for dev in [&mut plain, &mut empty, &mut noisy] {
            assert_eq!(commit_exec(dev, image), Ok(()));
        }
    }
    let recovered = recover_exec(&mut plain).unwrap();
    for dev in [&mut empty, &mut noisy] {
        assert_eq!(recover_exec(dev).unwrap(), recovered);
    }
    assert_eq!(empty.ops(), plain.ops());
    assert_eq!(noisy.ops(), plain.ops());
    assert_eq!(empty.image(), plain.image());
    assert_eq!(slots_of(&noisy), plain.image());
    assert_eq!(noisy.arena_image(), noisy_arena(ARENA_SECTORS));
}

#[test]
fn commits_never_touch_the_arena() {
    let arena = noisy_arena(ARENA_SECTORS);
    let mut dev = with_arena(&SimDevice::blank(SLOT_SECTORS), &arena);
    for epoch in 1..=5 {
        assert_eq!(commit_exec(&mut dev, &patterned(epoch)), Ok(()));
    }
    // A failed final flush, then a retry without a reboot.
    dev.inject(Fault::Flush(2));
    assert_eq!(
        commit_exec(&mut dev, &patterned(6)),
        Err(SlotError::Device(DevError::Io))
    );
    assert_eq!(commit_exec(&mut dev, &patterned(7)), Ok(()));
    let arena_start = dev.arena_start();
    assert!(dev.written_lbas().iter().all(|lba| *lba < arena_start));
    assert!(dev.ops().iter().all(|op| match op {
        crate::sim::Op::Read(lba) => *lba < arena_start,
        _ => true,
    }));
    assert_eq!(dev.arena_image(), arena);
}

/// Whatever the slots hold, the arena's contents do not change what recovery returns:
/// zeros, noise, or bytes that look exactly like a valid slot of a later epoch.
#[test]
fn recovery_ignores_the_arena() {
    let mut lookalike = raw_slot(99, &oracle::payload_of(&patterned(99).cells));
    lookalike.resize(usize::try_from(ARENA_SECTORS).unwrap() * SECTOR, 0);
    let arenas = [
        vec![0; usize::try_from(ARENA_SECTORS).unwrap() * SECTOR],
        noisy_arena(ARENA_SECTORS),
        lookalike,
    ];
    let starts = [
        SimDevice::blank(SLOT_SECTORS),
        device_with(SLOT_SECTORS, &[patterned(1)]),
        device_with(SLOT_SECTORS, &[patterned(1), patterned(2)]),
    ];
    for start in &starts {
        let expected: Recovered = recover_exec(&mut start.clone()).unwrap();
        for arena in &arenas {
            let mut dev = with_arena(start, arena);
            assert_eq!(recover_exec(&mut dev).unwrap(), expected);
            assert_eq!(dev.mutation_count(), 0, "recovery only reads");
        }
    }
}

/// A crash at every step of a commit, with tears of every kind, leaves the arena as it
/// was before the commit and recovers what the same crash recovers without an arena.
#[test]
fn a_crash_at_any_step_of_a_commit_leaves_the_arena_as_it_was() {
    let arena = noisy_arena(ARENA_SECTORS);
    let starts = [
        (SimDevice::blank(SLOT_SECTORS), patterned(1)),
        (device_with(SLOT_SECTORS, &[patterned(1)]), patterned(2)),
        (
            device_with(SLOT_SECTORS, &[patterned(1), patterned(2)]),
            patterned(3),
        ),
    ];
    let fates = [
        vec![Fate::Kept],
        vec![Fate::Dropped],
        vec![Fate::Garbage(3)],
        vec![Fate::TornPrefix(24)],
        vec![Fate::Scattered(1), Fate::Kept],
    ];
    for (plain, next) in &starts {
        let start = with_arena(plain, &arena);
        let mut probe = start.clone();
        probe.clear_ops();
        commit_exec(&mut probe, next).unwrap();
        let steps = probe.mutation_count();
        for cut in 0..=steps {
            for fate in &fates {
                let mut dev = start.clone();
                dev.cut_power_after(cut);
                let mut bare = plain.clone();
                bare.cut_power_after(cut);
                assert_eq!(commit_exec(&mut dev, next), commit_exec(&mut bare, next));
                let mut dev = dev.crash(fate);
                let mut bare = bare.crash(fate);
                let case = format!("epoch {}, cut {cut} of {steps}, {fate:?}", next.epoch);
                assert_eq!(dev.arena_image(), arena, "{case}: the arena changed");
                assert_eq!(slots_of(&dev), bare.image(), "{case}");
                assert_eq!(
                    recover_exec(&mut dev).unwrap(),
                    recover_exec(&mut bare).unwrap(),
                    "{case}"
                );
                if cut == steps {
                    assert_eq!(
                        recover_exec(&mut dev).unwrap(),
                        Some((
                            recover_exec(&mut plain.clone())
                                .unwrap()
                                .map_or(SlotId::A, |(slot, _)| slot.other()),
                            next.clone()
                        )),
                        "{case}"
                    );
                }
            }
        }
    }
}

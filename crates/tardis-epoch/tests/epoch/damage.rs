//! RED rows "Damaged block", "No epoch is whole" (on the host) and "Damaged slot, with
//! history": damage from outside the crash model is detected by the hashes in the root,
//! affects exactly the epochs that refer to the damaged block, and never passes for a
//! whole epoch.

use std::collections::BTreeSet;

use tardis_epoch::{
    read_epoch, recover_epoch, EpochError, Layout, Recovery, Snapshot, BLOCK_BYTES,
};
use tardis_slot::{recover_exec, Epoch, SlotId};

use crate::rig::{check_device, commit, device, layout, store, Oracle};
use crate::sim::{SimDevice, SECTOR};

/// K = 3, three cells, five commits: cell 0 never changes, cell 1 changes every time,
/// cell 2 every other time.
fn history() -> (Layout, SimDevice, Oracle) {
    let layout = layout(3, 3);
    let mut dev = device(&layout);
    let mut oracle = Oracle::default();
    let mut base = Snapshot::blank();
    for i in 1..=5u64 {
        commit(
            &mut dev,
            &layout,
            &mut base,
            &store(&layout, &[0, i, i / 2]),
            &mut oracle,
        )
        .unwrap();
    }
    (layout, dev.reboot(), oracle)
}

fn block_offset(dev: &SimDevice, block: u64) -> usize {
    usize::try_from(dev.arena_start()).unwrap() * SECTOR
        + usize::try_from(block).unwrap() * BLOCK_BYTES
}

#[test]
fn a_damaged_block_affects_exactly_the_epochs_that_refer_to_it() {
    let (layout, dev, mut oracle) = history();
    let root = check_device(&dev, &layout, &mut oracle).unwrap();
    let referenced: BTreeSet<u64> = root
        .entries()
        .iter()
        .flat_map(|e| e.cells.iter().map(|(_, r)| r.block.0))
        .collect();
    for block in 0..layout.blocks() {
        for offset in [0, 17, BLOCK_BYTES - 1] {
            let mut damaged = dev.clone();
            damaged.flip_bit(block_offset(&dev, block) + offset, 3);
            let mut whole = Vec::new();
            for entry in root.entries() {
                let refers = entry.cells.iter().any(|(_, r)| r.block.0 == block);
                match read_epoch(&mut damaged, &layout, &root, entry.epoch) {
                    Ok(snapshot) => {
                        assert!(!refers, "epoch {} refers to block {block}", entry.epoch);
                        assert_eq!(
                            snapshot.cells(),
                            oracle.attempted[&entry.epoch.0].as_slice()
                        );
                        whole.push(entry.epoch);
                    }
                    Err(EpochError::Damaged(d)) => {
                        assert!(
                            refers,
                            "epoch {} does not refer to block {block}",
                            entry.epoch
                        );
                        assert_eq!(d.epoch, entry.epoch);
                        assert_eq!(d.block.0, block);
                    }
                    Err(e) => panic!("unexpected error {e}"),
                }
            }
            if !referenced.contains(&block) {
                assert_eq!(
                    whole.len(),
                    root.entries().len(),
                    "a free block affects nothing"
                );
            }
            match recover_epoch(&mut damaged, &layout, None).unwrap() {
                Recovery::Resumed {
                    snapshot, skipped, ..
                } => {
                    assert_eq!(
                        Some(&snapshot.epoch()),
                        whole.last(),
                        "the newest whole epoch"
                    );
                    let skipped_epochs: Vec<Epoch> = skipped.iter().map(|d| d.epoch).collect();
                    let newer: Vec<Epoch> = root
                        .entries()
                        .iter()
                        .map(|e| e.epoch)
                        .filter(|e| *e > snapshot.epoch())
                        .rev()
                        .collect();
                    assert_eq!(
                        skipped_epochs, newer,
                        "every epoch skipped is reported, newest first"
                    );
                }
                Recovery::Damaged { damage, .. } => {
                    assert!(whole.is_empty());
                    assert_eq!(damage.len(), root.entries().len());
                }
                other => panic!("unexpected recovery {other:?}"),
            }
        }
    }
}

#[test]
fn damage_to_a_block_every_epoch_shares_leaves_no_epoch_whole() {
    let (layout, dev, mut oracle) = history();
    let root = check_device(&dev, &layout, &mut oracle).unwrap();
    // Cell 0 never changed: every epoch refers to the same block.
    let shared = root.entries()[0].cells[0].1.block.0;
    assert!(root
        .entries()
        .iter()
        .all(|e| e.cells[0].1.block.0 == shared));
    let mut damaged = dev.clone();
    damaged.flip_bit(block_offset(&dev, shared) + 100, 0);
    match recover_epoch(&mut damaged, &layout, None).unwrap() {
        Recovery::Damaged { damage, root } => {
            let epochs: Vec<Epoch> = damage.iter().map(|d| d.epoch).collect();
            let mut all: Vec<Epoch> = root.entries().iter().map(|e| e.epoch).collect();
            all.reverse();
            assert_eq!(epochs, all);
            assert!(damage.iter().all(|d| d.block.0 == shared));
        }
        other => panic!("no epoch is whole, yet {other:?}"),
    }
}

#[test]
fn a_named_epoch_that_is_damaged_gets_no_substitute() {
    let (layout, dev, mut oracle) = history();
    let root = check_device(&dev, &layout, &mut oracle).unwrap();
    // Cell 1 changes every time: the newest epoch's block for it is its own.
    let newest = root.entries().last().unwrap();
    let own = newest.cells[1].1.block.0;
    let mut damaged = dev.clone();
    damaged.flip_bit(block_offset(&dev, own), 7);
    match recover_epoch(&mut damaged, &layout, Some(newest.epoch)).unwrap() {
        Recovery::Damaged { damage, .. } => {
            assert_eq!(damage.len(), 1);
            assert_eq!(damage[0].epoch, newest.epoch);
            assert_eq!(damage[0].block.0, own);
        }
        other => panic!("a damaged named epoch resumed: {other:?}"),
    }
    // An older epoch still resumes when named, and the newest whole one when not.
    let older = root.entries()[1].epoch;
    assert!(matches!(
        recover_epoch(&mut damaged, &layout, Some(older)).unwrap(),
        Recovery::Resumed { ref snapshot, .. } if snapshot.epoch() == older
    ));
}

#[test]
fn damage_to_the_newer_slot_recovers_the_older_root_with_every_epoch() {
    let (layout, dev, mut oracle) = history();
    let mut probe = dev.clone();
    let (slot, image) = recover_exec(&mut probe).unwrap().unwrap();
    assert_eq!(image.epoch, Epoch(5));
    let start = match slot {
        SlotId::A => 0,
        SlotId::B => usize::try_from(layout.slot_sectors()).unwrap() * SECTOR,
    };
    let mut damaged = dev;
    damaged.flip_bit(start + 9, 1);
    // Damage is outside the crash model: the acknowledged epoch 5 is lost with its slot.
    oracle.acked.clear();
    let root = check_device(&damaged, &layout, &mut oracle).unwrap();
    let epochs: Vec<u64> = root.entries().iter().map(|e| e.epoch.0).collect();
    assert_eq!(epochs, vec![2, 3, 4]);
    // check_device has read every one of them back.
}

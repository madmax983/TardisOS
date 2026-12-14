//! The typed errors: every refusal of `Layout::new`, of a commit and of recovery, each
//! with the device left as it was where the API promises that, and how each prints.

use std::collections::BTreeSet;

use tardis_epoch::{
    commit_epoch, encode_entry, read_epoch, read_root, recover_epoch, BlockNo, BlockRef, Damage,
    EntryImage, EpochError, Layout, Recovery, Retention, Snapshot, BLOCK_SECTORS,
};
use tardis_slot::{commit_exec, CellId, CheckpointImage, DevError, Epoch, Geometry, SlotError};

use crate::rig::{cell_ids, commit, device, layout, page, store, Oracle};
use crate::sim::{Fault, SimDevice};

fn geometry(k: u64, cells: u64) -> Geometry {
    Geometry {
        slot_sectors: Layout::required_slot_sectors(k, cells).unwrap(),
        arena_sectors: Layout::required_arena_sectors(k, cells).unwrap(),
    }
}

const fn k(n: u64) -> Retention {
    Retention::new(n).unwrap()
}

#[test]
fn a_layout_needs_cells_in_ascending_order() {
    let g = geometry(2, 3);
    assert_eq!(Layout::new(g, k(2), Vec::new()), Err(EpochError::NoCells));
    let ids = vec![CellId(1), CellId(5), CellId(5)];
    assert_eq!(
        Layout::new(g, k(2), ids),
        Err(EpochError::CellsNotAscending)
    );
    let ids = vec![CellId(4), CellId(2), CellId(9)];
    assert_eq!(
        Layout::new(g, k(2), ids),
        Err(EpochError::CellsNotAscending)
    );
}

#[test]
fn a_layout_needs_room_for_k_stores_and_a_delta() {
    let g = geometry(2, 3);
    let short_arena = Geometry {
        arena_sectors: g.arena_sectors - 1,
        ..g
    };
    assert_eq!(
        Layout::new(short_arena, k(2), cell_ids(3)),
        Err(EpochError::ArenaTooSmall {
            needed: g.arena_sectors,
            available: g.arena_sectors - 1,
        })
    );
    let short_slot = Geometry {
        slot_sectors: g.slot_sectors - 1,
        ..g
    };
    assert_eq!(
        Layout::new(short_slot, k(2), cell_ids(3)),
        Err(EpochError::SlotTooSmall {
            needed: g.slot_sectors,
            available: g.slot_sectors - 1,
        })
    );
    // K + 1 blocks per cell overflow: no arena is large enough.
    assert!(matches!(
        Layout::new(g, k(u64::MAX), cell_ids(3)),
        Err(EpochError::ArenaTooSmall {
            needed: u64::MAX,
            ..
        })
    ));
    // The arena is large enough, but the slots cannot hold u64::MAX - 1 entries.
    let huge = Geometry {
        slot_sectors: g.slot_sectors,
        arena_sectors: u64::MAX,
    };
    assert!(matches!(
        Layout::new(huge, k(u64::MAX / 16), cell_ids(1)),
        Err(EpochError::SlotTooSmall { .. })
    ));
    // Everything fits, but the device is larger than a byte offset can address.
    let wide = Geometry {
        slot_sectors: u64::MAX / 2,
        arena_sectors: g.arena_sectors,
    };
    assert_eq!(
        Layout::new(wide, k(2), cell_ids(3)),
        Err(EpochError::GeometryTooLarge)
    );
}

#[test]
fn a_device_of_another_geometry_is_refused_before_it_is_touched() {
    let layout = layout(2, 3);
    let other = crate::rig::layout(2, 4);
    let mut dev = device(&other);
    assert_eq!(
        read_root(&mut dev, &layout),
        Err(EpochError::GeometryMismatch)
    );
    assert_eq!(
        recover_epoch(&mut dev, &layout, None),
        Err(EpochError::GeometryMismatch)
    );
    dev.clear_ops();
    let mut base = Snapshot::blank();
    let next = store(&layout, &[1, 2, 3]);
    assert_eq!(
        commit_epoch(&mut dev, &layout, &mut base, next),
        Err(EpochError::GeometryMismatch)
    );
    assert_eq!(dev.mutation_count(), 0);
    assert_eq!(base, Snapshot::blank());
}

#[test]
fn a_store_that_is_not_the_layouts_is_refused_before_the_device_is_written() {
    let layout = layout(2, 3);
    let mut dev = device(&layout);
    let mut oracle = Oracle::default();
    let mut base = Snapshot::blank();
    commit(
        &mut dev,
        &layout,
        &mut base,
        &store(&layout, &[1, 2, 3]),
        &mut oracle,
    )
    .unwrap();
    let before = base.clone();
    let good = store(&layout, &[4, 5, 6]);
    let mut wrong_ids = good.clone();
    wrong_ids[1].0 = CellId(999);
    let mut too_few = good.clone();
    too_few.pop();
    let mut short_page = good;
    short_page[2].1.pop();
    for (next, want) in [
        (wrong_ids, EpochError::CellsMismatch),
        (too_few, EpochError::CellsMismatch),
        (short_page, EpochError::BadCellLength),
    ] {
        dev.clear_ops();
        assert_eq!(commit_epoch(&mut dev, &layout, &mut base, next), Err(want));
        assert_eq!(dev.mutation_count(), 0, "{want}");
        assert_eq!(base, before);
    }
}

/// Commits `checkpoint` straight through `tardis-slot`, bypassing this crate.
fn plant(dev: &mut SimDevice, checkpoint: &CheckpointImage) {
    commit_exec(dev, checkpoint).unwrap();
}

#[test]
fn a_checkpoint_that_is_not_a_root_is_foreign() {
    let layout = layout(2, 3);
    let mut dev = device(&layout);
    plant(
        &mut dev,
        &CheckpointImage {
            epoch: Epoch(4),
            cells: vec![(CellId(4), vec![1, 2, 3])],
        },
    );
    assert_eq!(read_root(&mut dev, &layout), Err(EpochError::ForeignRoot));
    assert_eq!(
        recover_epoch(&mut dev, &layout, None),
        Err(EpochError::ForeignRoot)
    );
    let mut base = Snapshot::blank();
    dev.clear_ops();
    assert_eq!(
        commit_epoch(&mut dev, &layout, &mut base, store(&layout, &[1, 2, 3])),
        Err(EpochError::ForeignRoot)
    );
    assert_eq!(dev.mutation_count(), 0);
}

/// A root whose only entry is epoch `epoch`, with every cell in block `i` and a hash
/// that matches no page.
fn planted_root(layout: &Layout, epoch: u64) -> CheckpointImage {
    let cells = layout
        .cells()
        .iter()
        .enumerate()
        .map(|(i, id)| {
            let r = BlockRef {
                block: BlockNo(i as u64),
                len: 4096,
                hash: [0xAB; 32],
            };
            (*id, r)
        })
        .collect();
    let entry = EntryImage {
        epoch: Epoch(epoch),
        parent: Epoch(0),
        cells,
    };
    CheckpointImage {
        epoch: Epoch(epoch),
        cells: vec![(CellId(epoch), encode_entry(&entry).unwrap())],
    }
}

#[test]
fn no_epoch_follows_u64_max() {
    let layout = layout(2, 3);
    let mut dev = device(&layout);
    plant(&mut dev, &planted_root(&layout, u64::MAX));
    let root = read_root(&mut dev, &layout).unwrap().unwrap();
    assert_eq!(root.newest(), Epoch(u64::MAX));
    let mut base = Snapshot::blank();
    dev.clear_ops();
    assert_eq!(
        commit_epoch(&mut dev, &layout, &mut base, store(&layout, &[1, 2, 3])),
        Err(EpochError::EpochsExhausted)
    );
    assert_eq!(dev.mutation_count(), 0);
}

#[test]
fn a_block_whose_hash_does_not_match_is_reported_with_its_cell() {
    let layout = layout(2, 3);
    let mut dev = device(&layout);
    plant(&mut dev, &planted_root(&layout, 7));
    let root = read_root(&mut dev, &layout).unwrap().unwrap();
    let damage = Damage {
        epoch: Epoch(7),
        cell: layout.cells()[0],
        block: BlockNo(0),
    };
    assert_eq!(
        read_epoch(&mut dev, &layout, &root, Epoch(7)),
        Err(EpochError::Damaged(damage))
    );
    assert_eq!(
        recover_epoch(&mut dev, &layout, Some(Epoch(7))).unwrap(),
        Recovery::Damaged {
            root: root.clone(),
            damage: vec![damage],
        }
    );
    assert_eq!(
        recover_epoch(&mut dev, &layout, Some(Epoch(3))).unwrap(),
        Recovery::NotRetained {
            root,
            wanted: Epoch(3),
        }
    );
}

#[test]
fn a_failed_read_during_recovery_is_a_device_error_not_damage() {
    let layout = layout(2, 3);
    let mut dev = device(&layout);
    let mut oracle = Oracle::default();
    let mut base = Snapshot::blank();
    commit(
        &mut dev,
        &layout,
        &mut base,
        &store(&layout, &[1, 2, 3]),
        &mut oracle,
    )
    .unwrap();
    let root = read_root(&mut dev, &layout).unwrap().unwrap();
    let mut failing = dev.clone();
    failing.inject(Fault::Read(0));
    assert_eq!(
        read_epoch(&mut failing, &layout, &root, Epoch(1)),
        Err(EpochError::Device(DevError::Io))
    );
    // The arena's blocks are read after the root's sectors: fail the first block read.
    let root_reads = {
        let mut probe = dev.clone();
        probe.clear_ops();
        read_root(&mut probe, &layout).unwrap();
        probe.ops().len()
    };
    for wanted in [None, Some(Epoch(1))] {
        let mut failing = dev.clone();
        failing.inject(Fault::Read(root_reads));
        assert_eq!(
            recover_epoch(&mut failing, &layout, wanted),
            Err(EpochError::Device(DevError::Io)),
            "{wanted:?}"
        );
    }
    let mut failing = dev.clone();
    failing.inject(Fault::Read(0));
    assert!(matches!(
        recover_epoch(&mut failing, &layout, None),
        Err(EpochError::Slot(SlotError::Device(DevError::Io)))
    ));
}

#[test]
fn recovery_of_a_blank_device_finds_no_checkpoint() {
    let layout = layout(2, 3);
    let mut dev = device(&layout);
    assert_eq!(read_root(&mut dev, &layout), Ok(None));
    assert_eq!(
        recover_epoch(&mut dev, &layout, None),
        Ok(Recovery::NoCheckpoint)
    );
    assert_eq!(
        recover_epoch(&mut dev, &layout, Some(Epoch(1))),
        Ok(Recovery::NoCheckpoint)
    );
}

#[test]
fn a_snapshot_gives_up_its_cells() {
    let layout = layout(2, 3);
    let mut dev = device(&layout);
    let mut oracle = Oracle::default();
    let mut base = Snapshot::blank();
    let s = store(&layout, &[1, 2, 3]);
    commit(&mut dev, &layout, &mut base, &s, &mut oracle).unwrap();
    assert_eq!(base.epoch(), Epoch(1));
    assert_eq!(base.into_cells(), s);
    assert_eq!(page(1).len(), usize::try_from(BLOCK_SECTORS).unwrap() * 512);
}

#[test]
fn every_error_prints_a_distinct_message() {
    let damage = Damage {
        epoch: Epoch(3),
        cell: CellId(7),
        block: BlockNo(9),
    };
    let errors = [
        EpochError::Slot(SlotError::Device(DevError::Io)),
        EpochError::Device(DevError::Io),
        EpochError::NoCells,
        EpochError::ZeroRetention,
        EpochError::CellsNotAscending,
        EpochError::ArenaTooSmall {
            needed: 10,
            available: 4,
        },
        EpochError::SlotTooSmall {
            needed: 10,
            available: 4,
        },
        EpochError::GeometryTooLarge,
        EpochError::GeometryMismatch,
        EpochError::ForeignRoot,
        EpochError::CellsMismatch,
        EpochError::BadCellLength,
        EpochError::NoSpace,
        EpochError::EpochsExhausted,
        EpochError::BaseTooNew,
        EpochError::NotRetained(Epoch(5)),
        EpochError::Damaged(damage),
    ];
    let messages: BTreeSet<String> = errors.iter().map(ToString::to_string).collect();
    assert_eq!(messages.len(), errors.len());
    assert!(messages.iter().all(|m| !m.is_empty()));
    let as_error: &dyn std::error::Error = &errors[0];
    assert!(as_error.to_string().contains("slot"));
    assert_eq!(
        damage.to_string(),
        "epoch 3: cell 7 in block 9 fails its check"
    );
    assert!(EpochError::Damaged(damage).to_string().contains("block 9"));
    assert!(EpochError::NotRetained(Epoch(5)).to_string().contains('5'));
}

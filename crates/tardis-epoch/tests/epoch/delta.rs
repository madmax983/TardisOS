//! RED row "Delta is small": a commit writes exactly one block per changed cell, and an
//! unchanged store writes no block. Also where the blocks go: the lowest free ones, in
//! ascending cell id order.

use std::collections::BTreeSet;

use proptest::collection::vec;
use proptest::prelude::*;
use tardis_epoch::{BlockNo, Snapshot};
use tardis_slot::Epoch;

use crate::rig::{blocks_written, boot, commit, device, layout, store, Oracle};

#[test]
fn an_unchanged_store_writes_no_block() {
    let layout = layout(3, 4);
    let mut dev = device(&layout);
    let mut oracle = Oracle::default();
    let mut base = Snapshot::blank();
    let s = store(&layout, &[1, 2, 3, 4]);
    commit(&mut dev, &layout, &mut base, &s, &mut oracle).unwrap();
    dev.clear_ops();
    let done = commit(&mut dev, &layout, &mut base, &s, &mut oracle).unwrap();
    assert_eq!(done.epoch, Epoch(2));
    assert_eq!(done.blocks_written, 0);
    assert!(blocks_written(&dev).is_empty());
}

#[test]
fn the_first_commit_writes_every_cell_into_the_lowest_blocks() {
    let layout = layout(2, 3);
    let mut dev = device(&layout);
    let mut oracle = Oracle::default();
    let mut base = Snapshot::blank();
    let done = commit(
        &mut dev,
        &layout,
        &mut base,
        &store(&layout, &[7, 8, 9]),
        &mut oracle,
    )
    .unwrap();
    assert_eq!(done.epoch, Epoch(1));
    assert_eq!(done.parent, Epoch(0));
    assert_eq!(done.blocks_written, 3);
    assert_eq!(blocks_written(&dev), vec![0, 1, 2]);
}

#[test]
fn changed_cells_share_nothing_and_unchanged_cells_share_their_block() {
    let layout = layout(3, 3);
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
    dev.clear_ops();
    commit(
        &mut dev,
        &layout,
        &mut base,
        &store(&layout, &[1, 5, 3]),
        &mut oracle,
    )
    .unwrap();
    // Blocks 0..3 hold epoch 1; the one changed cell goes to the lowest free block.
    assert_eq!(blocks_written(&dev), vec![3]);
    let root = crate::rig::check_device(&dev, &layout, &mut oracle).unwrap();
    let blocks = |i: usize| -> Vec<BlockNo> {
        root.entries()[i]
            .cells
            .iter()
            .map(|(_, r)| r.block)
            .collect()
    };
    assert_eq!(blocks(0), vec![BlockNo(0), BlockNo(1), BlockNo(2)]);
    assert_eq!(blocks(1), vec![BlockNo(0), BlockNo(3), BlockNo(2)]);
    assert_eq!(root.entries()[1].parent, Epoch(1));
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    /// Over random workloads, every commit writes exactly the cells that changed since
    /// the epoch it resumed from, each into its own block, none of them a block the
    /// root before the commit refers to.
    #[test]
    fn blocks_written_are_exactly_the_cells_changed(
        steps in vec((vec((0usize..5, 0u64..4), 0..6), any::<bool>()), 1..14)
    ) {
        let layout = layout(3, 5);
        let mut dev = device(&layout);
        let mut oracle = Oracle::default();
        let mut base = Snapshot::blank();
        let mut seeds = [0u64; 5];
        let mut seeds_of = std::collections::BTreeMap::new();
        for (changes, reboot_into_oldest) in steps {
            if reboot_into_oldest {
                dev = dev.reboot();
                let root = crate::rig::check_device(&dev, &layout, &mut oracle);
                let wanted = root.map(|r| r.entries()[0].epoch);
                base = boot(&mut dev, &layout, wanted, &mut oracle);
                if let Some(epoch) = wanted {
                    seeds = seeds_of[&epoch.0];
                }
            }
            for (cell, seed) in changes {
                seeds[cell] = seed;
            }
            let next = store(&layout, &seeds);
            let changed: usize = if base.cells().is_empty() {
                next.len()
            } else {
                base.cells().iter().zip(&next).filter(|(a, b)| a.1 != b.1).count()
            };
            let before = crate::rig::check_device(&dev, &layout, &mut oracle);
            let referenced: BTreeSet<u64> = before
                .iter()
                .flat_map(|r| r.entries().iter())
                .flat_map(|e| e.cells.iter().map(|(_, r)| r.block.0))
                .collect();
            dev.clear_ops();
            let done = commit(&mut dev, &layout, &mut base, &next, &mut oracle).unwrap();
            seeds_of.insert(done.epoch.0, seeds);
            let written = blocks_written(&dev);
            prop_assert_eq!(written.len(), changed);
            prop_assert_eq!(done.blocks_written, changed as u64);
            let distinct: BTreeSet<u64> = written.iter().copied().collect();
            prop_assert_eq!(distinct.len(), written.len());
            prop_assert!(distinct.is_disjoint(&referenced));
            // The lowest free blocks, in ascending order.
            let free: Vec<u64> = (0..layout.blocks()).filter(|b| !referenced.contains(b)).collect();
            prop_assert_eq!(&written[..], &free[..changed]);
        }
        crate::rig::check_device(&dev, &layout, &mut oracle);
    }
}

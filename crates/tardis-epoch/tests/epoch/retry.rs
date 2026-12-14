//! RED row "Retry without a reboot, with an arena": the final flush of a commit fails,
//! the next commit starts in the same boot and is killed; the recovered root still reads
//! back every one of its epochs. Enumerated over every crash point of the retry, then of
//! two more commits after it, three crashes deep.
//!
//! Without the flush before planning (protocol step 2), the retry would plan on the root
//! that exists only in pending writes, free the blocks of the epoch that root dropped
//! and write over them; a crash could then bring back the older root with that epoch
//! destroyed. `the_scenario_is_the_dangerous_one` checks that the setup really frees
//! such blocks.

use tardis_epoch::{Layout, Snapshot};
use tardis_slot::Epoch;

use crate::rig::{boot, check_device, commit, device, layout, next_epoch, store, Oracle};
use crate::sim::{Fate, Fault, SimDevice};

/// K = 2, three cells; epochs 1 and 2 acknowledged, then epoch 3 whose final flush
/// failed: its root is in pending writes and the device reads it back.
fn after_failed_final_flush() -> (Layout, SimDevice, Snapshot, Oracle) {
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
    commit(
        &mut dev,
        &layout,
        &mut base,
        &store(&layout, &[4, 2, 3]),
        &mut oracle,
    )
    .unwrap();
    // The flushes of a commit: before planning, after the blocks, then the slot
    // commit's three (first, payload, header). The fifth is the final one.
    dev.inject(Fault::Flush(4));
    let failed = commit(
        &mut dev,
        &layout,
        &mut base,
        &store(&layout, &[4, 5, 3]),
        &mut oracle,
    );
    assert!(failed.is_err());
    assert_eq!(
        base.epoch(),
        Epoch(2),
        "the base stays at the acknowledged epoch"
    );
    assert!(dev.pending_len() > 0);
    assert_eq!(
        next_epoch(&dev, &layout),
        4,
        "the device reads back epoch 3"
    );
    (layout, dev, base, oracle)
}

const FATES_1: &[&[Fate]] = &[
    &[Fate::Dropped],
    &[Fate::Kept],
    &[Fate::TornPrefix(100)],
    &[Fate::Kept, Fate::Dropped],
    &[Fate::Dropped, Fate::Kept],
    &[Fate::Garbage(7)],
];
const FATES_2: &[&[Fate]] = &[
    &[Fate::Kept],
    &[Fate::Dropped],
    &[Fate::TornSuffix(300), Fate::Kept],
];
const FATES_3: &[&[Fate]] = &[&[Fate::Kept, Fate::TornWindow(8, 90)]];

/// Mutating requests (writes and flushes) a commit of `next` makes on `dev`.
fn commit_length(
    dev: &SimDevice,
    layout: &Layout,
    base: &Snapshot,
    next: &crate::rig::Cells,
) -> usize {
    let mut probe = dev.clone();
    let mut base = base.clone();
    probe.clear_ops();
    let _ = tardis_epoch::commit_epoch(&mut probe, layout, &mut base, next.clone());
    probe.mutation_count()
}

/// Commits `next` with the power cut after `n` requests, crashes with `fates`, checks
/// the device and boots into the newest epoch.
fn cut_and_boot(
    dev: &SimDevice,
    layout: &Layout,
    base: &Snapshot,
    next: &crate::rig::Cells,
    n: usize,
    fates: &[Fate],
    oracle: &mut Oracle,
) -> (SimDevice, Snapshot) {
    let mut dev = dev.clone();
    let mut base = base.clone();
    dev.cut_power_after(n);
    let _ = commit(&mut dev, layout, &mut base, next, oracle);
    let mut dev = dev.crash(fates);
    check_device(&dev, layout, oracle);
    let base = boot(&mut dev, layout, None, oracle);
    (dev, base)
}

#[test]
fn the_scenario_is_the_dangerous_one() {
    let (layout, dev, base, mut oracle) = after_failed_final_flush();
    // The durable root is {1, 2}; the root reads return is {2, 3}. Planning on the
    // latter frees epoch 1's blocks, so the retry writes a block epoch 1 refers to.
    let durable = dev.clone().crash(&[Fate::Dropped]);
    let durable_root = check_device(&durable, &layout, &mut oracle.clone()).unwrap();
    let epochs: Vec<u64> = durable_root.entries().iter().map(|e| e.epoch.0).collect();
    assert_eq!(epochs, vec![1, 2]);
    let epoch_1_blocks: Vec<u64> = durable_root.entries()[0]
        .cells
        .iter()
        .map(|(_, r)| r.block.0)
        .collect();
    let mut retry = dev;
    retry.clear_ops();
    let mut b = base;
    commit(
        &mut retry,
        &layout,
        &mut b,
        &store(&layout, &[6, 5, 7]),
        &mut oracle,
    )
    .unwrap();
    let written = crate::rig::blocks_written(&retry);
    assert!(
        written.iter().any(|blk| epoch_1_blocks.contains(blk)),
        "the retry must reuse a block of the dropped epoch 1 ({written:?} vs {epoch_1_blocks:?})"
    );
}

#[test]
fn a_retry_killed_anywhere_three_crashes_deep_reads_back() {
    let (layout, dev, base, oracle) = after_failed_final_flush();
    let retry = store(&layout, &[6, 5, 7]);
    let second = store(&layout, &[6, 8, 7]);
    let third = store(&layout, &[9, 8, 1]);
    let n1 = commit_length(&dev, &layout, &base, &retry);
    let mut cases = 0usize;
    for cut1 in 0..=n1 {
        for fates1 in FATES_1 {
            let mut o1 = oracle.clone();
            let (d1, b1) = cut_and_boot(&dev, &layout, &base, &retry, cut1, fates1, &mut o1);
            let n2 = commit_length(&d1, &layout, &b1, &second);
            for cut2 in 0..=n2 {
                for fates2 in FATES_2 {
                    let mut o2 = o1.clone();
                    let (d2, b2) = cut_and_boot(&d1, &layout, &b1, &second, cut2, fates2, &mut o2);
                    let n3 = commit_length(&d2, &layout, &b2, &third);
                    for cut3 in [0, n3 / 3, n3 / 2, n3 - 1, n3] {
                        for fates3 in FATES_3 {
                            let mut o3 = o2.clone();
                            let _ = cut_and_boot(&d2, &layout, &b2, &third, cut3, fates3, &mut o3);
                            cases += 1;
                        }
                    }
                }
            }
        }
    }
    assert!(cases > 1000, "only {cases} cases ran");
}

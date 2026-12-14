//! RED rows "Fewer than K commits", "Epoch not retained", "Arena never fills", "Naming
//! the newest epoch", "Abandoned commit", "Retry after the resumed epoch aged out" and
//! "Root fits the smallest slot", on the simulated device.

use proptest::collection::vec;
use proptest::prelude::*;
use proptest::sample::Index;
use tardis_epoch::{read_epoch, recover_epoch, EpochError, Recovery, Snapshot};
use tardis_slot::Epoch;

use crate::rig::{
    boot, check_device, commit, device, layout, live_image, next_epoch, store, Oracle,
};
use crate::sim::{Fate, Fault};

fn epochs_of(root: &tardis_epoch::RootImage) -> Vec<u64> {
    root.entries().iter().map(|e| e.epoch.0).collect()
}

#[test]
fn with_fewer_than_k_commits_exactly_those_are_retained() {
    let layout = layout(4, 2);
    let mut dev = device(&layout);
    let mut oracle = Oracle::default();
    let mut base = Snapshot::blank();
    for i in 1..=6u64 {
        commit(
            &mut dev,
            &layout,
            &mut base,
            &store(&layout, &[i, 0]),
            &mut oracle,
        )
        .unwrap();
        let root = check_device(&dev, &layout, &mut oracle).unwrap();
        let want: Vec<u64> = (i.saturating_sub(3).max(1)..=i).collect();
        assert_eq!(epochs_of(&root), want);
        assert_eq!(root.newest(), Epoch(i));
    }
}

#[test]
fn an_epoch_that_aged_out_or_never_existed_is_reported_and_nothing_resumes() {
    let layout = layout(2, 2);
    let mut dev = device(&layout);
    let mut oracle = Oracle::default();
    let mut base = Snapshot::blank();
    for i in 1..=4u64 {
        commit(
            &mut dev,
            &layout,
            &mut base,
            &store(&layout, &[i, i]),
            &mut oracle,
        )
        .unwrap();
    }
    let mut dev = dev.reboot();
    for wanted in [Epoch(1), Epoch(2), Epoch(5), Epoch(0), Epoch(u64::MAX)] {
        dev.clear_ops();
        match recover_epoch(&mut dev, &layout, Some(wanted)).unwrap() {
            Recovery::NotRetained { root, wanted: w } => {
                assert_eq!(w, wanted);
                assert_eq!(epochs_of(&root), vec![3, 4]);
            }
            other => panic!("epoch {wanted} must not resume: {other:?}"),
        }
        assert_eq!(dev.mutation_count(), 0, "recovery never writes");
        let root = check_device(&dev, &layout, &mut oracle).unwrap();
        assert_eq!(
            read_epoch(&mut dev, &layout, &root, wanted),
            Err(EpochError::NotRetained(wanted))
        );
    }
    // A retained epoch resumes with its own store.
    let base = boot(&mut dev, &layout, Some(Epoch(3)), &mut oracle);
    assert_eq!(base.epoch(), Epoch(3));
}

#[test]
fn a_blank_device_has_no_checkpoint_whatever_is_named() {
    let layout = layout(2, 2);
    let mut dev = device(&layout);
    for wanted in [None, Some(Epoch(1))] {
        assert!(matches!(
            recover_epoch(&mut dev, &layout, wanted).unwrap(),
            Recovery::NoCheckpoint
        ));
    }
}

#[test]
fn a_boot_into_the_past_commits_above_every_epoch_with_the_old_one_as_parent() {
    let layout = layout(3, 2);
    let mut dev = device(&layout);
    let mut oracle = Oracle::default();
    let mut base = Snapshot::blank();
    for i in 1..=3u64 {
        commit(
            &mut dev,
            &layout,
            &mut base,
            &store(&layout, &[i, 9]),
            &mut oracle,
        )
        .unwrap();
    }
    let mut dev = dev.reboot();
    let mut base = boot(&mut dev, &layout, Some(Epoch(1)), &mut oracle);
    let done = commit(
        &mut dev,
        &layout,
        &mut base,
        &store(&layout, &[1, 7]),
        &mut oracle,
    )
    .unwrap();
    assert_eq!(done.epoch, Epoch(4));
    assert_eq!(done.parent, Epoch(1));
    assert_eq!(done.blocks_written, 1, "only the changed cell is written");
    let root = check_device(&dev, &layout, &mut oracle).unwrap();
    assert_eq!(epochs_of(&root), vec![2, 3, 4]);
    assert_eq!(root.entries()[2].parent, Epoch(1));
}

/// One event of a long run at the smallest accepted geometry.
#[derive(Clone, Debug)]
enum Run {
    Commit(usize, u64),
    Fail(usize, u64, Fault),
    Crash(Vec<Fate>, Option<Index>),
}

fn run_event() -> impl Strategy<Value = Run> {
    prop_oneof![
        6 => (0usize..3, 0u64..50).prop_map(|(c, s)| Run::Commit(c, s)),
        2 => (0usize..3, 0u64..50, prop_oneof![
            (0usize..30).prop_map(Fault::Write),
            (0usize..5).prop_map(Fault::Flush),
        ]).prop_map(|(c, s, f)| Run::Fail(c, s, f)),
        1 => (vec(prop_oneof![Just(Fate::Kept), Just(Fate::Dropped), Just(Fate::TornPrefix(64))], 1..3),
              proptest::option::of(any::<Index>())).prop_map(|(f, i)| Run::Crash(f, i)),
    ]
}

fn never_fills(k: u64, cells: u64, events: Vec<Run>) {
    let layout = layout(k, cells);
    let mut dev = device(&layout);
    let mut oracle = Oracle::default();
    let mut base = Snapshot::blank();
    let n = usize::try_from(cells).unwrap();
    let mut seeds = vec![0u64; n];
    for event in events {
        match event {
            Run::Commit(cell, seed) | Run::Fail(cell, seed, _) => {
                seeds[cell % n] = seed;
                if let Run::Fail(_, _, fault) = event {
                    dev.inject(fault);
                }
                let next = store(&layout, &seeds);
                match commit(&mut dev, &layout, &mut base, &next, &mut oracle) {
                    Ok(_)
                    | Err(
                        EpochError::Device(_) | EpochError::Slot(tardis_slot::SlotError::Device(_)),
                    ) => {}
                    Err(e) => panic!("a commit failed for a reason other than the device: {e}"),
                }
            }
            Run::Crash(fates, pick) => {
                dev = dev.crash(&fates);
                let root = check_device(&dev, &layout, &mut oracle);
                let wanted = match (root, pick) {
                    (Some(root), Some(pick)) => Some(pick.get(root.entries()).epoch),
                    _ => None,
                };
                base = boot(&mut dev, &layout, wanted, &mut oracle);
            }
        }
    }
    check_device(&dev, &layout, &mut oracle);
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]

    #[test]
    fn the_arena_never_fills_at_the_smallest_geometry(events in vec(run_event(), 1..60)) {
        never_fills(2, 3, events.clone());
        never_fills(1, 3, events);
    }
}

#[test]
fn naming_the_newest_epoch_gives_the_same_bytes_as_naming_none() {
    let layout = layout(3, 3);
    let mut dev = device(&layout);
    let mut oracle = Oracle::default();
    let mut base = Snapshot::blank();
    for i in 1..=4u64 {
        commit(
            &mut dev,
            &layout,
            &mut base,
            &store(&layout, &[i, 2, i % 2]),
            &mut oracle,
        )
        .unwrap();
    }
    let dev = dev.reboot();
    let mut named = dev.clone();
    let mut unnamed = dev;
    let mut base_named = boot(&mut named, &layout, Some(Epoch(4)), &mut oracle.clone());
    let mut base_unnamed = boot(&mut unnamed, &layout, None, &mut oracle.clone());
    assert_eq!(base_named, base_unnamed);
    for i in 5..=7u64 {
        let next = store(&layout, &[i, 3, 1]);
        commit(
            &mut named,
            &layout,
            &mut base_named,
            &next,
            &mut oracle.clone(),
        )
        .unwrap();
        commit(
            &mut unnamed,
            &layout,
            &mut base_unnamed,
            &next,
            &mut oracle.clone(),
        )
        .unwrap();
        assert_eq!(named.image(), unnamed.image(), "after epoch {i}");
    }
}

#[test]
fn an_abandoned_commit_leaves_the_live_image_of_every_later_epoch_unchanged() {
    let layout = layout(2, 3);
    let stores = [
        store(&layout, &[1, 2, 3]),
        store(&layout, &[1, 5, 3]),
        store(&layout, &[6, 5, 3]),
        store(&layout, &[6, 5, 8]),
    ];
    // The reference run.
    let mut reference = Vec::new();
    {
        let mut dev = device(&layout);
        let mut oracle = Oracle::default();
        let mut base = Snapshot::blank();
        for s in &stores {
            commit(&mut dev, &layout, &mut base, s, &mut oracle).unwrap();
            reference.push(live_image(&dev, &layout));
        }
    }
    let abandoned = store(&layout, &[9, 9, 9]);
    let probe_len = {
        let mut dev = device(&layout);
        let mut base = Snapshot::blank();
        let mut oracle = Oracle::default();
        commit(&mut dev, &layout, &mut base, &stores[0], &mut oracle).unwrap();
        dev.clear_ops();
        tardis_epoch::commit_epoch(&mut dev, &layout, &mut base, abandoned.clone()).unwrap();
        dev.mutation_count()
    };
    let mut checked = 0;
    for cut in 0..probe_len {
        for fates in [
            &[Fate::Kept][..],
            &[Fate::Dropped],
            &[Fate::TornPrefix(10), Fate::Kept],
        ] {
            let mut dev = device(&layout);
            let mut oracle = Oracle::default();
            let mut base = Snapshot::blank();
            commit(&mut dev, &layout, &mut base, &stores[0], &mut oracle).unwrap();
            dev.cut_power_after(cut);
            let _ = commit(&mut dev, &layout, &mut base, &abandoned, &mut oracle);
            let mut dev = dev.crash(fates);
            if next_epoch(&dev, &layout) != 2 {
                // The commit reached its commit point: not abandoned.
                continue;
            }
            let mut base = boot(&mut dev, &layout, None, &mut oracle);
            assert_eq!(live_image(&dev, &layout), reference[0]);
            for (i, s) in stores.iter().enumerate().skip(1) {
                commit(&mut dev, &layout, &mut base, s, &mut oracle).unwrap();
                assert_eq!(
                    live_image(&dev, &layout),
                    reference[i],
                    "epoch {} after cut {cut}",
                    i + 1
                );
            }
            checked += 1;
        }
    }
    assert!(checked > 20, "only {checked} abandoned commits");
}

/// RED row "Retry after the resumed epoch aged out": a boot into the oldest retained
/// epoch, a commit that reaches its commit point but is not acknowledged (its last
/// flush fails), and a retry in the same boot. The failed commit's root becomes durable
/// at the retry's first flush and no longer retains the epoch the boot resumed from, so
/// the retry has no parent store on the device to share blocks with: it writes every
/// cell, and every epoch still reads back.
#[test]
fn a_retry_whose_resumed_epoch_aged_out_writes_every_cell() {
    let layout = layout(3, 3);
    let mut dev = device(&layout);
    let mut oracle = Oracle::default();
    let mut base = Snapshot::blank();
    for seeds in [[1, 2, 3], [1, 5, 3], [6, 5, 3]] {
        commit(
            &mut dev,
            &layout,
            &mut base,
            &store(&layout, &seeds),
            &mut oracle,
        )
        .unwrap();
    }
    let mut base = boot(&mut dev, &layout, Some(Epoch(1)), &mut oracle);
    assert_eq!(base.epoch(), Epoch(1));
    // The number of flushes in a commit, from a commit on a copy.
    let flushes = {
        let mut probe = dev.clone();
        probe.clear_ops();
        tardis_epoch::commit_epoch(
            &mut probe,
            &layout,
            &mut base.clone(),
            store(&layout, &[1, 2, 7]),
        )
        .unwrap();
        probe
            .ops()
            .iter()
            .filter(|op| matches!(op, crate::sim::Op::Flush))
            .count()
    };
    dev.inject(Fault::Flush(flushes - 1));
    let failed = store(&layout, &[1, 2, 7]);
    assert!(commit(&mut dev, &layout, &mut base, &failed, &mut oracle).is_err());
    assert_eq!(
        base.epoch(),
        Epoch(1),
        "a failed commit leaves the base alone"
    );
    dev.clear_ops();
    let retry = store(&layout, &[1, 2, 8]);
    let done = commit(&mut dev, &layout, &mut base, &retry, &mut oracle).unwrap();
    assert_eq!(done.epoch, Epoch(5));
    assert_eq!(done.parent, Epoch(1));
    assert_eq!(
        done.blocks_written, 3,
        "no retained parent store: every cell"
    );
    // `check_device` reads every retained epoch back against the oracle.
    let root = check_device(&dev, &layout, &mut oracle).unwrap();
    assert_eq!(epochs_of(&root), vec![3, 4, 5]);
}

/// Sectors a slot needs for a root of `k` entries of `cells` cells, worked out here from
/// the encodings rather than taken from `Layout`: the header sector, then for each entry
/// `tardis-slot`'s 16 bytes of id and length, the 24 fixed bytes of the entry and 56
/// bytes for each of its cells.
const fn slot_sectors_by_hand(k: u64, cells: u64) -> u64 {
    let bytes = 512 + k * (16 + 24 + 56 * cells);
    bytes.div_ceil(512)
}

#[test]
fn the_smallest_accepted_slot_holds_a_root_of_k_entries() {
    for k in [1u64, 2, 3, 4, 5, 7, 8, 9, 16] {
        for cells in 1..=48u64 {
            let ids = crate::rig::cell_ids(cells);
            let retention = tardis_epoch::Retention::new(k).unwrap();
            let arena_sectors = tardis_epoch::Layout::required_arena_sectors(k, cells).unwrap();
            let slot_sectors = slot_sectors_by_hand(k, cells);
            // One sector less is refused: the check is not looser than the root.
            let short = tardis_slot::Geometry {
                slot_sectors: slot_sectors - 1,
                arena_sectors,
            };
            assert!(
                matches!(
                    tardis_epoch::Layout::new(short, retention, ids.clone()),
                    Err(EpochError::SlotTooSmall { .. })
                ),
                "K = {k}, S = {cells}: a slot of {} sectors must be refused",
                slot_sectors - 1
            );
            // Exactly enough is accepted, and K + 1 commits of every cell all succeed,
            // the last ones with K entries in the root.
            let geometry = tardis_slot::Geometry {
                slot_sectors,
                arena_sectors,
            };
            let layout = tardis_epoch::Layout::new(geometry, retention, ids)
                .unwrap_or_else(|e| panic!("K = {k}, S = {cells}: {e}"));
            let mut dev = device(&layout);
            let mut oracle = Oracle::default();
            let mut base = Snapshot::blank();
            let n = usize::try_from(cells).unwrap();
            for i in 1..=k + 1 {
                let seeds = vec![i; n];
                if let Err(e) = commit(
                    &mut dev,
                    &layout,
                    &mut base,
                    &store(&layout, &seeds),
                    &mut oracle,
                ) {
                    panic!("K = {k}, S = {cells}: commit {i} failed: {e}");
                }
            }
            let root = check_device(&dev, &layout, &mut oracle).unwrap();
            assert_eq!(root.entries().len() as u64, k);
        }
    }
}

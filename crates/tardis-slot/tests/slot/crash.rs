//! Crashes during a commit: at every step of one commit with every kind of torn
//! write, and over random schedules of commits and crashes.
//!
//! These are the test-level counterparts of the proved invariants:
//!
//! - I1, I3: recovery returns exactly the pre-commit checkpoint or exactly the new one.
//! - I4: the recovered epoch never goes backward and never falls below an
//!   acknowledged commit.

use proptest::prelude::*;
use tardis_slot::{commit_exec, CellId, CheckpointImage, DevError, Epoch, SlotError, SlotId};

use crate::driver::{device_with, patterned, recovered, run, Observation};
use crate::oracle::{self, epoch_of, Recovered};
use crate::sim::{Fate, SimDevice, SECTOR};
use crate::strategies::schedule;

const SLOT_SECTORS: u64 = 4;

/// How many of the images that first appear at level 2 the multi-crash test starts a
/// third commit from.
const LEVEL_3_SAMPLE: usize = 40;

/// Crash fates worth trying at every step: whole, lost, garbage, and tears at the
/// boundaries of every header field (8, 16, 24, 56, 88) and around them.
fn fate_catalogue() -> Vec<Vec<Fate>> {
    let mut all = vec![
        vec![Fate::Kept],
        vec![Fate::Dropped],
        vec![Fate::Garbage(0xDEAD_BEEF)],
        // Mixed: some of the pending writes land and others do not.
        vec![Fate::Kept, Fate::Dropped],
        vec![Fate::Dropped, Fate::Kept],
        vec![Fate::Kept, Fate::Garbage(1), Fate::Dropped],
    ];
    for n in [
        1,
        7,
        8,
        9,
        16,
        23,
        24,
        55,
        56,
        57,
        87,
        88,
        89,
        256,
        SECTOR - 1,
    ] {
        all.push(vec![Fate::TornPrefix(n)]);
        all.push(vec![Fate::TornSuffix(n)]);
        all.push(vec![Fate::Kept, Fate::TornPrefix(n)]);
    }
    // Tears that are not a prefix or a suffix: a window over each run of header
    // fields, single bytes of the epoch, and byte-by-byte mixtures.
    let edges = [0, 8, 16, 24, 56, 88, SECTOR];
    for (i, from) in edges.iter().enumerate() {
        for to in &edges[i + 1..] {
            all.push(vec![Fate::TornWindow(*from, *to)]);
        }
    }
    for at in [0, 8, 9, 16, 87] {
        all.push(vec![Fate::TornWindow(at, at + 1)]);
        all.push(vec![Fate::TornWindow(at, at + 1), Fate::Kept]);
    }
    for seed in 0..4 {
        all.push(vec![Fate::Scattered(seed)]);
        all.push(vec![Fate::Scattered(seed), Fate::Kept]);
        all.push(vec![Fate::Dropped, Fate::Scattered(seed)]);
    }
    all
}

/// The devices a commit can start from, with the checkpoint to commit next.
fn starting_points() -> Vec<(&'static str, SimDevice, CheckpointImage)> {
    vec![
        ("blank device", SimDevice::blank(SLOT_SECTORS), patterned(1)),
        (
            "one checkpoint",
            device_with(SLOT_SECTORS, &[patterned(1)]),
            patterned(2),
        ),
        (
            "two checkpoints, target A",
            device_with(SLOT_SECTORS, &[patterned(1), patterned(2)]),
            patterned(3),
        ),
        (
            "two checkpoints, target B",
            device_with(SLOT_SECTORS, &[patterned(1), patterned(2), patterned(3)]),
            patterned(4),
        ),
        (
            "same store as the stale target",
            device_with(SLOT_SECTORS, &[patterned(1), patterned(2)]),
            CheckpointImage {
                epoch: Epoch(3),
                cells: patterned(1).cells,
            },
        ),
    ]
}

/// Writes and flushes one uninterrupted commit of `next` issues on `dev`.
fn commit_length(dev: &SimDevice, next: &CheckpointImage) -> usize {
    let mut dev = dev.clone();
    dev.clear_ops();
    commit_exec(&mut dev, next).expect("uninterrupted commit");
    dev.mutation_count()
}

/// I1 and I3, exhaustively for one commit: cut the power before every write and flush,
/// let the crash do each thing in the catalogue to the unflushed writes, and recover.
#[test]
fn a_crash_at_any_step_recovers_the_old_checkpoint_or_the_new_one() {
    for (name, start, next) in starting_points() {
        let mut probe = start.clone();
        let pre = recovered(&mut probe);
        let target = pre.as_ref().map_or(SlotId::A, |(slot, _)| slot.other());
        let committed: Recovered = Some((target, next.clone()));
        let steps = commit_length(&start, &next);
        assert!(steps >= 4, "{name}: payload, flush, header, flush");

        for cut in 0..=steps {
            for fates in fate_catalogue() {
                let case = format!("{name}, power cut after {cut} of {steps}, fates {fates:?}");
                let mut dev = start.clone();
                dev.cut_power_after(cut);
                let result = commit_exec(&mut dev, &next);
                if cut < steps {
                    assert_eq!(result, Err(SlotError::Device(DevError::Io)), "{case}");
                } else {
                    assert_eq!(result, Ok(()), "{case}");
                }

                let mut dev = dev.crash(&fates);
                let post = recovered(&mut dev);
                assert!(
                    post == pre || post == committed,
                    "{case}: recovered {post:?}"
                );
                assert_eq!(post, oracle::recover(dev.image(), SLOT_SECTORS), "{case}");
                assert_eq!(
                    dev.slot_image(target.other()),
                    start.slot_image(target.other()),
                    "{case}: the good slot changed"
                );
                if result.is_ok() {
                    assert_eq!(post, committed, "{case}: an acknowledged commit was lost");
                }
            }
        }
    }
}

/// The fates of the multi-crash test: each tear of a header sector alone, and with the
/// write before it kept or lost (the zeroed header and the first payload sector are
/// pending together).
fn tear_catalogue() -> Vec<Vec<Fate>> {
    let edges = [0, 8, 16, 24, 56, 88, SECTOR];
    let mut tears = Vec::new();
    for (i, from) in edges.iter().enumerate() {
        tears.push(Fate::TornPrefix(*from));
        tears.push(Fate::TornSuffix(*from));
        for to in &edges[i + 1..] {
            tears.push(Fate::TornWindow(*from, *to));
        }
    }
    for at in [1, 9, 87] {
        tears.push(Fate::TornPrefix(at));
        tears.push(Fate::TornSuffix(at));
    }
    for at in [0, 8, 9, 16, 87] {
        tears.push(Fate::TornWindow(at, at + 1));
    }
    tears.push(Fate::Scattered(1));
    tears.push(Fate::Garbage(1));

    let mut all = vec![vec![Fate::Kept], vec![Fate::Dropped]];
    for tear in tears {
        all.push(vec![tear]);
        all.push(vec![tear, Fate::Kept]);
        all.push(vec![tear, Fate::Dropped]);
    }
    all
}

/// One commit of `next` on a copy of `start`, cut after `cut` writes and flushes and
/// crashed with `fates`. Checks I1, I3 and I4 for it against the oracle and returns the
/// device the next boot finds.
fn crash_one_commit(
    start: &SimDevice,
    slot_sectors: u64,
    next: &CheckpointImage,
    cut: usize,
    fates: &[Fate],
    case: &dyn Fn() -> String,
) -> SimDevice {
    let pre = oracle::recover(start.image(), slot_sectors);
    let target = pre.as_ref().map_or(SlotId::A, |(slot, _)| slot.other());
    let committed: Recovered = Some((target, next.clone()));

    let mut dev = start.clone();
    dev.cut_power_after(cut);
    let result = commit_exec(&mut dev, next);
    assert!(
        matches!(result, Ok(()) | Err(SlotError::Device(DevError::Io))),
        "{}: {result:?}",
        case()
    );

    let mut dev = dev.crash(fates);
    let post = recovered(&mut dev);
    assert!(
        post == pre || post == committed,
        "{}: recovered {post:?}",
        case()
    );
    assert_eq!(
        post,
        oracle::recover(dev.image(), slot_sectors),
        "{}",
        case()
    );
    assert_eq!(
        dev.slot_image(target.other()),
        start.slot_image(target.other()),
        "{}: the good slot changed",
        case()
    );
    if result.is_ok() {
        assert_eq!(
            post,
            committed,
            "{}: an acknowledged commit was lost",
            case()
        );
    }
    dev
}

/// I1 and I3 for commits that start from what earlier crashes left behind.
///
/// Level 1 crashes one commit at every step with every fate, from clean devices, and
/// keeps every distinct device image that results. Level 2 starts a commit from each of
/// those images and crashes it the same way; level 3 does it once more from a sample.
/// The stores are chosen so that one is the empty store, one is a prefix of another
/// and one is unrelated, and a later attempt reuses the epoch of an abandoned one: the
/// cases in which the remnant of an abandoned header could be completed by a later
/// tear.
#[test]
fn crashes_of_commits_started_from_post_crash_images_are_safe() {
    use std::collections::BTreeSet;
    const SMALL: u64 = 2;
    let stores: [Vec<(CellId, Vec<u8>)>; 4] = [
        Vec::new(),
        vec![(CellId(1), vec![7; 8])],
        vec![(CellId(1), vec![7; 8]), (CellId(2), vec![9; 40])],
        vec![(CellId(3), vec![1; 100])],
    ];
    let image = |epoch: u64, store: usize| CheckpointImage {
        epoch: Epoch(epoch),
        cells: stores[store].clone(),
    };
    let fates = tear_catalogue();

    // Every crash of a commit of every store, from `start`.
    let crash_all = |start: &SimDevice, level: usize, found: &mut BTreeSet<Vec<u8>>| {
        let recovered_epoch = epoch_of(&oracle::recover(start.image(), SMALL));
        for store in 0..stores.len() {
            let next = image(recovered_epoch + 1, store);
            let steps = commit_length(start, &next);
            for cut in 0..=steps {
                for fates in &fates {
                    let case = || {
                        format!(
                            "level {level}, store {store} at epoch {}, cut {cut} of {steps}, \
                             {fates:?}, from headers {:02x?} and {:02x?}",
                            next.epoch.0,
                            &start.slot_image(SlotId::A)[..88],
                            &start.slot_image(SlotId::B)[..88]
                        )
                    };
                    let dev = crash_one_commit(start, SMALL, &next, cut, fates, &case);
                    found.insert(dev.image().to_vec());
                }
            }
        }
    };

    let clean = [
        SimDevice::blank(SMALL),
        device_with(SMALL, &[image(1, 1)]),
        device_with(SMALL, &[image(1, 1), image(2, 3)]),
        SimDevice::from_image(SMALL, vec![0xFF; 4 * SECTOR]),
    ];
    let mut level1 = BTreeSet::new();
    for start in &clean {
        crash_all(start, 1, &mut level1);
    }
    assert!(level1.len() > 100, "only {} images", level1.len());

    // Level 2 is a few million commits; spread it over the available cores.
    let starts: Vec<&Vec<u8>> = level1.iter().collect();
    let workers = std::thread::available_parallelism().map_or(1, usize::from);
    let mut level2 = BTreeSet::new();
    std::thread::scope(|scope| {
        let handles: Vec<_> = starts
            .chunks(starts.len().div_ceil(workers))
            .map(|chunk| {
                let crash_all = &crash_all;
                scope.spawn(move || {
                    let mut found = BTreeSet::new();
                    for bytes in chunk {
                        crash_all(
                            &SimDevice::from_image(SMALL, (*bytes).clone()),
                            2,
                            &mut found,
                        );
                    }
                    found
                })
            })
            .collect();
        for handle in handles {
            match handle.join() {
                Ok(found) => level2.extend(found),
                Err(panic) => std::panic::resume_unwind(panic),
            }
        }
    });

    let mut level3 = BTreeSet::new();
    let fresh: Vec<&Vec<u8>> = level2.difference(&level1).collect();
    let stride = (fresh.len() / LEVEL_3_SAMPLE).max(1);
    assert!(fresh.len() > 1000, "only {} new images", fresh.len());
    for bytes in fresh.iter().step_by(stride) {
        crash_all(
            &SimDevice::from_image(SMALL, (*bytes).clone()),
            3,
            &mut level3,
        );
    }
}

/// Before the header write is issued, nothing a crash does can make the new
/// checkpoint appear; once the final flush has returned, nothing can make it vanish.
#[test]
fn the_header_write_is_the_commit_point() {
    let start = device_with(SLOT_SECTORS, &[patterned(1), patterned(2)]);
    let next = patterned(3);
    let steps = commit_length(&start, &next);
    let pre: Recovered = Some((SlotId::B, patterned(2)));

    // The header write is the second-to-last step: every cut before it leaves `pre`.
    for cut in 0..steps - 2 {
        for fates in fate_catalogue() {
            let mut dev = start.clone();
            dev.cut_power_after(cut);
            assert!(commit_exec(&mut dev, &next).is_err());
            assert_eq!(
                recovered(&mut dev.crash(&fates)),
                pre,
                "cut {cut}, fates {fates:?}"
            );
        }
    }

    // Header write in flight, or written but not flushed: kept whole it commits, lost
    // it does not.
    for cut in [steps - 2, steps - 1] {
        let crash = |fate| {
            let mut dev = start.clone();
            dev.cut_power_after(cut);
            assert!(commit_exec(&mut dev, &next).is_err());
            recovered(&mut dev.crash(&[fate]))
        };
        assert_eq!(
            crash(Fate::Kept),
            Some((SlotId::A, next.clone())),
            "cut {cut}"
        );
        assert_eq!(crash(Fate::Dropped), pre, "cut {cut}");
    }
}

/// A commit that crashed can simply be tried again after the reboot.
#[test]
fn a_crashed_commit_can_be_retried() {
    let start = device_with(SLOT_SECTORS, &[patterned(1), patterned(2)]);
    let next = patterned(3);
    let steps = commit_length(&start, &next);
    for cut in 0..steps {
        for fates in [
            vec![Fate::Dropped],
            vec![Fate::TornPrefix(40)],
            vec![Fate::Garbage(5)],
        ] {
            let mut dev = start.clone();
            dev.cut_power_after(cut);
            assert!(commit_exec(&mut dev, &next).is_err());
            let mut dev = dev.crash(&fates);
            let after_crash = epoch_of(&recovered(&mut dev));

            let retry = patterned(after_crash + 1);
            assert_eq!(
                commit_exec(&mut dev, &retry),
                Ok(()),
                "cut {cut}, fates {fates:?}"
            );
            let mut dev = dev.reboot();
            assert_eq!(epoch_of(&recovered(&mut dev)), after_crash + 1);
            assert_eq!(recovered(&mut dev).unwrap().1, retry);
        }
    }
}

/// Crashing the same commit over and over never erodes the good slot.
#[test]
fn repeated_crashes_of_the_same_commit_keep_the_good_slot() {
    let mut dev = device_with(SLOT_SECTORS, &[patterned(1), patterned(2)]);
    let good = dev.slot_image(SlotId::B).to_vec();
    for round in 0..20 {
        dev.cut_power_after(round % 3);
        assert!(commit_exec(&mut dev, &patterned(3)).is_err());
        dev = dev.crash(&[Fate::Garbage(round as u64), Fate::TornPrefix(100 + round)]);
        assert_eq!(dev.slot_image(SlotId::B), good, "round {round}");
        assert_eq!(
            recovered(&mut dev),
            Some((SlotId::B, patterned(2))),
            "round {round}"
        );
    }
}

fn check_matches_oracle(step: usize, seen: &Observation) -> Result<(), TestCaseError> {
    prop_assert_eq!(
        &seen.pre,
        &seen.oracle_pre,
        "step {}: recovery before the commit",
        step
    );
    prop_assert_eq!(
        &seen.post,
        &seen.oracle_post,
        "step {}: recovery after the crash",
        step
    );
    prop_assert!(
        matches!(seen.result, Ok(()) | Err(SlotError::Device(DevError::Io))),
        "step {}: commit returned {:?}",
        step,
        seen.result
    );
    Ok(())
}

proptest! {
    /// The slot codec model test of the design: the crate, driven against a device
    /// that tears writes at arbitrary byte offsets, agrees with the plain-Rust oracle.
    #[test]
    fn commit_crash_recover_sequences_match_the_oracle(schedule in schedule()) {
        for (step, seen) in run(&schedule).iter().enumerate() {
            check_matches_oracle(step, seen)?;
        }
    }

    /// I1 and I3: never a blend, never a third checkpoint, and the good slot is not
    /// touched.
    #[test]
    fn recovery_is_exactly_the_old_checkpoint_or_the_new_one(schedule in schedule()) {
        for (step, seen) in run(&schedule).iter().enumerate() {
            prop_assert!(
                seen.post == seen.pre || seen.post == Some(seen.committed()),
                "step {}: recovered {:?}, expected {:?} or {:?}",
                step, seen.post, seen.pre, Some(seen.committed())
            );
            prop_assert!(seen.good_slot_untouched, "step {}: the good slot changed", step);
            if seen.pre.is_some() {
                prop_assert!(seen.post.is_some(), "step {}: the checkpoint was lost", step);
            }
        }
    }

    /// Epochs never go backward across any schedule of commits and crashes.
    #[test]
    fn recovered_epochs_never_decrease(schedule in schedule()) {
        let mut last = 0;
        for (step, seen) in run(&schedule).iter().enumerate() {
            prop_assert!(epoch_of(&seen.pre) >= last, "step {}: before the commit", step);
            prop_assert!(epoch_of(&seen.post) >= epoch_of(&seen.pre), "step {}: after it", step);
            last = epoch_of(&seen.post);
        }
    }

    /// I4: once `commit_exec` returns `Ok`, that checkpoint is what the next boot
    /// recovers, and no later crash recovers an epoch below it.
    #[test]
    fn acknowledged_commits_are_durable(schedule in schedule()) {
        for (step, seen) in run(&schedule).iter().enumerate() {
            if seen.result.is_ok() {
                prop_assert_eq!(seen.pending_at_return, 0, "step {}: acknowledged unflushed", step);
                prop_assert_eq!(&seen.post, &Some(seen.committed()), "step {}", step);
            }
            prop_assert!(
                epoch_of(&seen.post) >= seen.acked,
                "step {}: recovered epoch {} is below acknowledged epoch {}",
                step, epoch_of(&seen.post), seen.acked
            );
        }
    }
}

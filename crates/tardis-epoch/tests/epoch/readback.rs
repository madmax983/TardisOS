//! RED row "Read back every epoch": over random commit sequences on the simulated
//! device, with crashes and torn writes anywhere, failed requests, retries in the same
//! boot and boots into random retained epochs, every retained epoch of the root the
//! device reads back reads as the store committed under it.

use proptest::collection::vec;
use proptest::prelude::*;
use proptest::sample::Index;
use tardis_epoch::Snapshot;

use crate::rig::{boot, check_device, commit, device, layout, store, Oracle};
use crate::sim::{Fate, Fault, SimDevice, SECTOR};

/// One event in the life of the device.
#[derive(Clone, Debug)]
enum Event {
    /// The task changes some cells and the kernel commits.
    Commit(Vec<(usize, u64)>),
    /// As `Commit`, with one request of the commit failing.
    Failing(Vec<(usize, u64)>, Fault),
    /// The power is cut after `n` more writes and flushes of a commit; then the crash.
    Cut(Vec<(usize, u64)>, usize, Vec<Fate>),
    /// A crash with nothing in flight beyond what earlier events left, then a boot into
    /// the newest epoch or into a retained one picked by the index.
    Crash(Vec<Fate>, Option<Index>),
}

fn fate() -> impl Strategy<Value = Fate> {
    prop_oneof![
        Just(Fate::Kept),
        Just(Fate::Dropped),
        (0..=SECTOR).prop_map(Fate::TornPrefix),
        (0..=SECTOR).prop_map(Fate::TornSuffix),
        any::<u64>().prop_map(Fate::Scattered),
        any::<u64>().prop_map(Fate::Garbage),
    ]
}

fn changes() -> impl Strategy<Value = Vec<(usize, u64)>> {
    vec((0usize..4, 0u64..6), 0..4)
}

fn fault() -> impl Strategy<Value = Fault> {
    prop_oneof![
        (0usize..40).prop_map(Fault::Write),
        (0usize..5).prop_map(Fault::Flush),
        (0usize..8).prop_map(Fault::Read),
    ]
}

fn event() -> impl Strategy<Value = Event> {
    prop_oneof![
        4 => changes().prop_map(Event::Commit),
        2 => (changes(), fault()).prop_map(|(c, f)| Event::Failing(c, f)),
        2 => (changes(), 0usize..48, vec(fate(), 1..4)).prop_map(|(c, n, f)| Event::Cut(c, n, f)),
        1 => (vec(fate(), 1..4), proptest::option::of(any::<Index>()))
            .prop_map(|(f, i)| Event::Crash(f, i)),
    ]
}

/// Runs a schedule and checks the device after every event.
fn run(events: Vec<Event>) {
    let layout = layout(3, 4);
    let mut dev = device(&layout);
    let mut oracle = Oracle::default();
    let mut base = Snapshot::blank();
    let mut seeds = [0u64; 4];
    let reboot = |dev: SimDevice,
                  fates: &[Fate],
                  pick: Option<Index>,
                  oracle: &mut Oracle,
                  seeds: &mut [u64; 4]| {
        let mut dev = dev.crash(fates);
        let root = check_device(&dev, &layout, oracle);
        let wanted = match (root, pick) {
            (Some(root), Some(pick)) => Some(pick.get(root.entries()).epoch),
            _ => None,
        };
        let base = boot(&mut dev, &layout, wanted, oracle);
        // The task resumes with the snapshot's pages; the seeds only drive changes.
        *seeds = [(base.epoch().0 & 0xFF) << 8; 4];
        (dev, base)
    };
    for event in events {
        match event {
            Event::Commit(c) => {
                apply(&mut seeds, &c);
                let next = resumed_store(&layout, &base, &seeds);
                let _ = commit(&mut dev, &layout, &mut base, &next, &mut oracle);
                check_device(&dev, &layout, &mut oracle);
            }
            Event::Failing(c, f) => {
                apply(&mut seeds, &c);
                let next = resumed_store(&layout, &base, &seeds);
                let before = base.clone();
                dev.inject(f);
                if commit(&mut dev, &layout, &mut base, &next, &mut oracle).is_err() {
                    assert_eq!(base, before, "a failed commit must leave the base alone");
                }
                check_device(&dev, &layout, &mut oracle);
            }
            Event::Cut(c, n, fates) => {
                apply(&mut seeds, &c);
                let next = resumed_store(&layout, &base, &seeds);
                dev.cut_power_after(n);
                let _ = commit(&mut dev, &layout, &mut base, &next, &mut oracle);
                (dev, base) = reboot(dev, &fates, None, &mut oracle, &mut seeds);
            }
            Event::Crash(fates, pick) => {
                (dev, base) = reboot(dev, &fates, pick, &mut oracle, &mut seeds);
            }
        }
    }
    let dev = dev.crash(&[Fate::Dropped]);
    check_device(&dev, &layout, &mut oracle);
}

fn apply(seeds: &mut [u64; 4], changes: &[(usize, u64)]) {
    for (cell, seed) in changes {
        seeds[*cell] = *seed;
    }
}

/// The store the task holds after `seeds` changed it: the base's pages where the seed
/// is unchanged since the boot, fresh pages elsewhere. A blank base gives fresh pages.
fn resumed_store(
    layout: &tardis_epoch::Layout,
    base: &Snapshot,
    seeds: &[u64; 4],
) -> crate::rig::Cells {
    let fresh = store(layout, seeds);
    if base.cells().is_empty() {
        return fresh;
    }
    let marker = (base.epoch().0 & 0xFF) << 8;
    base.cells()
        .iter()
        .zip(fresh)
        .zip(seeds)
        .map(|((old, new), seed)| if *seed == marker { old.clone() } else { new })
        .collect()
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(160))]

    #[test]
    fn every_retained_epoch_reads_back_as_committed(events in vec(event(), 1..24)) {
        run(events);
    }
}

#[test]
fn a_long_fixed_schedule_reads_back() {
    let mut events = Vec::new();
    for i in 0..40u64 {
        let c = vec![(usize::try_from(i % 4).unwrap(), i)];
        events.push(match i % 7 {
            0 => Event::Failing(c, Fault::Flush(usize::try_from(i % 5).unwrap())),
            3 => Event::Cut(
                c,
                usize::try_from(i * 3 % 30).unwrap(),
                vec![Fate::TornPrefix(200), Fate::Kept],
            ),
            5 => Event::Crash(vec![Fate::Kept], None),
            _ => Event::Commit(c),
        });
    }
    run(events);
}

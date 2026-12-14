//! When to kill the machine.
//!
//! A kill is a `SIGKILL` of the QEMU process. A [`KillPlan`] says when one boot is
//! killed: after a time, after the n-th event of a kind, after the disk image was seen
//! to change, or never. A [`KillSchedule`]
//! is a sequence of plans for successive boots of one disk image, drawn from a seeded
//! generator so that every schedule can be run again from its [`Seed`].
//!
//! The [`KillTracker`] is the pure part of carrying a plan out: it is fed the events of
//! a boot with their arrival times and answers when the kill is due.
use std::fmt;
use std::num::NonZeroU32;
use std::ops::RangeInclusive;
use std::time::Duration;

use tardis_slot::Epoch;

use crate::serial::{EventKind, SerialEvent};

/// The seed of a random schedule or of random damage.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Seed(pub u64);

impl fmt::Display for Seed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// A small deterministic generator (`SplitMix64`).
///
/// It is written out here, and not taken from a crate, so that a seed logged today
/// names the same schedule after any dependency update.
#[derive(Clone, Debug)]
pub struct SeededRng {
    state: u64,
}

impl SeededRng {
    /// A generator that produces the sequence of `seed`.
    #[must_use]
    pub const fn new(seed: Seed) -> Self {
        Self { state: seed.0 }
    }

    /// The next 64 bits.
    pub const fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    /// A number in `0..=max`, close to uniform (the bias is below 2^-64 per value).
    pub fn up_to(&mut self, max: u64) -> u64 {
        let span = u128::from(max) + 1;
        let scaled = (u128::from(self.next_u64()) * span) >> 64;
        // `scaled <= max` because `next_u64() < 2^64`; the fallback is never taken.
        u64::try_from(scaled).unwrap_or(max)
    }

    /// A number in the range, close to uniform. An empty range gives its start.
    pub fn in_range(&mut self, range: &RangeInclusive<u64>) -> u64 {
        let (low, high) = (*range.start(), *range.end());
        low + self.up_to(high.saturating_sub(low))
    }
}

/// When one boot is killed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KillPlan {
    /// The harness does not kill. The boot ends when the machine exits by itself,
    /// which the kernel does after `HALT`.
    Never,
    /// Kill this long after the QEMU process was started.
    AfterSpawn(Duration),
    /// Kill `delay` after the `nth` event of `kind` arrived.
    AfterEvent {
        /// The class of events counted.
        kind: EventKind,
        /// Which of them triggers the kill; 1 is the first.
        nth: NonZeroU32,
        /// How long after that event the kill is sent.
        delay: Duration,
    },
    /// Kill `delay` after the disk image was seen to change for the `changes`-th time,
    /// counted from the arrival of the `nth` event of `kind`.
    ///
    /// The kernel prints while the task is stopped and writes the image only during a
    /// commit, so a kill timed from a serial line seldom meets a write. This plan waits
    /// for the writes themselves: the harness compares the image with its last look at
    /// it every [`DISK_POLL`], so `changes` counts looks that found a difference, not
    /// single sector writes.
    AfterDiskChange {
        /// The class of events counted before the image is watched.
        kind: EventKind,
        /// Which of them starts the watch; 1 is the first.
        nth: NonZeroU32,
        /// Which observed change of the image triggers the kill; 1 is the first.
        changes: NonZeroU32,
        /// How long after that change the kill is sent.
        delay: Duration,
    },
}

/// How often the session looks at the disk image for [`KillPlan::AfterDiskChange`].
pub const DISK_POLL: Duration = Duration::from_micros(250);

impl KillPlan {
    /// Kill as soon as the `nth` event of `kind` arrived.
    #[must_use]
    pub const fn at_event(kind: EventKind, nth: NonZeroU32) -> Self {
        Self::AfterEvent {
            kind,
            nth,
            delay: Duration::ZERO,
        }
    }

    /// Kill as soon as the first event of `kind` arrived.
    #[must_use]
    pub const fn at_first(kind: EventKind) -> Self {
        Self::at_event(kind, NonZeroU32::MIN)
    }
}

impl fmt::Display for KillPlan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Never => f.write_str("never"),
            Self::AfterSpawn(delay) => write!(f, "spawn+{}us", delay.as_micros()),
            Self::AfterEvent { kind, nth, delay } => {
                write!(f, "{kind:?}#{nth}+{}us", delay.as_micros())
            }
            Self::AfterDiskChange {
                kind,
                nth,
                changes,
                delay,
            } => write!(f, "{kind:?}#{nth}/write#{changes}+{}us", delay.as_micros()),
        }
    }
}

/// Follows one boot and says when its kill is due.
#[derive(Clone, Debug)]
pub struct KillTracker {
    plan: KillPlan,
    /// Events of the plan's kind seen so far.
    seen: u32,
    /// Changes of the disk image seen since the watch started; `None` before it.
    disk_changes: Option<u32>,
    /// The time of the kill, measured from the start of the QEMU process.
    deadline: Option<Duration>,
}

impl KillTracker {
    /// A tracker for a boot that has printed nothing yet.
    #[must_use]
    pub const fn new(plan: KillPlan) -> Self {
        let deadline = match plan {
            KillPlan::AfterSpawn(delay) => Some(delay),
            KillPlan::Never | KillPlan::AfterEvent { .. } | KillPlan::AfterDiskChange { .. } => {
                None
            }
        };
        Self {
            plan,
            seen: 0,
            disk_changes: None,
            deadline,
        }
    }

    /// Records an event that arrived `at` after the QEMU process was started.
    pub fn observe(&mut self, event: &SerialEvent, at: Duration) {
        let (kind, nth) = match self.plan {
            KillPlan::AfterEvent { kind, nth, .. }
            | KillPlan::AfterDiskChange { kind, nth, .. } => (kind, nth),
            KillPlan::Never | KillPlan::AfterSpawn(_) => return,
        };
        if event.kind() != kind {
            return;
        }
        self.seen = self.seen.saturating_add(1);
        if self.seen == nth.get() {
            match self.plan {
                KillPlan::AfterEvent { delay, .. } => {
                    self.deadline = Some(at.saturating_add(delay));
                }
                _ => self.disk_changes = Some(0),
            }
        }
    }

    /// Whether the session must look at the disk image now: the awaited event of a
    /// [`KillPlan::AfterDiskChange`] arrived and the awaited change did not yet.
    #[must_use]
    pub const fn watches_disk(&self) -> bool {
        self.disk_changes.is_some() && self.deadline.is_none()
    }

    /// Records that the disk image was seen to differ from the last look at it, `at`
    /// after the QEMU process was started. Ignored while the image is not watched.
    pub const fn observe_disk_change(&mut self, at: Duration) {
        if !self.watches_disk() {
            return;
        }
        if let (KillPlan::AfterDiskChange { changes, delay, .. }, Some(seen)) =
            (self.plan, self.disk_changes.as_mut())
        {
            *seen = seen.saturating_add(1);
            if *seen == changes.get() {
                self.deadline = Some(at.saturating_add(delay));
            }
        }
    }

    /// When the kill is due, measured from the start of the QEMU process. `None` while
    /// the event the plan waits for has not arrived, and always for [`KillPlan::Never`].
    #[must_use]
    pub const fn deadline(&self) -> Option<Duration> {
        self.deadline
    }
}

/// The ranges random schedules are drawn from.
///
/// Times depend on the machine: QEMU takes seconds to reach the kernel, the model
/// machine of the harness's own tests takes none.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScheduleShape {
    /// How many boots are killed in one schedule.
    pub boots: RangeInclusive<u64>,
    /// Longest delay of a kill timed from the start of the process. Such a kill can
    /// land in the firmware, in the bootloader or anywhere in the kernel.
    pub max_spawn_delay: Duration,
    /// Highest `nth` of a kill that waits for the n-th `TICK`.
    pub max_ticks: NonZeroU32,
    /// Highest `nth` of a kill that waits for the n-th `COMMIT`.
    pub max_commits: NonZeroU32,
    /// Longest delay between the awaited event and the kill.
    pub max_event_delay: Duration,
    /// Highest `changes` of a kill that waits for the image to change.
    pub max_disk_changes: NonZeroU32,
    /// Boots into the past: about one boot in four names an epoch up to this many back
    /// from the newest retained one (see [`past_epoch`]). A depth at or beyond the
    /// number of retained epochs names one that is not retained. `None`: every boot
    /// resumes the newest.
    pub max_past_depth: Option<u64>,
}

/// Plans for successive boots of one disk image.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KillSchedule {
    /// The seed the schedule was drawn from.
    pub seed: Seed,
    /// One plan per boot, in order.
    pub boots: Vec<KillPlan>,
    /// For the boot of the same index, how far back from the newest retained epoch it
    /// asks to resume (see [`past_epoch`]); `None`, or no entry, asks for the newest.
    pub past: Vec<Option<u64>>,
}

impl KillSchedule {
    /// Draws the schedule of `seed`. The same seed and shape always give the same
    /// schedule.
    ///
    /// Of ten kills, about one is timed from the start of the process, one waits for
    /// the boot report, two for a `TICK`, three for a `COMMIT`, and three wait for the
    /// disk image to change after the boot report or a `COMMIT`; the last kind lands
    /// inside a commit. One delay in four is zero.
    ///
    /// The boots into the past are drawn after the plans, so a seed names the same
    /// plans with and without them.
    #[must_use]
    pub fn random(seed: Seed, shape: &ScheduleShape) -> Self {
        let mut rng = SeededRng::new(seed);
        let count = rng.in_range(&shape.boots);
        let boots: Vec<KillPlan> = (0..count).map(|_| random_plan(&mut rng, shape)).collect();
        let past = shape.max_past_depth.map_or_else(Vec::new, |max| {
            boots
                .iter()
                .map(|_| (rng.up_to(3) == 0).then(|| rng.up_to(max)))
                .collect()
        });
        Self { seed, boots, past }
    }

    /// How far back from the newest retained epoch boot `index` asks to resume.
    #[must_use]
    pub fn past_depth(&self, index: usize) -> Option<u64> {
        self.past.get(index).copied().flatten()
    }
}

/// The epoch that a boot `depth` back from the newest names, given the epochs the device
/// retains, oldest first.
///
/// Depth 0 is the newest. A depth at or beyond the number retained names an epoch that
/// is not retained: the one just below the oldest (it aged out) when there is one, and
/// otherwise one above the newest (it never existed).
#[must_use]
pub fn past_epoch(depth: u64, retained: &[Epoch]) -> Epoch {
    let count = retained.len() as u64;
    if let Some(index) = count
        .checked_sub(depth.saturating_add(1))
        .and_then(|index| usize::try_from(index).ok())
    {
        return retained[index];
    }
    match retained.first() {
        Some(oldest) if oldest.0 > 1 => Epoch(oldest.0 - 1),
        _ => {
            let newest = retained.last().map_or(0, |epoch| epoch.0);
            Epoch(
                newest
                    .saturating_add(1)
                    .saturating_add(depth.saturating_sub(count)),
            )
        }
    }
}

impl fmt::Display for KillSchedule {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "seed {}:", self.seed)?;
        for (index, plan) in self.boots.iter().enumerate() {
            write!(f, " {plan}")?;
            if let Some(depth) = self.past_depth(index) {
                write!(f, "@past{depth}")?;
            }
        }
        Ok(())
    }
}

fn micros(duration: Duration) -> u64 {
    u64::try_from(duration.as_micros()).unwrap_or(u64::MAX)
}

fn random_nth(rng: &mut SeededRng, max: NonZeroU32) -> NonZeroU32 {
    let drawn = rng.in_range(&(1..=u64::from(max.get())));
    u32::try_from(drawn)
        .ok()
        .and_then(NonZeroU32::new)
        .unwrap_or(max)
}

fn random_plan(rng: &mut SeededRng, shape: &ScheduleShape) -> KillPlan {
    let choice = rng.up_to(9);
    if choice == 0 {
        return KillPlan::AfterSpawn(Duration::from_micros(
            rng.up_to(micros(shape.max_spawn_delay)),
        ));
    }
    let on_disk_change = choice >= 7;
    // A watched commit is the first of the boot (7), or the one after a `COMMIT`.
    let (kind, nth) = match choice {
        1 | 7 => (EventKind::BootReport, NonZeroU32::MIN),
        2 | 3 => (EventKind::Tick, random_nth(rng, shape.max_ticks)),
        _ => (EventKind::Commit, random_nth(rng, shape.max_commits)),
    };
    let changes = if on_disk_change {
        random_nth(rng, shape.max_disk_changes)
    } else {
        NonZeroU32::MIN
    };
    let delay = if rng.up_to(3) == 0 {
        Duration::ZERO
    } else {
        Duration::from_micros(rng.up_to(micros(shape.max_event_delay)))
    };
    if on_disk_change {
        KillPlan::AfterDiskChange {
            kind,
            nth,
            changes,
            delay,
        }
    } else {
        KillPlan::AfterEvent { kind, nth, delay }
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;
    use tardis_slot::Epoch;

    use super::*;
    use crate::serial::Counter;

    const fn nth(n: u32) -> NonZeroU32 {
        match NonZeroU32::new(n) {
            Some(n) => n,
            None => NonZeroU32::MIN,
        }
    }

    fn shape() -> ScheduleShape {
        ScheduleShape {
            boots: 1..=4,
            max_spawn_delay: Duration::from_millis(900),
            max_ticks: nth(20),
            max_commits: nth(3),
            max_event_delay: Duration::from_millis(40),
            max_disk_changes: nth(4),
            max_past_depth: Some(9),
        }
    }

    const TICK: SerialEvent = SerialEvent::Tick(Counter(1));
    const COMMIT: SerialEvent = SerialEvent::Commit {
        epoch: Epoch(1),
        counter: Counter(1),
    };

    #[test]
    fn splitmix_matches_its_reference_vectors() {
        // First outputs of `SplitMix64` for seed 1234567, from the reference
        // implementation by Sebastiano Vigna.
        let mut rng = SeededRng::new(Seed(1_234_567));
        assert_eq!(rng.next_u64(), 6_457_827_717_110_365_317);
        assert_eq!(rng.next_u64(), 3_203_168_211_198_807_973);
        assert_eq!(rng.next_u64(), 9_817_491_932_198_370_423);
    }

    #[test]
    fn a_never_plan_has_no_deadline() {
        let mut tracker = KillTracker::new(KillPlan::Never);
        tracker.observe(&TICK, Duration::from_secs(1));
        assert_eq!(tracker.deadline(), None);
    }

    #[test]
    fn a_timed_plan_is_due_from_the_start() {
        let delay = Duration::from_millis(250);
        let mut tracker = KillTracker::new(KillPlan::AfterSpawn(delay));
        assert_eq!(tracker.deadline(), Some(delay));
        tracker.observe(&TICK, Duration::from_secs(1));
        assert_eq!(tracker.deadline(), Some(delay));
    }

    #[test]
    fn an_event_plan_waits_for_the_nth_event_of_its_kind() {
        let delay = Duration::from_millis(7);
        let mut tracker = KillTracker::new(KillPlan::AfterEvent {
            kind: EventKind::Commit,
            nth: nth(2),
            delay,
        });
        tracker.observe(&TICK, Duration::from_millis(1));
        tracker.observe(&COMMIT, Duration::from_millis(2));
        tracker.observe(&TICK, Duration::from_millis(3));
        assert_eq!(tracker.deadline(), None);
        tracker.observe(&COMMIT, Duration::from_millis(10));
        assert_eq!(tracker.deadline(), Some(Duration::from_millis(17)));
        // Later events do not move the deadline.
        tracker.observe(&COMMIT, Duration::from_millis(50));
        assert_eq!(tracker.deadline(), Some(Duration::from_millis(17)));
    }

    #[test]
    fn a_disk_plan_watches_the_image_after_its_event_and_counts_changes() {
        let mut tracker = KillTracker::new(KillPlan::AfterDiskChange {
            kind: EventKind::Commit,
            nth: nth(1),
            changes: nth(2),
            delay: Duration::from_millis(1),
        });
        // Before the event the image is not watched and changes do not count.
        assert!(!tracker.watches_disk());
        tracker.observe_disk_change(Duration::from_millis(1));
        tracker.observe(&TICK, Duration::from_millis(2));
        assert!(!tracker.watches_disk());
        tracker.observe(&COMMIT, Duration::from_millis(3));
        assert!(tracker.watches_disk());
        assert_eq!(tracker.deadline(), None);
        tracker.observe_disk_change(Duration::from_millis(5));
        assert!(tracker.watches_disk());
        tracker.observe_disk_change(Duration::from_millis(9));
        assert_eq!(tracker.deadline(), Some(Duration::from_millis(10)));
        // The watch is over; later changes and events move nothing.
        assert!(!tracker.watches_disk());
        tracker.observe_disk_change(Duration::from_millis(20));
        tracker.observe(&COMMIT, Duration::from_millis(30));
        assert_eq!(tracker.deadline(), Some(Duration::from_millis(10)));

        // The other plans never watch the image.
        for plan in [
            KillPlan::Never,
            KillPlan::AfterSpawn(Duration::ZERO),
            KillPlan::at_first(EventKind::Commit),
        ] {
            let mut tracker = KillTracker::new(plan);
            tracker.observe(&COMMIT, Duration::ZERO);
            assert!(!tracker.watches_disk());
            let before = tracker.deadline();
            tracker.observe_disk_change(Duration::from_secs(1));
            assert_eq!(tracker.deadline(), before);
        }
    }

    #[test]
    fn the_shortcuts_build_immediate_plans() {
        assert_eq!(
            KillPlan::at_first(EventKind::BootReport),
            KillPlan::AfterEvent {
                kind: EventKind::BootReport,
                nth: nth(1),
                delay: Duration::ZERO
            }
        );
        let mut tracker = KillTracker::new(KillPlan::at_first(EventKind::BootReport));
        tracker.observe(&SerialEvent::NoValidCheckpoint, Duration::from_millis(4));
        assert_eq!(tracker.deadline(), Some(Duration::from_millis(4)));
    }

    #[test]
    fn plans_and_schedules_are_displayed_for_logs() {
        let schedule = KillSchedule {
            seed: Seed(9),
            boots: vec![
                KillPlan::Never,
                KillPlan::AfterSpawn(Duration::from_millis(2)),
                KillPlan::AfterEvent {
                    kind: EventKind::Tick,
                    nth: nth(3),
                    delay: Duration::from_micros(5),
                },
                KillPlan::AfterDiskChange {
                    kind: EventKind::Commit,
                    nth: nth(2),
                    changes: nth(4),
                    delay: Duration::ZERO,
                },
            ],
            past: vec![None, Some(3)],
        };
        assert_eq!(
            schedule.to_string(),
            "seed 9: never spawn+2000us@past3 Tick#3+5us Commit#2/write#4+0us"
        );
    }

    #[test]
    fn a_boot_into_the_past_names_a_retained_epoch_or_one_that_is_not() {
        let retained = [Epoch(4), Epoch(5), Epoch(7)];
        assert_eq!(past_epoch(0, &retained), Epoch(7));
        assert_eq!(past_epoch(1, &retained), Epoch(5));
        assert_eq!(past_epoch(2, &retained), Epoch(4));
        // Beyond the oldest: the epoch that aged out last.
        assert_eq!(past_epoch(3, &retained), Epoch(3));
        assert_eq!(past_epoch(u64::MAX, &retained), Epoch(3));
        // Nothing aged out yet: an epoch that never existed.
        let young = [Epoch(1), Epoch(2)];
        assert_eq!(past_epoch(2, &young), Epoch(3));
        assert_eq!(past_epoch(4, &young), Epoch(5));
        assert_eq!(past_epoch(0, &[]), Epoch(1));
        assert_eq!(past_epoch(2, &[]), Epoch(3));
    }

    #[test]
    fn some_boots_go_into_the_past_and_the_plans_stay_what_the_seed_named() {
        let without = ScheduleShape {
            max_past_depth: None,
            ..shape()
        };
        let mut past = 0;
        for seed in 0..200 {
            let with_past = KillSchedule::random(Seed(seed), &shape());
            let plain = KillSchedule::random(Seed(seed), &without);
            assert_eq!(with_past.boots, plain.boots);
            assert!(plain.past.is_empty());
            assert_eq!(with_past.past.len(), with_past.boots.len());
            for index in 0..with_past.boots.len() {
                if let Some(depth) = with_past.past_depth(index) {
                    assert!(depth <= 9);
                    past += 1;
                }
            }
        }
        assert!(past > 0);
    }

    #[test]
    fn schedules_cover_every_kind_of_kill() {
        let mut spawn = 0;
        let mut on_disk = std::collections::HashSet::new();
        let mut kinds = std::collections::HashSet::new();
        let mut zero_delays = 0;
        for seed in 0..200 {
            for plan in KillSchedule::random(Seed(seed), &shape()).boots {
                match plan {
                    KillPlan::Never => panic!("random schedules always kill"),
                    KillPlan::AfterSpawn(_) => spawn += 1,
                    KillPlan::AfterEvent { kind, delay, .. } => {
                        kinds.insert(kind);
                        zero_delays += u32::from(delay.is_zero());
                    }
                    KillPlan::AfterDiskChange { kind, .. } => {
                        on_disk.insert(kind);
                    }
                }
            }
        }
        assert!(spawn > 0 && zero_delays > 0);
        assert_eq!(on_disk, [EventKind::BootReport, EventKind::Commit].into());
        assert_eq!(
            kinds,
            [EventKind::BootReport, EventKind::Tick, EventKind::Commit].into()
        );
    }

    proptest! {
        #[test]
        fn up_to_stays_in_range(seed in any::<u64>(), max in any::<u64>()) {
            let mut rng = SeededRng::new(Seed(seed));
            prop_assert!(rng.up_to(max) <= max);
            prop_assert_eq!(rng.up_to(0), 0);
        }

        #[test]
        fn in_range_stays_in_range(seed in any::<u64>(), a in any::<u64>(), b in any::<u64>()) {
            let (low, high) = (a.min(b), a.max(b));
            let mut rng = SeededRng::new(Seed(seed));
            prop_assert!((low..=high).contains(&rng.in_range(&(low..=high))));
        }

        #[test]
        fn a_seed_names_one_schedule_within_the_shape(seed in any::<u64>()) {
            let shape = shape();
            let schedule = KillSchedule::random(Seed(seed), &shape);
            prop_assert_eq!(&schedule, &KillSchedule::random(Seed(seed), &shape));
            prop_assert_eq!(schedule.seed, Seed(seed));
            prop_assert!(shape.boots.contains(&(schedule.boots.len() as u64)));
            for plan in schedule.boots {
                match plan {
                    KillPlan::Never => prop_assert!(false, "random schedules always kill"),
                    KillPlan::AfterSpawn(delay) => prop_assert!(delay <= shape.max_spawn_delay),
                    KillPlan::AfterEvent { kind, nth, delay } => {
                        prop_assert!(delay <= shape.max_event_delay);
                        let max = match kind {
                            EventKind::Tick => shape.max_ticks,
                            EventKind::Commit => shape.max_commits,
                            _ => NonZeroU32::MIN,
                        };
                        prop_assert!(nth <= max);
                    }
                    KillPlan::AfterDiskChange { kind, nth, changes, delay } => {
                        prop_assert!(delay <= shape.max_event_delay);
                        prop_assert!(changes <= shape.max_disk_changes);
                        prop_assert!(kind == EventKind::BootReport || kind == EventKind::Commit);
                        let max = if kind == EventKind::Commit {
                            shape.max_commits
                        } else {
                            NonZeroU32::MIN
                        };
                        prop_assert!(nth <= max);
                    }
                }
            }
        }

        /// The deadline is set exactly when the nth matching event arrives.
        #[test]
        fn the_tracker_counts_only_its_kind(
            ticks_before in 0u32..5,
            wanted in 1u32..5,
            commits in 0u32..8,
        ) {
            let mut tracker = KillTracker::new(KillPlan::at_event(EventKind::Commit, nth(wanted)));
            for _ in 0..ticks_before {
                tracker.observe(&TICK, Duration::ZERO);
            }
            for seen in 1..=commits {
                tracker.observe(&COMMIT, Duration::from_millis(u64::from(seen)));
                prop_assert_eq!(tracker.deadline().is_some(), seen >= wanted);
            }
            if commits >= wanted {
                prop_assert_eq!(tracker.deadline(), Some(Duration::from_millis(u64::from(wanted))));
            }
        }
    }
}

//! The observable properties of Milestones 0 and 1, as pure functions over transcripts.
//!
//! Each checker takes the boots of one disk image in order and returns every
//! [`Violation`] it finds; an empty result means the property holds. The checkers judge
//! only what the kernel printed, and what each boot was asked to resume
//! ([`BootTranscript::resume_epoch`]). They assume nothing damaged the image between
//! boots: the fault-injection tests assert their expectations directly.
//!
//! | Checker | Property |
//! |---|---|
//! | [`check_resume_bounds`] | A `RESUME` names the epoch the boot asked for, or the newest one; its counter is the one that epoch's `COMMIT` announced; without a name it is not behind the last `COMMIT`; and its counter is at most the last `TICK` seen |
//! | [`check_epochs_monotone`] | The newest epoch on the device never goes backward, and no `COMMIT` repeats an epoch or goes below one an earlier boot saw |
//! | [`check_zero_only_without_commit`] | `NO VALID CHECKPOINT` appears only while no commit was acknowledged |
//! | [`check_boot_shape`] | Each boot reports once, before it counts, explains a fresh start, commits in order, reports no panic, runs nothing after a refusal, and leaves by itself only after `HALT` |
//! | [`check_retained`] | The `RETAIN` lines list the last K epochs, oldest first, each with the parent and the counter its commit had, every acknowledged epoch of the window among them |
//! | [`check_no_failed_commits`] | No boot reports a failed commit. Holds only for boots whose device was given no fault, so it is not part of [`check_all`] |
//!
//! Two kinds of `# ` lines are read by [`check_boot_shape`], by their first words:
//! [`COMMIT_FAILED`] and [`PANIC`]. Every other diagnostic is free text, except that
//! the lines after `NO VALID CHECKPOINT` must say `blank` or `damaged`.
//!
//! # History
//!
//! A boot into the past resumes below the last `COMMIT` on purpose, so three properties
//! of Milestone 0 are restated over the history of commits (design doc, "Contract
//! between kernel and harness"): the newest epoch on the device never regresses; a
//! `RESUME` carries the counter its epoch's `COMMIT` announced and is the newest epoch
//! unless the boot named another; and the first `COMMIT` after a boot into the past
//! goes one past the newest.
//!
//! An epoch may reach its commit point without a `COMMIT`: when the final flush of its
//! commit fails (a [`COMMIT_FAILED`] line), or when the kill comes after its header
//! write. Such an epoch may be listed later. [`check_retained`] accepts it only with the
//! epoch number that commit would have had, the parent it would have had, and a counter
//! between its parent's and the last `TICK` of its boot.
use std::collections::BTreeMap;
use std::ops::RangeInclusive;

use tardis_slot::Epoch;

use crate::serial::{Counter, SerialEvent};
use crate::session::{BootEnd, BootTranscript, Retained};

/// How the `# ` line of a commit that was not acknowledged starts, after the `# `.
///
/// After such a line the next `COMMIT` of the boot may skip an epoch: the failed commit
/// may have left its checkpoint on the device, and the kernel then commits past it.
/// Each line excuses one epoch, because one failed commit leaves at most one checkpoint.
pub const COMMIT_FAILED: &str = "COMMIT FAILED";

/// How the `# ` line of a kernel panic starts, after the `# `.
pub const PANIC: &str = "PANIC";

/// The one switch for the upper bound of [`check_resume_bounds`].
///
/// The bound assumes that no serial output is lost when QEMU is killed. The design
/// allows dropping it if it proves flaky: set this to `false`.
pub const CHECK_UPPER_BOUND: bool = true;

/// K of a kernel built without `TARDIS_K`, and of the model machine: how many epochs
/// the device retains.
pub const DEFAULT_RETENTION: u64 = 8;

/// Which bounds the checkers apply.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CheckOptions {
    /// Whether a `RESUME` counter must be at most the last `TICK` seen, and the counter
    /// of an epoch that was never acknowledged at most the last `TICK` of its boot.
    pub upper_bound: bool,
    /// K: how many epochs the device retains.
    pub retention: u64,
}

impl Default for CheckOptions {
    /// Follows [`CHECK_UPPER_BOUND`] and [`DEFAULT_RETENTION`].
    fn default() -> Self {
        Self {
            upper_bound: CHECK_UPPER_BOUND,
            retention: DEFAULT_RETENTION,
        }
    }
}

/// One way a sequence of boots breaks a property. `boot` counts boots from 0.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Violation {
    /// Work the kernel acknowledged was lost: a boot that named no epoch resumed one
    /// older than the last `COMMIT`.
    #[error(
        "boot {boot}: RESUME {epoch} {counter} is behind the last acknowledged \
         COMMIT {committed_epoch} {committed_counter}"
    )]
    ResumeBehindCommit {
        /// The boot that resumed.
        boot: usize,
        /// The epoch it resumed at.
        epoch: Epoch,
        /// The counter it resumed at.
        counter: Counter,
        /// The epoch of the last `COMMIT` seen before.
        committed_epoch: Epoch,
        /// The counter of the last `COMMIT` seen before.
        committed_counter: Counter,
    },
    /// The kernel resumed an acknowledged epoch with another counter than its `COMMIT`
    /// announced.
    #[error(
        "boot {boot}: RESUME {epoch} {counter}, but COMMIT {epoch} {committed} was acknowledged"
    )]
    ResumeCounterMismatch {
        /// The boot that resumed.
        boot: usize,
        /// The epoch it resumed at.
        epoch: Epoch,
        /// The counter it resumed at.
        counter: Counter,
        /// The counter the `COMMIT` of that epoch announced.
        committed: Counter,
    },
    /// The kernel resumed with a counter the task never reported.
    #[error("boot {boot}: RESUME counter {counter} is ahead of the last TICK seen, {last_tick:?}")]
    ResumeAheadOfTick {
        /// The boot that resumed.
        boot: usize,
        /// The counter it resumed at.
        counter: Counter,
        /// The last `TICK` seen before, if any.
        last_tick: Option<Counter>,
    },
    /// A boot that named an epoch resumed another one.
    #[error("boot {boot}: RESUME {epoch}, but the boot asked for epoch {named}")]
    ResumeNotNamed {
        /// The boot.
        boot: usize,
        /// The epoch it resumed.
        epoch: Epoch,
        /// The epoch it was asked for.
        named: Epoch,
    },
    /// A boot that named no epoch resumed one that is not the newest it listed.
    #[error("boot {boot}: RESUME {epoch} names no epoch, so it must be the newest, {newest}")]
    ResumeNotNewest {
        /// The boot.
        boot: usize,
        /// The epoch it resumed.
        epoch: Epoch,
        /// The newest epoch its `RETAIN` lines listed.
        newest: Epoch,
    },
    /// A boot resumed an epoch its own `RETAIN` lines do not list.
    #[error("boot {boot}: RESUME {epoch}, but no RETAIN line lists epoch {epoch}")]
    ResumeNotRetained {
        /// The boot.
        boot: usize,
        /// The epoch it resumed.
        epoch: Epoch,
    },
    /// A boot resumed an epoch with another counter than its own `RETAIN` line gives.
    #[error("boot {boot}: RESUME {epoch} {counter}, but its RETAIN line says counter {listed}")]
    ResumeDisagreesWithRetain {
        /// The boot.
        boot: usize,
        /// The epoch it resumed.
        epoch: Epoch,
        /// The counter it resumed at.
        counter: Counter,
        /// The counter the `RETAIN` line gives.
        listed: Counter,
    },
    /// The newest epoch on the device went backward.
    #[error("boot {boot}: epoch {epoch} at boot is behind epoch {previous} of an earlier boot")]
    EpochRegressed {
        /// The boot that reported the lower epoch.
        boot: usize,
        /// The newest epoch it found; 0 for `NO VALID CHECKPOINT`.
        epoch: Epoch,
        /// The highest epoch found by an earlier boot.
        previous: Epoch,
    },
    /// A `COMMIT` repeated an epoch, or went below one an earlier boot committed or
    /// found on the device.
    #[error(
        "boot {boot}: COMMIT {epoch} is not above epoch {previous}, which an earlier boot \
         committed or found on the device"
    )]
    CommitEpochReused {
        /// The boot.
        boot: usize,
        /// The epoch committed.
        epoch: Epoch,
        /// The highest epoch an earlier boot committed or found.
        previous: Epoch,
    },
    /// A fresh start although a commit had been acknowledged.
    #[error(
        "boot {boot}: NO VALID CHECKPOINT although COMMIT {committed_epoch} \
         {committed_counter} was acknowledged"
    )]
    ResetAfterCommit {
        /// The boot that started fresh.
        boot: usize,
        /// The epoch of the last `COMMIT` seen before.
        committed_epoch: Epoch,
        /// The counter of the last `COMMIT` seen before.
        committed_counter: Counter,
    },
    /// More than one `RESUME`, `NO VALID CHECKPOINT` or `NO SUCH EPOCH` in one boot.
    #[error("boot {boot}: more than one boot report")]
    RepeatedBootReport {
        /// The boot.
        boot: usize,
    },
    /// A `TICK`, `COMMIT`, `HALT` or `RETAIN` before the boot report.
    #[error("boot {boot}: `{event}` before RESUME or NO VALID CHECKPOINT")]
    EventBeforeBootReport {
        /// The boot.
        boot: usize,
        /// The early event.
        event: SerialEvent,
    },
    /// A `TICK` or `COMMIT` after `NO SUCH EPOCH`: a boot that refused its epoch must
    /// resume nothing.
    #[error("boot {boot}: `{event}` after NO SUCH EPOCH")]
    RunAfterRefusal {
        /// The boot.
        boot: usize,
        /// The event.
        event: SerialEvent,
    },
    /// A `COMMIT` whose epoch is not the one after the previous epoch of the boot, nor,
    /// after failed commits, at most as many epochs further as commits failed.
    #[error("boot {boot}: COMMIT {epoch}, expected epoch {expected}")]
    CommitOutOfSequence {
        /// The boot.
        boot: usize,
        /// The epoch printed.
        epoch: Epoch,
        /// The epoch that follows the boot report or the previous commit.
        expected: Epoch,
    },
    /// A `COMMIT` or `TICK` whose counter is behind an earlier one of the same boot.
    #[error("boot {boot}: `{event}` goes back from counter {previous}")]
    CounterWentBack {
        /// The boot.
        boot: usize,
        /// The event with the lower counter.
        event: SerialEvent,
        /// The counter reached before it.
        previous: Counter,
    },
    /// A `HALT` for an epoch other than the last one committed.
    #[error("boot {boot}: HALT {epoch} does not follow COMMIT {epoch}")]
    HaltWithoutCommit {
        /// The boot.
        boot: usize,
        /// The epoch of the `HALT`.
        epoch: Epoch,
    },
    /// The machine left by itself without a `HALT` as its last line: it crashed, or the
    /// kernel stopped at boot.
    #[error("boot {boot}: the machine left by itself (exit code {code:?}) without a HALT")]
    ExitWithoutHalt {
        /// The boot.
        boot: usize,
        /// The exit code of the process, if it was not ended by a signal.
        code: Option<i32>,
    },
    /// The kernel reported a panic.
    #[error("boot {boot}: the kernel panicked: {line:?}")]
    PanicReported {
        /// The boot.
        boot: usize,
        /// The text of the diagnostic line.
        line: String,
    },
    /// The boot counted or committed after `NO VALID CHECKPOINT` without a `# ` line in
    /// between that says exactly one of `blank` and `damaged`.
    #[error(
        "boot {boot}: NO VALID CHECKPOINT is not followed by a `# ` line that says either \
         blank or damaged"
    )]
    UnexplainedFreshStart {
        /// The boot.
        boot: usize,
    },
    /// A commit was reported as failed in a boot whose device was given no fault.
    #[error("boot {boot}: a commit failed on a device without a fault: {line:?}")]
    FailedCommitWithoutFault {
        /// The boot.
        boot: usize,
        /// The text of the diagnostic line.
        line: String,
    },
    /// A complete line that is not part of the serial contract.
    #[error("boot {boot}: line outside the serial contract: {line:?}")]
    GarbageLine {
        /// The boot.
        boot: usize,
        /// The line, lossily decoded.
        line: String,
    },
    /// A boot that resumed or refused went on without listing its retained epochs.
    #[error("boot {boot}: the boot report is not followed by RETAIN lines")]
    MissingRetainLines {
        /// The boot.
        boot: usize,
    },
    /// The `RETAIN` lines are not in ascending epoch order without repeats.
    #[error("boot {boot}: RETAIN {epoch} follows RETAIN {previous}; oldest first, no repeats")]
    RetainNotAscending {
        /// The boot.
        boot: usize,
        /// The epoch out of order.
        epoch: Epoch,
        /// The epoch listed before it.
        previous: Epoch,
    },
    /// More `RETAIN` lines than the device retains epochs.
    #[error("boot {boot}: {count} RETAIN lines, but the device retains {retention} epochs")]
    TooManyRetained {
        /// The boot.
        boot: usize,
        /// The `RETAIN` lines printed.
        count: usize,
        /// K.
        retention: u64,
    },
    /// A `RETAIN` line for an epoch whose commit had another parent or counter.
    #[error(
        "boot {boot}: RETAIN {epoch} {parent} {counter}, but epoch {epoch} was committed with \
         parent {expected_parent} and counter {expected_counter}"
    )]
    RetainMismatch {
        /// The boot.
        boot: usize,
        /// The epoch listed.
        epoch: Epoch,
        /// The parent listed.
        parent: Epoch,
        /// The counter listed.
        counter: Counter,
        /// The parent of its commit.
        expected_parent: Epoch,
        /// The counter of its commit.
        expected_counter: Counter,
    },
    /// A `RETAIN` line for an epoch that no commit acknowledged and that no commit that
    /// may have reached its commit point without an acknowledgement explains.
    #[error(
        "boot {boot}: RETAIN {epoch} {parent} {counter} names an epoch that was never \
         acknowledged and that no unacknowledged commit can have left"
    )]
    RetainUnexplained {
        /// The boot.
        boot: usize,
        /// The epoch listed.
        epoch: Epoch,
        /// The parent listed.
        parent: Epoch,
        /// The counter listed.
        counter: Counter,
    },
    /// An acknowledged epoch is newer than the newest epoch the device lists.
    #[error(
        "boot {boot}: the newest RETAIN is epoch {newest}, but COMMIT {committed} was acknowledged"
    )]
    RetainedBehindCommit {
        /// The boot.
        boot: usize,
        /// The newest epoch listed.
        newest: Epoch,
        /// The newest acknowledged epoch.
        committed: Epoch,
    },
    /// An acknowledged epoch that the window of the last K must hold is not listed.
    #[error("boot {boot}: acknowledged epoch {epoch} is in the retention window but not listed")]
    AcknowledgedNotRetained {
        /// The boot.
        boot: usize,
        /// The epoch missing.
        epoch: Epoch,
    },
    /// `NO SUCH EPOCH` for an epoch the boot lists as retained, or for an epoch it was not
    /// asked for.
    #[error(
        "boot {boot}: NO SUCH EPOCH {epoch}, but the boot asked for {named:?} and lists {listed}"
    )]
    RefusalUnfounded {
        /// The boot.
        boot: usize,
        /// The epoch refused.
        epoch: Epoch,
        /// The epoch the boot was asked for.
        named: Option<Epoch>,
        /// Whether the boot's `RETAIN` lines list the epoch refused.
        listed: bool,
    },
}

/// The parent and the counter an epoch was committed with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Known {
    parent: Epoch,
    counter: Counter,
}

/// A commit that may have reached its commit point without a `COMMIT`: its epoch is one
/// of `epochs`, its parent is `parent`, and its counter is in `counters`.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Pending {
    epochs: RangeInclusive<u64>,
    parent: Epoch,
    counters: RangeInclusive<u64>,
}

/// What the boots before the current one printed, as far as the checkers need it.
#[derive(Clone, Debug, Default)]
struct History {
    /// Every acknowledged epoch, with its parent and counter.
    acked: BTreeMap<Epoch, Known>,
    /// Unacknowledged epochs that a `RETAIN` line listed: they reached their commit
    /// point, and later boots must list them the same way.
    listed: BTreeMap<Epoch, Known>,
    /// Commits that may have reached their commit point unacknowledged.
    pending: Vec<Pending>,
    /// The last `TICK` seen.
    last_tick: Option<Counter>,
}

impl History {
    /// The acknowledged epoch with the highest number, with its counter.
    fn last_commit(&self) -> Option<(Epoch, Counter)> {
        self.acked
            .iter()
            .next_back()
            .map(|(epoch, known)| (*epoch, known.counter))
    }

    /// What is known about `epoch`: acknowledged, or listed before.
    fn known(&self, epoch: Epoch) -> Option<Known> {
        self.acked
            .get(&epoch)
            .or_else(|| self.listed.get(&epoch))
            .copied()
    }

    /// Takes in one more boot.
    fn record(&mut self, boot: &BootTranscript, options: CheckOptions) {
        // The parent of the next commit of the boot, with its counter.
        let mut base: Option<(Epoch, Counter)> = None;
        // The epoch the first commit of the boot gets, once the report is known.
        let mut newest_listed: Option<Epoch> = None;
        let mut next: Option<u64> = None;
        let mut failures = 0_u64;
        let mut refused = false;
        let mut last_tick: Option<Counter> = None;
        let pending = |base: (Epoch, Counter),
                       first: u64,
                       failures: u64,
                       last_tick: Option<Counter>| Pending {
            epochs: first..=first.saturating_add(failures),
            parent: base.0,
            counters: base.1 .0..=if options.upper_bound {
                last_tick.map_or(base.1 .0, |tick| tick.0.max(base.1 .0))
            } else {
                u64::MAX
            },
        };
        let first_of = |base: (Epoch, Counter), newest_listed: Option<Epoch>| {
            base.0
                .max(newest_listed.unwrap_or(Epoch(0)))
                .0
                .saturating_add(1)
        };
        for event in &boot.events {
            match event {
                SerialEvent::Resume { epoch, counter } if base.is_none() && !refused => {
                    base = Some((*epoch, *counter));
                }
                SerialEvent::NoValidCheckpoint if base.is_none() && !refused => {
                    base = Some((Epoch(0), Counter(0)));
                }
                SerialEvent::NoSuchEpoch(_) => refused = true,
                SerialEvent::Retain { epoch, .. } => {
                    newest_listed = newest_listed.max(Some(*epoch));
                }
                SerialEvent::Tick(counter) => {
                    last_tick = Some(*counter);
                    self.last_tick = Some(*counter);
                }
                SerialEvent::Commit { epoch, counter } => {
                    let parent = base.map_or(Epoch(0), |(parent, _)| parent);
                    self.acked.insert(
                        *epoch,
                        Known {
                            parent,
                            counter: *counter,
                        },
                    );
                    base = Some((*epoch, *counter));
                    next = Some(epoch.0.saturating_add(1));
                    failures = 0;
                }
                SerialEvent::Diagnostic(text) if text.starts_with(COMMIT_FAILED) => {
                    if let Some(base) = base {
                        let first = next.unwrap_or_else(|| first_of(base, newest_listed));
                        self.pending.push(pending(base, first, failures, last_tick));
                    }
                    failures = failures.saturating_add(1);
                }
                _ => {}
            }
        }
        // A boot that did not stop by itself may have been cut after a commit point.
        let halted = matches!(boot.events.last(), Some(SerialEvent::Halt(_)));
        if let (Some(base), false) = (base, halted || refused) {
            let first = next.unwrap_or_else(|| first_of(base, newest_listed));
            self.pending.push(pending(base, first, failures, last_tick));
        }
    }

    /// Whether a commit that may have reached its commit point unacknowledged explains
    /// the `RETAIN` line.
    fn explains(&self, line: &Retained) -> bool {
        self.pending.iter().any(|pending| {
            pending.epochs.contains(&line.epoch.0)
                && pending.parent == line.parent
                && pending.counters.contains(&line.counter.0)
        })
    }
}

/// A `RESUME` resumes what it must, and loses nothing acknowledged:
///
/// - a boot that named an epoch resumes exactly that epoch; one that named none resumes
///   the newest epoch it lists, and not one older than the last `COMMIT` seen;
/// - the counter of an acknowledged epoch is the one its `COMMIT` announced;
/// - with [`CheckOptions::upper_bound`], the counter of an epoch never acknowledged is at
///   most the last `TICK` seen.
///
/// "Seen" means printed in an earlier boot. A boot that was killed before its report is
/// skipped.
#[must_use]
pub fn check_resume_bounds(boots: &[BootTranscript], options: CheckOptions) -> Vec<Violation> {
    let mut violations = Vec::new();
    let mut history = History::default();
    for (boot, transcript) in boots.iter().enumerate() {
        if let Some(SerialEvent::Resume { epoch, counter }) = transcript.boot_report() {
            let (epoch, counter) = (*epoch, *counter);
            match transcript.resume_epoch {
                Some(named) if named != epoch => {
                    violations.push(Violation::ResumeNotNamed { boot, epoch, named });
                }
                None => {
                    let newest = transcript
                        .retained()
                        .last()
                        .map(|line| line.epoch)
                        .filter(|_| transcript.listed_all());
                    if let Some(newest) = newest {
                        if newest != epoch {
                            violations.push(Violation::ResumeNotNewest {
                                boot,
                                epoch,
                                newest,
                            });
                        }
                    }
                }
                Some(_) => {}
            }
            let behind = history
                .last_commit()
                .filter(|(committed, _)| transcript.resume_epoch.is_none() && epoch < *committed);
            if let Some((committed_epoch, committed_counter)) = behind {
                violations.push(Violation::ResumeBehindCommit {
                    boot,
                    epoch,
                    counter,
                    committed_epoch,
                    committed_counter,
                });
            } else if let Some(known) = history.known(epoch) {
                if known.counter != counter {
                    violations.push(Violation::ResumeCounterMismatch {
                        boot,
                        epoch,
                        counter,
                        committed: known.counter,
                    });
                }
            } else if options.upper_bound && history.last_tick.is_none_or(|tick| counter > tick) {
                violations.push(Violation::ResumeAheadOfTick {
                    boot,
                    counter,
                    last_tick: history.last_tick,
                });
            }
        }
        history.record(transcript, options);
    }
    violations
}

/// The newest epoch on the device is non-decreasing from boot to boot, and no `COMMIT`
/// repeats an epoch.
///
/// The newest epoch of a boot is its last `RETAIN` line; for a boot that printed none,
/// the epoch of a `RESUME` it was not asked for (a boot into the past resumes below the
/// newest on purpose), and 0 for `NO VALID CHECKPOINT`. A boot that was killed before
/// its report is skipped, and so is a boot without `RETAIN` lines that named its epoch.
///
/// A `COMMIT` is above every epoch an earlier boot committed or found on the device.
#[must_use]
pub fn check_epochs_monotone(boots: &[BootTranscript]) -> Vec<Violation> {
    let mut violations = Vec::new();
    let mut previous = Epoch(0);
    let mut floor: Option<Epoch> = None;
    for (boot, transcript) in boots.iter().enumerate() {
        let complete = transcript.listed_all();
        let newest = match (transcript.retained().last(), transcript.boot_report()) {
            (Some(line), _) if complete => Some(line.epoch),
            (None, Some(SerialEvent::Resume { epoch, .. }))
                if transcript.resume_epoch.is_none() =>
            {
                Some(*epoch)
            }
            (None, Some(SerialEvent::NoValidCheckpoint)) => Some(Epoch(0)),
            _ => None,
        };
        if let Some(epoch) = newest {
            if epoch < previous {
                violations.push(Violation::EpochRegressed {
                    boot,
                    epoch,
                    previous,
                });
            }
            previous = previous.max(epoch);
        }
        let below = floor;
        for event in transcript.commits() {
            if let SerialEvent::Commit { epoch, .. } = event {
                if let Some(previous) = below.filter(|floor| epoch <= floor) {
                    violations.push(Violation::CommitEpochReused {
                        boot,
                        epoch: *epoch,
                        previous,
                    });
                }
                floor = floor.max(Some(*epoch));
            }
        }
        if newest.is_some_and(|epoch| epoch > Epoch(0)) {
            floor = floor.max(newest);
        }
    }
    violations
}

/// The counter resets to zero only when no commit was ever acknowledged: a boot prints
/// `NO VALID CHECKPOINT` only if no earlier boot printed a `COMMIT`.
#[must_use]
pub fn check_zero_only_without_commit(boots: &[BootTranscript]) -> Vec<Violation> {
    let mut violations = Vec::new();
    let mut history = History::default();
    let options = CheckOptions::default();
    for (boot, transcript) in boots.iter().enumerate() {
        if let (Some(SerialEvent::NoValidCheckpoint), Some((committed_epoch, committed_counter))) =
            (transcript.boot_report(), history.last_commit())
        {
            violations.push(Violation::ResetAfterCommit {
                boot,
                committed_epoch,
                committed_counter,
            });
        }
        history.record(transcript, options);
    }
    violations
}

/// The `RETAIN` lines of every boot list what the device must retain:
///
/// - oldest first, without repeats, and at most K of them;
/// - each epoch with the parent and the counter of its commit: for an acknowledged
///   epoch, the epoch its boot last resumed or committed before it and the counter of
///   its `COMMIT`; for an epoch never acknowledged, what a commit that may have reached
///   its commit point unacknowledged would have had (see the module documentation),
///   and the same in every later boot;
/// - no acknowledged epoch is newer than the newest listed, and every acknowledged
///   epoch at least as new as the oldest listed is listed; with fewer than K lines,
///   every acknowledged epoch is listed;
/// - the epoch a `RESUME` names is listed, with the same counter; the epoch of a
///   `NO SUCH EPOCH` is the one the boot asked for, and it is not listed.
///
/// A boot that resumed or refused and then went on (a `TICK`, `COMMIT` or `HALT`)
/// without a `RETAIN` line is a violation; a boot killed right after its report is not.
#[must_use]
pub fn check_retained(boots: &[BootTranscript], options: CheckOptions) -> Vec<Violation> {
    let mut violations = Vec::new();
    let mut history = History::default();
    for (boot, transcript) in boots.iter().enumerate() {
        judge_retained(boot, transcript, &mut history, options, &mut violations);
        history.record(transcript, options);
    }
    violations
}

/// [`check_retained`] for one boot.
fn judge_retained(
    boot: usize,
    transcript: &BootTranscript,
    history: &mut History,
    options: CheckOptions,
    violations: &mut Vec<Violation>,
) {
    let lines = transcript.retained();
    let report = transcript.boot_report();
    let complete = transcript.listed_all();
    let Some((oldest, newest)) = lines.first().zip(lines.last()) else {
        if complete
            && matches!(
                report,
                Some(SerialEvent::Resume { .. } | SerialEvent::NoSuchEpoch(_))
            )
        {
            violations.push(Violation::MissingRetainLines { boot });
        }
        return;
    };
    let (oldest, newest) = (oldest.epoch, newest.epoch);
    for pair in lines.windows(2) {
        if pair[1].epoch <= pair[0].epoch {
            violations.push(Violation::RetainNotAscending {
                boot,
                epoch: pair[1].epoch,
                previous: pair[0].epoch,
            });
        }
    }
    if lines.len() as u64 > options.retention {
        violations.push(Violation::TooManyRetained {
            boot,
            count: lines.len(),
            retention: options.retention,
        });
    }
    for line in &lines {
        if let Some(known) = history.known(line.epoch) {
            if known.parent != line.parent || known.counter != line.counter {
                violations.push(Violation::RetainMismatch {
                    boot,
                    epoch: line.epoch,
                    parent: line.parent,
                    counter: line.counter,
                    expected_parent: known.parent,
                    expected_counter: known.counter,
                });
            }
        } else if history.explains(line) {
            history.listed.insert(
                line.epoch,
                Known {
                    parent: line.parent,
                    counter: line.counter,
                },
            );
        } else {
            violations.push(Violation::RetainUnexplained {
                boot,
                epoch: line.epoch,
                parent: line.parent,
                counter: line.counter,
            });
        }
    }
    // The rest needs the whole list; a boot killed while it listed printed the oldest
    // epochs only.
    if !complete {
        judge_report(boot, transcript, &lines, false, violations);
        return;
    }
    if let Some((committed, _)) = history.last_commit().filter(|(epoch, _)| *epoch > newest) {
        violations.push(Violation::RetainedBehindCommit {
            boot,
            newest,
            committed,
        });
    }
    let room = (lines.len() as u64) < options.retention;
    for epoch in history.acked.keys() {
        let in_window = *epoch <= newest && (*epoch >= oldest || room);
        if in_window && !lines.iter().any(|line| line.epoch == *epoch) {
            violations.push(Violation::AcknowledgedNotRetained {
                boot,
                epoch: *epoch,
            });
        }
    }
    judge_report(boot, transcript, &lines, true, violations);
}

/// The boot report of a boot agrees with its `RETAIN` lines: a resumed epoch is listed
/// with the counter it resumed, and a refused one is the epoch the boot named and is
/// not listed. `complete` says whether `lines` is the whole list; a resumed epoch can
/// be missing only from the whole list.
fn judge_report(
    boot: usize,
    transcript: &BootTranscript,
    lines: &[crate::session::Retained],
    complete: bool,
    violations: &mut Vec<Violation>,
) {
    match transcript.boot_report() {
        Some(SerialEvent::Resume { epoch, counter }) => {
            match lines.iter().find(|line| line.epoch == *epoch) {
                None if !complete => {}
                None => violations.push(Violation::ResumeNotRetained {
                    boot,
                    epoch: *epoch,
                }),
                Some(line) if line.counter != *counter => {
                    violations.push(Violation::ResumeDisagreesWithRetain {
                        boot,
                        epoch: *epoch,
                        counter: *counter,
                        listed: line.counter,
                    });
                }
                Some(_) => {}
            }
        }
        Some(SerialEvent::NoSuchEpoch(epoch)) => {
            let listed = lines.iter().any(|line| line.epoch == *epoch);
            if listed || transcript.resume_epoch != Some(*epoch) {
                violations.push(Violation::RefusalUnfounded {
                    boot,
                    epoch: *epoch,
                    named: transcript.resume_epoch,
                    listed,
                });
            }
        }
        _ => {}
    }
}

/// Each boot is well formed on its own:
///
/// - at most one boot report, and no `TICK`, `COMMIT`, `HALT` or `RETAIN` before it;
/// - between `NO VALID CHECKPOINT` and the first `TICK`, `COMMIT` or `HALT`, the `# `
///   lines say `blank` or `damaged` (any letter case), and not both;
/// - `COMMIT` epochs count up by one from the reported epoch; the first `COMMIT` of a
///   boot whose `RETAIN` lines list a newer epoch (a boot into the past, or a fresh
///   start over a root with no whole epoch) is one past the newest listed; only after
///   `# ` lines that start with [`COMMIT_FAILED`] may the next `COMMIT` skip epochs, and
///   at most one epoch for each such line since the last `COMMIT` or the boot report;
/// - no `# ` line starts with [`PANIC`];
/// - after `NO SUCH EPOCH`, no `TICK` and no `COMMIT`;
/// - the machine leaves by itself only after `HALT`: a boot that the harness did not
///   kill ends with that line;
/// - `TICK` and `COMMIT` counters never go back, starting from the reported counter;
/// - a `HALT` names the epoch of the last `COMMIT`, or, in a boot without one (after
///   `NO SUCH EPOCH`), the newest epoch the `RETAIN` lines listed;
/// - no complete line outside the serial contract. A line cut by the kill is not a
///   complete line and is not judged.
#[must_use]
pub fn check_boot_shape(boots: &[BootTranscript]) -> Vec<Violation> {
    let mut violations = Vec::new();
    for (boot, transcript) in boots.iter().enumerate() {
        if let BootEnd::Exited(code) = transcript.end {
            if !matches!(transcript.events.last(), Some(SerialEvent::Halt(_))) {
                violations.push(Violation::ExitWithoutHalt { boot, code });
            }
        }
        let mut shape = BootShape {
            boot,
            reached: None,
            last_commit: None,
            newest_retained: None,
            failed_commits: 0,
            fresh_start: None,
            refused: false,
        };
        for event in &transcript.events {
            shape.judge(event, &mut violations);
        }
    }
    violations
}

/// What [`check_boot_shape`] knows about one boot while it reads its events.
struct BootShape {
    boot: usize,
    /// The epoch and counter the boot has reached; `None` before the boot report.
    reached: Option<(Epoch, Counter)>,
    /// The epoch of the last `COMMIT`.
    last_commit: Option<Epoch>,
    /// The newest epoch a `RETAIN` line listed.
    newest_retained: Option<Epoch>,
    /// Commits reported as failed since the last `COMMIT` or the boot report.
    failed_commits: u64,
    /// After `NO VALID CHECKPOINT` and before the boot counts: whether the `# ` lines
    /// said blank, and whether they said damaged.
    fresh_start: Option<(bool, bool)>,
    /// Whether the boot report was `NO SUCH EPOCH`.
    refused: bool,
}

impl BootShape {
    fn judge(&mut self, event: &SerialEvent, violations: &mut Vec<Violation>) {
        let boot = self.boot;
        let counter_of_event = match event {
            SerialEvent::Resume { .. }
            | SerialEvent::NoValidCheckpoint
            | SerialEvent::NoSuchEpoch(_) => {
                if self.reached.is_some() {
                    violations.push(Violation::RepeatedBootReport { boot });
                }
                self.failed_commits = 0;
                match event {
                    SerialEvent::Resume { epoch, counter } => {
                        self.reached = Some((*epoch, *counter));
                    }
                    SerialEvent::NoValidCheckpoint => {
                        self.reached = Some((Epoch(0), Counter(0)));
                        self.fresh_start = Some((false, false));
                    }
                    _ => {
                        self.reached = Some((Epoch(0), Counter(0)));
                        self.refused = true;
                    }
                }
                return;
            }
            SerialEvent::Retain { epoch, .. } => {
                if self.reached.is_none() {
                    violations.push(Violation::EventBeforeBootReport {
                        boot,
                        event: event.clone(),
                    });
                }
                self.newest_retained = self.newest_retained.max(Some(*epoch));
                return;
            }
            SerialEvent::Diagnostic(text) => {
                if text.starts_with(COMMIT_FAILED) {
                    self.failed_commits = self.failed_commits.saturating_add(1);
                }
                if text.starts_with(PANIC) {
                    violations.push(Violation::PanicReported {
                        boot,
                        line: text.clone(),
                    });
                }
                if let Some((blank, damaged)) = self.fresh_start.as_mut() {
                    let text = text.to_lowercase();
                    *blank |= text.contains("blank");
                    *damaged |= text.contains("damaged");
                }
                return;
            }
            SerialEvent::Garbage(line) => {
                violations.push(Violation::GarbageLine {
                    boot,
                    line: String::from_utf8_lossy(line).into_owned(),
                });
                return;
            }
            SerialEvent::Tick(counter) | SerialEvent::Commit { counter, .. } => {
                if self.refused {
                    violations.push(Violation::RunAfterRefusal {
                        boot,
                        event: event.clone(),
                    });
                }
                Some(*counter)
            }
            SerialEvent::Halt(_) => None,
        };
        // The boot counts, commits or halts: a fresh start must be explained by now.
        if let Some((blank, damaged)) = self.fresh_start.take() {
            if blank == damaged {
                violations.push(Violation::UnexplainedFreshStart { boot });
            }
        }
        let Some((_, counter_reached)) = self.reached.as_mut() else {
            violations.push(Violation::EventBeforeBootReport {
                boot,
                event: event.clone(),
            });
            return;
        };
        if let Some(counter) = counter_of_event {
            if counter < *counter_reached {
                violations.push(Violation::CounterWentBack {
                    boot,
                    event: event.clone(),
                    previous: *counter_reached,
                });
            }
            *counter_reached = counter;
        }
        self.judge_sequence(event, violations);
    }

    /// Judges the epoch of a `COMMIT` or a `HALT`, once the boot has reported.
    fn judge_sequence(&mut self, event: &SerialEvent, violations: &mut Vec<Violation>) {
        let boot = self.boot;
        let Some((epoch_reached, _)) = self.reached.as_mut() else {
            return;
        };
        match event {
            SerialEvent::Commit { epoch, .. } => {
                // The first commit of a boot goes one past the newest epoch on the
                // device, which is above the reported one after a boot into the past.
                let base = match self.newest_retained {
                    Some(newest) if self.last_commit.is_none() => newest.max(*epoch_reached),
                    _ => *epoch_reached,
                };
                let expected = Epoch(base.0.saturating_add(1));
                // Each failed commit may have left one checkpoint to commit past.
                let furthest = expected.0.saturating_add(self.failed_commits);
                self.failed_commits = 0;
                if !(expected.0..=furthest).contains(&epoch.0) {
                    violations.push(Violation::CommitOutOfSequence {
                        boot,
                        epoch: *epoch,
                        expected,
                    });
                }
                *epoch_reached = *epoch;
                self.last_commit = Some(*epoch);
            }
            SerialEvent::Halt(epoch)
                if self.last_commit != Some(*epoch)
                    && !(self.last_commit.is_none() && self.newest_retained == Some(*epoch)) =>
            {
                violations.push(Violation::HaltWithoutCommit {
                    boot,
                    epoch: *epoch,
                });
            }
            _ => {}
        }
    }
}

/// No boot reports a failed commit: no `# ` line starts with [`COMMIT_FAILED`].
///
/// This holds for boots whose checkpoint device was given no fault, and only for those.
/// Without it a machine that claims failures on a healthy device, and so earns the
/// skipped epochs that [`check_boot_shape`] allows after one, would pass every kill
/// schedule.
#[must_use]
pub fn check_no_failed_commits(boots: &[BootTranscript]) -> Vec<Violation> {
    let mut violations = Vec::new();
    for (boot, transcript) in boots.iter().enumerate() {
        for line in transcript.diagnostics() {
            if line.starts_with(COMMIT_FAILED) {
                violations.push(Violation::FailedCommitWithoutFault {
                    boot,
                    line: line.to_owned(),
                });
            }
        }
    }
    violations
}

/// Every checker of this module that holds whatever faults the device was given, in the
/// order of the module table. [`check_no_failed_commits`] is not among them.
#[must_use]
pub fn check_all(boots: &[BootTranscript], options: CheckOptions) -> Vec<Violation> {
    let mut violations = check_resume_bounds(boots, options);
    violations.extend(check_epochs_monotone(boots));
    violations.extend(check_zero_only_without_commit(boots));
    violations.extend(check_boot_shape(boots));
    violations.extend(check_retained(boots, options));
    violations
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    const ALL: CheckOptions = CheckOptions {
        upper_bound: true,
        retention: DEFAULT_RETENTION,
    };
    const LOWER_ONLY: CheckOptions = CheckOptions {
        upper_bound: false,
        retention: DEFAULT_RETENTION,
    };

    const fn tick(counter: u64) -> SerialEvent {
        SerialEvent::Tick(Counter(counter))
    }

    const fn commit(epoch: u64, counter: u64) -> SerialEvent {
        SerialEvent::Commit {
            epoch: Epoch(epoch),
            counter: Counter(counter),
        }
    }

    const fn resume(epoch: u64, counter: u64) -> SerialEvent {
        SerialEvent::Resume {
            epoch: Epoch(epoch),
            counter: Counter(counter),
        }
    }

    const FRESH: SerialEvent = SerialEvent::NoValidCheckpoint;

    fn diagnostic(text: &str) -> SerialEvent {
        SerialEvent::Diagnostic(text.to_owned())
    }

    /// A boot that printed exactly `events` and was killed.
    fn raw_boot(events: &[SerialEvent]) -> BootTranscript {
        BootTranscript::killed(events.to_vec())
    }

    /// A killed boot that printed `events`, and after each `NO VALID CHECKPOINT` the
    /// line a kernel prints for a blank device.
    fn boot(events: &[SerialEvent]) -> BootTranscript {
        let mut all = Vec::new();
        for event in events {
            all.push(event.clone());
            if *event == FRESH {
                all.push(diagnostic("DISK BLANK: all sectors are zero"));
            }
        }
        raw_boot(&all)
    }

    /// A boot that printed `events` and then left by itself with `code`.
    fn exited(events: &[SerialEvent], code: i32) -> BootTranscript {
        BootTranscript {
            end: BootEnd::Exited(Some(code)),
            ..boot(events)
        }
    }

    /// A first boot that counts to 4 and commits epoch 1 at 2 and epoch 2 at 4.
    fn first_boot() -> BootTranscript {
        boot(&[
            FRESH,
            tick(1),
            tick(2),
            commit(1, 2),
            tick(3),
            tick(4),
            commit(2, 4),
            tick(5),
        ])
    }

    #[test]
    fn the_default_options_follow_the_switch() {
        assert_eq!(CheckOptions::default().upper_bound, CHECK_UPPER_BOUND);
        // The upper bound is on unless it proved flaky.
        const { assert!(CHECK_UPPER_BOUND) };
    }

    #[test]
    fn a_healthy_history_has_no_violations() {
        let boots = [
            first_boot(),
            boot(&[
                resume(2, 4),
                retain(1, 0, 2),
                retain(2, 1, 4),
                tick(5),
                tick(6),
                commit(3, 6),
                tick(7),
            ]),
            // Killed before its report.
            boot(&[]),
            // The commit of epoch 4 was durable but its acknowledgement was cut off.
            boot(&[
                resume(4, 7),
                retain(1, 0, 2),
                retain(2, 1, 4),
                retain(3, 2, 6),
                retain(4, 3, 7),
                tick(8),
            ]),
            boot(&[resume(4, 7)]),
        ];
        assert_eq!(check_all(&boots, ALL), vec![]);
    }

    #[test]
    fn no_boots_and_unreported_boots_are_fine() {
        assert_eq!(check_all(&[], ALL), vec![]);
        assert_eq!(check_all(&[boot(&[]), boot(&[])], ALL), vec![]);
    }

    #[test]
    fn a_resume_behind_the_acknowledged_commit_is_lost_work() {
        let boots = [first_boot(), boot(&[resume(1, 2)])];
        assert_eq!(
            check_resume_bounds(&boots, ALL),
            vec![Violation::ResumeBehindCommit {
                boot: 1,
                epoch: Epoch(1),
                counter: Counter(2),
                committed_epoch: Epoch(2),
                committed_counter: Counter(4),
            }]
        );
        // The same epoch with a lower counter is a blend, and is caught too.
        let boots = [first_boot(), boot(&[resume(2, 3)])];
        assert_eq!(check_resume_bounds(&boots, ALL).len(), 1);
        // And a lower epoch with a plausible counter.
        let boots = [first_boot(), boot(&[resume(1, 4)])];
        assert_eq!(check_resume_bounds(&boots, LOWER_ONLY).len(), 1);
    }

    #[test]
    fn a_resume_ahead_of_every_tick_is_invented() {
        let boots = [first_boot(), boot(&[resume(3, 6)])];
        assert_eq!(
            check_resume_bounds(&boots, ALL),
            vec![Violation::ResumeAheadOfTick {
                boot: 1,
                counter: Counter(6),
                last_tick: Some(Counter(5)),
            }]
        );
        assert_eq!(check_resume_bounds(&boots, LOWER_ONLY), vec![]);

        // A resume although no TICK was ever seen.
        let boots = [boot(&[]), boot(&[resume(1, 1)])];
        assert_eq!(
            check_resume_bounds(&boots, ALL),
            vec![Violation::ResumeAheadOfTick {
                boot: 1,
                counter: Counter(1),
                last_tick: None,
            }]
        );
        assert_eq!(check_resume_bounds(&boots, LOWER_ONLY), vec![]);
    }

    #[test]
    fn the_last_tick_is_the_most_recent_one() {
        // The second boot resumed at 4 and was killed after TICK 5; the third boot may
        // resume at most at 5, although the first boot once printed TICK 9.
        let mut first = first_boot();
        first.events.extend([tick(6), tick(7), tick(8), tick(9)]);
        let boots = [first, boot(&[resume(2, 4), tick(5)]), boot(&[resume(3, 9)])];
        assert_eq!(check_resume_bounds(&boots, ALL).len(), 1);
    }

    #[test]
    fn epochs_must_not_go_backward() {
        let boots = [
            first_boot(),
            boot(&[resume(2, 4)]),
            boot(&[]),
            boot(&[resume(1, 2)]),
            boot(&[FRESH]),
            boot(&[resume(2, 4)]),
        ];
        assert_eq!(
            check_epochs_monotone(&boots),
            vec![
                Violation::EpochRegressed {
                    boot: 3,
                    epoch: Epoch(1),
                    previous: Epoch(2),
                },
                Violation::EpochRegressed {
                    boot: 4,
                    epoch: Epoch(0),
                    previous: Epoch(2),
                },
            ]
        );
    }

    #[test]
    fn a_fresh_start_after_a_commit_is_a_silent_reset() {
        let boots = [first_boot(), boot(&[FRESH, tick(1)])];
        assert_eq!(
            check_zero_only_without_commit(&boots),
            vec![Violation::ResetAfterCommit {
                boot: 1,
                committed_epoch: Epoch(2),
                committed_counter: Counter(4),
            }]
        );
    }

    #[test]
    fn fresh_starts_before_any_commit_are_legitimate() {
        let boots = [
            boot(&[FRESH, tick(1)]),
            boot(&[FRESH, tick(1), tick(2)]),
            boot(&[]),
            boot(&[FRESH]),
        ];
        assert_eq!(check_all(&boots, ALL), vec![]);
    }

    #[test]
    fn a_boot_reports_once_and_first() {
        let boots = [boot(&[tick(1), FRESH, FRESH, resume(1, 1)])];
        assert_eq!(
            check_boot_shape(&boots),
            vec![
                Violation::EventBeforeBootReport {
                    boot: 0,
                    event: tick(1),
                },
                Violation::RepeatedBootReport { boot: 0 },
                Violation::RepeatedBootReport { boot: 0 },
            ]
        );
        let early = [boot(&[commit(1, 1)]), boot(&[SerialEvent::Halt(Epoch(1))])];
        assert_eq!(check_boot_shape(&early).len(), 2);
    }

    #[test]
    fn commits_count_up_by_one_from_the_report() {
        let boots = [
            boot(&[FRESH, tick(1), commit(2, 1)]),
            boot(&[resume(2, 1), commit(3, 1), commit(3, 1), commit(5, 1)]),
        ];
        assert_eq!(
            check_boot_shape(&boots),
            vec![
                Violation::CommitOutOfSequence {
                    boot: 0,
                    epoch: Epoch(2),
                    expected: Epoch(1),
                },
                Violation::CommitOutOfSequence {
                    boot: 1,
                    epoch: Epoch(3),
                    expected: Epoch(4),
                },
                Violation::CommitOutOfSequence {
                    boot: 1,
                    epoch: Epoch(5),
                    expected: Epoch(4),
                },
            ]
        );
    }

    #[test]
    fn a_commit_may_skip_epochs_only_after_a_failed_commit() {
        let failed = diagnostic("COMMIT FAILED epoch 3 counter 6: block device error");
        // The failed commit left epoch 3 on the device; the kernel commits epoch 4.
        let boots = [boot(&[
            resume(2, 4),
            tick(6),
            failed.clone(),
            tick(8),
            commit(4, 8),
            tick(10),
            commit(5, 10),
        ])];
        assert_eq!(check_boot_shape(&boots), vec![]);
        // The failure excuses one gap, not the next, and never a step back or a repeat.
        let boots = [boot(&[
            resume(2, 4),
            failed.clone(),
            commit(4, 8),
            commit(6, 10),
            failed.clone(),
            commit(6, 12),
            failed.clone(),
            commit(5, 14),
        ])];
        assert_eq!(
            check_boot_shape(&boots),
            vec![
                Violation::CommitOutOfSequence {
                    boot: 0,
                    epoch: Epoch(6),
                    expected: Epoch(5),
                },
                Violation::CommitOutOfSequence {
                    boot: 0,
                    epoch: Epoch(6),
                    expected: Epoch(7),
                },
                Violation::CommitOutOfSequence {
                    boot: 0,
                    epoch: Epoch(5),
                    expected: Epoch(7),
                },
            ]
        );
        // One failure excuses one epoch: the failed commit left at most one checkpoint.
        let boots = [boot(&[resume(2, 4), failed.clone(), commit(5, 8)])];
        assert_eq!(
            check_boot_shape(&boots),
            vec![Violation::CommitOutOfSequence {
                boot: 0,
                epoch: Epoch(5),
                expected: Epoch(3),
            }]
        );
        // Two failures in a row excuse two, and no more; and the next commit may also
        // be for the very epoch that failed.
        for (epoch, violations) in [(3, 0), (4, 0), (5, 0), (6, 1), (900, 1)] {
            let boots = [boot(&[
                resume(2, 4),
                failed.clone(),
                tick(6),
                failed.clone(),
                commit(epoch, 8),
            ])];
            assert_eq!(check_boot_shape(&boots).len(), violations, "COMMIT {epoch}");
        }
        // Another diagnostic excuses nothing.
        let boots = [boot(&[
            resume(2, 4),
            diagnostic("the last COMMIT FAILED"),
            commit(4, 8),
        ])];
        assert_eq!(check_boot_shape(&boots).len(), 1);
    }

    #[test]
    fn a_failed_commit_is_a_violation_where_no_fault_was_injected() {
        let line = "COMMIT FAILED epoch 3 counter 6: block device error";
        let boots = [
            first_boot(),
            boot(&[
                resume(2, 4),
                retain(1, 0, 2),
                retain(2, 1, 4),
                tick(6),
                diagnostic(line),
                tick(8),
            ]),
            boot(&[resume(2, 4), diagnostic("no COMMIT FAILED here")]),
        ];
        assert_eq!(
            check_no_failed_commits(&boots),
            vec![Violation::FailedCommitWithoutFault {
                boot: 1,
                line: line.to_owned(),
            }]
        );
        // The checkers that hold under a device fault accept the same boots.
        assert_eq!(check_all(&boots, ALL), vec![]);
        assert_eq!(check_no_failed_commits(&[]), vec![]);
    }

    #[test]
    fn a_machine_that_leaves_by_itself_must_have_halted() {
        let halt = SerialEvent::Halt(Epoch(1));
        assert_eq!(
            check_all(&[exited(&[FRESH, tick(1), commit(1, 1), halt], 33)], ALL),
            vec![]
        );
        // A kernel that dies at boot although a checkpoint was acknowledged: no report
        // to judge, so the exit itself is the violation.
        let panic = diagnostic("PANIC recovery: block device error");
        let boots = [
            first_boot(),
            exited(std::slice::from_ref(&panic), 71),
            exited(&[], 2),
            exited(
                &[resume(2, 4), retain(1, 0, 2), retain(2, 1, 4), tick(5)],
                0,
            ),
            BootTranscript {
                end: BootEnd::Exited(None),
                ..boot(&[])
            },
        ];
        assert_eq!(
            check_all(&boots, ALL),
            vec![
                Violation::ExitWithoutHalt {
                    boot: 1,
                    code: Some(71),
                },
                Violation::PanicReported {
                    boot: 1,
                    line: "PANIC recovery: block device error".to_owned(),
                },
                Violation::ExitWithoutHalt {
                    boot: 2,
                    code: Some(2),
                },
                Violation::ExitWithoutHalt {
                    boot: 3,
                    code: Some(0),
                },
                Violation::ExitWithoutHalt {
                    boot: 4,
                    code: None,
                },
            ]
        );
        // A panic line is a violation in a boot that was killed, too.
        assert_eq!(check_boot_shape(&[boot(&[resume(1, 1), panic])]).len(), 1);
    }

    #[test]
    fn a_fresh_start_says_blank_or_damaged_before_it_counts() {
        let said = |lines: &[&str]| {
            let mut events = vec![FRESH];
            events.extend(lines.iter().map(|line| diagnostic(line)));
            events.push(tick(1));
            check_boot_shape(&[raw_boot(&events)])
        };
        assert_eq!(said(&["DISK BLANK: all 512 sectors are zero"]), vec![]);
        assert_eq!(said(&["checkpoint device looked damaged"]), vec![]);
        assert_eq!(
            said(&["heap ready", "DISK DAMAGED: slot A: bad magic"]),
            vec![]
        );
        let unexplained = vec![Violation::UnexplainedFreshStart { boot: 0 }];
        assert_eq!(said(&[]), unexplained);
        assert_eq!(
            said(&["DISK UNCOMMITTED: both header sectors are zero"]),
            unexplained
        );
        assert_eq!(said(&["DISK BLANK", "DISK DAMAGED"]), unexplained);
        assert_eq!(said(&["blank or damaged"]), unexplained);
        // A line after the first TICK is too late, and is judged once.
        let late = raw_boot(&[FRESH, tick(1), diagnostic("DISK BLANK"), tick(2)]);
        assert_eq!(check_boot_shape(&[late]), unexplained);
        // A boot killed before it counted is not judged: the line may not have arrived.
        assert_eq!(check_boot_shape(&[raw_boot(&[FRESH])]), vec![]);
        // A RESUME needs no such line.
        assert_eq!(
            check_boot_shape(&[raw_boot(&[resume(1, 1), tick(2)])]),
            vec![]
        );
    }

    #[test]
    fn counters_do_not_go_back_within_a_boot() {
        let boots = [boot(&[resume(1, 10), tick(9), tick(12), commit(2, 11)])];
        assert_eq!(
            check_boot_shape(&boots),
            vec![
                Violation::CounterWentBack {
                    boot: 0,
                    event: tick(9),
                    previous: Counter(10),
                },
                Violation::CounterWentBack {
                    boot: 0,
                    event: commit(2, 11),
                    previous: Counter(12),
                },
            ]
        );
    }

    const fn retain(epoch: u64, parent: u64, counter: u64) -> SerialEvent {
        SerialEvent::Retain {
            epoch: Epoch(epoch),
            parent: Epoch(parent),
            counter: Counter(counter),
        }
    }

    #[test]
    fn retain_lines_follow_the_boot_report() {
        assert_eq!(
            check_boot_shape(&[boot(&[
                resume(3, 9),
                retain(2, 1, 5),
                retain(3, 2, 9),
                tick(10),
                commit(4, 10),
            ])]),
            vec![]
        );
        assert_eq!(
            check_boot_shape(&[boot(&[retain(3, 2, 9), resume(3, 9)])]),
            vec![Violation::EventBeforeBootReport {
                boot: 0,
                event: retain(3, 2, 9),
            }]
        );
    }

    #[test]
    fn the_first_commit_after_a_boot_into_the_past_is_one_past_the_newest() {
        let past = [
            resume(2, 5),
            retain(2, 1, 5),
            retain(3, 2, 9),
            retain(4, 3, 12),
        ];
        let with = |more: &[SerialEvent]| {
            let mut events = past.to_vec();
            events.extend_from_slice(more);
            check_boot_shape(&[boot(&events)])
        };
        assert_eq!(with(&[tick(6), commit(5, 6), commit(6, 6)]), vec![]);
        // Only the first commit may jump, and only to one past the newest.
        assert_eq!(
            with(&[commit(3, 6)]),
            vec![Violation::CommitOutOfSequence {
                boot: 0,
                epoch: Epoch(3),
                expected: Epoch(5),
            }]
        );
        assert_eq!(
            with(&[commit(5, 6), commit(7, 6)]),
            vec![Violation::CommitOutOfSequence {
                boot: 0,
                epoch: Epoch(7),
                expected: Epoch(6),
            }]
        );
        // A fresh start over a root with no whole epoch commits past it too.
        assert_eq!(
            check_boot_shape(&[boot(&[FRESH, retain(4, 3, 12), tick(1), commit(5, 1)])]),
            vec![]
        );
    }

    #[test]
    fn a_boot_that_names_an_epoch_not_retained_halts_at_the_newest() {
        let refused = SerialEvent::NoSuchEpoch(Epoch(1));
        let halt = |epoch| SerialEvent::Halt(Epoch(epoch));
        let events = [refused.clone(), retain(3, 2, 9), retain(4, 3, 12), halt(4)];
        assert_eq!(check_boot_shape(&[exited(&events, 33)]), vec![]);
        assert_eq!(
            check_boot_shape(&[exited(&[refused, retain(4, 3, 12), halt(3)], 33)]),
            vec![Violation::HaltWithoutCommit {
                boot: 0,
                epoch: Epoch(3),
            }]
        );
        // It is neither a regression nor a reset.
        let history = [first_boot(), exited(&events, 33)];
        assert_eq!(check_epochs_monotone(&history), vec![]);
        assert_eq!(check_zero_only_without_commit(&history), vec![]);
    }

    #[test]
    fn a_halt_follows_the_commit_of_its_epoch() {
        let halt = SerialEvent::Halt(Epoch(1));
        assert_eq!(
            check_boot_shape(&[boot(&[FRESH, tick(1), commit(1, 1), halt.clone()])]),
            vec![]
        );
        assert_eq!(
            check_boot_shape(&[boot(&[FRESH, halt])]),
            vec![Violation::HaltWithoutCommit {
                boot: 0,
                epoch: Epoch(1),
            }]
        );
    }

    #[test]
    fn complete_garbage_lines_are_reported_and_cut_lines_are_not() {
        let mut cut = raw_boot(&[
            FRESH,
            SerialEvent::Diagnostic("device looked blank".to_owned()),
            SerialEvent::Garbage(b"K 91".to_vec()),
        ]);
        cut.tail = b"TICK 1".to_vec();
        assert_eq!(
            check_boot_shape(&[cut]),
            vec![Violation::GarbageLine {
                boot: 0,
                line: "K 91".to_owned(),
            }]
        );
    }

    #[test]
    fn violations_read_as_sentences() {
        let text = Violation::ResumeBehindCommit {
            boot: 2,
            epoch: Epoch(1),
            counter: Counter(2),
            committed_epoch: Epoch(2),
            committed_counter: Counter(4),
        }
        .to_string();
        assert_eq!(
            text,
            "boot 2: RESUME 1 2 is behind the last acknowledged COMMIT 2 4"
        );
        let text = Violation::EventBeforeBootReport {
            boot: 0,
            event: tick(3),
        }
        .to_string();
        assert_eq!(
            text,
            "boot 0: `TICK 3` before RESUME or NO VALID CHECKPOINT"
        );
    }

    /// A boot that printed `events`, was killed, and was asked to resume `named`.
    fn named(epoch: u64, events: &[SerialEvent]) -> BootTranscript {
        BootTranscript {
            resume_epoch: Some(Epoch(epoch)),
            ..boot(events)
        }
    }

    /// A first boot that commits epochs 1 to 3 at counters 3, 6 and 9 and halts.
    fn three_commits() -> BootTranscript {
        exited(
            &[
                FRESH,
                tick(3),
                commit(1, 3),
                tick(6),
                commit(2, 6),
                tick(9),
                commit(3, 9),
                SerialEvent::Halt(Epoch(3)),
            ],
            33,
        )
    }

    const THREE: [SerialEvent; 3] = [retain(1, 0, 3), retain(2, 1, 6), retain(3, 2, 9)];

    fn with(first: SerialEvent, lines: &[SerialEvent], rest: &[SerialEvent]) -> Vec<SerialEvent> {
        let mut events = vec![first];
        events.extend_from_slice(lines);
        events.extend_from_slice(rest);
        events
    }

    #[test]
    fn a_boot_into_the_past_resumes_the_named_epoch_with_its_counter() {
        // Into epoch 2, then a commit one past the newest with epoch 2 as its parent.
        let past = named(2, &with(resume(2, 6), &THREE, &[tick(9), commit(4, 9)]));
        let after = boot(&with(
            resume(4, 9),
            &[
                THREE[0].clone(),
                THREE[1].clone(),
                THREE[2].clone(),
                retain(4, 2, 9),
            ],
            &[tick(10)],
        ));
        assert_eq!(check_all(&[three_commits(), past, after], ALL), vec![]);

        // Another epoch than the one asked for.
        let wrong = named(2, &with(resume(3, 9), &THREE, &[tick(10)]));
        assert_eq!(
            check_resume_bounds(&[three_commits(), wrong], ALL),
            vec![Violation::ResumeNotNamed {
                boot: 1,
                epoch: Epoch(3),
                named: Epoch(2),
            }]
        );
        // The epoch asked for, with the newest one's store.
        let store = named(2, &with(resume(2, 9), &THREE, &[tick(10)]));
        assert_eq!(
            check_all(&[three_commits(), store], ALL),
            vec![
                Violation::ResumeCounterMismatch {
                    boot: 1,
                    epoch: Epoch(2),
                    counter: Counter(9),
                    committed: Counter(6),
                },
                Violation::ResumeDisagreesWithRetain {
                    boot: 1,
                    epoch: Epoch(2),
                    counter: Counter(9),
                    listed: Counter(6),
                },
            ]
        );
        // Into the past without being asked: behind the last commit, and not the newest.
        let unasked = boot(&with(resume(2, 6), &THREE, &[tick(7)]));
        assert_eq!(
            check_resume_bounds(&[three_commits(), unasked], ALL),
            vec![
                Violation::ResumeNotNewest {
                    boot: 1,
                    epoch: Epoch(2),
                    newest: Epoch(3),
                },
                Violation::ResumeBehindCommit {
                    boot: 1,
                    epoch: Epoch(2),
                    counter: Counter(6),
                    committed_epoch: Epoch(3),
                    committed_counter: Counter(9),
                },
            ]
        );
        // An epoch its own lines do not list.
        let unlisted = named(
            2,
            &with(resume(2, 6), std::slice::from_ref(&THREE[2]), &[tick(7)]),
        );
        assert!(check_retained(&[three_commits(), unlisted], ALL).contains(
            &Violation::ResumeNotRetained {
                boot: 1,
                epoch: Epoch(2)
            }
        ));
    }

    #[test]
    fn retain_lines_carry_the_parent_and_the_counter_of_their_commit() {
        let listed = |lines: &[SerialEvent]| {
            check_retained(
                &[
                    three_commits(),
                    boot(&with(resume(3, 9), lines, &[tick(10)])),
                ],
                ALL,
            )
        };
        assert_eq!(listed(&THREE), vec![]);
        assert_eq!(
            listed(&[retain(1, 0, 3), retain(2, 1, 7), retain(3, 1, 9)]),
            vec![
                Violation::RetainMismatch {
                    boot: 1,
                    epoch: Epoch(2),
                    parent: Epoch(1),
                    counter: Counter(7),
                    expected_parent: Epoch(1),
                    expected_counter: Counter(6),
                },
                Violation::RetainMismatch {
                    boot: 1,
                    epoch: Epoch(3),
                    parent: Epoch(1),
                    counter: Counter(9),
                    expected_parent: Epoch(2),
                    expected_counter: Counter(9),
                },
            ]
        );
        // An epoch nothing can have committed: the first boot halted after epoch 3.
        assert_eq!(
            listed(&[
                THREE[0].clone(),
                THREE[1].clone(),
                THREE[2].clone(),
                retain(4, 3, 9)
            ]),
            vec![
                Violation::RetainUnexplained {
                    boot: 1,
                    epoch: Epoch(4),
                    parent: Epoch(3),
                    counter: Counter(9),
                },
                Violation::ResumeNotNewest {
                    boot: 1,
                    epoch: Epoch(3),
                    newest: Epoch(4),
                },
            ]
            .into_iter()
            .filter(|violation| matches!(violation, Violation::RetainUnexplained { .. }))
            .collect::<Vec<_>>()
        );
        // Out of order, and repeated.
        assert_eq!(
            listed(&[
                THREE[1].clone(),
                THREE[0].clone(),
                THREE[2].clone(),
                THREE[2].clone()
            ]),
            vec![
                Violation::RetainNotAscending {
                    boot: 1,
                    epoch: Epoch(1),
                    previous: Epoch(2),
                },
                Violation::RetainNotAscending {
                    boot: 1,
                    epoch: Epoch(3),
                    previous: Epoch(3),
                },
            ]
        );
    }

    #[test]
    fn an_unacknowledged_epoch_is_listed_with_what_its_commit_would_have_had() {
        // Killed after TICK 11: epoch 4 may be on the device, with parent 3 and a
        // counter from 9 to 11.
        let cut = boot(&with(resume(3, 9), &THREE, &[tick(10), tick(11)]));
        let next = |line: SerialEvent| {
            boot(&with(
                resume(4, 11),
                &[THREE[0].clone(), THREE[1].clone(), THREE[2].clone(), line],
                &[tick(12)],
            ))
        };
        let history = |line| [three_commits(), cut.clone(), next(line)];
        assert_eq!(check_all(&history(retain(4, 3, 11)), ALL), vec![]);
        for (line, unexplained) in [
            (retain(4, 3, 12), true),
            (retain(4, 2, 11), true),
            (retain(5, 4, 11), true),
            (retain(4, 3, 8), true),
        ] {
            let found = check_retained(&history(line.clone()), ALL);
            assert_eq!(
                found
                    .iter()
                    .any(|v| matches!(v, Violation::RetainUnexplained { .. })),
                unexplained,
                "{line}: {found:?}"
            );
        }
        // Without the upper bound only the lower one holds.
        assert!(!check_retained(&history(retain(4, 3, 12)), LOWER_ONLY)
            .iter()
            .any(|v| matches!(v, Violation::RetainUnexplained { .. })));
        // Once listed, it is listed the same way in every later boot.
        let mut boots = history(retain(4, 3, 11)).to_vec();
        boots.push(next(retain(4, 3, 10)));
        let found = check_retained(&boots, ALL);
        assert!(
            matches!(
                found[..],
                [
                    Violation::RetainMismatch {
                        boot: 3,
                        expected_counter: Counter(11),
                        ..
                    },
                    ..
                ]
            ),
            "{found:?}"
        );

        // A failed commit whose final flush failed: its epoch may be on the device too.
        let failed = boot(&with(
            resume(3, 9),
            &THREE,
            &[
                tick(10),
                diagnostic("COMMIT FAILED epoch 4 counter 10: device"),
                tick(11),
                commit(5, 11),
            ],
        ));
        let lines = [
            THREE[0].clone(),
            THREE[1].clone(),
            THREE[2].clone(),
            retain(4, 3, 10),
            retain(5, 3, 11),
        ];
        let after = boot(&with(resume(5, 11), &lines, &[tick(12)]));
        assert_eq!(check_all(&[three_commits(), failed, after], ALL), vec![]);
    }

    #[test]
    fn the_window_is_the_last_k_with_every_acknowledged_epoch_in_it() {
        let k3 = CheckOptions {
            retention: 3,
            ..ALL
        };
        let five = exited(
            &[
                FRESH,
                tick(1),
                commit(1, 1),
                tick(2),
                commit(2, 2),
                tick(3),
                commit(3, 3),
                tick(4),
                commit(4, 4),
                tick(5),
                commit(5, 5),
                SerialEvent::Halt(Epoch(5)),
            ],
            33,
        );
        let listing = |lines: &[SerialEvent], report: SerialEvent| {
            check_retained(&[five.clone(), boot(&with(report, lines, &[tick(6)]))], k3)
        };
        let last = [retain(3, 2, 3), retain(4, 3, 4), retain(5, 4, 5)];
        assert_eq!(listing(&last, resume(5, 5)), vec![]);
        // One more than K.
        let mut four = vec![retain(2, 1, 2)];
        four.extend_from_slice(&last);
        assert_eq!(
            listing(&four, resume(5, 5)),
            vec![Violation::TooManyRetained {
                boot: 1,
                count: 4,
                retention: 3,
            }]
        );
        // A hole in the window.
        assert_eq!(
            listing(&[retain(3, 2, 3), retain(5, 4, 5)], resume(5, 5)),
            [1, 2, 4]
                .map(|epoch| Violation::AcknowledgedNotRetained {
                    boot: 1,
                    epoch: Epoch(epoch),
                })
                .to_vec()
        );
        // With K lines the oldest may have aged out, but not one inside the window.
        let mut holed = vec![retain(2, 1, 2)];
        holed.extend_from_slice(&[retain(3, 2, 3), retain(5, 4, 5)]);
        assert_eq!(
            listing(&holed, resume(5, 5)),
            vec![Violation::AcknowledgedNotRetained {
                boot: 1,
                epoch: Epoch(4),
            }]
        );
        // Fewer than K, so nothing may have aged out.
        assert_eq!(
            listing(&[retain(4, 3, 4), retain(5, 4, 5)], resume(5, 5)),
            vec![
                Violation::AcknowledgedNotRetained {
                    boot: 1,
                    epoch: Epoch(1),
                },
                Violation::AcknowledgedNotRetained {
                    boot: 1,
                    epoch: Epoch(2),
                },
                Violation::AcknowledgedNotRetained {
                    boot: 1,
                    epoch: Epoch(3),
                },
            ]
        );
        // The newest acknowledged epoch is gone.
        assert_eq!(
            listing(
                &[retain(2, 1, 2), retain(3, 2, 3), retain(4, 3, 4)],
                resume(4, 4)
            ),
            vec![Violation::RetainedBehindCommit {
                boot: 1,
                newest: Epoch(4),
                committed: Epoch(5),
            }]
        );
    }

    #[test]
    fn a_boot_that_goes_on_lists_its_epochs_first() {
        let silent = boot(&[resume(3, 9), tick(10)]);
        assert_eq!(
            check_retained(&[three_commits(), silent], ALL),
            vec![Violation::MissingRetainLines { boot: 1 }]
        );
        // Killed right after the report: the lines may not have been printed yet.
        assert_eq!(
            check_retained(&[three_commits(), boot(&[resume(3, 9)])], ALL),
            vec![]
        );
        // A fresh start on a blank device has nothing to list.
        assert_eq!(check_retained(&[boot(&[FRESH, tick(1)])], ALL), vec![]);
        let refused = exited(
            &[
                SerialEvent::NoSuchEpoch(Epoch(1)),
                SerialEvent::Halt(Epoch(3)),
            ],
            33,
        );
        assert_eq!(
            check_retained(&[three_commits(), refused], ALL),
            vec![Violation::MissingRetainLines { boot: 1 }]
        );
    }

    #[test]
    fn a_boot_killed_while_it_listed_has_listed_the_oldest_epochs_only() {
        // Killed after the first RETAIN line: the newest epoch is not known yet.
        let cut = boot(&[resume(3, 9), THREE[0].clone()]);
        assert_eq!(check_all(&[three_commits(), cut], ALL), vec![]);
        // What was listed is still judged.
        let wrong = boot(&[resume(3, 9), retain(1, 0, 4)]);
        assert!(matches!(
            check_all(&[three_commits(), wrong], ALL)[..],
            [Violation::RetainMismatch { boot: 1, .. }]
        ));
        // The same lines with a TICK after them are a whole list, and a short one.
        let short = boot(&[resume(3, 9), THREE[0].clone(), tick(10)]);
        let found = check_all(&[three_commits(), short], ALL);
        assert!(
            found.contains(&Violation::ResumeNotNewest {
                boot: 1,
                epoch: Epoch(3),
                newest: Epoch(1),
            }) && found.contains(&Violation::ResumeNotRetained {
                boot: 1,
                epoch: Epoch(3),
            }),
            "{found:?}"
        );
    }

    #[test]
    fn a_refusal_is_for_the_epoch_asked_for_and_only_when_it_is_not_retained() {
        let refusal = |epoch: u64, named: Option<u64>| BootTranscript {
            resume_epoch: named.map(Epoch),
            ..exited(
                &with(
                    SerialEvent::NoSuchEpoch(Epoch(epoch)),
                    &THREE,
                    &[SerialEvent::Halt(Epoch(3))],
                ),
                33,
            )
        };
        assert_eq!(
            check_all(&[three_commits(), refusal(7, Some(7))], ALL),
            vec![]
        );
        assert_eq!(
            check_retained(&[three_commits(), refusal(2, Some(2))], ALL),
            vec![Violation::RefusalUnfounded {
                boot: 1,
                epoch: Epoch(2),
                named: Some(Epoch(2)),
                listed: true,
            }]
        );
        assert_eq!(
            check_retained(&[three_commits(), refusal(7, None)], ALL),
            vec![Violation::RefusalUnfounded {
                boot: 1,
                epoch: Epoch(7),
                named: None,
                listed: false,
            }]
        );
        // A refused boot resumes nothing.
        let ran = named(
            7,
            &with(
                SerialEvent::NoSuchEpoch(Epoch(7)),
                &THREE,
                &[tick(1), commit(4, 1)],
            ),
        );
        let shape = check_boot_shape(&[ran]);
        assert_eq!(
            shape,
            vec![
                Violation::RunAfterRefusal {
                    boot: 0,
                    event: tick(1),
                },
                Violation::RunAfterRefusal {
                    boot: 0,
                    event: commit(4, 1),
                },
            ]
        );
    }

    #[test]
    fn the_newest_epoch_on_the_device_never_regresses_and_commits_never_repeat() {
        // A boot into the past resumes below the newest, and that is no regression.
        let past = named(1, &with(resume(1, 3), &THREE, &[tick(4), commit(4, 4)]));
        assert_eq!(
            check_epochs_monotone(&[three_commits(), past.clone()]),
            vec![]
        );
        // Its device lists fewer epochs than any boot listed before: a regression. (The
        // lost commit of epoch 4 is `RetainedBehindCommit`, judged by `check_retained`.)
        let shrunk = boot(&with(
            resume(2, 6),
            &[THREE[0].clone(), THREE[1].clone()],
            &[tick(7)],
        ));
        assert_eq!(
            check_epochs_monotone(&[three_commits(), past, shrunk]),
            vec![Violation::EpochRegressed {
                boot: 2,
                epoch: Epoch(2),
                previous: Epoch(3),
            }]
        );
        // A boot that named its epoch and printed no lines tells nothing.
        assert_eq!(
            check_epochs_monotone(&[three_commits(), named(1, &[resume(1, 3)])]),
            vec![]
        );
        // An epoch committed again in a later boot.
        let again = boot(&[resume(2, 6), tick(7), commit(3, 7)]);
        assert_eq!(
            check_epochs_monotone(&[three_commits(), again]),
            vec![Violation::CommitEpochReused {
                boot: 1,
                epoch: Epoch(3),
                previous: Epoch(3),
            },]
        );
    }

    /// What a kill does to one boot of a correct machine.
    #[derive(Clone, Copy, Debug)]
    struct Run {
        /// Ticks the task counts in this boot.
        ticks: u64,
        /// Whether the kernel ran at all before the kill.
        reported: bool,
        /// Whether the acknowledgement of the last commit was printed before the kill.
        acknowledged: bool,
    }

    fn runs() -> impl Strategy<Value = Vec<Run>> {
        proptest::collection::vec(
            (0u64..12, any::<bool>(), any::<bool>()).prop_map(|(ticks, reported, acknowledged)| {
                Run {
                    ticks,
                    reported,
                    acknowledged,
                }
            }),
            1..8,
        )
    }

    /// The transcripts of a correct machine that commits every `interval` ticks, under
    /// the given kills. A commit is durable before its acknowledgement is printed.
    fn correct_history(interval: u64, runs: &[Run]) -> Vec<BootTranscript> {
        let (mut epoch, mut durable) = (0, 0);
        // Every epoch on the device: (epoch, parent, counter).
        let mut device: Vec<(u64, u64, u64)> = Vec::new();
        let mut boots = Vec::new();
        for run in runs {
            let mut events = Vec::new();
            if !run.reported {
                // Killed in the firmware or the bootloader: the kernel never ran.
                boots.push(boot(&events));
                continue;
            }
            events.push(if epoch == 0 {
                FRESH
            } else {
                resume(epoch, durable)
            });
            let keep = usize::try_from(DEFAULT_RETENTION).unwrap();
            for (e, p, c) in &device[device.len().saturating_sub(keep)..] {
                events.push(retain(*e, *p, *c));
            }
            let mut counter = durable;
            for step in 1..=run.ticks {
                counter += 1;
                events.push(tick(counter));
                if step % interval == 0 {
                    device.push((epoch + 1, epoch, counter));
                    epoch += 1;
                    durable = counter;
                    let last = step + interval > run.ticks;
                    if run.acknowledged || !last {
                        events.push(commit(epoch, counter));
                    }
                }
            }
            boots.push(boot(&events));
        }
        boots
    }

    proptest! {
        /// No checker has a false positive on a correct machine, wherever it is killed.
        #[test]
        fn a_correct_machine_never_violates(interval in 1u64..5, runs in runs()) {
            let boots = correct_history(interval, &runs);
            prop_assert_eq!(check_all(&boots, ALL), vec![]);
            prop_assert_eq!(check_all(&boots, LOWER_ONLY), vec![]);
            prop_assert_eq!(check_no_failed_commits(&boots), vec![]);
        }

        /// A machine that forgets its checkpoint is caught by the lower bound or by the
        /// reset check as soon as a commit was acknowledged before the faulty boot.
        #[test]
        fn a_forgetful_machine_is_caught(
            interval in 1u64..5,
            runs in runs(),
            at in any::<prop::sample::Index>(),
            reset in any::<bool>(),
        ) {
            let mut boots = correct_history(interval, &runs);
            let faulty = at.index(boots.len());
            let acknowledged = boots[..faulty]
                .iter()
                .flat_map(|b| &b.events)
                .any(|e| matches!(e, SerialEvent::Commit { .. }));
            let Some(report) = boots[faulty].events.first_mut().filter(|e| e.is_boot_report())
            else {
                return Ok(());
            };
            prop_assume!(acknowledged);
            *report = if reset { FRESH } else { resume(0, 0) };
            let violations = check_all(&boots, LOWER_ONLY);
            prop_assert!(violations.iter().any(|v| matches!(
                v,
                Violation::ResumeBehindCommit { boot, .. } | Violation::ResetAfterCommit { boot, .. }
                    if *boot == faulty
            )), "{violations:?}");
        }
    }
}

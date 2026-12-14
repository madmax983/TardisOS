//! The observable properties of Milestone 0, as pure functions over transcripts.
//!
//! Each checker takes the boots of one disk image in order and returns every
//! [`Violation`] it finds; an empty result means the property holds. The checkers judge
//! only what the kernel printed. They assume nothing damaged the image between boots:
//! the fault-injection tests assert their expectations directly.
//!
//! | Checker | Property |
//! |---|---|
//! | [`check_resume_bounds`] | A `RESUME` is at or after the last `COMMIT` seen, and at most the last `TICK` seen |
//! | [`check_epochs_monotone`] | The epochs reported at boot never go backward |
//! | [`check_zero_only_without_commit`] | `NO VALID CHECKPOINT` appears only while no commit was acknowledged |
//! | [`check_boot_shape`] | Each boot reports once, before it counts, explains a fresh start, commits in order, reports no panic, and leaves by itself only after `HALT` |
//! | [`check_no_failed_commits`] | No boot reports a failed commit. Holds only for boots whose device was given no fault, so it is not part of [`check_all`] |
//!
//! Two kinds of `# ` lines are read by [`check_boot_shape`], by their first words:
//! [`COMMIT_FAILED`] and [`PANIC`]. Every other diagnostic is free text, except that
//! the lines after `NO VALID CHECKPOINT` must say `blank` or `damaged`.
use tardis_slot::Epoch;

use crate::serial::{Counter, SerialEvent};
use crate::session::{BootEnd, BootTranscript};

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

/// Which bounds [`check_resume_bounds`] applies.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CheckOptions {
    /// Whether a `RESUME` counter must be at most the last `TICK` seen.
    pub upper_bound: bool,
}

impl Default for CheckOptions {
    /// Follows [`CHECK_UPPER_BOUND`].
    fn default() -> Self {
        Self {
            upper_bound: CHECK_UPPER_BOUND,
        }
    }
}

/// One way a sequence of boots breaks a property. `boot` counts boots from 0.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Violation {
    /// Work the kernel acknowledged was lost.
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
    /// The epoch reported at boot went backward.
    #[error("boot {boot}: epoch {epoch} at boot is behind epoch {previous} of an earlier boot")]
    EpochRegressed {
        /// The boot that reported the lower epoch.
        boot: usize,
        /// The epoch it reported; 0 for `NO VALID CHECKPOINT`.
        epoch: Epoch,
        /// The highest epoch reported by an earlier boot.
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
    /// More than one `RESUME` or `NO VALID CHECKPOINT` in one boot.
    #[error("boot {boot}: more than one boot report")]
    RepeatedBootReport {
        /// The boot.
        boot: usize,
    },
    /// A `TICK`, `COMMIT` or `HALT` before the boot report.
    #[error("boot {boot}: `{event}` before RESUME or NO VALID CHECKPOINT")]
    EventBeforeBootReport {
        /// The boot.
        boot: usize,
        /// The early event.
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
}

/// The last `COMMIT` and the last `TICK` seen in the boots before the current one.
#[derive(Clone, Copy, Debug, Default)]
struct Seen {
    commit: Option<(Epoch, Counter)>,
    tick: Option<Counter>,
}

impl Seen {
    fn record(&mut self, boot: &BootTranscript) {
        for event in &boot.events {
            match event {
                SerialEvent::Commit { epoch, counter } => self.commit = Some((*epoch, *counter)),
                SerialEvent::Tick(counter) => self.tick = Some(*counter),
                _ => {}
            }
        }
    }
}

/// The counter resumes at or after the last commit the kernel acknowledged, and (with
/// [`CheckOptions::upper_bound`]) at most at the last `TICK` seen.
///
/// "Seen" means printed in an earlier boot. The lower bound covers the epoch as well as
/// the counter. A boot that was killed before its report is skipped.
#[must_use]
pub fn check_resume_bounds(boots: &[BootTranscript], options: CheckOptions) -> Vec<Violation> {
    let mut violations = Vec::new();
    let mut seen = Seen::default();
    for (boot, transcript) in boots.iter().enumerate() {
        if let Some(SerialEvent::Resume { epoch, counter }) = transcript.boot_report() {
            if let Some((committed_epoch, committed_counter)) = seen.commit {
                if *epoch < committed_epoch || *counter < committed_counter {
                    violations.push(Violation::ResumeBehindCommit {
                        boot,
                        epoch: *epoch,
                        counter: *counter,
                        committed_epoch,
                        committed_counter,
                    });
                }
            }
            if options.upper_bound && seen.tick.is_none_or(|tick| *counter > tick) {
                violations.push(Violation::ResumeAheadOfTick {
                    boot,
                    counter: *counter,
                    last_tick: seen.tick,
                });
            }
        }
        seen.record(transcript);
    }
    violations
}

/// The epochs reported at boot are non-decreasing from boot to boot.
///
/// `NO VALID CHECKPOINT` counts as epoch 0. A boot that was killed before its report is
/// skipped, and so is `NO SUCH EPOCH`, which resumes nothing.
#[must_use]
pub fn check_epochs_monotone(boots: &[BootTranscript]) -> Vec<Violation> {
    let mut violations = Vec::new();
    let mut previous = Epoch(0);
    for (boot, transcript) in boots.iter().enumerate() {
        let epoch = match transcript.boot_report() {
            Some(SerialEvent::Resume { epoch, .. }) => *epoch,
            Some(SerialEvent::NoSuchEpoch(_)) | None => continue,
            Some(_) => Epoch(0),
        };
        if epoch < previous {
            violations.push(Violation::EpochRegressed {
                boot,
                epoch,
                previous,
            });
        }
        previous = previous.max(epoch);
    }
    violations
}

/// The counter resets to zero only when no commit was ever acknowledged: a boot prints
/// `NO VALID CHECKPOINT` only if no earlier boot printed a `COMMIT`.
#[must_use]
pub fn check_zero_only_without_commit(boots: &[BootTranscript]) -> Vec<Violation> {
    let mut violations = Vec::new();
    let mut seen = Seen::default();
    for (boot, transcript) in boots.iter().enumerate() {
        if let (Some(SerialEvent::NoValidCheckpoint), Some((committed_epoch, committed_counter))) =
            (transcript.boot_report(), seen.commit)
        {
            violations.push(Violation::ResetAfterCommit {
                boot,
                committed_epoch,
                committed_counter,
            });
        }
        seen.record(transcript);
    }
    violations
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
                    _ => self.reached = Some((Epoch(0), Counter(0))),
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
            SerialEvent::Tick(counter) | SerialEvent::Commit { counter, .. } => Some(*counter),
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
    violations
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    const ALL: CheckOptions = CheckOptions { upper_bound: true };
    const LOWER_ONLY: CheckOptions = CheckOptions { upper_bound: false };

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
        BootTranscript {
            events: events.to_vec(),
            tail: Vec::new(),
            end: BootEnd::Killed,
            stderr: String::new(),
        }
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
            boot(&[resume(2, 4), tick(5), tick(6), commit(3, 6), tick(7)]),
            // Killed before its report.
            boot(&[]),
            // The commit of epoch 4 was durable but its acknowledgement was cut off.
            boot(&[resume(4, 7), tick(8)]),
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
            boot(&[resume(2, 4), tick(6), diagnostic(line), tick(8)]),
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
            exited(&[resume(2, 4), tick(5)], 0),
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
            let mut counter = durable;
            for step in 1..=run.ticks {
                counter += 1;
                events.push(tick(counter));
                if step % interval == 0 {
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

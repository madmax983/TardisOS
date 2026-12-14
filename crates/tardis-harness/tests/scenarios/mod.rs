//! The QEMU rows of the RED tables in `docs/milestone-0.md` and `docs/milestone-1.md`,
//! written against a [`Rig`].
//!
//! `tests/qemu` runs every scenario against the kernel under QEMU. `tests/model` runs
//! the same code against the model machine, which shows that a machine that keeps the
//! serial contract passes and that the scenarios do not depend on QEMU's timing.
#![allow(
    dead_code,
    reason = "each test binary uses its own subset of the scenarios"
)]

use std::cell::{Cell, RefCell};
use std::collections::BTreeSet;
use std::future::Future;
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};

use anyhow::{bail, ensure, Context, Result};
use proptest::prelude::*;
use proptest::test_runner::{Config, RngAlgorithm, TestCaseError, TestRng, TestRunner};
use tardis_epoch::{BlockNo, EntryImage, Retention, BLOCK_SECTORS};
use tardis_harness::check::COMMIT_FAILED;
use tardis_harness::image::{blocks_of, ensure_no_checkpoint, slot_range};
use tardis_harness::session::classify_landing;
use tardis_harness::{
    check_all, check_boot_shape, check_epochs_monotone, check_no_failed_commits, read_write_log,
    BootEnd, BootRequest, BootSession, BootTranscript, CheckOptions, Counter, Damage, DiskFault,
    DiskImage, EventKind, KillLanding, KillPlan, KillSchedule, Region, ScheduleLog,
    ScheduleOutcome, ScheduleShape, Seed, SerialEvent, SlotDigests, Violation, DEFAULT_GEOMETRY,
    DEFAULT_RETENTION,
};
use tardis_slot::codec::SECTOR_SIZE;
use tardis_slot::{CellId, Epoch, SlotId};

/// The machine under test and how to drive it.
pub struct Rig {
    /// The program run in place of QEMU, or QEMU itself.
    pub program: PathBuf,
    /// The ISO to boot.
    pub iso: PathBuf,
    /// Environment variables for the machine.
    pub env: Vec<(&'static str, String)>,
    /// The ranges kill schedules are drawn from.
    pub shape: ScheduleShape,
}

impl Rig {
    /// A session on `disk`.
    pub fn session(&self, disk: DiskImage) -> BootSession {
        let mut session = BootSession::new(disk).program(&self.program).iso(&self.iso);
        for (key, value) in &self.env {
            session = session.env(*key, value);
        }
        session
    }

    /// A session on a new blank image `name` in `dir`.
    pub fn blank(&self, dir: &Path, name: &str) -> Result<BootSession> {
        Ok(self.session(DiskImage::create_blank(dir.join(name), DEFAULT_GEOMETRY)?))
    }
}

/// Runs a future on a runtime of its own, for scenarios driven by a proptest runner.
pub fn block_on<F: Future>(future: F) -> Result<F::Output> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("building a Tokio runtime")?;
    Ok(runtime.block_on(future))
}

/// The number in environment variable `name`, or `default` when it is not set.
pub fn env_number(name: &str, default: u64) -> Result<u64> {
    match std::env::var(name) {
        Ok(text) if !text.trim().is_empty() => text
            .trim()
            .parse()
            .with_context(|| format!("{name}={text:?} is not a number")),
        _ => Ok(default),
    }
}

// ---------------------------------------------------------------------------------------
// Reading transcripts
// ---------------------------------------------------------------------------------------

fn commits(boot: &BootTranscript) -> Vec<(Epoch, Counter)> {
    boot.commits()
        .filter_map(|event| match event {
            SerialEvent::Commit { epoch, counter } => Some((*epoch, *counter)),
            _ => None,
        })
        .collect()
}

fn ticks(boot: &BootTranscript) -> Vec<Counter> {
    boot.ticks()
        .filter_map(|event| match event {
            SerialEvent::Tick(counter) => Some(*counter),
            _ => None,
        })
        .collect()
}

fn report(boot: &BootTranscript) -> Result<&SerialEvent> {
    boot.boot_report()
        .with_context(|| format!("the boot printed no boot report: {}", boot.summary()))
}

/// The boot ended by itself right after `HALT <epoch>`, through the debug-exit device.
fn ensure_halted(boot: &BootTranscript, epoch: Epoch) -> Result<()> {
    ensure!(
        boot.events.last() == Some(&SerialEvent::Halt(epoch)) && boot.tail.is_empty(),
        "expected the boot to end with HALT {epoch}: {}",
        boot.summary()
    );
    ensure!(
        matches!(boot.end, BootEnd::Exited(Some(code)) if code % 2 == 1),
        "expected an odd exit code from the debug-exit device: {}",
        boot.summary()
    );
    Ok(())
}

/// The boot committed exactly the epochs `first..=last`, in order.
fn ensure_commits(boot: &BootTranscript, first: u64, last: u64) -> Result<Vec<(Epoch, Counter)>> {
    let commits = commits(boot);
    let epochs: Vec<u64> = commits.iter().map(|(epoch, _)| epoch.0).collect();
    ensure!(
        epochs == (first..=last).collect::<Vec<_>>(),
        "expected COMMIT for epochs {first}..={last}: {}",
        boot.summary()
    );
    Ok(commits)
}

/// No checker finds a violation in `boots`, none of which had a device fault: a commit
/// reported as failed is a violation too.
fn ensure_no_violations(boots: &[BootTranscript]) -> Result<()> {
    ensure_no_violations_with_fault(boots, None)
}

/// As [`ensure_no_violations`], for boots of which the one at index `faulty` was given
/// a [`DiskFault`]: that boot may report failed commits, the others may not.
fn ensure_no_violations_with_fault(boots: &[BootTranscript], faulty: Option<usize>) -> Result<()> {
    let mut violations = check_all(boots, options()?);
    violations.extend(check_no_failed_commits(boots).into_iter().filter(|found| {
        !matches!(found, Violation::FailedCommitWithoutFault { boot, .. } if Some(*boot) == faulty)
    }));
    ensure!(
        violations.is_empty(),
        "violations: {}; boots: {}",
        list(&violations),
        boots
            .iter()
            .map(BootTranscript::summary)
            .collect::<Vec<_>>()
            .join(" || ")
    );
    Ok(())
}

/// The boot, whose device was given no fault, reported no failed commit. For boots
/// the other checkers cannot judge, because the test damaged the image before them.
fn ensure_no_failed_commits(boot: &BootTranscript) -> Result<()> {
    let violations = check_no_failed_commits(std::slice::from_ref(boot));
    ensure!(
        violations.is_empty(),
        "violations: {}; boot: {}",
        list(&violations),
        boot.summary()
    );
    Ok(())
}

fn list(violations: &[Violation]) -> String {
    violations
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("; ")
}

/// Whether a diagnostic line of the boot contains `word`, in any letter case.
fn diagnostic_says(boot: &BootTranscript, word: &str) -> bool {
    boot.diagnostics()
        .any(|text| text.to_lowercase().contains(word))
}

/// A fresh start: `NO VALID CHECKPOINT`, never a `RESUME`, and counting from 0.
///
/// The first `TICK` may carry 0 or 1: the task may report the initial value or the
/// first increment.
fn ensure_fresh_start(boot: &BootTranscript) -> Result<()> {
    ensure!(
        report(boot)? == &SerialEvent::NoValidCheckpoint,
        "expected NO VALID CHECKPOINT: {}",
        boot.summary()
    );
    ensure!(
        !boot
            .events
            .iter()
            .any(|e| matches!(e, SerialEvent::Resume { .. })),
        "a RESUME after NO VALID CHECKPOINT: {}",
        boot.summary()
    );
    if let Some(first) = ticks(boot).first() {
        ensure!(
            first.0 <= 1,
            "the counter did not start at 0: {}",
            boot.summary()
        );
    }
    Ok(())
}

/// Boots a blank image until the kernel halts after `epoch`, and returns the session
/// and the transcript.
async fn committed(
    rig: &Rig,
    dir: &Path,
    name: &str,
    epoch: u64,
) -> Result<(BootSession, BootTranscript)> {
    let session = rig.blank(dir, name)?;
    let boot = session.boot(&BootRequest::halt_after(Epoch(epoch))).await?;
    ensure_halted(&boot, Epoch(epoch))?;
    ensure_no_failed_commits(&boot)?;
    ensure_commits(&boot, 1, epoch)?;
    Ok((session, boot))
}

// ---------------------------------------------------------------------------------------
// Clean reboot
// ---------------------------------------------------------------------------------------

/// After k commits and a clean stop, the next boot prints `RESUME` with the last
/// `COMMIT` values and keeps counting.
pub async fn clean_reboot(rig: &Rig, dir: &Path) -> Result<()> {
    const K: u64 = 3;
    let (session, first) = committed(rig, dir, "clean.img", K).await?;
    ensure_fresh_start(&first)?;
    ensure!(
        diagnostic_says(&first, "blank") && !diagnostic_says(&first, "damaged"),
        "a blank device must be reported as blank in a `# ` line: {}",
        first.summary()
    );
    let (epoch, counter) = *commits(&first).last().context("no commit")?;

    let second = session.boot(&BootRequest::halt_after(Epoch(K + 1))).await?;
    ensure!(
        report(&second)? == &SerialEvent::Resume { epoch, counter },
        "expected RESUME {epoch} {counter}: {}",
        second.summary()
    );
    let later = ticks(&second);
    ensure!(
        !later.is_empty() && later.iter().all(|tick| *tick > counter),
        "the counter did not continue after {counter}: {}",
        second.summary()
    );
    let next = ensure_commits(&second, K + 1, K + 1)?;
    ensure!(
        next[0].1 > counter,
        "COMMIT {} did not advance: {}",
        K + 1,
        second.summary()
    );
    ensure_halted(&second, Epoch(K + 1))?;
    ensure_no_violations(&[first, second])?;

    let recovered = session
        .disk()
        .recover()?
        .context("no checkpoint on the image")?;
    ensure!(
        recovered.1.epoch == Epoch(K + 1),
        "the image holds epoch {}",
        recovered.1.epoch
    );
    Ok(())
}

// ---------------------------------------------------------------------------------------
// Kill before first commit
// ---------------------------------------------------------------------------------------

/// A machine killed before its first commit boots with `NO VALID CHECKPOINT` and starts
/// at 0.
///
/// The kill is sent when the boot report arrives. Whether it landed before the first
/// commit point is read from the image, not guessed from timing: an attempt whose image
/// holds a checkpoint is repeated.
pub async fn kill_before_first_commit(rig: &Rig, dir: &Path) -> Result<()> {
    const ATTEMPTS: usize = 5;
    for attempt in 0..ATTEMPTS {
        let session = rig.blank(dir, &format!("early-{attempt}.img"))?;
        let first = session
            .boot(&BootRequest::kill(KillPlan::at_first(
                EventKind::BootReport,
            )))
            .await?;
        ensure_fresh_start(&first)?;
        if !commits(&first).is_empty() || ensure_no_checkpoint(session.disk()).is_err() {
            continue;
        }
        let second = session
            .boot(&BootRequest::kill(KillPlan::at_first(EventKind::Tick)))
            .await?;
        ensure_fresh_start(&second)?;
        ensure!(
            !ticks(&second).is_empty(),
            "the second boot did not count: {}",
            second.summary()
        );
        return ensure_no_violations(&[first, second]);
    }
    bail!(
        "in {ATTEMPTS} attempts the first commit was always durable before a kill sent at the \
         boot report took effect; the checkpoint interval is too short for this test"
    )
}

/// A machine killed inside its first commit, before the commit point, boots with
/// `NO VALID CHECKPOINT`, says that the device is damaged and not that it is blank, and
/// starts at 0.
///
/// The kill is sent when the image is first seen to change after the boot report. That
/// it landed before the commit point is read from the image: an attempt whose image is
/// still all zeros or already holds a checkpoint is repeated.
pub async fn kill_inside_first_commit(rig: &Rig, dir: &Path) -> Result<()> {
    const ATTEMPTS: usize = 8;
    let plan = KillPlan::AfterDiskChange {
        kind: EventKind::BootReport,
        nth: NonZeroU32::MIN,
        changes: NonZeroU32::MIN,
        delay: std::time::Duration::ZERO,
    };
    for attempt in 0..ATTEMPTS {
        let session = rig.blank(dir, &format!("first-commit-{attempt}.img"))?;
        let first = session.boot(&BootRequest::kill(plan)).await?;
        ensure_fresh_start(&first)?;
        let untouched = session.disk().read_bytes()?.iter().all(|byte| *byte == 0);
        if untouched || !commits(&first).is_empty() || session.disk().recover()?.is_some() {
            continue;
        }
        let second = session.boot(&BootRequest::halt_after(Epoch(1))).await?;
        ensure_fresh_start(&second)?;
        ensure!(
            diagnostic_says(&second, "damaged") && !diagnostic_says(&second, "blank"),
            "a device with an interrupted first commit is not blank; a `# ` line must say \
             damaged: {}",
            second.summary()
        );
        ensure_commits(&second, 1, 1)?;
        ensure_halted(&second, Epoch(1))?;
        return ensure_no_violations(&[first, second]);
    }
    bail!(
        "in {ATTEMPTS} attempts no kill sent at the first change of the image landed before \
         the commit point of the first commit"
    )
}

// ---------------------------------------------------------------------------------------
// Kill anywhere, and epochs never regress
// ---------------------------------------------------------------------------------------

/// How many schedules [`kill_campaign`] runs when `TARDIS_KILL_SCHEDULES` is not set.
pub const DEFAULT_KILL_SCHEDULES: u64 = 6;

/// What one kill schedule showed.
#[derive(Clone, Debug)]
pub struct ScheduleResult {
    /// The schedule, with its seed.
    pub schedule: String,
    /// Violations of the resume bounds, of "zero only without a commit", of the shape
    /// of a boot, and of "no failed commit": the device of a schedule has no fault.
    pub kill_anywhere: Vec<Violation>,
    /// Violations of "epochs never regress".
    pub epochs: Vec<Violation>,
    /// Where each kill of the schedule found the image.
    pub landings: Vec<KillLanding>,
}

/// How many kills of `results` landed as `wanted`.
fn landings(results: &[ScheduleResult], wanted: KillLanding) -> usize {
    results
        .iter()
        .flat_map(|result| &result.landings)
        .filter(|landing| **landing == wanted)
        .count()
}

/// How many kills of `results` found a commit's slot write in flight: before its
/// commit point, and after it but before the acknowledgement.
pub fn kills_inside_commits(results: &[ScheduleResult]) -> (usize, usize) {
    (
        landings(results, KillLanding::BeforeCommitPoint),
        landings(results, KillLanding::Unacknowledged),
    )
}

/// How many kills of `results` landed in the block writes of a commit, before it wrote
/// its root.
pub fn kills_in_block_writes(results: &[ScheduleResult]) -> usize {
    landings(results, KillLanding::InBlockWrites)
}

/// From how many schedules on a run must have met a commit ([`ensure_kills_met_commits`]).
pub const SCHEDULES_THAT_MUST_MEET_A_COMMIT: usize = 50;

/// Fails when a run of [`SCHEDULES_THAT_MUST_MEET_A_COMMIT`] schedules or more had no
/// kill inside a commit, or none in the block writes of a commit: such a run passes
/// without having tested a cut commit.
pub fn ensure_kills_met_commits(results: &[ScheduleResult]) -> Result<()> {
    let (before, after) = kills_inside_commits(results);
    let blocks = kills_in_block_writes(results);
    let long = results.len() >= SCHEDULES_THAT_MUST_MEET_A_COMMIT;
    ensure!(
        !long || before + after + blocks > 0,
        "none of the kills of {} schedules landed inside a commit",
        results.len()
    );
    ensure!(
        !long || blocks > 0,
        "none of the kills of {} schedules landed in the block writes of a commit",
        results.len()
    );
    Ok(())
}

/// Runs kill schedules and judges each with every checker, [`check_no_failed_commits`]
/// included: the schedules run on a device without a fault.
///
/// - `TARDIS_KILL_SCHEDULES`: how many schedules (default [`DEFAULT_KILL_SCHEDULES`]).
/// - `TARDIS_KILL_SEED`: seeds the generator the schedule seeds are drawn from
///   (default 0). The same value always gives the same schedules; different values
///   give different ones, which is how a long run is split.
/// - `TARDIS_KILL_LOG`: a file that receives one line per schedule with its seed and
///   outcome. A schedule the log already records as passed is not run again, which is
///   how an interrupted run is resumed.
///
/// A schedule that breaks a property does not stop the run: every schedule is run and
/// logged, and the results are returned for the tests to judge. Only a failure of the
/// machinery (a boot that cannot be started, a timeout) ends the run with an error.
pub fn kill_campaign(rig: &Rig, dir: &Path) -> Result<Vec<ScheduleResult>> {
    let count = u32::try_from(env_number("TARDIS_KILL_SCHEDULES", DEFAULT_KILL_SCHEDULES)?)
        .context("TARDIS_KILL_SCHEDULES is too large")?;
    let base = env_number("TARDIS_KILL_SEED", 0)?;
    let mut log = match std::env::var_os("TARDIS_KILL_LOG").filter(|path| !path.is_empty()) {
        Some(path) => Some(ScheduleLog::open(path)?),
        None => None,
    };
    kill_campaign_with(rig, dir, count, Seed(base), log.as_mut())
}

/// [`kill_campaign`] with its settings given as arguments.
pub fn kill_campaign_with(
    rig: &Rig,
    dir: &Path,
    count: u32,
    base: Seed,
    log: Option<&mut ScheduleLog>,
) -> Result<Vec<ScheduleResult>> {
    let mut seed = [0; 32];
    seed[..8].copy_from_slice(&base.0.to_le_bytes());
    let config = Config {
        cases: count,
        failure_persistence: None,
        max_shrink_iters: 0,
        ..Config::default()
    };
    let mut runner =
        TestRunner::new_with_rng(config, TestRng::from_seed(RngAlgorithm::ChaCha, &seed));
    let options = options()?;
    // The runner takes a `Fn`: what the cases change is behind cells.
    let log = RefCell::new(log);
    let results = RefCell::new(Vec::new());
    let index = Cell::new(0_u32);
    let run = runner.run(&any::<u64>().prop_map(Seed), |seed| {
        index.set(index.get() + 1);
        let index = index.get();
        if log
            .borrow()
            .as_ref()
            .is_some_and(|log| log.has_passed(seed))
        {
            eprintln!("schedule {index}/{count} seed {seed}: passed in an earlier run, skipped");
            return Ok(());
        }
        let schedule = KillSchedule::random(seed, &rig.shape);
        let (boots, landings) = block_on(async {
            let session = rig.blank(dir, &format!("kill-{seed}.img"))?;
            let boots = session.run_schedule_observed(&schedule).await;
            // The image of a schedule that ran to its end is not needed any more.
            if boots.is_ok() {
                std::fs::remove_file(session.disk().path())?;
            }
            boots
        })
        .and_then(|boots| boots)
        .map_err(|error| TestCaseError::fail(format!("{error:#}")))?;

        let epochs = check_epochs_monotone(&boots);
        // No schedule injects a device fault, so a commit reported as failed is a
        // violation as well.
        let kill_anywhere: Vec<Violation> = check_all(&boots, options)
            .into_iter()
            .filter(|violation| !epochs.contains(violation))
            .chain(check_no_failed_commits(&boots))
            .collect();
        let passed = epochs.is_empty() && kill_anywhere.is_empty();
        let last = boots.last().and_then(BootTranscript::boot_report);
        let in_commit = landings
            .iter()
            .filter(|landing| **landing != KillLanding::BetweenCommits)
            .count();
        let detail = format!(
            "[{schedule}] kills-in-commit={in_commit}/{} final boot: {} violations: {}",
            landings.len(),
            last.map_or_else(|| "no report".to_owned(), ToString::to_string),
            if passed {
                "none".to_owned()
            } else {
                format!("{}; {}", list(&kill_anywhere), list(&epochs))
            },
        );
        eprintln!(
            "schedule {index}/{count} {}: {detail}",
            if passed { "ok" } else { "FAIL" }
        );
        if let Some(log) = log.borrow_mut().as_mut() {
            log.record(&ScheduleOutcome {
                seed,
                passed,
                detail,
            })
            .map_err(|error| TestCaseError::fail(format!("{error:#}")))?;
        }
        results.borrow_mut().push(ScheduleResult {
            schedule: schedule.to_string(),
            kill_anywhere,
            epochs,
            landings,
        });
        Ok(())
    });
    if let Err(error) = run {
        bail!("the kill schedules could not be run: {error}");
    }
    let results = results.into_inner();
    let kills: usize = results.iter().map(|result| result.landings.len()).sum();
    let (before, after) = kills_inside_commits(&results);
    let blocks = kills_in_block_writes(&results);
    eprintln!(
        "{} schedules run, {kills} kills: {blocks} in the block writes of a commit, {before} \
         inside a commit before its commit point, {after} after the commit point and before \
         the acknowledgement, {} between commits",
        results.len(),
        kills - blocks - before - after
    );
    Ok(results)
}

/// Fails when a schedule broke the properties `pick` selects.
pub fn ensure_schedules_hold(
    results: &[ScheduleResult],
    pick: impl Fn(&ScheduleResult) -> &[Violation],
) -> Result<()> {
    let failures: Vec<String> = results
        .iter()
        .filter(|result| !pick(result).is_empty())
        .map(|result| format!("[{}] {}", result.schedule, list(pick(result))))
        .collect();
    ensure!(
        failures.is_empty(),
        "{} of {} kill schedules failed:\n{}",
        failures.len(),
        results.len(),
        failures.join("\n")
    );
    Ok(())
}

// ---------------------------------------------------------------------------------------
// Fault injection
// ---------------------------------------------------------------------------------------

/// An image with epoch 1 in one slot and epoch 2 in the other, and the two commits.
struct TwoEpochs {
    session: BootSession,
    older: SlotId,
    newer: SlotId,
    commits: Vec<(Epoch, Counter)>,
    /// The boot that made the two commits.
    boot: BootTranscript,
}

async fn two_epochs(rig: &Rig, dir: &Path, name: &str) -> Result<TwoEpochs> {
    let (session, boot) = committed(rig, dir, name, 2).await?;
    let state = session.disk().inspect()?;
    let newer = state.newer().context("no valid slot after two commits")?;
    let older = state.older();
    ensure!(
        state.state(newer).epoch() == Some(Epoch(2))
            && state.state(older).epoch() == Some(Epoch(1)),
        "expected epochs 1 and 2 on the image, found {state:?}"
    );
    Ok(TwoEpochs {
        session,
        older,
        newer,
        commits: commits(&boot),
        boot,
    })
}

/// One boot of a damaged copy of `base`: the kernel must resume from `expected`, leave
/// the slot it resumed from untouched, and commit the next epoch into the other slot.
async fn boot_damaged_copy(
    rig: &Rig,
    base: &TwoEpochs,
    copy: &str,
    damaged: SlotId,
    region: Region,
    damage: Damage,
    expected: (Epoch, Counter),
) -> Result<()> {
    let dir = base
        .session
        .disk()
        .path()
        .parent()
        .context("the image has no directory")?;
    let disk = base.session.disk().copy_to(dir.join(copy))?;
    disk.corrupt(damaged, region, damage)?;
    let good = damaged.other();
    let good_bytes = disk.read_slot(good)?;
    let session = rig.session(disk);

    let next = Epoch(expected.0 .0 + 1);
    let boot = session.boot(&BootRequest::halt_after(next)).await?;
    let (epoch, counter) = expected;
    ensure!(
        report(&boot)? == &SerialEvent::Resume { epoch, counter },
        "{region:?} of slot {damaged:?} damaged with {damage:?}: expected RESUME {epoch} \
         {counter}: {}",
        boot.summary()
    );
    ensure_commits(&boot, next.0, next.0)?;
    ensure_halted(&boot, next)?;
    ensure_no_failed_commits(&boot)?;
    ensure!(
        session.disk().read_slot(good)? == good_bytes,
        "slot {good:?}, which the kernel resumed from, was written"
    );
    let state = session.disk().inspect()?;
    ensure!(
        state.newer() == Some(damaged) && state.state(damaged).epoch() == Some(next),
        "expected epoch {next} in the slot that was damaged, found {state:?}"
    );
    std::fs::remove_file(session.disk().path())?;
    Ok(())
}

/// How many random sector ranges [`torn_target_slot`] damages when `TARDIS_FAULT_CASES`
/// is not set.
pub const DEFAULT_FAULT_CASES: u64 = 3;

/// Corrupt random sector ranges of the older slot. Boot resumes from the newer slot,
/// unchanged.
///
/// The header alone and the whole slot are always tried; `TARDIS_FAULT_CASES` random
/// sector ranges follow (default [`DEFAULT_FAULT_CASES`]).
pub fn torn_target_slot(rig: &Rig, dir: &Path) -> Result<()> {
    let cases = u32::try_from(env_number("TARDIS_FAULT_CASES", DEFAULT_FAULT_CASES)?)
        .context("TARDIS_FAULT_CASES is too large")?;
    let base = block_on(two_epochs(rig, dir, "torn-base.img"))??;
    let newest = *base.commits.last().context("no commit")?;
    for (name, region) in [
        ("torn-header.img", Region::Header),
        ("torn-whole.img", Region::Whole),
    ] {
        block_on(boot_damaged_copy(
            rig,
            &base,
            name,
            base.older,
            region,
            Damage::Flip,
            newest,
        ))??;
    }

    let sectors = base.session.disk().geometry().slot_sectors;
    let ranges = (0..sectors)
        .prop_flat_map(move |first| (Just(first), 1..=sectors - first))
        .prop_map(|(first, count)| Region::Sectors { first, count });
    let damages = prop_oneof![
        Just(Damage::Flip),
        Just(Damage::Zero),
        any::<u64>().prop_map(|seed| Damage::Noise(Seed(seed))),
    ];
    let config = Config {
        cases,
        failure_persistence: None,
        max_shrink_iters: 0,
        ..Config::default()
    };
    let rng = TestRng::from_seed(RngAlgorithm::ChaCha, &[7; 32]);
    let mut runner = TestRunner::new_with_rng(config, rng);
    let case = Cell::new(0_u32);
    runner
        .run(&(ranges, damages), |(region, damage)| {
            case.set(case.get() + 1);
            let name = format!("torn-{}.img", case.get());
            block_on(boot_damaged_copy(
                rig, &base, &name, base.older, region, damage, newest,
            ))
            .and_then(|result| result)
            .map_err(|error| TestCaseError::fail(format!("{error:#}")))
        })
        .map_err(|error| anyhow::anyhow!("{error}"))
}

/// Corrupt the newer slot's header or payload. Boot resumes from the older slot's epoch.
pub async fn damaged_latest_slot(rig: &Rig, dir: &Path) -> Result<()> {
    let base = two_epochs(rig, dir, "latest-base.img").await?;
    let oldest = *base.commits.first().context("no commit")?;
    for (name, region, damage) in [
        ("latest-header.img", Region::Header, Damage::Flip),
        ("latest-header-zero.img", Region::Header, Damage::Zero),
        ("latest-payload.img", Region::Payload, Damage::Flip),
        (
            "latest-payload-noise.img",
            Region::Payload,
            Damage::Noise(Seed(1)),
        ),
    ] {
        boot_damaged_copy(rig, &base, name, base.newer, region, damage, oldest).await?;
    }
    Ok(())
}

/// Damage both slots. Boot prints `NO VALID CHECKPOINT` and says the device was
/// damaged; it never resumes with invented values.
///
/// The last case zeroes both header sectors and leaves the payloads: what is left of
/// two acknowledged checkpoints must not pass for a device that was never written.
pub async fn both_slots_damaged(rig: &Rig, dir: &Path) -> Result<()> {
    let base = two_epochs(rig, dir, "both-base.img").await?;
    let noise = Damage::Noise(Seed(2));
    for (name, in_a, in_b) in [
        (
            "both-headers.img",
            (Region::Header, Damage::Flip),
            (Region::Header, noise),
        ),
        (
            "both-mixed.img",
            (Region::Header, Damage::Flip),
            (Region::Payload, noise),
        ),
        (
            "both-whole.img",
            (Region::Whole, Damage::Flip),
            (Region::Whole, noise),
        ),
        (
            "both-headers-zero.img",
            (Region::Header, Damage::Zero),
            (Region::Header, Damage::Zero),
        ),
    ] {
        let disk = base.session.disk().copy_to(dir.join(name))?;
        disk.corrupt(SlotId::A, in_a.0, in_a.1)?;
        disk.corrupt(SlotId::B, in_b.0, in_b.1)?;
        let state = disk.inspect()?;
        ensure!(
            state.newer().is_none() && disk.read_bytes()?.iter().any(|byte| *byte != 0),
            "the damage missed: {state:?}"
        );

        let session = rig.session(disk);
        let boot = session.boot(&BootRequest::halt_after(Epoch(1))).await?;
        ensure_fresh_start(&boot).with_context(|| format!("{name}: both slots damaged"))?;
        ensure!(
            diagnostic_says(&boot, "damaged") && !diagnostic_says(&boot, "blank"),
            "{name}: damage to both slots must be reported as damage in a `# ` line: {}",
            boot.summary()
        );
        ensure_commits(&boot, 1, 1)?;
        ensure_halted(&boot, Epoch(1))?;
        ensure_no_violations(&[boot])?;
    }
    Ok(())
}

/// `TICK` lines a boot with a failing device is given before it is killed. With the
/// default checkpoint interval that is several intervals, so several commits fail.
const TICKS_WITH_A_FAILING_DEVICE: NonZeroU32 = NonZeroU32::new(40).unwrap();

/// A commit that fails is reported and never acknowledged.
///
/// Every flush of the checkpoint device fails for one boot. The kernel must keep
/// counting, print no `COMMIT`, say `COMMIT FAILED` in a `# ` line, and leave the
/// checkpoint on the device as it was. The next boot, on a healthy device, resumes from
/// that checkpoint and commits the next epoch.
pub async fn a_failed_commit_is_not_acknowledged(rig: &Rig, dir: &Path) -> Result<()> {
    let base = two_epochs(rig, dir, "failing.img").await?;
    let (epoch, counter) = *base.commits.last().context("no commit")?;
    let disk = base.session.disk();
    let good_bytes = disk.read_slot(base.newer)?;

    let request = BootRequest::kill(KillPlan::at_event(
        EventKind::Tick,
        TICKS_WITH_A_FAILING_DEVICE,
    ))
    .with_disk_fault(DiskFault::FlushFails);
    let failing = base.session.boot(&request).await?;
    ensure!(
        report(&failing)? == &SerialEvent::Resume { epoch, counter },
        "expected RESUME {epoch} {counter}: {}",
        failing.summary()
    );
    ensure!(
        commits(&failing).is_empty(),
        "a COMMIT was acknowledged although every flush failed: {}",
        failing.summary()
    );
    ensure!(
        diagnostic_says(&failing, "commit failed"),
        "the failed commits were not reported in a `# ` line: {}",
        failing.summary()
    );
    ensure!(
        ticks(&failing).last().is_some_and(|tick| *tick > counter),
        "the task did not keep counting: {}",
        failing.summary()
    );
    let recovered = disk.recover()?.context("the checkpoint is gone")?;
    ensure!(
        recovered.1.epoch == epoch && disk.read_slot(base.newer)? == good_bytes,
        "the failed commits changed the checkpoint: the image now holds epoch {}",
        recovered.1.epoch
    );

    let next = Epoch(epoch.0 + 1);
    let healthy = base.session.boot(&BootRequest::halt_after(next)).await?;
    ensure!(
        report(&healthy)? == &SerialEvent::Resume { epoch, counter },
        "expected RESUME {epoch} {counter} on the healthy device: {}",
        healthy.summary()
    );
    ensure_commits(&healthy, next.0, next.0)?;
    ensure_halted(&healthy, next)?;
    ensure_no_violations_with_fault(&[base.boot.clone(), failing, healthy], Some(1))
}

/// `TICK` lines a boot with one failing flush is given before it is killed: enough
/// intervals for the failed commit and at least one more, for the kernel's default
/// interval and for the model's.
const TICKS_AFTER_ONE_FAILED_FLUSH: NonZeroU32 = NonZeroU32::new(70).unwrap();

/// Whether the event is the `# ` line of a commit that failed.
fn is_commit_failure(event: &SerialEvent) -> bool {
    matches!(event, SerialEvent::Diagnostic(text) if text.starts_with(COMMIT_FAILED))
}

/// One failed flush fails one commit, and the commits after it succeed in the same
/// boot.
///
/// Exactly one flush of the boot fails: the first, second or third flush that reaches
/// the image, which are the flush after the arena blocks, the flush after the root's
/// payload and the final flush of the boot's first commit. (The flush a commit asks
/// for before its first write finds nothing to flush on a device whose last commit
/// succeeded, and QEMU does not pass it on.) The kernel must report that commit as
/// failed without a `COMMIT` for it, before or after, and must acknowledge later
/// commits without a reboot.
///
/// The third flush is the final one of the commit. The header is on the device by
/// then, so the image holds a checkpoint the kernel never acknowledged, and the next
/// commit has to be for the epoch after it: `COMMIT` skips one epoch. A kernel that
/// asks for the unacknowledged epoch again is refused by the slot protocol at every
/// stop and never commits again; a kernel that prints `COMMIT` before the final flush
/// returned has acknowledged a commit that failed.
pub async fn commits_resume_after_one_failed_flush(rig: &Rig, dir: &Path) -> Result<()> {
    let base = two_epochs(rig, dir, "one-flush-base.img").await?;
    let (epoch, counter) = *base.commits.last().context("no commit")?;
    for nth in 1..=3_u32 {
        let fault = DiskFault::FlushFailsOnce(NonZeroU32::new(nth).context("nth is 0")?);
        let disk = base
            .session
            .disk()
            .copy_to(dir.join(format!("one-flush-{nth}.img")))?;
        let session = rig.session(disk);
        let request = BootRequest::kill(KillPlan::at_event(
            EventKind::Tick,
            TICKS_AFTER_ONE_FAILED_FLUSH,
        ))
        .with_disk_fault(fault);
        let failing = session.boot(&request).await?;
        let what = format!("flush {nth} of the boot failed");
        ensure!(
            report(&failing)? == &SerialEvent::Resume { epoch, counter },
            "{what}: expected RESUME {epoch} {counter}: {}",
            failing.summary()
        );

        // The first commit of the boot is the one that failed: its `# ` line comes
        // before any COMMIT, and there is exactly one such line.
        let outcomes: Vec<&SerialEvent> = failing
            .events
            .iter()
            .filter(|event| event.kind() == EventKind::Commit || is_commit_failure(event))
            .collect();
        ensure!(
            outcomes
                .first()
                .is_some_and(|first| is_commit_failure(first)),
            "{what}: the first commit of the boot was not reported as failed before any \
             COMMIT: {outcomes:?}"
        );
        ensure!(
            outcomes
                .iter()
                .filter(|event| is_commit_failure(event))
                .count()
                == 1,
            "{what}: one flush failed, but more than one commit was reported as failed: \
             {outcomes:?}"
        );
        // No COMMIT belongs to the stop of the failed commit: between that line and the
        // COMMIT after it the task counted.
        let failure = failing
            .events
            .iter()
            .position(is_commit_failure)
            .context("no failed commit")?;
        let task_ran = failing.events[failure..]
            .iter()
            .take_while(|event| event.kind() != EventKind::Commit)
            .any(|event| event.kind() == EventKind::Tick);
        ensure!(
            task_ran,
            "{what}: a COMMIT was printed at the stop of the failed commit: {outcomes:?}"
        );
        // The commits after it are acknowledged in the same boot. When the header of
        // the failed commit was on the device, its epoch is taken.
        let later = commits(&failing);
        let expected = if nth == 3 { epoch.0 + 2 } else { epoch.0 + 1 };
        ensure!(
            later.first().map(|(epoch, _)| epoch.0) == Some(expected),
            "{what}: expected COMMIT {expected} at the stop after the failed commit: \
             {outcomes:?}"
        );
        let (last_epoch, _) = *later.last().context("no commit")?;

        let recovered = session
            .disk()
            .recover()?
            .context("the checkpoint is gone")?;
        ensure!(
            recovered.1.epoch >= last_epoch,
            "{what}: the image holds epoch {}, COMMIT {last_epoch} was acknowledged",
            recovered.1.epoch
        );
        let healthy = session
            .boot(&BootRequest::kill(KillPlan::at_first(
                EventKind::BootReport,
            )))
            .await?;
        ensure!(
            matches!(report(&healthy)?, SerialEvent::Resume { epoch, .. } if *epoch >= last_epoch),
            "{what}: expected a RESUME at or after epoch {last_epoch}: {}",
            healthy.summary()
        );
        ensure_no_violations_with_fault(&[base.boot.clone(), failing, healthy], Some(1))
            .with_context(|| what.clone())?;
        // The retry wrote its blocks next to those of the failed commit and of the
        // epochs before it: every retained epoch still reads back.
        ensure_reads_back(session.disk(), &what)?;
        std::fs::remove_file(session.disk().path())?;
    }
    Ok(())
}

/// `COMMIT` lines a boot that must halt is allowed before the harness kills it. A
/// machine that halts as asked prints one; a machine that missed its halt epoch would
/// otherwise run until the boot timeout.
const COMMITS_BEFORE_A_MISSED_HALT: NonZeroU32 = NonZeroU32::new(3).unwrap();

/// A boot that must end with `HALT` at its first `COMMIT`, with whatever `fault`.
async fn boot_that_must_halt(
    session: &BootSession,
    knob: Epoch,
    fault: Option<DiskFault>,
    expected: Epoch,
    what: &str,
) -> Result<BootTranscript> {
    let mut request = BootRequest::halt_after(knob).with_kill(KillPlan::at_event(
        EventKind::Commit,
        COMMITS_BEFORE_A_MISSED_HALT,
    ));
    request.disk_fault = fault;
    let boot = session.boot(&request).await?;
    ensure!(
        boot.end != BootEnd::Killed,
        "{what}: the machine was asked to halt after epoch {knob} and went on past it; \
         it must halt at the first acknowledged commit whose epoch is {knob} or later: {}",
        boot.summary()
    );
    ensure_commits(&boot, expected.0, expected.0).with_context(|| what.to_owned())?;
    ensure_halted(&boot, expected).with_context(|| what.to_owned())?;
    Ok(boot)
}

/// The halt knob names an epoch that is never acknowledged, and the machine halts all
/// the same: at the first acknowledged commit whose epoch is the knob's or later.
///
/// The final flush of the boot's first commit fails. The checkpoint of that commit is
/// on the device, unacknowledged, and the next `COMMIT` is for the epoch after it. The
/// knob asks for the skipped epoch. A machine that compares the knob for equality
/// never sees that epoch acknowledged and runs for ever.
///
/// Two more boots: a failed flush after the root's payload (flush 2; flush 1 follows
/// the arena blocks), where no epoch is skipped and the knob's epoch is acknowledged
/// one stop later, and a knob below the epoch the boot resumes from.
pub async fn the_halt_knob_survives_a_skipped_epoch(rig: &Rig, dir: &Path) -> Result<()> {
    let base = two_epochs(rig, dir, "halt-base.img").await?;
    let (epoch, counter) = *base.commits.last().context("no commit")?;
    let knob = Epoch(epoch.0 + 1);
    for (nth, expected) in [(3_u32, Epoch(epoch.0 + 2)), (2, knob)] {
        let fault = DiskFault::FlushFailsOnce(NonZeroU32::new(nth).context("nth is 0")?);
        let disk = base
            .session
            .disk()
            .copy_to(dir.join(format!("halt-{nth}.img")))?;
        let session = rig.session(disk);
        let what = format!("flush {nth} of the boot failed, halt after epoch {knob}");
        let failing = boot_that_must_halt(&session, knob, Some(fault), expected, &what).await?;
        ensure!(
            report(&failing)? == &SerialEvent::Resume { epoch, counter },
            "{what}: expected RESUME {epoch} {counter}: {}",
            failing.summary()
        );
        ensure!(
            failing
                .events
                .iter()
                .filter(|e| is_commit_failure(e))
                .count()
                == 1,
            "{what}: expected one failed commit: {}",
            failing.summary()
        );
        let recovered = session
            .disk()
            .recover()?
            .context("the checkpoint is gone")?;
        ensure!(
            recovered.1.epoch == expected,
            "{what}: the image holds epoch {}, the machine halted after {expected}",
            recovered.1.epoch
        );

        // A knob below what the device already holds: the first commit halts.
        let after = Epoch(expected.0 + 1);
        let what = format!("resumed from epoch {expected}, halt after epoch 1");
        let late = boot_that_must_halt(&session, Epoch(1), None, after, &what).await?;
        ensure!(
            matches!(report(&late)?, SerialEvent::Resume { epoch, .. } if *epoch == expected),
            "{what}: expected RESUME {expected}: {}",
            late.summary()
        );
        ensure_no_violations_with_fault(&[base.boot.clone(), failing, late], Some(1))
            .with_context(|| what.clone())?;
        std::fs::remove_file(session.disk().path())?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------
// Who writes the image
// ---------------------------------------------------------------------------------------

/// Only a commit writes the checkpoint device, and it writes only its target slot and
/// arena blocks that the root it falls back to does not refer to.
///
/// The image holds one checkpoint, in slot A, whose header is sector 0 of the device:
/// the sector a firmware or a bootloader that probes its disks would touch. Every
/// request to the image is recorded in a write log on the host, below the guest.
///
/// 1. A boot killed at its boot report, before its first commit: the image has the
///    bytes it had, and the log holds no write. A write that put back the bytes it
///    found does not show in the image and does show in the log. That the kill came
///    before the commit is read from the image: an attempt whose image changed is
///    repeated.
/// 2. A boot through one commit: the log holds writes, so the log works, and every one
///    of them is inside slot B, the target, or inside an arena block that no epoch of
///    the root on the image before the boot refers to (Milestone 1's restatement: the
///    target slot and blocks free in the good root). The slot recovery chose was not
///    written. A checkpoint that is not a root (the model machine's) refers to no
///    arena block, so every block is free in it.
pub async fn only_commits_write_the_image(rig: &Rig, dir: &Path) -> Result<()> {
    const ATTEMPTS: usize = 5;
    let (base, first) = committed(rig, dir, "writes-base.img", 1).await?;
    let (epoch, counter) = *commits(&first).last().context("no commit")?;
    let state = base.disk().inspect()?;
    ensure!(
        state.newer() == Some(SlotId::A) && state.state(SlotId::B).epoch().is_none(),
        "expected the first checkpoint in slot A and nothing in slot B, found {state:?}"
    );
    let before = base.disk().read_bytes()?;

    let mut quiet = None;
    for attempt in 0..ATTEMPTS {
        let disk = base
            .disk()
            .copy_to(dir.join(format!("writes-kill-{attempt}.img")))?;
        let log = dir.join(format!("writes-kill-{attempt}.log"));
        let session = rig.session(disk);
        let request =
            BootRequest::kill(KillPlan::at_first(EventKind::BootReport)).with_write_log(&log);
        let boot = session.boot(&request).await?;
        ensure!(
            report(&boot)? == &SerialEvent::Resume { epoch, counter },
            "expected RESUME {epoch} {counter}: {}",
            boot.summary()
        );
        if session.disk().read_bytes()? != before {
            // The kill came after the first commit of the boot began.
            continue;
        }
        let writes: Vec<_> = read_write_log(&log)?
            .into_iter()
            .filter(tardis_harness::LoggedRequest::is_write)
            .collect();
        ensure!(
            writes.is_empty(),
            "the machine was killed before its first commit and the image has the bytes it \
             had before the boot, yet the checkpoint device was written: {writes:?}. Something \
             other than a commit writes the device: the firmware, the bootloader or the \
             kernel's boot path: {}",
            boot.summary()
        );
        quiet = Some(boot);
        break;
    }
    let quiet = quiet.with_context(|| {
        format!(
            "in {ATTEMPTS} attempts a kill sent at the boot report never took effect before \
             the first commit wrote the image; the checkpoint interval is too short for this \
             test"
        )
    })?;

    let geometry = base.disk().geometry();
    let in_use = base.disk().root_blocks()?;
    let log = dir.join("writes-commit.log");
    let next = Epoch(epoch.0 + 1);
    let request = BootRequest::halt_after(next).with_write_log(&log);
    let boot = base.boot(&request).await?;
    ensure_commits(&boot, next.0, next.0)?;
    ensure_halted(&boot, next)?;
    let target = slot_range(geometry, SlotId::B)?;
    let arena_start = 2 * geometry.slot_sectors;
    let arena_end = arena_start + geometry.arena_sectors;
    let free_block = |sector: u64| {
        (arena_start..arena_end).contains(&sector)
            && in_use.as_ref().is_some_and(|used| {
                !used.contains(&BlockNo((sector - arena_start) / BLOCK_SECTORS))
            })
    };
    let mut writes = 0;
    for request in read_write_log(&log)? {
        let tardis_harness::LoggedRequest::Write { lba, sectors } = request else {
            continue;
        };
        writes += 1;
        let sector = SECTOR_SIZE as u64;
        let end = lba.0.checked_add(sectors).context("a write past the end")?;
        let in_target = target.start <= lba.0 * sector && end * sector <= target.end;
        ensure!(
            in_target || (lba.0..end).all(free_block),
            "a commit into slot B wrote {sectors} sectors at sector {}, outside its target \
             slot and outside the arena blocks free in the root it falls back to \
             ({in_use:?}): {}",
            lba.0,
            boot.summary()
        );
    }
    ensure!(
        writes > 0,
        "COMMIT {next} was acknowledged and the write log holds no write: the log does not \
         record the device"
    );
    let after = base.disk().read_bytes()?;
    let slot_a_len = usize::try_from(target.start).context("the slot offset")?;
    ensure!(
        after[..slot_a_len] == before[..slot_a_len],
        "slot A, which the boot resumed from, changed"
    );
    ensure_no_violations(&[first, quiet, boot])
}

// ---------------------------------------------------------------------------------------
// Determinism
// ---------------------------------------------------------------------------------------

/// The epoch at which the determinism tests compare slot bytes. At epoch 4 each slot
/// has been written twice, so the bytes include a slot that was overwritten.
pub const DETERMINISM_EPOCH: u64 = 4;

fn ensure_same_bytes(a: &DiskImage, b: &DiskImage, what: &str) -> Result<()> {
    let (bytes_a, bytes_b) = (a.read_bytes()?, b.read_bytes()?);
    let first = bytes_a.iter().zip(&bytes_b).position(|(x, y)| x != y);
    ensure!(
        first.is_none() && bytes_a.len() == bytes_b.len(),
        "{what}: {} and {} differ, first at byte {first:?}",
        a.path().display(),
        b.path().display()
    );
    Ok(())
}

/// Two runs from the same image with the same N produce byte-identical slots at epoch k.
/// Returns the image of the first run.
pub async fn two_runs_are_identical(rig: &Rig, dir: &Path) -> Result<DiskImage> {
    let (first, boot_a) = committed(rig, dir, "run-a.img", DETERMINISM_EPOCH).await?;
    let (second, boot_b) = committed(rig, dir, "run-b.img", DETERMINISM_EPOCH).await?;
    ensure!(
        commits(&boot_a) == commits(&boot_b) && ticks(&boot_a) == ticks(&boot_b),
        "two runs printed different TICK or COMMIT lines: {} || {}",
        boot_a.summary(),
        boot_b.summary()
    );
    ensure_same_bytes(first.disk(), second.disk(), "two runs from a blank image")?;
    Ok(first.disk().clone())
}

/// A clean stop and a reboot on the way to epoch k change no slot byte: the task
/// resumed by recovery takes the same steps as the task resumed after a commit.
pub async fn a_reboot_changes_no_bytes(rig: &Rig, dir: &Path) -> Result<()> {
    let (straight, _) = committed(rig, dir, "straight.img", DETERMINISM_EPOCH).await?;
    let (stopped, _) = committed(rig, dir, "stopped.img", 2).await?;
    let boot = stopped
        .boot(&BootRequest::halt_after(Epoch(DETERMINISM_EPOCH)))
        .await?;
    ensure_halted(&boot, Epoch(DETERMINISM_EPOCH))?;
    ensure_no_failed_commits(&boot)?;
    ensure_same_bytes(
        straight.disk(),
        stopped.disk(),
        "with and without a reboot at epoch 2",
    )
}

/// After damage to the newer slot, the kernel resumes from the older epoch and commits
/// the lost epoch again with the very same bytes.
pub async fn a_recommit_reproduces_the_bytes(rig: &Rig, dir: &Path) -> Result<()> {
    let base = two_epochs(rig, dir, "recommit-base.img").await?;
    let disk = base.session.disk().copy_to(dir.join("recommit.img"))?;
    disk.corrupt(base.newer, Region::Payload, Damage::Flip)?;
    let session = rig.session(disk);
    let boot = session.boot(&BootRequest::halt_after(Epoch(2))).await?;
    ensure_halted(&boot, Epoch(2))?;
    ensure_no_failed_commits(&boot)?;
    ensure!(
        commits(&boot) == base.commits[1..],
        "the second COMMIT 2 differs from the first: {}",
        boot.summary()
    );
    ensure_same_bytes(
        base.session.disk(),
        session.disk(),
        "epoch 2 committed twice",
    )
}

// ---------------------------------------------------------------------------------------
// The golden digests
// ---------------------------------------------------------------------------------------

/// Set to a non-empty value to write the golden file in place of comparing with it.
pub const BLESS_ENV: &str = "TARDIS_BLESS_GOLDEN";

/// The text of a golden file for `digests` at `epoch`.
pub fn golden_text(epoch: u64, digests: &SlotDigests) -> String {
    format!(
        "# BLAKE3 digests of the two checkpoint slots after a run from a blank image to\n\
         # HALT at this epoch, for the default checkpoint interval N and the image geometry\n\
         # of crates/tardis-harness/slot-sectors.txt and arena-sectors.txt. The roots in\n\
         # the slots hold the hashes of the arena blocks they refer to. Written by\n\
         #   {BLESS_ENV}=1 cargo test -p tardis-harness --test qemu determinism::golden\n\
         epoch {epoch}\nslot_a {}\nslot_b {}\n",
        digests.a, digests.b
    )
}

/// Compares `digests` with the golden file, or writes the file when [`BLESS_ENV`] is
/// set.
pub fn check_golden(file: &Path, epoch: u64, digests: &SlotDigests, bless: bool) -> Result<()> {
    let expected = golden_text(epoch, digests);
    let command =
        format!("{BLESS_ENV}=1 cargo test -p tardis-harness --test qemu determinism::golden");
    if bless {
        if let Some(dir) = file.parent() {
            std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        }
        return std::fs::write(file, expected)
            .with_context(|| format!("writing {}", file.display()));
    }
    let found = match std::fs::read_to_string(file) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => bail!(
            "the golden digest file {} does not exist. Generate it on a host whose result you \
             trust with `{command}`, and commit it.",
            file.display()
        ),
        Err(error) => return Err(error).with_context(|| format!("reading {}", file.display())),
    };
    let lines = |text: &str| -> Vec<String> {
        text.lines()
            .filter(|l| !l.starts_with('#'))
            .map(str::to_owned)
            .collect()
    };
    ensure!(
        lines(&found) == lines(&expected),
        "the slots at epoch {epoch} do not match the golden digests in {}.\nexpected: {:?}\n\
         found:    {:?}\nEither this host is not deterministic with the host that wrote the \
         file, or the kernel, the checkpoint interval N or the image geometry changed. After \
         an intended change, write the file again with `{command}`.",
        file.display(),
        lines(&found),
        lines(&expected)
    );
    Ok(())
}

// ---------------------------------------------------------------------------------------
// History: the rows of the RED table in `docs/milestone-1.md`
// ---------------------------------------------------------------------------------------

/// K, the number of epochs a root retains: `TARDIS_K`, as for the kernel's build, or
/// [`DEFAULT_RETENTION`].
pub fn retention() -> Result<u64> {
    env_number("TARDIS_K", DEFAULT_RETENTION)
}

/// The options the checkers run with: the retention of [`retention`].
pub fn options() -> Result<CheckOptions> {
    Ok(CheckOptions {
        retention: retention()?,
        ..CheckOptions::default()
    })
}

/// The `RETAIN` lines of a boot, as `(epoch, parent, counter)`.
fn listed(boot: &BootTranscript) -> Vec<(u64, u64, Counter)> {
    boot.retained()
        .iter()
        .map(|line| (line.epoch.0, line.parent.0, line.counter))
        .collect()
}

/// The `RETAIN` lines a boot must print after a run that committed `commits`, one
/// epoch after the other from a blank image: the last K, each with the epoch before it
/// as its parent and the counter of its `COMMIT`.
fn expected_listing(commits: &[(Epoch, Counter)], k: u64) -> Vec<(u64, u64, Counter)> {
    let skip = commits
        .len()
        .saturating_sub(usize::try_from(k).unwrap_or(usize::MAX));
    commits[skip..]
        .iter()
        .map(|(epoch, counter)| (epoch.0, epoch.0 - 1, *counter))
        .collect()
}

/// The entry of `epoch` in the root on `disk`.
fn entry_of(disk: &DiskImage, epoch: Epoch) -> Result<EntryImage> {
    disk.root_entries()?
        .context("the image holds no root")?
        .into_iter()
        .find(|entry| entry.epoch == epoch)
        .with_context(|| format!("the root on the image does not retain epoch {epoch}"))
}

/// The value of every cell of an entry, as its length and hash, without the blocks.
fn values(entry: &EntryImage) -> Vec<(CellId, u64, [u8; 32])> {
    entry
        .cells
        .iter()
        .map(|(cell, reference)| (*cell, reference.len, reference.hash))
        .collect()
}

/// Every epoch the root on `disk` retains reads back whole, read on the host. Returns
/// the epochs.
fn ensure_reads_back(disk: &DiskImage, what: &str) -> Result<Vec<Epoch>> {
    let k = Retention::new(retention()?).context("TARDIS_K is 0")?;
    let read = disk
        .read_back(k)?
        .with_context(|| format!("{what}: the image holds no root"))?;
    let broken: Vec<String> = read
        .iter()
        .filter_map(|epoch| {
            epoch
                .store
                .as_ref()
                .err()
                .map(|error| format!("epoch {}: {error}", epoch.epoch))
        })
        .collect();
    ensure!(
        broken.is_empty(),
        "{what}: retained epochs do not read back: {}",
        broken.join("; ")
    );
    Ok(read.iter().map(|epoch| epoch.epoch).collect())
}

/// A copy of the image of `session` named `name`, next to it.
fn copy_of(session: &BootSession, name: &str) -> Result<DiskImage> {
    let dir = session
        .disk()
        .path()
        .parent()
        .context("the image has no directory")?;
    session.disk().copy_to(dir.join(name))
}

/// After fewer than K commits, a boot lists exactly those, oldest first, each with its
/// parent and the counter of its `COMMIT`.
pub async fn fewer_than_k_commits(rig: &Rig, dir: &Path) -> Result<()> {
    const COMMITS: u64 = 3;
    let k = retention()?;
    ensure!(COMMITS < k, "TARDIS_K={k} is not more than {COMMITS}");
    let (session, first) = committed(rig, dir, "fewer.img", COMMITS).await?;
    let second = session
        .boot(&BootRequest::halt_after(Epoch(COMMITS + 1)))
        .await?;
    let expected = expected_listing(&commits(&first), k);
    ensure!(
        listed(&second) == expected,
        "after {COMMITS} commits, expected the RETAIN lines {expected:?}: {}",
        second.summary()
    );
    ensure_halted(&second, Epoch(COMMITS + 1))?;
    ensure_no_violations(&[first, second])
}

/// After a run past K commits, a boot lists the last K epochs, each with its parent and
/// the counter its `COMMIT` announced, and the image holds exactly those.
pub async fn retained_epochs_are_listed(rig: &Rig, dir: &Path) -> Result<()> {
    let k = retention()?;
    let last = k + 3;
    let (session, first) = committed(rig, dir, "listed.img", last).await?;
    let second = session
        .boot(&BootRequest::halt_after(Epoch(last + 1)))
        .await?;
    let expected = expected_listing(&commits(&first), k);
    ensure!(
        listed(&second) == expected,
        "after {last} commits, expected the last {k} epochs as RETAIN lines {expected:?}: {}",
        second.summary()
    );
    let on_image: Vec<u64> = session
        .disk()
        .root_entries()?
        .context("no root on the image")?
        .iter()
        .map(|entry| entry.epoch.0)
        .collect();
    ensure!(
        on_image == (last + 2 - k..=last + 1).collect::<Vec<_>>(),
        "after epoch {} the root retains {on_image:?}",
        last + 1
    );
    ensure_halted(&second, Epoch(last + 1))?;
    ensure_no_violations(&[first, second])
}

/// A boot into a retained epoch resumes that epoch's counter and commits one past the
/// newest epoch, with the epoch it resumed as parent. Because the machine is
/// deterministic, that commit holds the store the straight run committed after the
/// epoch it resumed. The next boot lists the new epoch with its parent, and every
/// retained epoch still reads back.
pub async fn boot_into_the_past(rig: &Rig, dir: &Path) -> Result<()> {
    const NEWEST: u64 = 5;
    const PAST: u64 = 2;
    let (session, first) = committed(rig, dir, "past.img", NEWEST).await?;
    let straight = commits(&first);
    let resumed = straight[usize::try_from(PAST - 1)?];
    let following = straight[usize::try_from(PAST)?];
    let next = Epoch(NEWEST + 1);
    let past = session
        .boot(&BootRequest::halt_after(next).with_resume_epoch(Epoch(PAST)))
        .await?;
    ensure!(
        report(&past)?
            == &SerialEvent::Resume {
                epoch: resumed.0,
                counter: resumed.1
            },
        "asked for epoch {PAST}: expected RESUME {} {}: {}",
        resumed.0,
        resumed.1,
        past.summary()
    );
    let made = ensure_commits(&past, next.0, next.0)?;
    ensure!(
        made[0].1 == following.1,
        "the commit after a boot into epoch {PAST} has counter {}, the straight run's \
         epoch {} had {}: the machine is not deterministic: {}",
        made[0].1,
        following.0,
        following.1,
        past.summary()
    );
    ensure_halted(&past, next)?;
    let entry = entry_of(session.disk(), next)?;
    ensure!(
        entry.parent == Epoch(PAST),
        "epoch {next} was committed after a boot into epoch {PAST}, and its parent is {}",
        entry.parent
    );
    ensure!(
        values(&entry) == values(&entry_of(session.disk(), following.0)?),
        "the store of epoch {next} differs from that of epoch {}, which the straight run \
         committed after epoch {PAST}",
        following.0
    );
    ensure_reads_back(session.disk(), "after a boot into the past")?;

    let after = session
        .boot(&BootRequest::halt_after(Epoch(next.0 + 1)))
        .await?;
    ensure!(
        listed(&after).last() == Some(&(next.0, PAST, following.1)),
        "expected RETAIN {next} {PAST} {} last: {}",
        following.1,
        after.summary()
    );
    ensure_halted(&after, Epoch(next.0 + 1))?;
    ensure_no_violations(&[first, past, after])
}

/// A boot that names an epoch that aged out, or one that never existed, prints
/// `NO SUCH EPOCH`, lists the retained epochs and halts at the newest, without
/// counting or committing: it does not fall back to the newest in silence. On a blank
/// image there is nothing to name, and the boot starts fresh.
pub async fn an_epoch_not_retained_is_refused(rig: &Rig, dir: &Path) -> Result<()> {
    let k = retention()?;
    let newest = k + 2;
    let (session, first) = committed(rig, dir, "refused.img", newest).await?;
    let before = session.disk().read_bytes()?;
    let mut boots = vec![first.clone()];
    for (wanted, why) in [(1, "aged out"), (newest + 1, "never existed")] {
        let what = format!("epoch {wanted}, which {why}");
        let request = BootRequest::halt_after(Epoch(newest + 1))
            .with_resume_epoch(Epoch(wanted))
            .with_kill(KillPlan::at_event(
                EventKind::Commit,
                COMMITS_BEFORE_A_MISSED_HALT,
            ));
        let boot = session.boot(&request).await?;
        ensure!(
            report(&boot)? == &SerialEvent::NoSuchEpoch(Epoch(wanted)),
            "{what}: expected NO SUCH EPOCH {wanted}: {}",
            boot.summary()
        );
        ensure!(
            listed(&boot) == expected_listing(&commits(&first), k),
            "{what}: expected the retained epochs listed: {}",
            boot.summary()
        );
        ensure!(
            ticks(&boot).is_empty() && commits(&boot).is_empty(),
            "{what}: the machine ran although it resumed nothing: {}",
            boot.summary()
        );
        ensure_halted(&boot, Epoch(newest)).with_context(|| what.clone())?;
        ensure!(
            session.disk().read_bytes()? == before,
            "{what}: the image changed"
        );
        boots.push(boot);
    }
    ensure_no_violations(&boots)?;

    let blank = rig.blank(dir, "refused-blank.img")?;
    let fresh = blank
        .boot(&BootRequest::halt_after(Epoch(1)).with_resume_epoch(Epoch(3)))
        .await?;
    ensure_fresh_start(&fresh)?;
    ensure!(
        diagnostic_says(&fresh, "blank"),
        "a blank image with an epoch named must be reported as blank: {}",
        fresh.summary()
    );
    ensure_commits(&fresh, 1, 1)?;
    ensure_halted(&fresh, Epoch(1))?;
    ensure_no_violations(&[fresh])
}

/// The arena blocks the requests of a write log wrote.
fn blocks_written(log: &Path, geometry: tardis_slot::Geometry) -> Result<BTreeSet<BlockNo>> {
    let arena = 2 * geometry.slot_sectors..2 * geometry.slot_sectors + geometry.arena_sectors;
    let mut blocks = BTreeSet::new();
    for request in read_write_log(log)? {
        let tardis_harness::LoggedRequest::Write { lba, sectors } = request else {
            continue;
        };
        let end = lba.0.checked_add(sectors).context("a write past the end")?;
        for sector in (lba.0..end).filter(|sector| arena.contains(sector)) {
            blocks.insert(BlockNo((sector - arena.start) / BLOCK_SECTORS));
        }
    }
    Ok(blocks)
}

/// A commit writes exactly the cells that changed, each into a block no retained epoch
/// refers to; the first commit writes every cell.
///
/// The write log records the arena blocks the commit wrote. The cells that changed are
/// those whose hash in the new entry differs from the parent's. A delta commit after a
/// short interval changes fewer than half the cells.
pub async fn a_commit_writes_only_the_cells_that_changed(rig: &Rig, dir: &Path) -> Result<()> {
    let session = rig.blank(dir, "delta.img")?;
    let geometry = session.disk().geometry();
    let first_log = dir.join("delta-first.log");
    let first = session
        .boot(&BootRequest::halt_after(Epoch(1)).with_write_log(&first_log))
        .await?;
    ensure_halted(&first, Epoch(1))?;
    let entry = entry_of(session.disk(), Epoch(1))?;
    let all: BTreeSet<BlockNo> = entry.cells.iter().map(|(_, r)| r.block).collect();
    let written = blocks_written(&first_log, geometry)?;
    ensure!(
        written == all && all.len() == entry.cells.len(),
        "the first commit wrote the blocks {written:?}, its entry refers to {all:?}"
    );

    let mut boots = vec![first];
    for epoch in 2..=3 {
        let in_use = session.disk().root_blocks()?.context("no root")?;
        let parent = entry_of(session.disk(), Epoch(epoch - 1))?;
        let log = dir.join(format!("delta-{epoch}.log"));
        let boot = session
            .boot(&BootRequest::halt_after(Epoch(epoch)).with_write_log(&log))
            .await?;
        ensure_commits(&boot, epoch, epoch)?;
        ensure_halted(&boot, Epoch(epoch))?;
        let entry = entry_of(session.disk(), Epoch(epoch))?;
        let changed: BTreeSet<BlockNo> = entry
            .cells
            .iter()
            .zip(&parent.cells)
            .filter(|((_, new), (_, old))| new.hash != old.hash || new.len != old.len)
            .map(|((_, new), _)| new.block)
            .collect();
        let written = blocks_written(&log, geometry)?;
        ensure!(
            written == changed,
            "commit {epoch} wrote the arena blocks {written:?}; the cells that changed are \
             in {changed:?}: {}",
            boot.summary()
        );
        ensure!(
            written.is_disjoint(&in_use),
            "commit {epoch} wrote blocks the root before it refers to: {:?}",
            written.intersection(&in_use).collect::<Vec<_>>()
        );
        ensure!(
            !changed.is_empty() && 2 * changed.len() < entry.cells.len(),
            "commit {epoch} changed {} of {} cells; a delta after one interval is small",
            changed.len(),
            entry.cells.len()
        );
        boots.push(boot);
    }
    ensure_no_violations(&boots)
}

/// Every retained epoch can be resumed: a boot into each one, on a copy of the image,
/// resumes its counter and then commits what the straight run committed after it.
pub async fn every_retained_epoch_reads_back(rig: &Rig, dir: &Path) -> Result<()> {
    let k = retention()?;
    let newest = k + 2;
    let (session, first) = committed(rig, dir, "readback.img", newest).await?;
    let straight = commits(&first);
    let retained = ensure_reads_back(session.disk(), "after a straight run")?;
    ensure!(
        retained.len() as u64 == k,
        "expected {k} retained epochs, found {retained:?}"
    );
    let next = Epoch(newest + 1);
    for epoch in retained {
        let disk = copy_of(&session, &format!("readback-{epoch}.img"))?;
        let copy = rig.session(disk);
        let boot = copy
            .boot(&BootRequest::halt_after(next).with_resume_epoch(epoch))
            .await?;
        let index = usize::try_from(epoch.0 - 1)?;
        let (_, counter) = straight[index];
        ensure!(
            report(&boot)? == &SerialEvent::Resume { epoch, counter },
            "asked for epoch {epoch}: expected RESUME {epoch} {counter}: {}",
            boot.summary()
        );
        let made = ensure_commits(&boot, next.0, next.0)?;
        if let Some((following, expected)) = straight.get(index + 1) {
            ensure!(
                made[0].1 == *expected
                    && values(&entry_of(copy.disk(), next)?)
                        == values(&entry_of(copy.disk(), *following)?),
                "the commit after a boot into epoch {epoch} is not what the straight run \
                 committed after it (epoch {following}, counter {expected}): {}",
                boot.summary()
            );
        }
        ensure_halted(&boot, next)?;
        ensure_no_violations(&[first.clone(), boot])?;
        std::fs::remove_file(copy.disk().path())?;
    }
    Ok(())
}

/// The `RETAIN` lines of a boot over a damaged image, which the checkers cannot judge:
/// one for each epoch of `entries` (the root the boot recovered), oldest first, unless a
/// `# DAMAGED BLOCK` line says that the epoch has no `RETAIN` line because its state
/// page is what was damaged. Each line carries the parent the root records and the
/// counter of the epoch's `COMMIT` in `straight`, a run one epoch after the other from
/// a blank image. `what` names the boot in the error.
fn ensure_listed_over_damage(
    boot: &BootTranscript,
    entries: &[EntryImage],
    straight: &[(Epoch, Counter)],
    what: &str,
) -> Result<()> {
    let mut expected = Vec::new();
    for entry in entries {
        let epoch = entry.epoch;
        let unlisted =
            format!("in epoch {epoch} fails its check; epoch {epoch} has no RETAIN line");
        if boot
            .diagnostics()
            .any(|text| text.starts_with("DAMAGED BLOCK") && text.contains(&unlisted))
        {
            continue;
        }
        let (_, counter) = straight
            .iter()
            .find(|(committed, _)| *committed == epoch)
            .with_context(|| format!("{what}: epoch {epoch} was never committed"))?;
        expected.push((epoch.0, entry.parent.0, *counter));
    }
    ensure!(
        listed(boot) == expected,
        "{what}: expected a RETAIN line or a DAMAGED BLOCK line that says it has none for \
         each of the epochs {:?}, listed as {expected:?}: {}",
        entries
            .iter()
            .map(|entry| entry.epoch.0)
            .collect::<Vec<_>>(),
        boot.summary()
    );
    Ok(())
}

/// A block of the image that exactly the epochs `pick` selects refer to, among the
/// blocks of the entries.
fn block_referred_by(
    entries: &[EntryImage],
    pick: impl Fn(&EntryImage) -> bool,
) -> Option<BlockNo> {
    blocks_of(entries).into_iter().find(|block| {
        entries.iter().all(|entry| {
            let refers = entry.cells.iter().any(|(_, r)| r.block == *block);
            refers == pick(entry)
        })
    })
}

/// Damage to one arena block is reported and affects exactly the epochs that refer to
/// it (decision 9 of ADR 0002).
///
/// 1. A block only the newest epoch refers to: the boot prints a `# DAMAGED BLOCK` line
///    for that epoch, resumes the one before it and commits.
/// 2. The same image, with the newest epoch named: no substitute; the boot reports and
///    halts.
/// 3. A block every epoch refers to: `NO VALID CHECKPOINT`, a `damaged` line, a fresh
///    start whose first commit is one past the newest epoch.
///
/// Every case also checks the `RETAIN` lines (`ensure_listed_over_damage`), which
/// `check_retained` does not judge after `NO VALID CHECKPOINT`.
pub async fn a_damaged_block_is_reported(rig: &Rig, dir: &Path) -> Result<()> {
    const NEWEST: u64 = 3;
    let (session, first) = committed(rig, dir, "block-base.img", NEWEST).await?;
    let straight = commits(&first);
    let entries = session.disk().root_entries()?.context("no root")?;
    let k = Retention::new(retention()?).context("TARDIS_K is 0")?;

    let newest_only = block_referred_by(&entries, |entry| entry.epoch == Epoch(NEWEST))
        .context("no block only the newest epoch refers to")?;
    let disk = copy_of(&session, "block-newest.img")?;
    disk.corrupt_block(newest_only, Damage::Flip)?;
    let read = disk.read_back(k)?.context("no root")?;
    for epoch in &read {
        ensure!(
            epoch.store.is_err() == (epoch.epoch == Epoch(NEWEST)),
            "block {} of epoch {NEWEST} damaged: epoch {} reads back as {:?}",
            newest_only.0,
            epoch.epoch,
            epoch.store.as_ref().map(|_| "whole")
        );
    }
    let damaged = rig.session(disk);
    let named = damaged
        .boot(
            &BootRequest::halt_after(Epoch(NEWEST + 1))
                .with_resume_epoch(Epoch(NEWEST))
                .with_kill(KillPlan::at_event(
                    EventKind::Commit,
                    COMMITS_BEFORE_A_MISSED_HALT,
                )),
        )
        .await?;
    ensure!(
        report(&named)? == &SerialEvent::NoValidCheckpoint
            && diagnostic_says(&named, "damaged block")
            && commits(&named).is_empty()
            && ticks(&named).is_empty(),
        "epoch {NEWEST}, named, has a damaged block: expected NO VALID CHECKPOINT, a \
         DAMAGED BLOCK line and no run: {}",
        named.summary()
    );
    ensure_listed_over_damage(
        &named,
        &entries,
        &straight,
        "epoch {NEWEST} named and damaged",
    )?;
    ensure_halted(&named, Epoch(NEWEST))?;

    let boot = damaged
        .boot(&BootRequest::halt_after(Epoch(NEWEST + 1)))
        .await?;
    let (epoch, counter) = straight[straight.len() - 2];
    let line = format!("in epoch {NEWEST} fails its check");
    ensure!(
        boot.diagnostics()
            .any(|text| text.starts_with("DAMAGED BLOCK") && text.contains(&line)),
        "damage to block {} was not reported with a DAMAGED BLOCK line for epoch {NEWEST}: {}",
        newest_only.0,
        boot.summary()
    );
    ensure!(
        report(&boot)? == &SerialEvent::Resume { epoch, counter },
        "expected RESUME {epoch} {counter}, the newest whole epoch: {}",
        boot.summary()
    );
    ensure_listed_over_damage(&boot, &entries, &straight, "the newest epoch damaged")?;
    ensure_commits(&boot, NEWEST + 1, NEWEST + 1)?;
    ensure_halted(&boot, Epoch(NEWEST + 1))?;
    ensure_no_failed_commits(&boot)?;
    ensure!(
        entry_of(damaged.disk(), Epoch(NEWEST + 1))?.parent == epoch,
        "the commit after skipping epoch {NEWEST} does not have epoch {epoch} as parent"
    );

    a_shared_block_leaves_no_epoch_whole(rig, &session, &entries, &straight, Epoch(NEWEST)).await
}

/// The third case of [`a_damaged_block_is_reported`]: damage to a block every epoch of
/// `entries` refers to, on a copy of the image of `session`, whose straight run
/// `straight` committed up to epoch `newest`.
async fn a_shared_block_leaves_no_epoch_whole(
    rig: &Rig,
    session: &BootSession,
    entries: &[EntryImage],
    straight: &[(Epoch, Counter)],
    newest: Epoch,
) -> Result<()> {
    let shared =
        block_referred_by(entries, |_| true).context("no block every retained epoch refers to")?;
    let disk = copy_of(session, "block-shared.img")?;
    disk.corrupt_block(shared, Damage::Flip)?;
    let shared_session = rig.session(disk);
    let boot = shared_session
        .boot(&BootRequest::halt_after(Epoch(newest.0 + 1)))
        .await?;
    ensure_fresh_start(&boot)?;
    ensure!(
        diagnostic_says(&boot, "damaged") && !diagnostic_says(&boot, "blank"),
        "a block every epoch shares is damaged: a `# ` line must say damaged: {}",
        boot.summary()
    );
    ensure!(
        boot.diagnostics()
            .filter(|text| text.starts_with("DAMAGED BLOCK"))
            .count()
            == entries.len(),
        "expected a DAMAGED BLOCK line for each of the {} epochs: {}",
        entries.len(),
        boot.summary()
    );
    ensure_listed_over_damage(&boot, entries, straight, "a block shared by every epoch")?;
    ensure_commits(&boot, newest.0 + 1, newest.0 + 1)?;
    ensure_halted(&boot, Epoch(newest.0 + 1))?;
    ensure_no_failed_commits(&boot)?;
    // A block every epoch shares is never a state page, which every commit changes, so
    // the newest epoch is listed and the boot's shape can be judged: its first commit
    // is one past the newest `RETAIN` line.
    let violations = check_boot_shape(std::slice::from_ref(&boot));
    ensure!(
        violations.is_empty(),
        "a block shared by every epoch: violations: {}; boot: {}",
        list(&violations),
        boot.summary()
    );
    Ok(())
}

/// Damage to the newer slot recovers the older root, and every epoch of it still reads
/// back: on the host before the boot, and as the boot lists it. The lost epoch is
/// committed again with the same counter.
pub async fn a_damaged_slot_keeps_the_history(rig: &Rig, dir: &Path) -> Result<()> {
    const NEWEST: u64 = 4;
    let (session, first) = committed(rig, dir, "slot-history.img", NEWEST).await?;
    let straight = commits(&first);
    let newer = session.disk().inspect()?.newer().context("no valid slot")?;
    for (name, region) in [
        ("slot-history-header.img", Region::Header),
        ("slot-history-payload.img", Region::Payload),
    ] {
        let disk = copy_of(&session, name)?;
        disk.corrupt(newer, region, Damage::Flip)?;
        let epochs = ensure_reads_back(&disk, name)?;
        ensure!(
            epochs == (1..NEWEST).map(Epoch).collect::<Vec<_>>(),
            "{name}: the older root retains {epochs:?}"
        );
        let copy = rig.session(disk);
        let boot = copy.boot(&BootRequest::halt_after(Epoch(NEWEST))).await?;
        let (epoch, counter) = straight[straight.len() - 2];
        ensure!(
            report(&boot)? == &SerialEvent::Resume { epoch, counter },
            "{name}: expected RESUME {epoch} {counter}: {}",
            boot.summary()
        );
        ensure!(
            listed(&boot) == expected_listing(&straight[..straight.len() - 1], retention()?),
            "{name}: the epochs of the older root are not all listed: {}",
            boot.summary()
        );
        let again = ensure_commits(&boot, NEWEST, NEWEST)?;
        ensure!(
            again[0] == straight[straight.len() - 1],
            "{name}: epoch {NEWEST} committed again is {:?}, it was {:?}",
            again[0],
            straight[straight.len() - 1]
        );
        ensure_halted(&boot, Epoch(NEWEST))?;
        ensure_no_failed_commits(&boot)?;
        ensure_reads_back(copy.disk(), name)?;
        std::fs::remove_file(copy.disk().path())?;
    }
    Ok(())
}

/// What a kill aimed at a commit left: the landing, the boot, and the session on the
/// image it left.
struct CutCommit {
    session: BootSession,
    boot: BootTranscript,
    landing: KillLanding,
}

/// Boots a copy of `base` named `name` and kills it at the first change of the image
/// after its boot report: inside the first commit of the boot.
async fn cut_a_commit(rig: &Rig, base: &BootSession, name: &str) -> Result<CutCommit> {
    let plan = KillPlan::AfterDiskChange {
        kind: EventKind::BootReport,
        nth: NonZeroU32::MIN,
        changes: NonZeroU32::MIN,
        delay: std::time::Duration::ZERO,
    };
    let disk = copy_of(base, name)?;
    let before = disk.read_bytes()?;
    let session = rig.session(disk);
    let boot = session.boot(&BootRequest::kill(plan)).await?;
    let after = session.disk().read_bytes()?;
    let landing = classify_landing(&before, &after, session.disk().geometry(), &boot)?;
    Ok(CutCommit {
        session,
        boot,
        landing,
    })
}

/// How many kills [`kills_inside_a_commit_keep_the_history`] sends.
const CUT_ATTEMPTS: usize = 12;

/// A kill inside a commit, in its block writes, before its commit point or after it,
/// loses no retained epoch: the root on the image reads back whole, and the next boot
/// resumes the newest epoch on it and commits above it.
///
/// The kills are sent at the first change of the image after the boot report; where
/// each landed is read from the image. At least one must land in the block writes.
pub async fn kills_inside_a_commit_keep_the_history(rig: &Rig, dir: &Path) -> Result<()> {
    const NEWEST: u64 = 3;
    let (base, first) = committed(rig, dir, "cut-base.img", NEWEST).await?;
    let mut landings = Vec::new();
    for attempt in 0..CUT_ATTEMPTS {
        let cut = cut_a_commit(rig, &base, &format!("cut-{attempt}.img")).await?;
        let what = format!("kill {attempt}, landed {:?}", cut.landing);
        let epochs = ensure_reads_back(cut.session.disk(), &what)?;
        let oldest_kept = epochs.first().copied().unwrap_or(Epoch(0));
        ensure!(
            epochs.contains(&Epoch(NEWEST)) && oldest_kept == Epoch(1),
            "{what}: the root on the image retains {epochs:?}"
        );
        let newest = *epochs.last().context("no epoch")?;
        let next = Epoch(newest.0 + 1);
        let boot = cut.session.boot(&BootRequest::halt_after(next)).await?;
        ensure!(
            matches!(report(&boot)?, SerialEvent::Resume { epoch, .. } if *epoch == newest),
            "{what}: expected RESUME {newest}: {}",
            boot.summary()
        );
        ensure_commits(&boot, next.0, next.0).with_context(|| what.clone())?;
        ensure_halted(&boot, next)?;
        ensure_no_violations(&[first.clone(), cut.boot, boot]).with_context(|| what.clone())?;
        landings.push(cut.landing);
        std::fs::remove_file(cut.session.disk().path())?;
    }
    ensure!(
        landings.contains(&KillLanding::InBlockWrites),
        "none of {CUT_ATTEMPTS} kills sent at the first change of the image landed in the \
         block writes of a commit: {landings:?}"
    );
    Ok(())
}

/// A commit fails, and the next boot names a retained epoch of the straight run: it
/// resumes, and its `COMMIT` is above every epoch on the device, the one a failed commit
/// left included. The epoch named is epoch 2, or the oldest the device still retains
/// when the failing boot committed so often that epoch 2 aged out.
pub async fn a_failed_commit_then_the_past(rig: &Rig, dir: &Path) -> Result<()> {
    const NEWEST: u64 = 3;
    let (base, first) = committed(rig, dir, "failed-past-base.img", NEWEST).await?;
    let straight = commits(&first);
    for (name, fault) in [
        ("failed-past-all.img", DiskFault::FlushFails),
        (
            "failed-past-final.img",
            DiskFault::FlushFailsOnce(NonZeroU32::new(3).context("3 is 0")?),
        ),
    ] {
        let session = rig.session(copy_of(&base, name)?);
        let request = BootRequest::kill(KillPlan::at_event(
            EventKind::Tick,
            TICKS_AFTER_ONE_FAILED_FLUSH,
        ))
        .with_disk_fault(fault);
        let failing = session.boot(&request).await?;
        ensure!(
            diagnostic_says(&failing, "commit failed"),
            "{name}: no commit failed: {}",
            failing.summary()
        );
        let entries = session.disk().root_entries()?.context("no root")?;
        let oldest = entries.first().map_or(Epoch(0), |entry| entry.epoch);
        let newest_on_device = entries.last().map_or(Epoch(0), |entry| entry.epoch);
        let past_epoch = oldest.0.max(2);
        ensure!(
            past_epoch <= NEWEST,
            "{name}: the failing boot committed so often that no epoch of the straight run is \
             retained: {}",
            failing.summary()
        );
        let next = Epoch(newest_on_device.0 + 1);
        let past = session
            .boot(&BootRequest::halt_after(next).with_resume_epoch(Epoch(past_epoch)))
            .await?;
        let (epoch, counter) = straight[usize::try_from(past_epoch - 1)?];
        ensure!(
            report(&past)? == &SerialEvent::Resume { epoch, counter },
            "{name}: expected RESUME {epoch} {counter}: {}",
            past.summary()
        );
        ensure!(
            listed(&past).last().map(|line| line.0) == Some(newest_on_device.0),
            "{name}: the last RETAIN line is not epoch {newest_on_device}, the newest on the \
             device: {}",
            past.summary()
        );
        ensure_commits(&past, next.0, next.0).with_context(|| name.to_owned())?;
        ensure_halted(&past, next)?;
        ensure!(
            entry_of(session.disk(), next)?.parent == epoch,
            "{name}: epoch {next} does not have epoch {epoch} as parent"
        );
        ensure_reads_back(session.disk(), name)?;
        ensure_no_violations_with_fault(&[first.clone(), failing, past], Some(1))
            .with_context(|| name.to_owned())?;
        std::fs::remove_file(session.disk().path())?;
    }
    Ok(())
}

/// After a boot into the past, the halt knob still means the first acknowledged commit
/// at or after its epoch: the first commit is one past the newest, so a knob at or
/// below it halts there.
pub async fn the_halt_knob_after_a_boot_into_the_past(rig: &Rig, dir: &Path) -> Result<()> {
    const NEWEST: u64 = 4;
    const PAST: u64 = 2;
    let (base, first) = committed(rig, dir, "halt-past-base.img", NEWEST).await?;
    let next = Epoch(NEWEST + 1);
    for knob in [PAST + 1, NEWEST, NEWEST + 1] {
        let session = rig.session(copy_of(&base, &format!("halt-past-{knob}.img"))?);
        let request = BootRequest::halt_after(Epoch(knob))
            .with_resume_epoch(Epoch(PAST))
            .with_kill(KillPlan::at_event(
                EventKind::Commit,
                COMMITS_BEFORE_A_MISSED_HALT,
            ));
        let boot = session.boot(&request).await?;
        let what = format!("into epoch {PAST}, halt after epoch {knob}");
        ensure!(
            boot.end != BootEnd::Killed,
            "{what}: the machine went on past its first commit, epoch {next}: {}",
            boot.summary()
        );
        ensure_commits(&boot, next.0, next.0).with_context(|| what.clone())?;
        ensure_halted(&boot, next).with_context(|| what.clone())?;
        ensure_no_violations(&[first.clone(), boot]).with_context(|| what.clone())?;
        std::fs::remove_file(session.disk().path())?;
    }
    Ok(())
}

/// A boot that names the newest epoch gives the same image as a boot that names none.
pub async fn naming_the_newest_changes_no_bytes(rig: &Rig, dir: &Path) -> Result<()> {
    const NEWEST: u64 = 3;
    let (base, _) = committed(rig, dir, "name-newest-base.img", NEWEST).await?;
    let unnamed = rig.session(copy_of(&base, "name-none.img")?);
    let named = rig.session(copy_of(&base, "name-newest.img")?);
    let next = Epoch(NEWEST + 1);
    let a = unnamed.boot(&BootRequest::halt_after(next)).await?;
    let b = named
        .boot(&BootRequest::halt_after(next).with_resume_epoch(Epoch(NEWEST)))
        .await?;
    for boot in [&a, &b] {
        ensure_halted(boot, next)?;
        ensure_no_failed_commits(boot)?;
    }
    ensure!(
        commits(&a) == commits(&b) && listed(&a) == listed(&b),
        "naming the newest epoch changed what was printed: {} || {}",
        a.summary(),
        b.summary()
    );
    ensure_same_bytes(
        unnamed.disk(),
        named.disk(),
        "a boot that names the newest epoch and one that names none",
    )
}

/// A commit killed before its commit point leaves the live image, and the live image of
/// every later epoch, as a run without it has them.
pub async fn an_abandoned_commit_changes_no_live_bytes(rig: &Rig, dir: &Path) -> Result<()> {
    const NEWEST: u64 = 3;
    const LATER: u64 = 2;
    let (base, _) = committed(rig, dir, "abandoned-base.img", NEWEST).await?;
    let straight = rig.session(copy_of(&base, "abandoned-straight.img")?);
    for attempt in 0..CUT_ATTEMPTS {
        let cut = cut_a_commit(rig, &base, &format!("abandoned-{attempt}.img")).await?;
        if !matches!(
            cut.landing,
            KillLanding::InBlockWrites | KillLanding::BeforeCommitPoint
        ) {
            std::fs::remove_file(cut.session.disk().path())?;
            continue;
        }
        let what = format!("kill {attempt}, landed {:?}", cut.landing);
        // Block writes leave the slots, and so the live image, as they were. A torn slot
        // is outside the live image only once a later commit has written it again.
        if cut.landing == KillLanding::InBlockWrites {
            ensure!(
                cut.session.disk().live_digest()? == base.disk().live_digest()?,
                "{what}: the live image changed"
            );
        }
        for epoch in NEWEST + 1..=NEWEST + LATER {
            let request = BootRequest::halt_after(Epoch(epoch));
            let a = cut.session.boot(&request).await?;
            ensure_halted(&a, Epoch(epoch)).with_context(|| what.clone())?;
            let b = straight.boot(&request).await?;
            ensure_halted(&b, Epoch(epoch))?;
            ensure!(
                cut.session.disk().live_digest()? == straight.disk().live_digest()?,
                "{what}: the live image at epoch {epoch} differs from the run without the \
                 abandoned commit"
            );
        }
        return Ok(());
    }
    bail!("in {CUT_ATTEMPTS} attempts no kill landed before the commit point of a commit")
}

/// The boots of [`determinism_with_history`]: to epoch 4, into epoch 2 and on to 6.
async fn a_run_with_history(rig: &Rig, dir: &Path, name: &str) -> Result<BootSession> {
    let (session, _) = committed(rig, dir, name, DETERMINISM_EPOCH).await?;
    let last = Epoch(DETERMINISM_EPOCH + 2);
    let boot = session
        .boot(&BootRequest::halt_after(last).with_resume_epoch(Epoch(2)))
        .await?;
    ensure_halted(&boot, last)?;
    ensure_no_failed_commits(&boot)?;
    Ok(session)
}

/// Two runs from a blank image with the same boot into the past give byte-identical
/// devices, and so byte-identical live images. Returns the image of the first run.
pub async fn determinism_with_history(rig: &Rig, dir: &Path) -> Result<DiskImage> {
    let a = a_run_with_history(rig, dir, "history-a.img").await?;
    let b = a_run_with_history(rig, dir, "history-b.img").await?;
    ensure_same_bytes(a.disk(), b.disk(), "two runs with a boot into the past")?;
    ensure!(
        a.disk().live_digest()? == b.disk().live_digest()?,
        "the live images differ although the devices are identical"
    );
    Ok(a.disk().clone())
}

/// The text of the golden file of the live image after [`determinism_with_history`].
pub fn golden_history_text(digest: &str) -> String {
    format!(
        "# BLAKE3 digest of the live image (both slots, then every arena block a valid root\n\
         # refers to, in ascending order) after a run from a blank image to epoch {DETERMINISM_EPOCH},\n\
         # a boot into epoch 2 and a run to epoch {}, for the default N and K and the image\n\
         # geometry. Written by\n\
         #   {BLESS_ENV}=1 cargo test -p tardis-harness --test qemu determinism::golden_history\n\
         live {digest}\n",
        DETERMINISM_EPOCH + 2
    )
}

/// Compares the live digest with the golden file of [`golden_history_text`], or writes
/// the file when `bless` is set.
pub fn check_golden_history(file: &Path, digest: &str, bless: bool) -> Result<()> {
    let expected = golden_history_text(digest);
    let command = format!(
        "{BLESS_ENV}=1 cargo test -p tardis-harness --test qemu determinism::golden_history"
    );
    if bless {
        return std::fs::write(file, expected)
            .with_context(|| format!("writing {}", file.display()));
    }
    let found = std::fs::read_to_string(file).with_context(|| {
        format!(
            "reading the golden file {}; generate it with `{command}` and commit it",
            file.display()
        )
    })?;
    let data = |text: &str| -> Vec<String> {
        text.lines()
            .filter(|l| !l.starts_with('#'))
            .map(str::to_owned)
            .collect()
    };
    ensure!(
        data(&found) == data(&expected),
        "the live image does not match the golden digest in {}: expected {:?}, found {:?}. \
         After an intended change, write the file again with `{command}`.",
        file.display(),
        data(&found),
        data(&expected)
    );
    Ok(())
}

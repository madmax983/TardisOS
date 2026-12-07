//! The harness tested without QEMU: every scenario of `tests/scenarios` and the boot
//! session itself, run against the model machine (`tardis-model-machine`).
//!
//! These tests show three things. A machine that keeps the serial contract passes every
//! QEMU scenario. A machine that breaks it is caught. And the session driver copes with
//! kills, clean stops, timeouts and machines that fail to start.
//!
//! Test code may use `unwrap()`; the helper functions here are test code too, but Clippy
//! only recognises `#[test]` functions, hence the crate-level `allow`.
#![allow(clippy::unwrap_used)]
#[path = "../scenarios/mod.rs"]
mod scenarios;

use std::num::NonZeroU32;
use std::path::Path;
use std::time::Duration;

use scenarios::Rig;
use tardis_harness::model::{
    MODEL_FAULT_ENV, MODEL_INTERVAL_ENV, MODEL_TICK_MICROS_ENV, MODEL_WRITE_MICROS_ENV,
};
use tardis_harness::{
    check_all, BootEnd, BootRequest, CheckOptions, DiskImage, EventKind, KillLanding, KillPlan,
    KillSchedule, ScheduleLog, ScheduleShape, Screendump, Seed, SerialEvent, Violation,
    DEFAULT_GEOMETRY,
};
use tardis_slot::Epoch;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

/// A rig that runs the model machine. `settings` are environment variables for it.
fn rig(dir: &Path, settings: &[(&'static str, &str)]) -> Rig {
    let iso = dir.join("model.iso");
    std::fs::write(&iso, b"the model machine boots no ISO").unwrap();
    Rig {
        program: env!("CARGO_BIN_EXE_tardis-model-machine").into(),
        iso,
        env: settings
            .iter()
            .map(|(key, value)| (*key, (*value).to_owned()))
            .collect(),
        shape: ScheduleShape {
            boots: 1..=4,
            max_spawn_delay: Duration::from_millis(60),
            max_ticks: NonZeroU32::new(40).unwrap(),
            max_commits: NonZeroU32::new(3).unwrap(),
            max_event_delay: Duration::from_millis(8),
            max_disk_changes: NonZeroU32::new(3).unwrap(),
        },
    }
}

// ---------------------------------------------------------------------------------------
// The QEMU scenarios, against a machine that keeps the contract
// ---------------------------------------------------------------------------------------

#[tokio::test]
async fn clean_reboot() {
    let dir = tempfile::tempdir().unwrap();
    scenarios::clean_reboot(&rig(dir.path(), &[]), dir.path())
        .await
        .unwrap();
}

#[tokio::test]
async fn kill_before_first_commit() {
    let dir = tempfile::tempdir().unwrap();
    // A long interval, so that the kill sent at the boot report lands before the commit.
    let rig = rig(dir.path(), &[(MODEL_INTERVAL_ENV, "400")]);
    scenarios::kill_before_first_commit(&rig, dir.path())
        .await
        .unwrap();
}

/// Slow sector writes, so that a commit of the model lasts long enough for a kill to
/// land inside it.
const SLOW_WRITES: (&str, &str) = (MODEL_WRITE_MICROS_ENV, "2000");

#[tokio::test]
async fn kill_inside_first_commit() {
    let dir = tempfile::tempdir().unwrap();
    let rig = rig(dir.path(), &[SLOW_WRITES]);
    scenarios::kill_inside_first_commit(&rig, dir.path())
        .await
        .unwrap();
}

#[test]
fn kill_anywhere_and_epochs_never_regress() {
    let dir = tempfile::tempdir().unwrap();
    let rig = rig(dir.path(), &[SLOW_WRITES]);
    let results = scenarios::kill_campaign_with(&rig, dir.path(), 25, Seed(1), None).unwrap();
    assert_eq!(results.len(), 25);
    scenarios::ensure_schedules_hold(&results, |result| &result.kill_anywhere).unwrap();
    scenarios::ensure_schedules_hold(&results, |result| &result.epochs).unwrap();
    // One landing per kill, and with writes this slow some kills meet a commit.
    assert!(results.iter().all(|r| !r.landings.is_empty()));
    let (before, after) = scenarios::kills_inside_commits(&results);
    assert!(before + after > 0, "no kill landed inside a commit");
    scenarios::ensure_kills_met_commits(&results).unwrap();
}

#[test]
fn a_long_run_whose_kills_all_missed_the_commits_is_not_a_pass() {
    let result = |landing| scenarios::ScheduleResult {
        schedule: String::new(),
        kill_anywhere: Vec::new(),
        epochs: Vec::new(),
        landings: vec![landing],
    };
    let short = vec![result(KillLanding::BetweenCommits); 49];
    scenarios::ensure_kills_met_commits(&short).unwrap();
    let mut long = vec![result(KillLanding::BetweenCommits); 50];
    let error = scenarios::ensure_kills_met_commits(&long).unwrap_err();
    assert!(
        error.to_string().contains("landed inside a commit"),
        "{error}"
    );
    long.push(result(KillLanding::Unacknowledged));
    long.push(result(KillLanding::BeforeCommitPoint));
    scenarios::ensure_kills_met_commits(&long).unwrap();
    assert_eq!(scenarios::kills_inside_commits(&long), (1, 1));
}

#[test]
fn torn_target_slot() {
    let dir = tempfile::tempdir().unwrap();
    scenarios::torn_target_slot(&rig(dir.path(), &[]), dir.path()).unwrap();
}

#[tokio::test]
async fn damaged_latest_slot() {
    let dir = tempfile::tempdir().unwrap();
    scenarios::damaged_latest_slot(&rig(dir.path(), &[]), dir.path())
        .await
        .unwrap();
}

#[tokio::test]
async fn both_slots_damaged() {
    let dir = tempfile::tempdir().unwrap();
    scenarios::both_slots_damaged(&rig(dir.path(), &[]), dir.path())
        .await
        .unwrap();
}

#[tokio::test]
async fn a_failed_commit_is_not_acknowledged() {
    let dir = tempfile::tempdir().unwrap();
    scenarios::a_failed_commit_is_not_acknowledged(&rig(dir.path(), &[]), dir.path())
        .await
        .unwrap();
}

#[tokio::test]
async fn commits_resume_after_one_failed_flush() {
    let dir = tempfile::tempdir().unwrap();
    scenarios::commits_resume_after_one_failed_flush(&rig(dir.path(), &[]), dir.path())
        .await
        .unwrap();
}

#[tokio::test]
async fn the_halt_knob_survives_a_skipped_epoch() {
    let dir = tempfile::tempdir().unwrap();
    scenarios::the_halt_knob_survives_a_skipped_epoch(&rig(dir.path(), &[]), dir.path())
        .await
        .unwrap();
}

#[tokio::test]
async fn only_commits_write_the_image() {
    let dir = tempfile::tempdir().unwrap();
    // A long interval, so that the kill sent at the boot report lands before the commit.
    let rig = rig(dir.path(), &[(MODEL_INTERVAL_ENV, "400")]);
    scenarios::only_commits_write_the_image(&rig, dir.path())
        .await
        .unwrap();
}

#[tokio::test]
async fn determinism() {
    let dir = tempfile::tempdir().unwrap();
    let rig = rig(dir.path(), &[]);
    let image = scenarios::two_runs_are_identical(&rig, dir.path())
        .await
        .unwrap();
    scenarios::a_reboot_changes_no_bytes(&rig, dir.path())
        .await
        .unwrap();
    scenarios::a_recommit_reproduces_the_bytes(&rig, dir.path())
        .await
        .unwrap();

    // The golden file: absent, blessed, matching, and mismatching.
    let golden = dir.path().join("golden.txt");
    let digests = image.digests().unwrap();
    let epoch = scenarios::DETERMINISM_EPOCH;
    let absent = scenarios::check_golden(&golden, epoch, &digests, false).unwrap_err();
    assert!(absent.to_string().contains("does not exist"), "{absent}");
    assert!(
        absent.to_string().contains(scenarios::BLESS_ENV),
        "{absent}"
    );
    scenarios::check_golden(&golden, epoch, &digests, true).unwrap();
    scenarios::check_golden(&golden, epoch, &digests, false).unwrap();
    let mismatch = scenarios::check_golden(&golden, epoch + 1, &digests, false).unwrap_err();
    assert!(mismatch.to_string().contains("do not match"), "{mismatch}");
    assert!(scenarios::check_golden(dir.path(), epoch, &digests, false).is_err());
    assert!(scenarios::check_golden(dir.path(), epoch, &digests, true).is_err());
}

/// A model with a different interval is a different machine: its slots differ, which
/// the golden file would catch.
#[tokio::test]
async fn a_different_interval_gives_different_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let a = scenarios::two_runs_are_identical(&rig(dir.path(), &[]), dir.path())
        .await
        .unwrap();
    let digests = a.digests().unwrap();
    let other = rig(dir.path(), &[(MODEL_INTERVAL_ENV, "21")]);
    let b = scenarios::two_runs_are_identical(&other, dir.path())
        .await
        .unwrap();
    assert_ne!(digests, b.digests().unwrap());
}

// ---------------------------------------------------------------------------------------
// The kill campaign: log, resume, environment
// ---------------------------------------------------------------------------------------

#[test]
fn a_campaign_is_logged_and_resumed() {
    let dir = tempfile::tempdir().unwrap();
    let rig = rig(dir.path(), &[]);
    let path = dir.path().join("kills.log");

    let mut log = ScheduleLog::open(&path).unwrap();
    let first =
        scenarios::kill_campaign_with(&rig, dir.path(), 4, Seed(3), Some(&mut log)).unwrap();
    assert_eq!((first.len(), log.passed_count()), (4, 4));
    let text = std::fs::read_to_string(&path).unwrap();
    assert_eq!(
        text.lines()
            .filter(|line| line.starts_with("ok seed="))
            .count(),
        4
    );

    // The same seed again, for more schedules: the four that passed are not run again.
    let mut log = ScheduleLog::open(&path).unwrap();
    let second =
        scenarios::kill_campaign_with(&rig, dir.path(), 6, Seed(3), Some(&mut log)).unwrap();
    assert_eq!((second.len(), log.passed_count()), (2, 6));
    assert!(first
        .iter()
        .all(|done| second.iter().all(|new| new.schedule != done.schedule)));

    // Another seed is another shard: other schedules.
    let third =
        scenarios::kill_campaign_with(&rig, dir.path(), 2, Seed(4), Some(&mut log)).unwrap();
    assert_eq!((third.len(), log.passed_count()), (2, 8));

    // No image of a finished schedule is left behind.
    let images = std::fs::read_dir(dir.path())
        .unwrap()
        .filter(|entry| {
            entry
                .as_ref()
                .unwrap()
                .path()
                .extension()
                .is_some_and(|e| e == "img")
        })
        .count();
    assert_eq!(images, 0);
}

#[test]
fn a_campaign_that_cannot_boot_is_an_error_and_not_a_pass() {
    let dir = tempfile::tempdir().unwrap();
    let mut rig = rig(dir.path(), &[]);
    rig.iso = dir.path().join("absent.iso");
    let error = scenarios::kill_campaign_with(&rig, dir.path(), 2, Seed(0), None).unwrap_err();
    assert!(
        format!("{error:#}").contains("kernel ISO not found"),
        "{error:#}"
    );
}

#[test]
fn settings_are_read_from_the_environment() {
    assert_eq!(
        scenarios::env_number("TARDIS_TEST_UNSET_VARIABLE", 9).unwrap(),
        9
    );
    // PATH is set and is not a number.
    assert!(scenarios::env_number("PATH", 9).is_err());
}

// ---------------------------------------------------------------------------------------
// Machines that break the contract are caught
// ---------------------------------------------------------------------------------------

#[tokio::test]
async fn a_machine_that_forgets_its_checkpoint_is_caught() {
    let dir = tempfile::tempdir().unwrap();
    let faulty = rig(dir.path(), &[(MODEL_FAULT_ENV, "forget-checkpoint")]);
    let error = scenarios::clean_reboot(&faulty, dir.path())
        .await
        .unwrap_err();
    assert!(
        error.to_string().contains("expected RESUME 3 60"),
        "{error}"
    );

    let session = faulty.blank(dir.path(), "forget.img").unwrap();
    let first = session
        .boot(&BootRequest::halt_after(Epoch(1)))
        .await
        .unwrap();
    let second = session
        .boot(&BootRequest::kill(KillPlan::at_first(EventKind::Tick)))
        .await
        .unwrap();
    let violations = check_all(&[first, second], CheckOptions::default());
    assert!(
        matches!(
            violations[..],
            [Violation::ResetAfterCommit { boot: 1, .. }]
        ),
        "{violations:?}"
    );
}

#[test]
fn a_forgetful_machine_fails_the_kill_schedules() {
    let dir = tempfile::tempdir().unwrap();
    let faulty = rig(dir.path(), &[(MODEL_FAULT_ENV, "forget-checkpoint")]);
    let path = dir.path().join("kills.log");
    let mut log = ScheduleLog::open(&path).unwrap();
    let results =
        scenarios::kill_campaign_with(&faulty, dir.path(), 12, Seed(1), Some(&mut log)).unwrap();
    let error = scenarios::ensure_schedules_hold(&results, |r| &r.kill_anywhere).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("NO VALID CHECKPOINT although COMMIT"),
        "{error}"
    );
    // It reports epoch 0 at every boot, so its epochs never go backward: the reset
    // check is the one that catches it.
    scenarios::ensure_schedules_hold(&results, |r| &r.epochs).unwrap();
    assert!(std::fs::read_to_string(&path)
        .unwrap()
        .contains("FAIL seed="));
    assert!(log.passed_count() < 12);
}

#[tokio::test]
async fn a_machine_that_acknowledges_too_early_is_caught() {
    let dir = tempfile::tempdir().unwrap();
    let honest = rig(dir.path(), &[]);
    let session = honest.blank(dir.path(), "early-ack.img").unwrap();
    let first = session
        .boot(&BootRequest::halt_after(Epoch(1)))
        .await
        .unwrap();

    // The faulty machine prints COMMIT 2 and is killed before the commit is made.
    let faulty = rig(dir.path(), &[(MODEL_FAULT_ENV, "early-ack")]);
    let second = faulty
        .session(session.disk().clone())
        .boot(&BootRequest::kill(KillPlan::at_first(EventKind::Commit)))
        .await
        .unwrap();
    let third = session
        .boot(&BootRequest::kill(KillPlan::at_first(
            EventKind::BootReport,
        )))
        .await
        .unwrap();
    let violations = check_all(&[first, second, third], CheckOptions::default());
    assert!(
        matches!(
            violations[..],
            [Violation::ResumeBehindCommit {
                boot: 2,
                epoch: Epoch(1),
                committed_epoch: Epoch(2),
                ..
            }]
        ),
        "{violations:?}"
    );
}

/// The defect found in review: after a commit whose final flush failed, the machine asks
/// for the same epoch again, the slot protocol refuses it, and nothing is ever committed
/// again in that boot.
#[tokio::test]
async fn a_machine_that_retries_the_unacknowledged_epoch_is_caught() {
    let dir = tempfile::tempdir().unwrap();
    let faulty = rig(dir.path(), &[(MODEL_FAULT_ENV, "retry-same-epoch")]);
    let error = scenarios::commits_resume_after_one_failed_flush(&faulty, dir.path())
        .await
        .unwrap_err();
    let message = format!("{error:#}");
    assert!(
        message.contains("flush 2 of the boot failed")
            && message.contains("more than one commit was reported as failed"),
        "{message}"
    );
}

/// The defect: the halt knob is compared for equality, so a machine whose commits
/// skipped the knob's epoch never halts.
#[tokio::test]
async fn a_machine_that_halts_only_at_the_exact_epoch_is_caught() {
    let dir = tempfile::tempdir().unwrap();
    let faulty = rig(dir.path(), &[(MODEL_FAULT_ENV, "halt-at-exact-epoch")]);
    let error = scenarios::the_halt_knob_survives_a_skipped_epoch(&faulty, dir.path())
        .await
        .unwrap_err();
    let message = format!("{error:#}");
    assert!(
        message.contains("flush 2 of the boot failed") && message.contains("went on past it"),
        "{message}"
    );
}

/// The writer the crash model does not know: a machine whose boot path writes sector 0
/// back with the bytes it read. No byte of the image changes; the write log shows it.
#[tokio::test]
async fn a_machine_that_writes_sector_zero_at_boot_is_caught() {
    let dir = tempfile::tempdir().unwrap();
    let faulty = rig(
        dir.path(),
        &[
            (MODEL_INTERVAL_ENV, "400"),
            (MODEL_FAULT_ENV, "boot-writes-sector-0"),
        ],
    );
    let error = scenarios::only_commits_write_the_image(&faulty, dir.path())
        .await
        .unwrap_err();
    let message = format!("{error:#}");
    assert!(
        message.contains("yet the checkpoint device was written")
            && message.contains("Write { lba: Lba(0), sectors: 1 }"),
        "{message}"
    );
}

/// A machine that prints `COMMIT` for a commit whose final flush failed.
#[tokio::test]
async fn a_machine_that_acknowledges_a_failed_commit_is_caught() {
    let dir = tempfile::tempdir().unwrap();
    let faulty = rig(dir.path(), &[(MODEL_FAULT_ENV, "ack-failed-commit")]);
    let error = scenarios::commits_resume_after_one_failed_flush(&faulty, dir.path())
        .await
        .unwrap_err();
    assert!(
        format!("{error:#}").contains("was not reported as failed before any COMMIT"),
        "{error:#}"
    );
    let error = scenarios::a_failed_commit_is_not_acknowledged(&faulty, dir.path())
        .await
        .unwrap_err();
    assert!(
        error.to_string().contains("a COMMIT was acknowledged"),
        "{error}"
    );
}

/// A machine that dies at boot once a checkpoint exists prints no boot report, so no
/// property about reports can judge it: the exit itself fails the schedule.
#[test]
fn a_machine_that_dies_at_boot_fails_the_kill_schedules() {
    let dir = tempfile::tempdir().unwrap();
    let faulty = rig(dir.path(), &[(MODEL_FAULT_ENV, "die-on-resume")]);
    let results = scenarios::kill_campaign_with(&faulty, dir.path(), 12, Seed(1), None).unwrap();
    let error = scenarios::ensure_schedules_hold(&results, |r| &r.kill_anywhere).unwrap_err();
    let message = error.to_string();
    assert!(
        message.contains("left by itself (exit code Some(2)) without a HALT")
            && message.contains("the kernel panicked"),
        "{message}"
    );
}

/// A machine that reports failed commits on a healthy device and whose epochs then jump.
/// It loses nothing it acknowledged, so the resume bounds hold; the schedules fail on
/// the failure line itself and on the size of the jump.
#[test]
fn a_machine_that_fails_spuriously_and_jumps_fails_the_kill_schedules() {
    let dir = tempfile::tempdir().unwrap();
    let faulty = rig(dir.path(), &[(MODEL_FAULT_ENV, "spurious-commit-failure")]);
    let results = scenarios::kill_campaign_with(&faulty, dir.path(), 12, Seed(1), None).unwrap();
    let error = scenarios::ensure_schedules_hold(&results, |r| &r.kill_anywhere).unwrap_err();
    let message = error.to_string();
    assert!(
        message.contains("a commit failed on a device without a fault")
            && message.contains("COMMIT 4, expected epoch 2"),
        "{message}"
    );
    scenarios::ensure_schedules_hold(&results, |r| &r.epochs).unwrap();

    // A scenario without a device fault refuses the failure line as well. Under a
    // device fault such a line is expected, and only the jump is a violation.
    let error = scenarios::block_on(scenarios::two_runs_are_identical(&faulty, dir.path()))
        .unwrap()
        .unwrap_err();
    assert!(
        format!("{error:#}").contains("a commit failed on a device without a fault"),
        "{error:#}"
    );
}

/// A machine that says neither blank nor damaged after `NO VALID CHECKPOINT`.
#[tokio::test]
async fn a_machine_that_does_not_explain_a_fresh_start_is_caught() {
    let dir = tempfile::tempdir().unwrap();
    let faulty = rig(dir.path(), &[(MODEL_FAULT_ENV, "unexplained-fresh-start")]);
    let session = faulty.blank(dir.path(), "unexplained.img").unwrap();
    let boot = session
        .boot(&BootRequest::kill(KillPlan::at_first(EventKind::Tick)))
        .await
        .unwrap();
    assert_eq!(
        check_all(&[boot], CheckOptions::default()),
        vec![Violation::UnexplainedFreshStart { boot: 0 }]
    );
    let error = scenarios::both_slots_damaged(&faulty, dir.path())
        .await
        .unwrap_err();
    assert!(
        error.to_string().contains("must be reported as damage"),
        "{error}"
    );
}

// ---------------------------------------------------------------------------------------
// The boot session
// ---------------------------------------------------------------------------------------

#[tokio::test]
async fn a_kill_waits_for_the_image_to_change() {
    let dir = tempfile::tempdir().unwrap();
    let rig = rig(dir.path(), &[SLOW_WRITES]);
    let session = rig.blank(dir.path(), "disk.img").unwrap();
    let before = session.disk().read_bytes().unwrap();
    // The watch starts at the first COMMIT, so the change seen is the second commit's.
    let plan = KillPlan::AfterDiskChange {
        kind: EventKind::Commit,
        nth: NonZeroU32::MIN,
        changes: NonZeroU32::new(2).unwrap(),
        delay: Duration::ZERO,
    };
    let boot = session.boot(&BootRequest::kill(plan)).await.unwrap();
    assert_eq!(boot.end, BootEnd::Killed);
    assert!(boot.commits().count() >= 1, "{}", boot.summary());
    let after = session.disk().read_bytes().unwrap();
    let landing =
        tardis_harness::classify_landing(&before, &after, DEFAULT_GEOMETRY, &boot).unwrap();
    // The second commit was in flight, or done and not yet acknowledged, or (when the
    // kill took long to arrive) acknowledged.
    let commits = boot.commits().count();
    assert!(
        landing != KillLanding::BetweenCommits || commits >= 2,
        "{landing:?}: {}",
        boot.summary()
    );
}

#[tokio::test]
async fn a_boot_without_the_iso_says_how_to_build_it() {
    let dir = tempfile::tempdir().unwrap();
    let mut rig = rig(dir.path(), &[]);
    rig.iso = dir.path().join("absent.iso");
    let session = rig.blank(dir.path(), "disk.img").unwrap();
    assert_eq!(session.iso_path(), rig.iso);
    let error = session
        .boot(&BootRequest::halt_after(Epoch(1)))
        .await
        .unwrap_err();
    let message = error.to_string();
    assert!(message.contains("kernel ISO not found at"), "{message}");
    assert!(message.contains("scripts/build-kernel.sh"), "{message}");
}

#[tokio::test]
async fn a_boot_that_never_ends_times_out_with_its_transcript() {
    let dir = tempfile::tempdir().unwrap();
    let rig = rig(dir.path(), &[]);
    let session = rig
        .blank(dir.path(), "disk.img")
        .unwrap()
        .timeout(Duration::from_millis(400));
    let error = session
        .boot(&BootRequest::kill(KillPlan::Never))
        .await
        .unwrap_err();
    let message = error.to_string();
    assert!(message.contains("still running after"), "{message}");
    assert!(message.contains("[NO VALID CHECKPOINT]"), "{message}");
    assert!(message.contains("TARDIS_BOOT_TIMEOUT_SECS"), "{message}");
    // The machine is gone: the image can be booted again at once.
    let again = session
        .boot(&BootRequest::kill(KillPlan::at_first(EventKind::Tick)))
        .await
        .unwrap();
    assert_eq!(again.end, BootEnd::Killed);
}

#[tokio::test]
async fn a_kill_timed_from_the_start_ends_the_boot() {
    let dir = tempfile::tempdir().unwrap();
    // A slow model: 20 ms a tick, so the kill after 150 ms lands in the first interval.
    let rig = rig(dir.path(), &[(MODEL_TICK_MICROS_ENV, "20000")]);
    let session = rig.blank(dir.path(), "disk.img").unwrap();
    let boot = session
        .boot(&BootRequest::kill(KillPlan::AfterSpawn(
            Duration::from_millis(150),
        )))
        .await
        .unwrap();
    assert_eq!(boot.end, BootEnd::Killed);
    assert_eq!(boot.boot_report(), Some(&SerialEvent::NoValidCheckpoint));
    assert_eq!(boot.commits().count(), 0);
    assert!(boot.ticks().count() < 20, "{}", boot.summary());
}

#[tokio::test]
async fn a_kill_waits_for_the_nth_event_and_its_delay() {
    let dir = tempfile::tempdir().unwrap();
    let rig = rig(dir.path(), &[]);
    let session = rig.blank(dir.path(), "disk.img").unwrap();
    let plan = KillPlan::AfterEvent {
        kind: EventKind::Commit,
        nth: NonZeroU32::new(2).unwrap(),
        delay: Duration::from_millis(3),
    };
    let boot = session.boot(&BootRequest::kill(plan)).await.unwrap();
    assert_eq!(boot.end, BootEnd::Killed);
    assert!(boot.commits().count() >= 2, "{}", boot.summary());
    let epoch = session.disk().recover().unwrap().unwrap().1.epoch;
    assert!(epoch >= Epoch(2), "epoch {epoch}");
}

#[tokio::test]
async fn a_schedule_ends_with_a_boot_that_shows_what_was_left() {
    let dir = tempfile::tempdir().unwrap();
    let rig = rig(dir.path(), &[]);
    let session = rig.blank(dir.path(), "disk.img").unwrap();
    let schedule = KillSchedule {
        seed: Seed(0),
        boots: vec![
            KillPlan::at_first(EventKind::Commit),
            KillPlan::AfterSpawn(Duration::ZERO),
            KillPlan::at_first(EventKind::Tick),
        ],
    };
    let boots = session.run_schedule(&schedule).await.unwrap();
    assert_eq!(boots.len(), 4);
    assert!(boots.iter().all(|boot| boot.end == BootEnd::Killed));
    assert!(matches!(
        boots[3].boot_report(),
        Some(SerialEvent::Resume { epoch, .. }) if *epoch >= Epoch(1)
    ));
    assert_eq!(check_all(&boots, CheckOptions::default()), vec![]);
}

#[tokio::test]
async fn a_machine_that_fails_to_start_is_reported_with_its_error() {
    let dir = tempfile::tempdir().unwrap();
    let rig = rig(dir.path(), &[(MODEL_INTERVAL_ENV, "0")]);
    let session = rig.blank(dir.path(), "disk.img").unwrap();
    let boot = session
        .boot(&BootRequest::halt_after(Epoch(1)))
        .await
        .unwrap();
    assert_eq!(boot.end, BootEnd::Exited(Some(2)));
    assert!(boot.events.is_empty());
    assert!(
        boot.stderr.contains("TARDIS_MODEL_N must not be 0"),
        "{}",
        boot.stderr
    );
    assert!(
        boot.summary().contains("stderr: tardis-model-machine:"),
        "{}",
        boot.summary()
    );

    let missing = rig
        .session(session.disk().clone())
        .program(dir.path().join("no-qemu"));
    let error = missing
        .boot(&BootRequest::halt_after(Epoch(1)))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("no-qemu"), "{error}");
}

#[tokio::test]
async fn a_screendump_is_taken_when_its_event_arrives() {
    let dir = tempfile::tempdir().unwrap();
    let rig = rig(dir.path(), &[]);
    let session = rig.blank(dir.path(), "disk.img").unwrap();
    let shot = Screendump {
        kind: EventKind::Commit,
        nth: NonZeroU32::MIN,
        file: dir.path().join("screen.ppm"),
        socket: dir.path().join("qmp.sock"),
    };

    // The model machine has no display. A QMP server of the test stands in for QEMU's
    // and records what the session asks of it.
    let listener = tokio::net::UnixListener::bind(&shot.socket).unwrap();
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut stream = BufReader::new(stream);
        stream
            .get_mut()
            .write_all(b"{\"QMP\": {}}\n")
            .await
            .unwrap();
        let mut requests = Vec::new();
        for _ in 0..2 {
            let mut line = String::new();
            stream.read_line(&mut line).await.unwrap();
            requests.push(line);
            stream
                .get_mut()
                .write_all(b"{\"return\": {}}\n")
                .await
                .unwrap();
        }
        requests
    });

    let request = BootRequest::halt_after(Epoch(2)).with_screendump(shot.clone());
    let boot = session.boot(&request).await.unwrap();
    assert_eq!(boot.end, BootEnd::Exited(Some(33)));
    let requests = server.await.unwrap();
    assert!(requests[0].contains("qmp_capabilities"), "{requests:?}");
    assert!(requests[1].contains("screendump"), "{requests:?}");
    assert!(
        requests[1].contains(shot.file.to_str().unwrap()),
        "{requests:?}"
    );
}

// ---------------------------------------------------------------------------------------
// scripts/make-disk.sh
// ---------------------------------------------------------------------------------------

fn make_disk(args: &[&Path]) -> std::process::Output {
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/make-disk.sh");
    std::process::Command::new(script)
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn make_disk_creates_a_blank_image_of_the_shared_geometry() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("made.img");
    // An old image of another size is replaced, not extended.
    std::fs::write(&path, vec![0xff; 4096]).unwrap();
    let output = make_disk(&[&path]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let image = DiskImage::open(&path).unwrap();
    assert_eq!(image.geometry(), DEFAULT_GEOMETRY);
    assert!(image.read_bytes().unwrap().iter().all(|byte| *byte == 0));
    assert!(image.inspect().unwrap().looks_blank());
    let made_by_harness =
        DiskImage::create_blank(dir.path().join("own.img"), DEFAULT_GEOMETRY).unwrap();
    assert_eq!(
        image.read_bytes().unwrap(),
        made_by_harness.read_bytes().unwrap()
    );
}

#[test]
fn make_disk_refuses_a_wrong_command_line() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = (dir.path().join("a.img"), dir.path().join("b.img"));
    for args in [&[][..], &[a.as_path(), b.as_path()][..]] {
        let output = make_disk(args);
        assert_eq!(output.status.code(), Some(2));
        assert!(String::from_utf8_lossy(&output.stderr).contains("usage:"));
    }
    assert!(!dir.path().join("a.img").exists());
}

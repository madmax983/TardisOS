//! The QEMU rows of the RED tables in `docs/milestone-0.md` and `docs/milestone-1.md`,
//! against the kernel.
//!
//! Every test boots the ISO that `scripts/build-kernel.sh` builds (or the one named by
//! `TARDIS_ISO`) under QEMU, and fails with the instruction to build it when the ISO
//! does not exist. The scenarios are in `tests/scenarios`; `tests/model` runs the same
//! scenarios against a model machine.
//!
//! ```sh
//! scripts/build-kernel.sh
//! cargo test -p tardis-harness --test qemu
//! ```
//!
//! Settings, all optional:
//!
//! | Variable | Meaning | Default |
//! |---|---|---|
//! | `TARDIS_ISO` | The ISO to boot | `$CARGO_TARGET_DIR/tardis/tardis.iso` |
//! | `TARDIS_QEMU` | The QEMU binary | `qemu-system-x86_64` |
//! | `TARDIS_BOOT_TIMEOUT_SECS` | When to give up on one boot | 300 |
//! | `TARDIS_KILL_SCHEDULES` | Kill schedules to run | 6 |
//! | `TARDIS_KILL_SEED` | Seed of the generator of schedule seeds | 0 |
//! | `TARDIS_KILL_LOG` | File that receives each schedule's seed and outcome | none |
//! | `TARDIS_FAULT_CASES` | Random sector ranges in the torn-slot test | 3 |
//! | `TARDIS_BLESS_GOLDEN` | Write the golden digest files | unset |
//! | `TARDIS_K` | The retention the ISO was built with | 8 |
//!
//! The 1,000-schedule run of the definition of done, in ten parts that can run one
//! after another or on different machines, and that can be interrupted and run again:
//!
//! ```sh
//! for part in 0 1 2 3 4 5 6 7 8 9; do
//!   TARDIS_KILL_SEED=$part TARDIS_KILL_SCHEDULES=100 TARDIS_KILL_LOG=$PWD/kill-schedules.log \
//!     cargo test -p tardis-harness --test qemu kill -- --nocapture || break
//! done
//! grep -c '^ok seed=' kill-schedules.log     # 1000 when every schedule passed
//! grep '^FAIL' kill-schedules.log            # the seeds to reproduce, if any
//! ```
//!
//! A part that is run again skips the schedules its log already records as passed.
//!
//! Test code may use `unwrap()`; the helper functions here are test code too, but Clippy
//! only recognises `#[test]` functions, hence the crate-level `allow`.
#![allow(clippy::unwrap_used)]
#[path = "../scenarios/mod.rs"]
mod scenarios;

use std::num::NonZeroU32;
use std::path::Path;
use std::sync::OnceLock;
use std::time::Duration;

use scenarios::{Rig, ScheduleResult};
use tardis_harness::qemu::ensure_iso_exists;
use tardis_harness::{default_iso_path, default_qemu_program, ScheduleShape};

/// The rig for the kernel under QEMU.
///
/// # Panics
///
/// When the ISO does not exist, with the instruction to build it.
fn rig() -> Rig {
    let iso = default_iso_path();
    if let Err(error) = ensure_iso_exists(&iso) {
        panic!("{error}");
    }
    Rig {
        program: default_qemu_program(),
        iso,
        env: Vec::new(),
        shape: ScheduleShape {
            boots: 1..=3,
            // Kills timed from the start can land in the firmware, in Limine or in the
            // kernel; the other kills wait for the kernel's own lines.
            max_spawn_delay: Duration::from_secs(4),
            max_ticks: NonZeroU32::new(30).unwrap(),
            max_commits: NonZeroU32::new(3).unwrap(),
            max_event_delay: Duration::from_millis(30),
            // A commit is a handful of writes; the later ones are the header's.
            max_disk_changes: NonZeroU32::new(4).unwrap(),
            // About one boot in four names a retained epoch, or one just past the window.
            max_past_depth: Some(9),
        },
    }
}

fn scratch() -> tempfile::TempDir {
    tempfile::tempdir().unwrap()
}

/// Fails the test with the whole error chain.
fn pass(result: anyhow::Result<()>) {
    if let Err(error) = result {
        panic!("{error:#}");
    }
}

/// RED table: clean reboot.
#[tokio::test]
async fn clean_reboot() {
    let (rig, dir) = (rig(), scratch());
    pass(scenarios::clean_reboot(&rig, dir.path()).await);
}

mod kill {
    use super::*;

    /// The kill schedules are run once and judged by both tests below.
    fn results() -> &'static Result<Vec<ScheduleResult>, String> {
        static RESULTS: OnceLock<Result<Vec<ScheduleResult>, String>> = OnceLock::new();
        RESULTS.get_or_init(|| {
            let (rig, dir) = (rig(), scratch());
            scenarios::kill_campaign(&rig, dir.path()).map_err(|error| format!("{error:#}"))
        })
    }

    fn judge(pick: impl Fn(&ScheduleResult) -> &[tardis_harness::Violation]) {
        // The ISO check comes first, so that its message is the failure of each test.
        let _ = rig();
        match results() {
            Ok(results) => pass(scenarios::ensure_schedules_hold(results, pick)),
            Err(error) => panic!("{error}"),
        }
    }

    /// RED table: kill before first commit.
    #[tokio::test]
    async fn before_first_commit() {
        let (rig, dir) = (rig(), scratch());
        pass(scenarios::kill_before_first_commit(&rig, dir.path()).await);
    }

    /// RED table: interrupted first commit. A kill inside the first commit leaves a
    /// device that is reported as damaged, not as blank.
    #[tokio::test]
    async fn inside_first_commit() {
        let (rig, dir) = (rig(), scratch());
        pass(scenarios::kill_inside_first_commit(&rig, dir.path()).await);
    }

    /// RED table: kill anywhere. Each `RESUME` counter is at least the last `COMMIT`
    /// seen and at most the last `TICK` seen; the counter resets only when no commit
    /// was acknowledged; no boot panics or leaves by itself. A run of 50 schedules or
    /// more must also have killed inside a commit at least once.
    #[test]
    fn anywhere() {
        judge(|result| &result.kill_anywhere);
        if let Ok(results) = results() {
            pass(scenarios::ensure_kills_met_commits(results));
        }
    }

    /// RED table: epochs never regress, across the same schedules.
    #[test]
    fn epochs_never_regress() {
        judge(|result| &result.epochs);
    }
}

mod fault {
    use super::*;

    /// RED table: torn target slot.
    #[test]
    fn torn_target_slot() {
        let (rig, dir) = (rig(), scratch());
        pass(scenarios::torn_target_slot(&rig, dir.path()));
    }

    /// RED table: damaged latest slot.
    #[tokio::test]
    async fn damaged_latest_slot() {
        let (rig, dir) = (rig(), scratch());
        pass(scenarios::damaged_latest_slot(&rig, dir.path()).await);
    }

    /// RED table: both slots damaged.
    #[tokio::test]
    async fn both_slots_damaged() {
        let (rig, dir) = (rig(), scratch());
        pass(scenarios::both_slots_damaged(&rig, dir.path()).await);
    }

    /// RED table: failed commit. A commit the device fails is reported, never
    /// acknowledged, and leaves the last checkpoint in place.
    #[tokio::test]
    async fn a_failed_commit_is_not_acknowledged() {
        let (rig, dir) = (rig(), scratch());
        pass(scenarios::a_failed_commit_is_not_acknowledged(&rig, dir.path()).await);
    }

    /// RED table: one failed flush. The commit it fails is not acknowledged, least of
    /// all when it is the commit's final flush, and later commits succeed in the same
    /// boot.
    #[tokio::test]
    async fn commits_resume_after_one_failed_flush() {
        let (rig, dir) = (rig(), scratch());
        pass(scenarios::commits_resume_after_one_failed_flush(&rig, dir.path()).await);
    }

    /// RED table: halt epoch skipped. The halt knob names the epoch a failed final
    /// flush left unacknowledged; the kernel halts at the next acknowledged commit.
    #[tokio::test]
    async fn the_halt_knob_survives_a_skipped_epoch() {
        let (rig, dir) = (rig(), scratch());
        pass(scenarios::the_halt_knob_survives_a_skipped_epoch(&rig, dir.path()).await);
    }
}

mod writes {
    use super::*;

    /// RED table: writes outside a commit. Neither the firmware nor the bootloader
    /// writes the checkpoint device, and a commit writes only its target slot.
    #[tokio::test]
    async fn only_commits_write_the_image() {
        let (rig, dir) = (rig(), scratch());
        pass(scenarios::only_commits_write_the_image(&rig, dir.path()).await);
    }
}

mod determinism {
    use super::*;

    /// The golden digests of the slots at [`scenarios::DETERMINISM_EPOCH`].
    fn golden_file() -> std::path::PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/golden")
            .join(format!("slots-epoch-{}.txt", scenarios::DETERMINISM_EPOCH))
    }

    /// RED table: determinism. Two runs from the same image give byte-identical slots.
    #[tokio::test]
    async fn two_runs_are_identical() {
        let (rig, dir) = (rig(), scratch());
        pass(
            scenarios::two_runs_are_identical(&rig, dir.path())
                .await
                .map(drop),
        );
    }

    /// Determinism across a reboot: recovery resumes the task exactly.
    #[tokio::test]
    async fn a_reboot_changes_no_bytes() {
        let (rig, dir) = (rig(), scratch());
        pass(scenarios::a_reboot_changes_no_bytes(&rig, dir.path()).await);
    }

    /// Determinism after damage: the lost epoch is committed again with the same bytes.
    #[tokio::test]
    async fn a_recommit_reproduces_the_bytes() {
        let (rig, dir) = (rig(), scratch());
        pass(scenarios::a_recommit_reproduces_the_bytes(&rig, dir.path()).await);
    }

    /// Determinism across hosts: the slots match the digests committed in
    /// `tests/golden`, which another host wrote.
    ///
    /// The digests are those of a kernel built with the default checkpoint interval.
    /// When `TARDIS_N` is set in the environment of the test, the ISO is taken to be
    /// built with that interval, and the comparison is skipped with a note.
    #[tokio::test]
    async fn golden() {
        let (rig, dir) = (rig(), scratch());
        if std::env::var_os("TARDIS_N").is_some_and(|n| !n.is_empty()) {
            eprintln!("TARDIS_N is set: the golden digests are for the default N; not compared");
            return;
        }
        let bless = std::env::var_os(scenarios::BLESS_ENV).is_some_and(|v| !v.is_empty());
        let result = async {
            let image = scenarios::two_runs_are_identical(&rig, dir.path()).await?;
            let digests = image.digests()?;
            scenarios::check_golden(
                &golden_file(),
                scenarios::DETERMINISM_EPOCH,
                &digests,
                bless,
            )
        };
        pass(result.await);
    }

    /// The golden digest of the live image after a run with a boot into the past.
    fn golden_history_file() -> std::path::PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden/live-with-history.txt")
    }

    /// Milestone 1 RED table: determinism, with history. Two runs with the same boot
    /// into the past give byte-identical devices, and the live image matches the
    /// digest committed in `tests/golden`. Skipped, with a note, for an ISO built with
    /// another `TARDIS_N` or `TARDIS_K`.
    #[tokio::test]
    async fn golden_history() {
        let (rig, dir) = (rig(), scratch());
        let set = |name| std::env::var_os(name).is_some_and(|v| !v.is_empty());
        let bless = set(scenarios::BLESS_ENV);
        let result = async {
            let image = scenarios::determinism_with_history(&rig, dir.path()).await?;
            if set("TARDIS_N") || set("TARDIS_K") {
                eprintln!(
                    "TARDIS_N or TARDIS_K is set: the golden digest is for the defaults; not \
                     compared"
                );
                return Ok(());
            }
            scenarios::check_golden_history(&golden_history_file(), &image.live_digest()?, bless)
        };
        pass(result.await);
    }
}

/// The rows of the RED table in `docs/milestone-1.md`.
mod history {
    use super::*;

    /// Fewer than K commits: exactly those are listed.
    #[tokio::test]
    async fn fewer_than_k_commits() {
        let (rig, dir) = (rig(), scratch());
        pass(scenarios::fewer_than_k_commits(&rig, dir.path()).await);
    }

    /// Retained epochs listed: the last K, with parents and counters.
    #[tokio::test]
    async fn retained_epochs_are_listed() {
        let (rig, dir) = (rig(), scratch());
        pass(scenarios::retained_epochs_are_listed(&rig, dir.path()).await);
    }

    /// Boot into the past: E's counter, then a commit above every epoch with E as parent.
    #[tokio::test]
    async fn boot_into_the_past() {
        let (rig, dir) = (rig(), scratch());
        pass(scenarios::boot_into_the_past(&rig, dir.path()).await);
    }

    /// Epoch not retained: reported, nothing resumed.
    #[tokio::test]
    async fn an_epoch_not_retained_is_refused() {
        let (rig, dir) = (rig(), scratch());
        pass(scenarios::an_epoch_not_retained_is_refused(&rig, dir.path()).await);
    }

    /// Delta is small: a commit writes exactly the cells that changed.
    #[tokio::test]
    async fn a_commit_writes_only_the_cells_that_changed() {
        let (rig, dir) = (rig(), scratch());
        pass(scenarios::a_commit_writes_only_the_cells_that_changed(&rig, dir.path()).await);
    }

    /// Read back every epoch: a boot into each retained epoch.
    #[tokio::test]
    async fn every_retained_epoch_reads_back() {
        let (rig, dir) = (rig(), scratch());
        pass(scenarios::every_retained_epoch_reads_back(&rig, dir.path()).await);
    }

    /// Damaged block and no epoch is whole: reported, exactly the epochs that refer to
    /// it affected.
    #[tokio::test]
    async fn a_damaged_block_is_reported() {
        let (rig, dir) = (rig(), scratch());
        pass(scenarios::a_damaged_block_is_reported(&rig, dir.path()).await);
    }

    /// Damaged slot, with history: the older root, every epoch of it readable.
    #[tokio::test]
    async fn a_damaged_slot_keeps_the_history() {
        let (rig, dir) = (rig(), scratch());
        pass(scenarios::a_damaged_slot_keeps_the_history(&rig, dir.path()).await);
    }

    /// Kill inside a delta write: every retained epoch survives.
    #[tokio::test]
    async fn kills_inside_a_commit_keep_the_history() {
        let (rig, dir) = (rig(), scratch());
        pass(scenarios::kills_inside_a_commit_keep_the_history(&rig, dir.path()).await);
    }

    /// Failed commit, then the past.
    #[tokio::test]
    async fn a_failed_commit_then_the_past() {
        let (rig, dir) = (rig(), scratch());
        pass(scenarios::a_failed_commit_then_the_past(&rig, dir.path()).await);
    }

    /// Halt knob after a boot into the past.
    #[tokio::test]
    async fn the_halt_knob_after_a_boot_into_the_past() {
        let (rig, dir) = (rig(), scratch());
        pass(scenarios::the_halt_knob_after_a_boot_into_the_past(&rig, dir.path()).await);
    }

    /// Naming the newest epoch gives the same bytes as naming none.
    #[tokio::test]
    async fn naming_the_newest_changes_no_bytes() {
        let (rig, dir) = (rig(), scratch());
        pass(scenarios::naming_the_newest_changes_no_bytes(&rig, dir.path()).await);
    }

    /// Abandoned commit: the live image of every later epoch is unchanged.
    #[tokio::test]
    async fn an_abandoned_commit_changes_no_live_bytes() {
        let (rig, dir) = (rig(), scratch());
        pass(scenarios::an_abandoned_commit_changes_no_live_bytes(&rig, dir.path()).await);
    }
}

mod display {
    use anyhow::{bail, ensure, Context};
    use tardis_harness::{
        check_status, reported_states, BootRequest, EventKind, KillPlan, Picture, Screendump,
        SerialEvent,
    };

    use super::*;

    /// Not a row of the RED table: the harness can take a picture of the framebuffer
    /// through QMP, which the recorded demo of the milestone needs. Serial output stays
    /// the oracle; the picture is only checked for being one.
    #[tokio::test]
    async fn a_screendump_shows_the_framebuffer() {
        let (rig, dir) = (rig(), scratch());
        let shot = Screendump {
            kind: EventKind::BootReport,
            nth: NonZeroU32::MIN,
            file: dir.path().join("screen.ppm"),
            socket: dir.path().join("qmp.sock"),
        };
        let request = BootRequest::kill(KillPlan::at_first(EventKind::BootReport))
            .with_screendump(shot.clone());
        let result = async {
            let boot = rig.blank(dir.path(), "screen.img")?.boot(&request).await?;
            let picture = std::fs::read(&shot.file)?;
            anyhow::ensure!(
                picture.starts_with(b"P6") && picture.len() > 640 * 480 * 3,
                "QEMU wrote no PPM picture of a framebuffer ({} bytes): {}",
                picture.len(),
                boot.summary()
            );
            Ok(())
        };
        pass(result.await);
    }

    /// One attempt of the test below. `Ok(Err(why))` is an attempt that proves nothing
    /// because of when its pictures were taken; `Err` is a failure.
    async fn one_attempt(rig: &Rig, dir: &Path, name: &str) -> anyhow::Result<Result<(), String>> {
        let session = rig.blank(dir, &format!("{name}.img"))?;
        let shot = |kind, tag: &str| Screendump {
            kind,
            nth: NonZeroU32::MIN,
            file: dir.join(format!("{name}-{tag}.ppm")),
            socket: dir.join(format!("{name}-{tag}.sock")),
        };
        let second_commit =
            KillPlan::at_event(EventKind::Commit, NonZeroU32::MIN.saturating_add(1));

        // The first boot, on a blank disk: a picture at the first TICK, the plug pulled
        // at the second commit. Not at the boot report: the kernel draws its first
        // screen only after the RETAIN lines, and on a loaded host a picture taken at
        // the report caught a screen not drawn yet in every attempt. The first TICK is
        // printed at the first stop of the task, long after that drawing.
        let before = shot(EventKind::Tick, "before");
        let first = session
            .boot(&BootRequest::kill(second_commit).with_screendump(before.clone()))
            .await?;
        let committed = reported_states(&first);
        ensure!(
            first.boot_report() == Some(&SerialEvent::NoValidCheckpoint) && committed.len() >= 3,
            "expected a fresh start and two commits: {}",
            first.summary()
        );
        let durable = committed[committed.len() - 1];

        // The second boot, on the same disk: a picture at its first commit.
        let after = shot(EventKind::Commit, "after");
        let second = session
            .boot(&BootRequest::kill(second_commit).with_screendump(after.clone()))
            .await?;
        let resumed = *reported_states(&second)
            .first()
            .with_context(|| format!("no boot report: {}", second.summary()))?;
        ensure!(
            matches!(second.boot_report(), Some(SerialEvent::Resume { .. }))
                && resumed.epoch >= durable.epoch
                && resumed.counter >= durable.counter
                && resumed.counter.0 > 0,
            "expected a RESUME at or after COMMIT {} {}: {}",
            durable.epoch,
            durable.counter,
            second.summary()
        );

        // A picture taken while the kernel draws shows no state of the boot.
        let mut shown = Vec::new();
        for (shot, boot) in [(&before, &first), (&after, &second)] {
            let status = match Picture::read(&shot.file)?.status() {
                Ok(status) => status,
                Err(error) => return Ok(Err(format!("{error:#}"))),
            };
            if let Err(error) = check_status(status, boot) {
                return Ok(Err(format!("{error:#}")));
            }
            shown.push(status);
        }
        let (old, new) = (shown[0], shown[1]);
        // Every state of the second boot is the resumed one or a later one, so this
        // holds for whatever state the second picture caught.
        ensure!(
            new.counter >= durable.counter && new.epoch >= durable.epoch && new.counter.0 > 0,
            "after the kill the screen shows epoch {} counter {}, before COMMIT {} {}",
            new.epoch,
            new.counter,
            durable.epoch,
            durable.counter
        );
        if new.counter <= old.counter || new.epoch <= old.epoch {
            return Ok(Err(format!(
                "both pictures show epoch {} counter {}: the first one was taken late",
                old.epoch, old.counter
            )));
        }
        Ok(Ok(()))
    }

    /// Definition of done, "the counter is visible on the framebuffer and survives a
    /// pulled plug": the screen is read back with the kernel's own font
    /// (`tardis_harness::screen`). Every picture must show an epoch and a counter that
    /// the serial line reported together in the same boot. A picture from a boot after
    /// a kill must show a counter at or after the last acknowledged commit, never zero,
    /// and a later state than a picture from the boot before the kill.
    ///
    /// The model machine has no display, so this is not a scenario of
    /// `tests/scenarios`; the judgement is the pure `check_status`, with its own unit
    /// tests. A picture can catch the kernel between two rows of an update or after
    /// more commits than expected; such an attempt is repeated, a wrong picture never.
    #[tokio::test]
    async fn the_screen_follows_the_counter_across_a_kill() {
        const ATTEMPTS: usize = 8;
        let (rig, dir) = (rig(), scratch());
        let result = async {
            let mut reasons = Vec::new();
            for attempt in 0..ATTEMPTS {
                let name = format!("follow-{attempt}");
                match one_attempt(&rig, dir.path(), &name).await? {
                    Ok(()) => return Ok(()),
                    Err(reason) => reasons.push(reason),
                }
            }
            bail!(
                "no attempt of {ATTEMPTS} gave two pictures of settled, different states: {}",
                reasons.join(" || ")
            )
        };
        pass(result.await);
    }
}

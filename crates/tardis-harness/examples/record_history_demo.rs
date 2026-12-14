//! Records the demo of Milestone 1: the counter resumes from the newest epoch after a
//! kill, then a boot asks for an older retained epoch, resumes it and commits on from
//! there.
//!
//! ```sh
//! scripts/build-kernel.sh
//! cargo run -p tardis-harness --example record_history_demo -- <output directory>
//! ```
//!
//! Four boots of one disk image, each with screendumps of the framebuffer through QMP
//! from its first `TICK` on and a `SIGKILL` of QEMU at an instant taken from the host
//! clock (the boot itself is in `recorder/mod.rs`, shared with `record_demo`):
//!
//! 1. A blank disk. The kernel counts and commits; the plug is pulled after
//!    [`FIRST_BOOT_COMMITS`] commits or more, more than the retention K, so that the
//!    oldest epochs have aged out.
//! 2. The same image, no epoch named: `RESUME` of the newest epoch, the `RETAIN` lines,
//!    the counter goes on; killed again.
//! 3. The same image, asking for the oldest epoch the image retains
//!    (`opt/tardis/resume_epoch`): `RESUME` of that epoch with the counter its `COMMIT`
//!    announced, and a first `COMMIT` above every epoch on the device; killed again.
//! 4. The same image, no epoch named: it resumes the newest epoch, which boot 3 made, and
//!    its `RETAIN` lines show that boot 3's first epoch has the old epoch as parent.
//!
//! It writes into the output directory `boot<N>-NNN.ppm`, `boot<N>.serial.txt`,
//! `frames.tsv` (as `record_demo` does), `past.txt` (the epoch boot 3 asked for and its
//! counter) and `summary.txt`. It fails when any of the properties above does not hold.
//! `scripts/record-history-demo.sh` runs it and turns the pictures into an animation.
mod recorder;

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use anyhow::{bail, ensure, Context, Result};
use recorder::{frame_lines, record_boot, BootNo, BootPlan, Recording, FRAMES_HEADER, RETAKES};
use tardis_harness::{default_iso_path, Counter, DiskImage, SerialEvent, DEFAULT_GEOMETRY};
use tardis_slot::Epoch;

/// The first boot is killed no earlier than this many commits: more than the default
/// retention of eight, so that the window has moved.
const FIRST_BOOT_COMMITS: usize = 12;
/// Boots 2 and 4 are killed no earlier than this many commits.
const LATER_BOOT_COMMITS: usize = 6;
/// Boot 3 is killed no earlier than this many commits, and soon after them: boot 4 must
/// still list boot 3's first epoch, so boot 3 must make fewer commits than K.
const PAST_BOOT_COMMITS: usize = 4;
/// The longest extra wait before the kill of boots 1, 2 and 4.
const MAX_EXTRA_WAIT_MS: u32 = 300;
/// The longest extra wait before the kill of boot 3. The kernel commits every few tens
/// of milliseconds under QEMU.
const PAST_BOOT_EXTRA_WAIT_MS: u32 = 20;

/// One `RETAIN` line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Retained {
    epoch: Epoch,
    parent: Epoch,
    counter: Counter,
}

/// The `RETAIN` lines of a boot, oldest first.
fn retained(recording: &Recording) -> Vec<Retained> {
    recording
        .events
        .iter()
        .filter_map(|event| match *event {
            SerialEvent::Retain {
                epoch,
                parent,
                counter,
            } => Some(Retained {
                epoch,
                parent,
                counter,
            }),
            _ => None,
        })
        .collect()
}

/// The `RESUME` line of a boot.
fn resumed(recording: &Recording, boot: BootNo) -> Result<(Epoch, Counter)> {
    match recording.boot_report() {
        Some(&SerialEvent::Resume { epoch, counter }) => Ok((epoch, counter)),
        other => bail!("boot {boot} printed {other:?} where RESUME was expected"),
    }
}

/// Checks a boot that named no epoch, after `before` (the boot before it): it resumes at
/// or after the last `COMMIT` of `before`, with the counter that `COMMIT` announced
/// when the resumed epoch is one of them.
fn check_resume_newest(
    before: &Recording,
    after: &Recording,
    boot: BootNo,
    announced: &BTreeMap<Epoch, Counter>,
) -> Result<(Epoch, Counter)> {
    let &(last_epoch, last_counter) = before
        .commits()
        .last()
        .context("the boot before committed nothing")?;
    let (epoch, counter) = resumed(after, boot)?;
    ensure!(
        epoch >= last_epoch && counter >= last_counter,
        "boot {boot}: RESUME {epoch} {counter} is before COMMIT {last_epoch} {last_counter}"
    );
    if let Some(&announced) = announced.get(&epoch) {
        ensure!(
            announced == counter,
            "boot {boot}: RESUME {epoch} {counter}, but COMMIT {epoch} announced {announced}"
        );
    }
    let newest = retained(after).last().map(|retain| retain.epoch);
    ensure!(
        newest == Some(epoch),
        "boot {boot}: the newest RETAIN line is {newest:?}, not the resumed epoch {epoch}"
    );
    ensure!(
        after
            .shown()
            .iter()
            .all(|status| status.epoch >= epoch && status.counter >= counter),
        "boot {boot}: a picture shows a state before RESUME {epoch} {counter}"
    );
    Ok((epoch, counter))
}

/// Checks the boot into the past and returns its resumed counter and its first new epoch.
fn check_past(
    past: Epoch,
    third: &Recording,
    announced: &BTreeMap<Epoch, Counter>,
) -> Result<(Counter, Epoch)> {
    let boot = BootNo(3);
    let (epoch, counter) = resumed(third, boot)?;
    let wanted = announced
        .get(&past)
        .copied()
        .with_context(|| format!("no COMMIT {past} was read in boots 1 and 2"))?;
    ensure!(
        epoch == past && counter == wanted,
        "boot 3 asked for epoch {past} (COMMIT {past} {wanted}) and printed RESUME {epoch} \
         {counter}"
    );
    let listing = retained(third);
    ensure!(
        listing
            .iter()
            .any(|retain| retain.epoch == past && retain.counter == wanted),
        "boot 3 did not list RETAIN {past} with counter {wanted}"
    );
    let newest = listing
        .last()
        .context("boot 3 printed no RETAIN line")?
        .epoch;
    ensure!(
        newest > past,
        "epoch {past} is the newest; the demo needs an older one"
    );
    let &(first_new, _) = third
        .commits()
        .first()
        .context("boot 3 committed nothing")?;
    ensure!(
        first_new.0 == newest.0 + 1,
        "boot 3's first COMMIT is epoch {first_new}, not one past the newest epoch {newest}"
    );
    ensure!(
        third
            .shown()
            .iter()
            .all(|status| status.counter >= counter
                && (status.epoch == past || status.epoch > newest)),
        "boot 3: a picture shows a state that is neither epoch {past} nor after it"
    );
    Ok((counter, first_new))
}

/// Checks the recording and describes it.
fn summarize(boots: &[Recording; 4], past: Epoch) -> Result<String> {
    let [first, second, third, fourth] = boots;
    ensure!(
        first.boot_report() == Some(&SerialEvent::NoValidCheckpoint),
        "the first boot did not start fresh"
    );
    let mut announced: BTreeMap<Epoch, Counter> = BTreeMap::new();
    for recording in [first, second] {
        announced.extend(recording.commits());
    }
    let (second_epoch, second_counter) = check_resume_newest(first, second, BootNo(2), &announced)?;
    let (past_counter, first_new) = check_past(past, third, &announced)?;
    announced.extend(third.commits());
    let (fourth_epoch, fourth_counter) = check_resume_newest(third, fourth, BootNo(4), &announced)?;
    let child = retained(fourth)
        .into_iter()
        .find(|retain| retain.epoch == first_new);
    ensure!(
        child.is_some_and(|retain| retain.parent == past),
        "boot 4 lists epoch {first_new} as {child:?}, not as a child of epoch {past}"
    );

    let mut summary = String::new();
    for (index, recording) in boots.iter().enumerate() {
        let boot = index + 1;
        let report = recording
            .boot_report()
            .map_or_else(|| "no boot report".to_owned(), ToString::to_string);
        let listed = retained(recording);
        let commits = recording.commits();
        let last = commits
            .last()
            .map_or_else(|| "none".to_owned(), |(e, c)| format!("COMMIT {e} {c}"));
        let shown = recording.shown();
        writeln!(
            summary,
            "boot {boot}: {report}; {} RETAIN lines{}; {} commits read, the last {last}; \
             SIGKILL {} ms after QEMU started; {} pictures, from EPOCH {} COUNTER {} to \
             EPOCH {} COUNTER {}",
            listed.len(),
            match (listed.first(), listed.last()) {
                (Some(oldest), Some(newest)) =>
                    format!(" (epochs {} to {})", oldest.epoch, newest.epoch),
                _ => String::new(),
            },
            commits.len(),
            recording.killed_at.as_millis(),
            recording.frames.len(),
            shown
                .first()
                .map_or_else(|| "-".to_owned(), |s| s.epoch.to_string()),
            shown
                .first()
                .map_or_else(|| "-".to_owned(), |s| s.counter.to_string()),
            shown
                .last()
                .map_or_else(|| "-".to_owned(), |s| s.epoch.to_string()),
            shown
                .last()
                .map_or_else(|| "-".to_owned(), |s| s.counter.to_string()),
        )?;
    }
    writeln!(
        summary,
        "boot 2 resumed the newest epoch: RESUME {second_epoch} {second_counter}\n\
         boot 3 asked for epoch {past} and resumed it: RESUME {past} {past_counter}; its \
         first COMMIT is epoch {first_new}, one past the newest on the device\n\
         boot 4 resumed the newest epoch, RESUME {fourth_epoch} {fourth_counter}, and lists \
         epoch {first_new} with parent {past}\n\
         pictures that could not be read (taken while the kernel was drawing, {RETAKES} \
         times in a row): {}",
        boots.iter().map(Recording::unreadable).sum::<usize>(),
    )?;
    Ok(summary)
}

/// The oldest epoch the image retains.
fn oldest_retained(disk: &DiskImage) -> Result<Epoch> {
    disk.root_entries()?
        .context("the image has no checkpoint after two boots")?
        .iter()
        .map(|entry| entry.epoch)
        .min()
        .context("the root of the image lists no epoch")
}

/// Runs the four boots.
async fn record(iso: &Path, disk: &DiskImage, out: &Path) -> Result<([Recording; 4], Epoch)> {
    let plan = |number, resume_epoch: Option<Epoch>| {
        let past = resume_epoch.is_some();
        BootPlan {
            number: BootNo(number),
            resume_epoch,
            commits_before_kill: match number {
                1 => FIRST_BOOT_COMMITS,
                _ if past => PAST_BOOT_COMMITS,
                _ => LATER_BOOT_COMMITS,
            },
            max_extra_wait_ms: if past {
                PAST_BOOT_EXTRA_WAIT_MS
            } else {
                MAX_EXTRA_WAIT_MS
            },
        }
    };
    let first = record_boot(iso, disk, out, plan(1, None)).await?;
    let second = record_boot(iso, disk, out, plan(2, None)).await?;
    let past = oldest_retained(disk)?;
    let third = record_boot(iso, disk, out, plan(3, Some(past))).await?;
    let fourth = record_boot(iso, disk, out, plan(4, None)).await?;
    Ok(([first, second, third, fourth], past))
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let out = std::env::args_os()
        .nth(1)
        .map(PathBuf::from)
        .context("usage: record_history_demo <output directory>")?;
    std::fs::create_dir_all(&out).with_context(|| format!("creating {}", out.display()))?;
    let out = out.canonicalize()?;
    let iso = default_iso_path();
    tardis_harness::qemu::ensure_iso_exists(&iso)?;
    let disk = DiskImage::create_blank(out.join("slots.img"), DEFAULT_GEOMETRY)?;

    let (boots, past) = record(&iso, &disk, &out).await?;

    let mut frames = FRAMES_HEADER.to_owned();
    for (number, recording) in (1..).zip(&boots) {
        frames.push_str(&frame_lines(BootNo(number), recording)?);
    }
    std::fs::write(out.join("frames.tsv"), frames)?;
    let past_counter = resumed(&boots[2], BootNo(3))?.1;
    std::fs::write(out.join("past.txt"), format!("{past} {past_counter}\n"))?;
    let summary = summarize(&boots, past)?;
    std::fs::write(out.join("summary.txt"), &summary)?;
    print!("{summary}");
    Ok(())
}

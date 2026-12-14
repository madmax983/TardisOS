//! Records the demo of Milestone 0: the counter on the framebuffer, a pulled plug, and
//! the counter going on after the next boot.
//!
//! ```sh
//! scripts/build-kernel.sh
//! cargo run -p tardis-harness --example record_demo -- <output directory>
//! ```
//!
//! The program boots the kernel on a blank checkpoint disk, takes a screendump of the
//! framebuffer through QMP at a fixed interval from the first `TICK` on, and sends
//! `SIGKILL` to QEMU at an instant taken from the host clock, some time after a number
//! of commits. It then boots the same disk image again, takes screendumps again and
//! kills that boot too. The boot itself is in `recorder/mod.rs`, which the Milestone 1
//! recorder `record_history_demo` shares.
//!
//! It writes into the output directory:
//!
//! - `boot1-NNN.ppm`, `boot2-NNN.ppm`: the screendumps, as QEMU wrote them;
//! - `boot1.serial.txt`, `boot2.serial.txt`: every byte of serial output of each boot;
//! - `frames.tsv`: one line per screendump with the epoch and the counter read back
//!   from the picture (`tardis_harness::screen`) and the last serial line the recorder
//!   had read when it asked for the picture;
//! - `summary.txt`: the last `COMMIT` before the kill and the `RESUME` after it.
//!
//! It fails when the second boot does not resume at or after the last acknowledged
//! commit of the first, or when a picture of the second boot shows an earlier counter.
//! `scripts/record-demo.sh` runs it and turns the pictures into an animation.
mod recorder;

use std::path::PathBuf;

use anyhow::{bail, ensure, Context, Result};
use recorder::{frame_lines, record_boot, BootNo, BootPlan, Recording, FRAMES_HEADER, RETAKES};
use tardis_harness::{default_iso_path, DiskImage, SerialEvent, DEFAULT_GEOMETRY};

/// The plug is pulled no earlier than this many commits into a boot.
const COMMITS_BEFORE_KILL: usize = 40;
/// The longest extra wait before the kill.
const MAX_EXTRA_WAIT_MS: u32 = 300;

/// Checks the recording and describes it.
fn summarize(first: &Recording, second: &Recording) -> Result<String> {
    let &(epoch, counter) = first
        .commits()
        .last()
        .context("the first boot committed nothing")?;
    ensure!(
        first.boot_report() == Some(&SerialEvent::NoValidCheckpoint),
        "the first boot did not start fresh"
    );
    let Some(&SerialEvent::Resume {
        epoch: resumed_epoch,
        counter: resumed_counter,
    }) = second.boot_report()
    else {
        bail!("the second boot did not print RESUME");
    };
    ensure!(
        resumed_epoch >= epoch && resumed_counter >= counter,
        "RESUME {resumed_epoch} {resumed_counter} is before COMMIT {epoch} {counter}"
    );
    let (before, after) = (first.shown(), second.shown());
    let last_before = before
        .last()
        .context("no readable picture of the first boot")?;
    let first_after = after
        .first()
        .context("no readable picture of the second boot")?;
    let last_after = after
        .last()
        .context("no readable picture of the second boot")?;
    ensure!(
        after
            .iter()
            .all(|status| status.counter >= counter && status.epoch >= epoch),
        "a picture of the second boot shows a state before COMMIT {epoch} {counter}"
    );
    Ok(format!(
        "boot 1: NO VALID CHECKPOINT; {} commits read; last acknowledged: COMMIT {epoch} {counter}\n\
         boot 1: SIGKILL sent {} ms after QEMU started\n\
         boot 1: {} pictures; the last readable one shows EPOCH {} COUNTER {}\n\
         boot 2: RESUME {resumed_epoch} {resumed_counter}\n\
         boot 2: SIGKILL sent {} ms after QEMU started\n\
         boot 2: {} pictures; the first readable one shows EPOCH {} COUNTER {}, the last EPOCH {} COUNTER {}\n\
         pictures that could not be read (taken while the kernel was drawing, {RETAKES} times in a row): {}\n",
        first.commits().len(),
        first.killed_at.as_millis(),
        first.frames.len(),
        last_before.epoch,
        last_before.counter,
        second.killed_at.as_millis(),
        second.frames.len(),
        first_after.epoch,
        first_after.counter,
        last_after.epoch,
        last_after.counter,
        first.unreadable() + second.unreadable(),
    ))
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let out = std::env::args_os()
        .nth(1)
        .map(PathBuf::from)
        .context("usage: record_demo <output directory>")?;
    std::fs::create_dir_all(&out).with_context(|| format!("creating {}", out.display()))?;
    let out = out.canonicalize()?;
    let iso = default_iso_path();
    tardis_harness::qemu::ensure_iso_exists(&iso)?;
    let disk = DiskImage::create_blank(out.join("slots.img"), DEFAULT_GEOMETRY)?;

    let plan = |number| BootPlan {
        number: BootNo(number),
        resume_epoch: None,
        commits_before_kill: COMMITS_BEFORE_KILL,
        max_extra_wait_ms: MAX_EXTRA_WAIT_MS,
    };
    let first = record_boot(&iso, &disk, &out, plan(1)).await?;
    let second = record_boot(&iso, &disk, &out, plan(2)).await?;

    let mut frames = FRAMES_HEADER.to_owned();
    frames.push_str(&frame_lines(BootNo(1), &first)?);
    frames.push_str(&frame_lines(BootNo(2), &second)?);
    std::fs::write(out.join("frames.tsv"), frames)?;
    let summary = summarize(&first, &second)?;
    std::fs::write(out.join("summary.txt"), &summary)?;
    print!("{summary}");
    Ok(())
}

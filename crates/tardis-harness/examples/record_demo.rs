//! Records the demo of Milestone 0: the counter on the framebuffer, a pulled plug, and
//! the counter going on after the next boot.
//!
//! ```sh
//! scripts/build-kernel.sh
//! cargo run -p tardis-harness --example record_demo -- <output directory>
//! ```
//!
//! The program boots the kernel on a blank checkpoint disk, takes a screendump of the
//! framebuffer through QMP at a fixed interval, and sends `SIGKILL` to QEMU at an
//! instant taken from the host clock, some time after a number of commits. It then
//! boots the same disk image again, takes screendumps again and kills that boot too.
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
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{bail, ensure, Context, Result};
use tardis_harness::{
    default_iso_path, Counter, DiskImage, LineSplitter, Picture, QemuConfig, QmpClient,
    ScreenStatus, SerialEvent, DEFAULT_GEOMETRY,
};
use tardis_slot::Epoch;
use tokio::io::AsyncReadExt;
use tokio::time::{interval, sleep_until, Instant, MissedTickBehavior};

/// The time between two screendumps.
const FRAME_INTERVAL: Duration = Duration::from_millis(70);
/// The plug is pulled no earlier than this many commits into a boot.
const COMMITS_BEFORE_KILL: usize = 40;
/// The longest extra wait before the kill; the wait itself comes from the host clock.
const MAX_EXTRA_WAIT_MS: u32 = 300;
/// A picture taken while the kernel draws is taken again, this often at most.
const RETAKES: usize = 5;
/// A boot that prints nothing for this long is given up.
const PATIENCE: Duration = Duration::from_mins(2);

/// One screendump.
struct Frame {
    file: PathBuf,
    /// Since QEMU was started.
    at: Duration,
    /// What the picture shows, when it could be read.
    status: Option<ScreenStatus>,
    /// The last serial line read before the picture was asked for.
    last_line: String,
}

/// What one boot left behind.
struct Recording {
    events: Vec<SerialEvent>,
    frames: Vec<Frame>,
    /// When the kill was sent, since QEMU was started.
    killed_at: Duration,
}

impl Recording {
    /// The epoch and counter of every `COMMIT`, in order.
    fn commits(&self) -> Vec<(Epoch, Counter)> {
        self.events
            .iter()
            .filter_map(|event| match *event {
                SerialEvent::Commit { epoch, counter } => Some((epoch, counter)),
                _ => None,
            })
            .collect()
    }

    /// The first `RESUME` or `NO VALID CHECKPOINT`.
    fn boot_report(&self) -> Option<&SerialEvent> {
        self.events.iter().find(|event| event.is_boot_report())
    }
}

/// A wait of 0 to [`MAX_EXTRA_WAIT_MS`] milliseconds, from the host clock.
fn arbitrary_wait() -> Result<Duration> {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .context("the host clock is before 1970")?
        .subsec_nanos();
    Ok(Duration::from_millis(u64::from(
        nanos % (MAX_EXTRA_WAIT_MS + 1),
    )))
}

/// Takes one picture, again while it shows the kernel in the middle of drawing.
async fn take_frame(qmp: &mut QmpClient, file: &Path) -> Result<Option<ScreenStatus>> {
    for _ in 0..RETAKES {
        qmp.screendump(file).await?;
        if let Ok(status) = Picture::read(file)?.status() {
            return Ok(Some(status));
        }
    }
    Ok(None)
}

/// Boots `disk` once, takes pictures from the boot report on, and pulls the plug.
async fn record_boot(iso: &Path, disk: &DiskImage, out: &Path, boot: u32) -> Result<Recording> {
    let socket = out.join(format!("boot{boot}.qmp.sock"));
    let mut machine = QemuConfig::new(iso, disk.path())
        .qmp_socket(Some(socket.clone()))
        .spawn()?;
    let start = Instant::now();
    let mut serial = machine.take_serial()?;
    let mut qmp = QmpClient::connect(&socket).await?;

    let mut ticker = interval(FRAME_INTERVAL);
    ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut splitter = LineSplitter::new();
    let mut recording = Recording {
        events: Vec::new(),
        frames: Vec::new(),
        killed_at: Duration::ZERO,
    };
    let mut raw = Vec::new();
    let mut buffer = vec![0; 64 * 1024];
    let mut reported = false;
    let mut commits = 0;
    let mut kill_at: Option<Instant> = None;
    let mut killed = false;
    let give_up = start + PATIENCE;

    loop {
        tokio::select! {
            biased;
            () = sleep_until(kill_at.unwrap_or(give_up)), if !killed => {
                machine.kill()?;
                killed = true;
                recording.killed_at = start.elapsed();
                ensure!(kill_at.is_some(), "boot {boot} did not reach {COMMITS_BEFORE_KILL} commits");
            }
            read = serial.read(&mut buffer) => {
                let read = read.context("reading the serial stream")?;
                if read == 0 {
                    break;
                }
                raw.extend_from_slice(&buffer[..read]);
                for event in splitter.push(&buffer[..read]) {
                    reported |= event.is_boot_report();
                    commits += usize::from(matches!(event, SerialEvent::Commit { .. }));
                    recording.events.push(event);
                }
                if commits >= COMMITS_BEFORE_KILL && kill_at.is_none() {
                    kill_at = Some(Instant::now() + arbitrary_wait()?);
                }
            }
            _ = ticker.tick(), if reported && !killed => {
                let file = out.join(format!("boot{boot}-{:03}.ppm", recording.frames.len()));
                let last_line = recording.events.last().map(ToString::to_string).unwrap_or_default();
                let at = start.elapsed();
                let status = take_frame(&mut qmp, &file).await?;
                recording.frames.push(Frame { file, at, status, last_line });
            }
        }
    }
    drop(qmp);
    machine.wait().await?;
    std::fs::remove_file(&socket).ok();
    std::fs::write(out.join(format!("boot{boot}.serial.txt")), raw)?;
    ensure!(killed, "boot {boot} ended by itself");
    Ok(recording)
}

/// The lines of `frames.tsv` for one boot.
fn frame_lines(boot: u32, recording: &Recording) -> Result<String> {
    let mut lines = String::new();
    for frame in &recording.frames {
        let name = frame
            .file
            .file_name()
            .and_then(|name| name.to_str())
            .context("a frame without a file name")?;
        let (epoch, counter) = frame.status.map_or_else(
            || ("-".to_owned(), "-".to_owned()),
            |status| (status.epoch.to_string(), status.counter.to_string()),
        );
        writeln!(
            lines,
            "{name}\t{boot}\t{}\t{epoch}\t{counter}\t{}",
            frame.at.as_millis(),
            frame.last_line
        )?;
    }
    Ok(lines)
}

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
    let shown = |recording: &Recording| -> Vec<ScreenStatus> {
        recording
            .frames
            .iter()
            .filter_map(|frame| frame.status)
            .collect()
    };
    let (before, after) = (shown(first), shown(second));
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
        first.frames.len() + second.frames.len() - before.len() - after.len(),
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

    let first = record_boot(&iso, &disk, &out, 1).await?;
    let second = record_boot(&iso, &disk, &out, 2).await?;

    let mut frames = "file\tboot\tms\tepoch\tcounter\tlast serial line read\n".to_owned();
    frames.push_str(&frame_lines(1, &first)?);
    frames.push_str(&frame_lines(2, &second)?);
    std::fs::write(out.join("frames.tsv"), frames)?;
    let summary = summarize(&first, &second)?;
    std::fs::write(out.join("summary.txt"), &summary)?;
    print!("{summary}");
    Ok(())
}

//! What the two demo recorders share: one boot under QEMU with screendumps taken on a
//! timer, a kill at an instant taken from the host clock, and the lines of `frames.tsv`.
//!
//! `record_demo` (Milestone 0) and `record_history_demo` (Milestone 1) include this file
//! as a module. It is not an example of its own: Cargo only builds `examples/*.rs` and
//! `examples/*/main.rs`.
use std::fmt::{self, Write as _};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{ensure, Context, Result};
use tardis_harness::{
    Counter, DiskImage, LineSplitter, Picture, QemuConfig, QmpClient, ScreenStatus, SerialEvent,
};
use tardis_slot::Epoch;
use tokio::io::AsyncReadExt;
use tokio::time::{interval, sleep_until, Instant, MissedTickBehavior};

/// The time between two screendumps.
pub const FRAME_INTERVAL: Duration = Duration::from_millis(70);
/// A picture taken while the kernel draws is taken again, this often at most.
pub const RETAKES: usize = 5;
/// A boot that prints nothing for this long is given up.
pub const PATIENCE: Duration = Duration::from_mins(2);

/// The number of a boot in a recording, from 1.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BootNo(pub u32);

impl fmt::Display for BootNo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// How one boot is run.
#[derive(Clone, Copy, Debug)]
pub struct BootPlan {
    /// Which boot of the recording this is; it names the files.
    pub number: BootNo,
    /// The epoch the boot asks for (`opt/tardis/resume_epoch`); `None` resumes the
    /// newest.
    pub resume_epoch: Option<Epoch>,
    /// The plug is pulled no earlier than this many `COMMIT` lines into the boot.
    pub commits_before_kill: usize,
    /// After those commits, the plug is pulled within this many milliseconds; the wait
    /// itself comes from the host clock.
    pub max_extra_wait_ms: u32,
}

/// One screendump.
pub struct Frame {
    /// The PPM file QEMU wrote.
    pub file: PathBuf,
    /// Since QEMU was started.
    pub at: Duration,
    /// What the picture shows, when it could be read.
    pub status: Option<ScreenStatus>,
    /// The last serial line read before the picture was asked for.
    pub last_line: String,
}

/// What one boot left behind.
pub struct Recording {
    /// Every complete serial line, parsed.
    pub events: Vec<SerialEvent>,
    /// The screendumps, in order.
    pub frames: Vec<Frame>,
    /// When the kill was sent, since QEMU was started.
    pub killed_at: Duration,
}

impl Recording {
    /// The epoch and counter of every `COMMIT`, in order.
    pub fn commits(&self) -> Vec<(Epoch, Counter)> {
        self.events
            .iter()
            .filter_map(|event| match *event {
                SerialEvent::Commit { epoch, counter } => Some((epoch, counter)),
                _ => None,
            })
            .collect()
    }

    /// The first `RESUME`, `NO VALID CHECKPOINT` or `NO SUCH EPOCH`.
    pub fn boot_report(&self) -> Option<&SerialEvent> {
        self.events.iter().find(|event| event.is_boot_report())
    }

    /// What the readable pictures show, in order.
    pub fn shown(&self) -> Vec<ScreenStatus> {
        self.frames
            .iter()
            .filter_map(|frame| frame.status)
            .collect()
    }

    /// How many pictures could not be read.
    pub fn unreadable(&self) -> usize {
        self.frames.len() - self.shown().len()
    }
}

/// A wait of 0 to `max_ms` milliseconds, from the host clock.
fn arbitrary_wait(max_ms: u32) -> Result<Duration> {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .context("the host clock is before 1970")?
        .subsec_nanos();
    Ok(Duration::from_millis(u64::from(nanos % (max_ms + 1))))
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

/// Boots `disk` once as `plan` says, takes pictures from the first `TICK` on, and pulls
/// the plug.
///
/// The first picture waits for a `TICK` rather than the boot report: the kernel draws
/// its first screen after the `RETAIN` lines. Writes `boot<N>-NNN.ppm` and
/// `boot<N>.serial.txt` into `out`.
pub async fn record_boot(
    iso: &Path,
    disk: &DiskImage,
    out: &Path,
    plan: BootPlan,
) -> Result<Recording> {
    let boot = plan.number;
    let socket = out.join(format!("boot{boot}.qmp.sock"));
    let mut machine = QemuConfig::new(iso, disk.path())
        .qmp_socket(Some(socket.clone()))
        .resume_epoch(plan.resume_epoch)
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
    let mut ticking = false;
    let mut commits = 0;
    let mut kill_at: Option<Instant> = None;
    let mut killed = false;
    let give_up = start + PATIENCE;
    let wanted = plan.commits_before_kill;

    loop {
        tokio::select! {
            biased;
            () = sleep_until(kill_at.unwrap_or(give_up)), if !killed => {
                machine.kill()?;
                killed = true;
                recording.killed_at = start.elapsed();
                ensure!(kill_at.is_some(), "boot {boot} did not reach {wanted} commits");
            }
            read = serial.read(&mut buffer) => {
                let read = read.context("reading the serial stream")?;
                if read == 0 {
                    break;
                }
                raw.extend_from_slice(&buffer[..read]);
                for event in splitter.push(&buffer[..read]) {
                    ticking |= matches!(event, SerialEvent::Tick(_));
                    commits += usize::from(matches!(event, SerialEvent::Commit { .. }));
                    recording.events.push(event);
                }
                if commits >= wanted && kill_at.is_none() {
                    kill_at = Some(Instant::now() + arbitrary_wait(plan.max_extra_wait_ms)?);
                }
            }
            _ = ticker.tick(), if ticking && !killed => {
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

/// The header line of `frames.tsv`.
pub const FRAMES_HEADER: &str = "file\tboot\tms\tepoch\tcounter\tlast serial line read\n";

/// The lines of `frames.tsv` for one boot.
pub fn frame_lines(boot: BootNo, recording: &Recording) -> Result<String> {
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

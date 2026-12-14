//! The boot-session driver: boot one disk image, observe, kill or let halt, repeat.
//!
//! A [`BootSession`] owns one disk image and boots it again and again. Each boot is
//! described by a [`BootRequest`] and returns a [`BootTranscript`]: the serial events in
//! order, the bytes of the line the kill cut, and how the boot ended. The transcripts of
//! a session are what the checkers in [`crate::check`] judge.
use std::fmt::Write as _;
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{bail, Context, Result};
use tardis_slot::{Epoch, SlotId};
use tokio::io::AsyncReadExt;
use tokio::time::Instant;

use crate::image::{
    blocks_of, changed_blocks, inspect_bytes, root_entries_in, slot_range, DiskImage, SlotState,
};
use crate::kill::{past_epoch, KillPlan, KillSchedule, KillTracker, DISK_POLL};
use crate::qemu::{
    default_iso_path, default_qemu_program, ensure_iso_exists, DiskFault, QemuConfig,
};
use crate::qmp::QmpClient;
use crate::serial::{Counter, EventKind, LineSplitter, SerialEvent};

/// The environment variable that overrides [`DEFAULT_BOOT_TIMEOUT`], in seconds.
pub const BOOT_TIMEOUT_ENV: &str = "TARDIS_BOOT_TIMEOUT_SECS";

/// How long one boot may take before the harness gives up on it.
///
/// It is long because QEMU runs without hardware acceleration, possibly next to other
/// builds; no test relies on it for anything but ending a hung run.
pub const DEFAULT_BOOT_TIMEOUT: Duration = Duration::from_mins(5);

/// The boot timeout for the given value of `TARDIS_BOOT_TIMEOUT_SECS`.
#[must_use]
pub fn boot_timeout_from(value: Option<&str>) -> Duration {
    value
        .and_then(|text| text.trim().parse().ok())
        .map_or(DEFAULT_BOOT_TIMEOUT, Duration::from_secs)
}

/// How a boot ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BootEnd {
    /// The harness killed the machine.
    Killed,
    /// The machine left by itself, with this exit code if it was not ended by a signal.
    /// After `HALT` the kernel leaves through the `isa-debug-exit` device, whose exit
    /// code is odd.
    Exited(Option<i32>),
}

/// Everything one boot printed, and how it ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BootTranscript {
    /// The complete lines of serial output, in order.
    pub events: Vec<SerialEvent>,
    /// The bytes of the last line when the boot ended inside it. Not an event.
    pub tail: Vec<u8>,
    /// How the boot ended.
    pub end: BootEnd,
    /// What the process wrote to standard error.
    pub stderr: String,
    /// The epoch the boot was asked to resume (`opt/tardis/resume_epoch`); `None` when
    /// it was asked for the newest.
    pub resume_epoch: Option<Epoch>,
}

/// One `RETAIN` line: an epoch the device retains, its parent and its counter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Retained {
    /// The retained epoch.
    pub epoch: Epoch,
    /// The epoch its store was derived from; 0 for a first commit.
    pub parent: Epoch,
    /// The counter its state holds.
    pub counter: Counter,
}

impl BootTranscript {
    /// A boot that printed `events` and was killed, asked for no epoch. For tests and
    /// for checkers given hand-made histories.
    #[must_use]
    pub const fn killed(events: Vec<SerialEvent>) -> Self {
        Self {
            events,
            tail: Vec::new(),
            end: BootEnd::Killed,
            stderr: String::new(),
            resume_epoch: None,
        }
    }

    /// The `RETAIN` lines of the boot, in order.
    #[must_use]
    pub fn retained(&self) -> Vec<Retained> {
        self.events
            .iter()
            .filter_map(|event| match event {
                SerialEvent::Retain {
                    epoch,
                    parent,
                    counter,
                } => Some(Retained {
                    epoch: *epoch,
                    parent: *parent,
                    counter: *counter,
                }),
                _ => None,
            })
            .collect()
    }

    /// Whether the boot printed its whole list of retained epochs: after the boot
    /// report it printed a line that comes only after the list, a `TICK`, a `COMMIT` or
    /// a `HALT`. A boot killed while it listed has printed only the oldest epochs.
    #[must_use]
    pub fn listed_all(&self) -> bool {
        self.events
            .iter()
            .skip_while(|event| !event.is_boot_report())
            .any(|event| {
                matches!(
                    event,
                    SerialEvent::Tick(_) | SerialEvent::Commit { .. } | SerialEvent::Halt(_)
                )
            })
    }

    /// The first `RESUME` or `NO VALID CHECKPOINT` of the boot.
    #[must_use]
    pub fn boot_report(&self) -> Option<&SerialEvent> {
        self.events.iter().find(|event| event.is_boot_report())
    }

    /// The `COMMIT` lines of the boot, in order.
    pub fn commits(&self) -> impl Iterator<Item = &SerialEvent> {
        self.events
            .iter()
            .filter(|event| event.kind() == EventKind::Commit)
    }

    /// The `TICK` lines of the boot, in order.
    pub fn ticks(&self) -> impl Iterator<Item = &SerialEvent> {
        self.events
            .iter()
            .filter(|event| event.kind() == EventKind::Tick)
    }

    /// The texts of the diagnostic lines of the boot, in order.
    pub fn diagnostics(&self) -> impl Iterator<Item = &str> {
        self.events.iter().filter_map(|event| match event {
            SerialEvent::Diagnostic(text) => Some(text.as_str()),
            _ => None,
        })
    }

    /// A short rendering for failure messages: how the boot ended, how many events it
    /// had, its first and last few lines, and standard error.
    #[must_use]
    pub fn summary(&self) -> String {
        const SHOWN: usize = 6;
        let mut text = format!("{:?}, {} events:", self.end, self.events.len());
        for (index, event) in self.events.iter().enumerate() {
            if index == SHOWN && self.events.len() > 2 * SHOWN {
                text.push_str(" ...");
            }
            if index < SHOWN || index + SHOWN >= self.events.len() {
                let _ = write!(text, " [{event}]");
            }
        }
        if !self.tail.is_empty() {
            let _ = write!(text, " cut line {:?}", String::from_utf8_lossy(&self.tail));
        }
        if !self.stderr.trim().is_empty() {
            let _ = write!(text, " stderr: {}", self.stderr.trim());
        }
        text
    }
}

/// Where a kill found the checkpoint device, read from the image after the boot.
///
/// A schedule passes whether or not its kills met a commit, so a run reports how many
/// did: a run whose kills all landed between commits has tested less than it seems.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KillLanding {
    /// No commit was in flight: the boot left the image as it found it, or every
    /// checkpoint on it was acknowledged.
    BetweenCommits,
    /// Inside a commit, in its block writes: the boot wrote arena blocks that the root
    /// left on the image does not refer to, and no slot holds a checkpoint that was not
    /// acknowledged or a torn one. The commit was cut before it wrote its root.
    InBlockWrites,
    /// Inside a commit, before its commit point: a slot the boot wrote does not hold a
    /// valid checkpoint.
    BeforeCommitPoint,
    /// After the commit point and before the acknowledgement: the image holds an epoch
    /// later than any the boot reported, listed or acknowledged.
    Unacknowledged,
}

impl KillLanding {
    /// Whether the kill found a commit in flight.
    #[must_use]
    pub const fn in_commit(self) -> bool {
        !matches!(self, Self::BetweenCommits)
    }
}

/// Where the end of `boot` found the image: `before` and `after` are the bytes of the
/// image before and after the boot.
///
/// A commit writes its blocks into the arena before it touches a slot, and only into
/// blocks free in the root it falls back to. So arena blocks that changed and that the
/// root after the boot does not refer to were written by a commit that never wrote its
/// root. A block an acknowledged commit of the boot wrote is referenced by the root
/// after it as long as that commit's epoch is still retained; when a boot committed so
/// often that one of its own epochs aged out, the blocks cannot be told apart and the
/// kill counts as between commits.
///
/// # Errors
///
/// When the two are not images of the same geometry, or a root on the image after the
/// boot is partly a root.
pub fn classify_landing(
    before: &[u8],
    after: &[u8],
    geometry: tardis_slot::Geometry,
    boot: &BootTranscript,
) -> Result<KillLanding> {
    let report = inspect_bytes(after, geometry)?;
    inspect_bytes(before, geometry).context("the image before the boot")?;
    // Both are images of `geometry`, so they have the same length.
    let part = |range: std::ops::Range<u64>| -> Result<std::ops::Range<usize>> {
        Ok(usize::try_from(range.start)?..usize::try_from(range.end)?)
    };
    let (a, b) = (
        part(slot_range(geometry, SlotId::A)?)?,
        part(slot_range(geometry, SlotId::B)?)?,
    );
    let changed = |range: &std::ops::Range<usize>| before[range.clone()] != after[range.clone()];
    let written_and_invalid = |state: SlotState, changed: bool| state.epoch().is_none() && changed;
    if written_and_invalid(report.a, changed(&a)) || written_and_invalid(report.b, changed(&b)) {
        return Ok(KillLanding::BeforeCommitPoint);
    }
    let known = boot
        .events
        .iter()
        .filter_map(|event| match event {
            SerialEvent::Resume { epoch, .. }
            | SerialEvent::Commit { epoch, .. }
            | SerialEvent::Retain { epoch, .. } => Some(*epoch),
            _ => None,
        })
        .max()
        .unwrap_or(Epoch(0));
    let on_image = report.a.epoch().max(report.b.epoch()).unwrap_or(Epoch(0));
    if before != after && on_image > known {
        return Ok(KillLanding::Unacknowledged);
    }
    let entries = root_entries_in(after, geometry)?.unwrap_or_default();
    let oldest = entries.iter().map(|entry| entry.epoch).min();
    let own_epochs_retained = boot.commits().all(|event| match event {
        SerialEvent::Commit { epoch, .. } => oldest.is_some_and(|oldest| *epoch >= oldest),
        _ => true,
    });
    let referenced = blocks_of(&entries);
    let stray = changed_blocks(before, after, geometry)?
        .iter()
        .any(|block| !referenced.contains(block));
    Ok(if stray && own_epochs_retained {
        KillLanding::InBlockWrites
    } else {
        KillLanding::BetweenCommits
    })
}

/// A picture of the guest's display, taken through QMP during a boot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Screendump {
    /// The class of events waited for.
    pub kind: EventKind,
    /// Which event of that class triggers the picture; 1 is the first.
    pub nth: NonZeroU32,
    /// Where QEMU writes the PPM file.
    pub file: PathBuf,
    /// Where QEMU opens its QMP socket for this boot.
    pub socket: PathBuf,
}

/// What to do with one boot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BootRequest {
    /// When the harness kills the machine.
    pub kill: KillPlan,
    /// The clean stop: the kernel prints `HALT` and leaves after acknowledging this
    /// epoch.
    pub halt_after_epoch: Option<Epoch>,
    /// A picture to take on the way.
    pub screendump: Option<Screendump>,
    /// A fault of the checkpoint device during this boot.
    pub disk_fault: Option<DiskFault>,
    /// A file that receives the log of every write and flush request to the image
    /// during this boot, for [`crate::writelog::read_write_log`].
    pub write_log: Option<PathBuf>,
    /// The retained epoch the kernel is asked to resume in place of the newest.
    pub resume_epoch: Option<Epoch>,
}

impl BootRequest {
    /// A boot that the harness kills according to `plan`.
    #[must_use]
    pub const fn kill(plan: KillPlan) -> Self {
        Self {
            kill: plan,
            halt_after_epoch: None,
            screendump: None,
            disk_fault: None,
            write_log: None,
            resume_epoch: None,
        }
    }

    /// A boot that ends by itself: the kernel halts after acknowledging `epoch`.
    #[must_use]
    pub const fn halt_after(epoch: Epoch) -> Self {
        Self {
            kill: KillPlan::Never,
            halt_after_epoch: Some(epoch),
            screendump: None,
            disk_fault: None,
            write_log: None,
            resume_epoch: None,
        }
    }

    /// Asks the kernel to resume `epoch` in place of the newest retained epoch.
    #[must_use]
    pub const fn with_resume_epoch(mut self, epoch: Epoch) -> Self {
        self.resume_epoch = Some(epoch);
        self
    }

    /// Makes the checkpoint device fail during the boot.
    #[must_use]
    pub const fn with_disk_fault(mut self, fault: DiskFault) -> Self {
        self.disk_fault = Some(fault);
        self
    }

    /// Also kills the machine according to `plan`, for a boot that is asked to halt by
    /// itself and must not run on if it does not.
    #[must_use]
    pub const fn with_kill(mut self, plan: KillPlan) -> Self {
        self.kill = plan;
        self
    }

    /// Records every write and flush request to the image in a file at `log`. Not
    /// together with a disk fault.
    #[must_use]
    pub fn with_write_log(mut self, log: impl Into<PathBuf>) -> Self {
        self.write_log = Some(log.into());
        self
    }

    /// Adds a screendump to the boot.
    #[must_use]
    pub fn with_screendump(mut self, screendump: Screendump) -> Self {
        self.screendump = Some(screendump);
        self
    }
}

/// Boots one disk image repeatedly.
#[derive(Clone, Debug)]
pub struct BootSession {
    program: PathBuf,
    iso: PathBuf,
    disk: DiskImage,
    timeout: Duration,
    env: Vec<(String, String)>,
}

impl BootSession {
    /// A session on `disk` with the defaults of the environment: the ISO of
    /// [`default_iso_path`], the QEMU of [`default_qemu_program`], and the timeout of
    /// [`BOOT_TIMEOUT_ENV`].
    #[must_use]
    pub fn new(disk: DiskImage) -> Self {
        Self {
            program: default_qemu_program(),
            iso: default_iso_path(),
            disk,
            timeout: boot_timeout_from(std::env::var(BOOT_TIMEOUT_ENV).ok().as_deref()),
            env: Vec::new(),
        }
    }

    /// Boots `iso` in place of the default ISO.
    #[must_use]
    pub fn iso(mut self, iso: impl Into<PathBuf>) -> Self {
        self.iso = iso.into();
        self
    }

    /// Runs `program` in place of QEMU.
    #[must_use]
    pub fn program(mut self, program: impl Into<PathBuf>) -> Self {
        self.program = program.into();
        self
    }

    /// Gives up on a boot after `timeout`.
    #[must_use]
    pub const fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Sets an environment variable of every machine of the session.
    #[must_use]
    pub fn env(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.env.push((key.into(), value.into()));
        self
    }

    /// The disk image of the session.
    #[must_use]
    pub const fn disk(&self) -> &DiskImage {
        &self.disk
    }

    /// The ISO the session boots.
    #[must_use]
    pub fn iso_path(&self) -> &Path {
        &self.iso
    }

    /// Boots the image once and returns what happened.
    ///
    /// The boot ends when the machine exits: by the kill of the request, or by itself.
    /// Serial output written before a kill is read to its end, so nothing the machine
    /// printed is missing from the transcript.
    ///
    /// # Errors
    ///
    /// When the ISO does not exist, the machine cannot be started, a screendump fails,
    /// or the boot is still running after the session's timeout. The last case kills
    /// the machine and reports what it had printed.
    pub async fn boot(&self, request: &BootRequest) -> Result<BootTranscript> {
        ensure_iso_exists(&self.iso)?;
        let mut config = QemuConfig::new(&self.iso, self.disk.path())
            .program(&self.program)
            .halt_after_epoch(request.halt_after_epoch)
            .resume_epoch(request.resume_epoch)
            .disk_fault(request.disk_fault)
            .write_log(request.write_log.clone())
            .qmp_socket(request.screendump.as_ref().map(|s| s.socket.clone()));
        for (key, value) in &self.env {
            config = config.env(key, value);
        }

        let mut machine = config.spawn()?;
        let start = Instant::now();
        let give_up = start + self.timeout;
        let mut serial = machine.take_serial()?;
        let mut tracker = KillTracker::new(request.kill);
        let mut screendump = request.screendump.as_ref().map(|shot| {
            (
                shot,
                KillTracker::new(KillPlan::at_event(shot.kind, shot.nth)),
            )
        });
        let mut splitter = LineSplitter::new();
        let mut events = Vec::new();
        let mut killed = false;
        let mut timed_out = false;
        let mut buffer = vec![0; 64 * 1024];
        // The last look at the image, while a plan watches it.
        let mut image: Option<Vec<u8>> = None;

        loop {
            let kill_at = if killed {
                None
            } else {
                tracker.deadline().map(|after| start + after)
            };
            tokio::select! {
                biased;
                () = sleep_until_some(kill_at), if kill_at.is_some() => {
                    machine.kill()?;
                    killed = true;
                }
                () = tokio::time::sleep_until(give_up), if !timed_out => {
                    machine.kill()?;
                    timed_out = true;
                }
                () = tokio::time::sleep(DISK_POLL), if !killed && tracker.watches_disk() => {
                    let now = self.disk.read_bytes()?;
                    if image.as_ref().is_some_and(|last| *last != now) {
                        tracker.observe_disk_change(start.elapsed());
                    }
                    image = Some(now);
                }
                read = serial.read(&mut buffer) => {
                    let read = read.context("reading the serial stream")?;
                    if read == 0 {
                        break;
                    }
                    let at = start.elapsed();
                    for event in splitter.push(&buffer[..read]) {
                        tracker.observe(&event, at);
                        if let Some((_, due)) = screendump.as_mut() {
                            due.observe(&event, at);
                        }
                        events.push(event);
                    }
                    if let Some((shot, _)) = screendump.take_if(|(_, due)| due.deadline().is_some()) {
                        QmpClient::connect(&shot.socket).await?.screendump(&shot.file).await?;
                    }
                    if tracker.watches_disk() && image.is_none() {
                        // The watch starts with the image as the awaited event left it.
                        image = Some(self.disk.read_bytes()?);
                    }
                }
            }
        }

        let (status, stderr) = machine.wait().await?;
        let transcript = BootTranscript {
            events,
            tail: splitter.finish(),
            end: if killed || timed_out {
                BootEnd::Killed
            } else {
                BootEnd::Exited(status.code())
            },
            stderr,
            resume_epoch: request.resume_epoch,
        };
        if timed_out {
            bail!(
                "the boot was still running after {} s (set {BOOT_TIMEOUT_ENV} to wait longer); \
                 request {request:?}; it printed: {}",
                self.timeout.as_secs(),
                transcript.summary()
            );
        }
        Ok(transcript)
    }

    /// Carries out a kill schedule, then boots once more to see what the last kill left.
    ///
    /// A boot the schedule sends into the past names the epoch [`past_epoch`] picks from
    /// the root on the image before that boot. The final boot names none and is killed as soon as it printed its boot report. The result has
    /// one transcript per boot, the final one included.
    ///
    /// # Errors
    ///
    /// When a boot fails (see [`BootSession::boot`]).
    pub async fn run_schedule(&self, schedule: &KillSchedule) -> Result<Vec<BootTranscript>> {
        Ok(self.run_schedule_observed(schedule).await?.0)
    }

    /// [`run_schedule`](Self::run_schedule), and where each kill of the schedule found
    /// the image: one [`KillLanding`] per boot of the schedule, none for the final boot.
    ///
    /// # Errors
    ///
    /// When a boot fails (see [`BootSession::boot`]) or the image cannot be read.
    pub async fn run_schedule_observed(
        &self,
        schedule: &KillSchedule,
    ) -> Result<(Vec<BootTranscript>, Vec<KillLanding>)> {
        let mut transcripts = Vec::with_capacity(schedule.boots.len() + 1);
        let mut landings = Vec::with_capacity(schedule.boots.len());
        let last = KillPlan::at_first(EventKind::BootReport);
        let mut before = self.disk.read_bytes()?;
        for (boot, plan) in schedule.boots.iter().chain([&last]).enumerate() {
            let mut request = BootRequest::kill(*plan);
            if let Some(depth) = schedule.past_depth(boot) {
                let retained: Vec<Epoch> = self
                    .disk
                    .root_entries()?
                    .unwrap_or_default()
                    .iter()
                    .map(|entry| entry.epoch)
                    .collect();
                request = request.with_resume_epoch(past_epoch(depth, &retained));
            }
            let transcript = self
                .boot(&request)
                .await
                .with_context(|| format!("boot {boot} of schedule [{schedule}]"))?;
            if boot < schedule.boots.len() {
                let after = self.disk.read_bytes()?;
                landings.push(classify_landing(
                    &before,
                    &after,
                    self.disk.geometry(),
                    &transcript,
                )?);
                before = after;
            }
            transcripts.push(transcript);
        }
        Ok((transcripts, landings))
    }
}

/// Sleeps until `deadline`; never completes for `None`.
async fn sleep_until_some(deadline: Option<Instant>) {
    match deadline {
        Some(deadline) => tokio::time::sleep_until(deadline).await,
        None => std::future::pending().await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::serial::Counter;

    fn transcript(events: Vec<SerialEvent>) -> BootTranscript {
        BootTranscript::killed(events)
    }

    #[test]
    fn the_timeout_follows_the_environment_value() {
        assert_eq!(boot_timeout_from(None), DEFAULT_BOOT_TIMEOUT);
        assert_eq!(boot_timeout_from(Some("")), DEFAULT_BOOT_TIMEOUT);
        assert_eq!(boot_timeout_from(Some("soon")), DEFAULT_BOOT_TIMEOUT);
        assert_eq!(boot_timeout_from(Some(" 45\n")), Duration::from_secs(45));
    }

    #[test]
    fn a_transcript_answers_questions_about_its_events() {
        let boot = transcript(vec![
            SerialEvent::Diagnostic("hello".to_owned()),
            SerialEvent::NoValidCheckpoint,
            SerialEvent::Tick(Counter(1)),
            SerialEvent::Commit {
                epoch: Epoch(1),
                counter: Counter(1),
            },
            SerialEvent::Tick(Counter(2)),
        ]);
        assert_eq!(boot.boot_report(), Some(&SerialEvent::NoValidCheckpoint));
        assert_eq!(boot.commits().count(), 1);
        assert_eq!(boot.ticks().count(), 2);
        assert_eq!(boot.diagnostics().collect::<Vec<_>>(), ["hello"]);
        assert_eq!(transcript(Vec::new()).boot_report(), None);
    }

    #[test]
    fn a_kill_is_classified_by_what_it_left_on_the_image() {
        use tardis_slot::{commit_exec, CellId, CheckpointImage};

        use crate::image::{Damage, FileDevice, Region, DEFAULT_GEOMETRY};

        let dir = tempfile::tempdir().unwrap();
        let disk = DiskImage::create_blank(dir.path().join("disk.img"), DEFAULT_GEOMETRY).unwrap();
        let commit = |epoch: u64| {
            let image = CheckpointImage {
                epoch: Epoch(epoch),
                cells: vec![(CellId(0), vec![epoch.to_le_bytes()[0]; 700])],
            };
            commit_exec(&mut FileDevice::open(disk.path()).unwrap(), &image).unwrap();
            disk.read_bytes().unwrap()
        };
        let blank = disk.read_bytes().unwrap();
        let epoch_1 = commit(1);
        let epoch_2 = commit(2);
        let landing = |before: &[u8], after: &[u8], events: Vec<SerialEvent>| {
            classify_landing(before, after, DEFAULT_GEOMETRY, &transcript(events)).unwrap()
        };
        let fresh = SerialEvent::NoValidCheckpoint;
        let ack = |epoch: u64| SerialEvent::Commit {
            epoch: Epoch(epoch),
            counter: Counter(epoch),
        };
        let resume = |epoch: u64| SerialEvent::Resume {
            epoch: Epoch(epoch),
            counter: Counter(epoch),
        };

        // Nothing written, or everything written was acknowledged.
        assert_eq!(landing(&blank, &blank, vec![]), KillLanding::BetweenCommits);
        assert_eq!(
            landing(&blank, &epoch_1, vec![fresh.clone(), ack(1)]),
            KillLanding::BetweenCommits
        );
        assert_eq!(
            landing(&epoch_1, &epoch_1, vec![resume(1)]),
            KillLanding::BetweenCommits
        );
        // The header is on the image and the boot did not print COMMIT for it.
        assert_eq!(
            landing(&blank, &epoch_1, vec![fresh.clone()]),
            KillLanding::Unacknowledged
        );
        assert_eq!(
            landing(&epoch_1, &epoch_2, vec![resume(1)]),
            KillLanding::Unacknowledged
        );
        // The payload of the first commit is on the image, its header is not.
        disk.corrupt(SlotId::A, Region::Header, Damage::Zero)
            .unwrap();
        let cut = disk.read_bytes().unwrap();
        assert_eq!(
            landing(&blank, &cut, vec![fresh]),
            KillLanding::BeforeCommitPoint
        );
        // The same image met again by a boot that wrote nothing.
        assert_eq!(
            landing(&cut, &cut, vec![resume(2)]),
            KillLanding::BetweenCommits
        );
        // A slot left invalid by an earlier boot does not count for a later commit
        // that was acknowledged in the other slot.
        assert_eq!(
            landing(&epoch_1, &epoch_2, vec![resume(1), ack(2)]),
            KillLanding::BetweenCommits
        );

        // Blocks in the arena and both slots as they were: a commit cut in its block
        // writes.
        let mut blocks = epoch_2.clone();
        let arena = crate::image::arena_range(DEFAULT_GEOMETRY).unwrap();
        blocks[usize::try_from(arena.start).unwrap()] ^= 1;
        assert_eq!(
            landing(&epoch_2, &blocks, vec![resume(2)]),
            KillLanding::InBlockWrites
        );
        assert!(KillLanding::InBlockWrites.in_commit());
        assert!(!KillLanding::BetweenCommits.in_commit());

        let boot = transcript(vec![]);
        assert!(classify_landing(&blank[1..], &blank, DEFAULT_GEOMETRY, &boot).is_err());
        assert!(classify_landing(&blank, &blank[1..], DEFAULT_GEOMETRY, &boot).is_err());
    }

    #[test]
    fn a_summary_shows_both_ends_of_a_long_boot() {
        let mut boot = transcript((0..20).map(|c| SerialEvent::Tick(Counter(c))).collect());
        boot.tail = b"TIC".to_vec();
        boot.stderr = "qemu: warning\n".to_owned();
        assert_eq!(
            boot.summary(),
            "Killed, 20 events: [TICK 0] [TICK 1] [TICK 2] [TICK 3] [TICK 4] [TICK 5] ... \
             [TICK 14] [TICK 15] [TICK 16] [TICK 17] [TICK 18] [TICK 19] cut line \"TIC\" \
             stderr: qemu: warning"
        );
        let short = BootTranscript {
            end: BootEnd::Exited(Some(33)),
            ..transcript(vec![SerialEvent::Halt(Epoch(2))])
        };
        assert_eq!(short.summary(), "Exited(Some(33)), 1 events: [HALT 2]");
    }

    #[test]
    fn requests_are_built_for_kills_and_clean_stops() {
        let kill = BootRequest::kill(KillPlan::at_first(EventKind::Tick));
        assert_eq!(kill.halt_after_epoch, None);
        let halt = BootRequest::halt_after(Epoch(3));
        assert_eq!(
            (halt.kill, halt.halt_after_epoch),
            (KillPlan::Never, Some(Epoch(3)))
        );
        let shot = Screendump {
            kind: EventKind::Tick,
            nth: NonZeroU32::MIN,
            file: "/tmp/a.ppm".into(),
            socket: "/tmp/q.sock".into(),
        };
        assert_eq!(halt.disk_fault, None);
        assert_eq!(
            halt.clone()
                .with_disk_fault(DiskFault::FlushFails)
                .disk_fault,
            Some(DiskFault::FlushFails)
        );
        assert_eq!(
            halt.clone().with_write_log("/tmp/d.log").write_log,
            Some(PathBuf::from("/tmp/d.log"))
        );
        let plan = KillPlan::at_first(EventKind::Commit);
        let guarded = halt.clone().with_kill(plan);
        assert_eq!(
            (guarded.kill, guarded.halt_after_epoch),
            (plan, Some(Epoch(3)))
        );
        assert_eq!(halt.with_screendump(shot.clone()).screendump, Some(shot));
    }
}

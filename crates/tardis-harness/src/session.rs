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
use tardis_slot::Epoch;
use tokio::io::AsyncReadExt;
use tokio::time::Instant;

use crate::image::DiskImage;
use crate::kill::{KillPlan, KillSchedule, KillTracker};
use crate::qemu::{
    default_iso_path, default_qemu_program, ensure_iso_exists, DiskFault, QemuConfig,
};
use crate::qmp::QmpClient;
use crate::serial::{EventKind, LineSplitter, SerialEvent};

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
}

impl BootTranscript {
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
        }
    }

    /// Makes the checkpoint device fail during the boot.
    #[must_use]
    pub const fn with_disk_fault(mut self, fault: DiskFault) -> Self {
        self.disk_fault = Some(fault);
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
            .disk_fault(request.disk_fault)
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
    /// The final boot is killed as soon as it printed its boot report. The result has
    /// one transcript per boot, the final one included.
    ///
    /// # Errors
    ///
    /// When a boot fails (see [`BootSession::boot`]).
    pub async fn run_schedule(&self, schedule: &KillSchedule) -> Result<Vec<BootTranscript>> {
        let mut transcripts = Vec::with_capacity(schedule.boots.len() + 1);
        let last = KillPlan::at_first(EventKind::BootReport);
        for (boot, plan) in schedule.boots.iter().chain([&last]).enumerate() {
            let transcript = self
                .boot(&BootRequest::kill(*plan))
                .await
                .with_context(|| format!("boot {boot} of schedule [{schedule}]"))?;
            transcripts.push(transcript);
        }
        Ok(transcripts)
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
        BootTranscript {
            events,
            tail: Vec::new(),
            end: BootEnd::Killed,
            stderr: String::new(),
        }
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
        assert_eq!(halt.with_screendump(shot.clone()).screendump, Some(shot));
    }
}

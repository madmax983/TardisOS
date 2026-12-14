//! The model machine: a host program that stands in for QEMU and the kernel.
//!
//! It takes the command line the harness gives QEMU, finds the disk image and the
//! `halt_after_epoch` knob in it, and then behaves as the serial contract says a kernel
//! must: it recovers with `recover_exec`, reports, counts with `TICK` lines, commits
//! with `commit_exec` and acknowledges with `COMMIT`. Its "machine steps" are ticks.
//! Its checkpoints are Milestone 0's, not roots of `tardis-epoch`; it prints no
//! `RETAIN` line and has no `resume_epoch` knob. A commit writes one arena block of
//! zeros and flushes before `commit_exec`, so that its flushes are numbered as the
//! kernel's are.
//!
//! It exists so that the harness and the QEMU test scenarios can be tested without QEMU
//! and before a kernel exists (`tests/model`). It is not a simulation of the kernel:
//! nothing here says anything about the kernel's correctness.
//!
//! A [`DiskFault`] in the command line (a `blkdebug:` drive) makes flushes of the model's
//! device fail as QEMU would make them fail. A commit that fails is reported with a
//! `# COMMIT FAILED` line and not acknowledged; the next commit asks for the epoch after
//! the one the device holds by then.
//!
//! A write log in the command line (a `blklogwrites` drive) makes the model record every
//! write and flush of its device in the file QEMU would write.
//!
//! A [`ModelFault`] makes the model break the contract on purpose, which shows that the
//! checkers and scenarios notice.
use std::ffi::OsString;
use std::io::Write;
use std::num::NonZeroU64;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{bail, ensure, Context, Result};
use tardis_epoch::BLOCK_SECTORS;
use tardis_slot::codec::SECTOR_SIZE;
use tardis_slot::{
    commit_exec, recover_exec, BlockDevice, CellId, CheckpointImage, DevError, Epoch, Geometry, Lba,
};

use crate::check::{COMMIT_FAILED, PANIC};
use crate::image::{DiskImage, FileDevice};
use crate::qemu::{parse_disk_file, DiskFault, HALT_AFTER_EPOCH_FW_CFG};
use crate::serial::{Counter, SerialEvent};
use crate::writelog::WriteLogWriter;

/// Environment variable: ticks between two commits of the model. Default 20.
pub const MODEL_INTERVAL_ENV: &str = "TARDIS_MODEL_N";

/// Environment variable: microseconds the model sleeps after each tick. Default 200.
pub const MODEL_TICK_MICROS_ENV: &str = "TARDIS_MODEL_TICK_MICROS";

/// Environment variable: microseconds the model sleeps before each sector write of a
/// commit. Default 0. With a pause, a commit lasts long enough for a kill to land in it.
pub const MODEL_WRITE_MICROS_ENV: &str = "TARDIS_MODEL_WRITE_MICROS";

/// Environment variable: the name of a [`ModelFault`].
///
/// One of `forget-checkpoint`, `early-ack`, `ack-failed-commit`, `retry-same-epoch`,
/// `die-on-resume`, `unexplained-fresh-start`, `halt-at-exact-epoch` and
/// `boot-writes-sector-0`.
pub const MODEL_FAULT_ENV: &str = "TARDIS_MODEL_FAULT";

/// The exit code after `HALT`, as the `isa-debug-exit` device produces for the value
/// `0x10`: `(0x10 << 1) | 1`.
pub const HALT_EXIT_CODE: u8 = 33;

/// How long a model with [`ModelFault::EarlyAck`] waits between printing `COMMIT` and
/// committing.
const EARLY_ACK_GAP: Duration = Duration::from_millis(300);

/// Bytes in the second cell of the model's store, which stands for a page of the task.
const PAGE_BYTES: usize = 4096;

/// A way for the model to break the serial contract.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModelFault {
    /// At boot, ignore a valid checkpoint: print `NO VALID CHECKPOINT` and count from 0.
    ForgetCheckpoint,
    /// Print `COMMIT` before the commit is made, and commit a moment later.
    EarlyAck,
    /// Print `COMMIT` for a commit although the device failed it.
    AckFailedCommit,
    /// After a failed commit, ask for the same epoch again without looking at the
    /// device. When the failed commit left its checkpoint there, every later commit is
    /// refused.
    RetrySameEpoch,
    /// At boot, when the device holds a checkpoint: print a `# PANIC` line and leave
    /// with an error, without a boot report.
    DieOnResume,
    /// After `NO VALID CHECKPOINT`, say neither `blank` nor `damaged`.
    UnexplainedFreshStart,
    /// Halt only after acknowledging exactly the epoch of the halt knob. When a failed
    /// commit made the acknowledgements skip that epoch, the model never halts.
    HaltAtExactEpoch,
    /// At boot, before anything else, read sector 0 of the device and write the same
    /// bytes back, as a bootloader that probes its disks by writing does. The image
    /// does not change; slot A's header sector was still written outside a commit.
    BootWritesSectorZero,
    /// On a device that failed nothing, at every commit whose epoch would be even:
    /// print a `# COMMIT FAILED` line for that epoch, then commit and acknowledge the
    /// epoch two after it. No acknowledged checkpoint is lost; the machine claims
    /// failures that did not happen and its epochs jump further than a failure allows.
    SpuriousCommitFailure,
}

/// How the model is run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelConfig {
    /// The disk image.
    pub disk: PathBuf,
    /// Stop after the first acknowledged commit whose epoch is this one or later.
    pub halt_after_epoch: Option<Epoch>,
    /// Ticks between two commits, counted from boot.
    pub interval: NonZeroU64,
    /// The pause after each tick.
    pub tick_pause: Duration,
    /// The pause before each sector write.
    pub write_pause: Duration,
    /// The fault to exhibit.
    pub fault: Option<ModelFault>,
    /// The fault of the checkpoint device.
    pub disk_fault: Option<DiskFault>,
    /// The file that receives the log of the device's write and flush requests.
    pub write_log: Option<PathBuf>,
    /// Stop after this many ticks. A real machine has no such limit; tests that run
    /// the model in their own process do.
    pub max_ticks: Option<u64>,
}

/// Why [`run`] returned.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModelExit {
    /// `HALT` was printed for this epoch.
    Halted(Epoch),
    /// [`ModelConfig::max_ticks`] was reached.
    OutOfTicks,
}

/// The value of `key` in a QEMU option list such as `file=a,,b,format=raw`, with
/// doubled commas undone.
fn option_value(list: &str, key: &str) -> Option<String> {
    let mut rest = list;
    loop {
        let (name, after) = rest.split_once('=')?;
        // The value ends at the first comma that is not doubled.
        let mut value = String::new();
        let mut chars = after.chars().peekable();
        let mut consumed = 0;
        while let Some(c) = chars.next() {
            consumed += c.len_utf8();
            if c == ',' {
                if chars.peek() == Some(&',') {
                    chars.next();
                    consumed += 1;
                } else {
                    break;
                }
            }
            value.push(c);
        }
        if name == key {
            return Some(value);
        }
        rest = &after[consumed..];
    }
}

impl ModelConfig {
    /// Reads the configuration from a QEMU command line of the harness and from the
    /// environment, looked up through `env`.
    ///
    /// # Errors
    ///
    /// When the command line names no `disk0` drive, or a value does not parse.
    pub fn from_command_line(
        args: &[OsString],
        env: impl Fn(&str) -> Option<String>,
    ) -> Result<Self> {
        let args: Vec<String> = args
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        let values_of = |flag: &'static str| {
            args.windows(2)
                .filter(move |pair| pair[0] == flag)
                .map(|pair| pair[1].as_str())
        };

        let no_disk = "the command line has no -drive with id=disk0 and a file";
        let drive = values_of("-drive")
            .find(|drive| option_value(drive, "id").as_deref() == Some("disk0"))
            .context(no_disk)?;
        let (disk, disk_fault, write_log) =
            if option_value(drive, "driver").as_deref() == Some("blklogwrites") {
                let image = option_value(drive, "file.filename").context(no_disk)?;
                let log = option_value(drive, "log.filename")
                    .context("the blklogwrites drive names no log file")?;
                (PathBuf::from(image), None, Some(PathBuf::from(log)))
            } else {
                let file = option_value(drive, "file").context(no_disk)?;
                let (disk, disk_fault) = parse_disk_file(&file)?;
                (disk, disk_fault, None)
            };
        let halt_after_epoch = values_of("-fw_cfg")
            .find(|item| option_value(item, "name").as_deref() == Some(HALT_AFTER_EPOCH_FW_CFG))
            .map(|item| {
                option_value(item, "string")
                    .and_then(|text| text.parse().ok())
                    .map(Epoch)
                    .with_context(|| format!("bad halt_after_epoch item {item:?}"))
            })
            .transpose()?;

        let number = |name: &str, default: u64| {
            env(name).map_or(Ok(default), |text| {
                text.parse::<u64>()
                    .with_context(|| format!("{name}={text:?} is not a number"))
            })
        };
        let interval = NonZeroU64::new(number(MODEL_INTERVAL_ENV, 20)?)
            .with_context(|| format!("{MODEL_INTERVAL_ENV} must not be 0"))?;
        let tick_pause = Duration::from_micros(number(MODEL_TICK_MICROS_ENV, 200)?);
        let write_pause = Duration::from_micros(number(MODEL_WRITE_MICROS_ENV, 0)?);
        let fault = match env(MODEL_FAULT_ENV).as_deref() {
            None | Some("") => None,
            Some("forget-checkpoint") => Some(ModelFault::ForgetCheckpoint),
            Some("early-ack") => Some(ModelFault::EarlyAck),
            Some("ack-failed-commit") => Some(ModelFault::AckFailedCommit),
            Some("retry-same-epoch") => Some(ModelFault::RetrySameEpoch),
            Some("die-on-resume") => Some(ModelFault::DieOnResume),
            Some("unexplained-fresh-start") => Some(ModelFault::UnexplainedFreshStart),
            Some("halt-at-exact-epoch") => Some(ModelFault::HaltAtExactEpoch),
            Some("boot-writes-sector-0") => Some(ModelFault::BootWritesSectorZero),
            Some("spurious-commit-failure") => Some(ModelFault::SpuriousCommitFailure),
            Some(other) => bail!("{MODEL_FAULT_ENV}={other:?} names no fault"),
        };
        Ok(Self {
            disk,
            halt_after_epoch,
            interval,
            tick_pause,
            write_pause,
            fault,
            disk_fault,
            write_log,
            max_ticks: None,
        })
    }
}

impl ModelConfig {
    /// Whether the model halts after acknowledging `acknowledged`: when its epoch is the
    /// halt knob's or later. The knob's epoch itself may have been skipped after a
    /// failed commit, which a model with [`ModelFault::HaltAtExactEpoch`] ignores.
    fn halt_is_due(&self, acknowledged: Epoch) -> bool {
        self.halt_after_epoch.is_some_and(|halt_after| {
            if self.fault == Some(ModelFault::HaltAtExactEpoch) {
                acknowledged == halt_after
            } else {
                acknowledged >= halt_after
            }
        })
    }
}

/// The checkpoint of the model at `counter`: the counter cell, and a page derived from
/// the counter.
fn checkpoint(epoch: Epoch, counter: Counter) -> CheckpointImage {
    CheckpointImage {
        epoch,
        cells: vec![
            (CellId(0), counter.0.to_le_bytes().to_vec()),
            (CellId(1), page_of(counter)),
        ],
    }
}

/// The page of the model's checkpoint at `counter`: the counter's bytes, repeated.
fn page_of(counter: Counter) -> Vec<u8> {
    counter
        .0
        .to_le_bytes()
        .iter()
        .copied()
        .cycle()
        .take(PAGE_BYTES)
        .collect()
}

/// One commit of the model, with the flushes of a commit of the kernel.
///
/// The kernel's commits (`tardis_epoch::commit_epoch`) write the changed cells into
/// arena blocks and flush before they write the root, so a commit asks for a flush with
/// something to flush before the two of `commit_exec`. The model writes zeros over the
/// first arena block and flushes. Its checkpoints are not roots and refer to no arena
/// block, and the block stays as a blank image has it, so the write changes no byte:
/// a kill or a look at the image sees only the slots change, as before. The write log
/// records it, and the flushes that reach the image are counted as the kernel's are:
/// 1 after the block, 2 after the payload, 3 the final flush.
///
/// # Errors
///
/// When the device has no arena block after its slots, and when a request fails.
fn commit(device: &mut ModelDevice, epoch: Epoch, counter: Counter) -> Result<()> {
    let geometry = device.geometry();
    ensure!(
        geometry.arena_sectors >= BLOCK_SECTORS,
        "the arena has {} sectors, fewer than a block",
        geometry.arena_sectors
    );
    let first = 2 * geometry.slot_sectors;
    for lba in first..first + BLOCK_SECTORS {
        device
            .write_sector(Lba(lba), &[0; SECTOR_SIZE])
            .context("writing the block")?;
    }
    device.flush().context("flushing the block")?;
    commit_exec(device, &checkpoint(epoch, counter))?;
    Ok(())
}

/// The counter in a recovered checkpoint of the model.
fn counter_of(image: &CheckpointImage) -> Result<Counter> {
    let cell = image
        .cells
        .iter()
        .find(|(id, _)| *id == CellId(0))
        .map(|(_, value)| value.as_slice())
        .context("the checkpoint has no counter cell")?;
    let bytes = <[u8; 8]>::try_from(cell).context("the counter cell is not 8 bytes")?;
    Ok(Counter(u64::from_le_bytes(bytes)))
}

/// Prints one line and flushes it, so that a kill loses nothing that was printed.
fn print(serial: &mut impl Write, event: &SerialEvent) -> Result<()> {
    serial
        .write_all(format!("{event}\n").as_bytes())
        .and_then(|()| serial.flush())
        .context("writing the serial stream")
}

/// The image file with the [`DiskFault`] of the boot: flushes fail as the fault says.
struct ModelDevice {
    file: FileDevice,
    fault: Option<DiskFault>,
    /// Flushes that reached the image so far.
    flushes: u64,
    /// Whether a sector was written since the last flush that succeeded. As with QEMU,
    /// a flush with nothing to flush is answered without reaching the image: it is not
    /// counted, cannot fail and is not recorded.
    dirty: bool,
    /// The pause before each sector write.
    write_pause: Duration,
    /// Where requests are recorded.
    log: Option<WriteLogWriter>,
}

impl ModelDevice {
    /// Opens the image of `config`, starts its write log, and does what a
    /// [`ModelFault::BootWritesSectorZero`] does before the model looks at the device.
    fn open(config: &ModelConfig) -> Result<Self> {
        let mut device = Self {
            file: FileDevice::open(&config.disk)?,
            fault: config.disk_fault,
            flushes: 0,
            dirty: false,
            write_pause: config.write_pause,
            log: config
                .write_log
                .as_deref()
                .map(WriteLogWriter::create)
                .transpose()?,
        };
        if config.fault == Some(ModelFault::BootWritesSectorZero) {
            let sector = device.read_sector(Lba(0)).context("probing sector 0")?;
            device
                .write_sector(Lba(0), &sector)
                .context("probing sector 0")?;
        }
        Ok(device)
    }
}

impl BlockDevice for ModelDevice {
    fn geometry(&self) -> Geometry {
        self.file.geometry()
    }

    fn read_sector(&mut self, lba: Lba) -> Result<[u8; SECTOR_SIZE], DevError> {
        self.file.read_sector(lba)
    }

    fn write_sector(&mut self, lba: Lba, data: &[u8; SECTOR_SIZE]) -> Result<(), DevError> {
        if !self.write_pause.is_zero() {
            std::thread::sleep(self.write_pause);
        }
        if let Some(log) = self.log.as_mut() {
            log.log_write(lba, data).map_err(|_| DevError::Io)?;
        }
        self.dirty = true;
        self.file.write_sector(lba, data)
    }

    fn flush(&mut self) -> Result<(), DevError> {
        if !self.dirty {
            return Ok(());
        }
        self.flushes += 1;
        if let Some(log) = self.log.as_mut() {
            log.log_flush().map_err(|_| DevError::Io)?;
        }
        if self
            .fault
            .is_some_and(|fault| fault.fails_flush(self.flushes))
        {
            return Err(DevError::Io);
        }
        self.file.flush()?;
        self.dirty = false;
        Ok(())
    }
}

/// Runs the model until it halts or runs out of ticks. Serial output goes to `serial`.
///
/// # Errors
///
/// When the image cannot be used or the serial stream cannot be written, and for
/// [`ModelFault::DieOnResume`].
pub fn run(config: &ModelConfig, serial: &mut impl Write) -> Result<ModelExit> {
    // Blank means that every sector is zero, as the kernel reads it.
    let all_zero = DiskImage::open(&config.disk)?
        .read_bytes()?
        .iter()
        .all(|byte| *byte == 0);
    let mut device = ModelDevice::open(config)?;
    let recovered = recover_exec(&mut device).context("recovering")?;
    if recovered.is_some() && config.fault == Some(ModelFault::DieOnResume) {
        let text = format!("{PANIC} the model dies when it finds a checkpoint");
        print(serial, &SerialEvent::Diagnostic(text))?;
        bail!("the model dies when it finds a checkpoint");
    }

    let (mut epoch, mut counter) = match &recovered {
        Some((_, image)) => (image.epoch, counter_of(image)?),
        None => (Epoch(0), Counter(0)),
    };
    if recovered.is_some() && config.fault != Some(ModelFault::ForgetCheckpoint) {
        print(serial, &SerialEvent::Resume { epoch, counter })?;
    } else {
        counter = Counter(0);
        print(serial, &SerialEvent::NoValidCheckpoint)?;
        let looked = if config.fault == Some(ModelFault::UnexplainedFreshStart) {
            "uncommitted"
        } else if all_zero {
            "blank"
        } else {
            "damaged"
        };
        let text = format!("checkpoint device looked {looked}");
        print(serial, &SerialEvent::Diagnostic(text))?;
    }

    let mut ticks = 0;
    // Whether a commit failed since the last one that succeeded.
    let mut uncertain = false;
    loop {
        if config.max_ticks.is_some_and(|max| ticks >= max) {
            return Ok(ModelExit::OutOfTicks);
        }
        // The line is complete before the counter is stored, so a recovered counter
        // was always reported by a TICK.
        let next = Counter(counter.0 + 1);
        print(serial, &SerialEvent::Tick(next))?;
        counter = next;
        ticks += 1;
        std::thread::sleep(config.tick_pause);

        if ticks % config.interval.get() != 0 {
            continue;
        }
        // After a failed commit the device may hold the checkpoint that was not
        // acknowledged; the next epoch is the one after what the device holds now.
        let mut base = epoch;
        if uncertain && config.fault != Some(ModelFault::RetrySameEpoch) {
            match recover_exec(&mut device) {
                Ok(found) => base = found.map_or(epoch, |(_, image)| image.epoch.max(epoch)),
                Err(error) => {
                    let text = format!("{COMMIT_FAILED} counter {counter}: {error}");
                    print(serial, &SerialEvent::Diagnostic(text))?;
                    continue;
                }
            }
        }
        let mut next = Epoch(base.0 + 1);
        if config.fault == Some(ModelFault::SpuriousCommitFailure) && next.0.is_multiple_of(2) {
            let text = format!("{COMMIT_FAILED} epoch {next} counter {counter}: nothing failed");
            print(serial, &SerialEvent::Diagnostic(text))?;
            next = Epoch(next.0 + 2);
        }
        let acknowledgement = SerialEvent::Commit {
            epoch: next,
            counter,
        };
        let early = config.fault == Some(ModelFault::EarlyAck);
        if early {
            print(serial, &acknowledgement)?;
            std::thread::sleep(EARLY_ACK_GAP);
        }
        let committed = commit(&mut device, next, counter);
        let acknowledged = committed.is_ok() || config.fault == Some(ModelFault::AckFailedCommit);
        if acknowledged && !early {
            print(serial, &acknowledgement)?;
        }
        match committed {
            Ok(()) => {
                epoch = next;
                uncertain = false;
            }
            Err(error) => {
                let text = format!("{COMMIT_FAILED} epoch {next} counter {counter}: {error}");
                print(serial, &SerialEvent::Diagnostic(text))?;
                uncertain = true;
            }
        }
        if !acknowledged {
            continue;
        }
        if config.halt_is_due(next) {
            print(serial, &SerialEvent::Halt(next))?;
            return Ok(ModelExit::Halted(next));
        }
    }
}

#[cfg(test)]
mod tests {
    use tardis_slot::SlotId;

    use super::*;
    use crate::image::{Damage, Region, DEFAULT_GEOMETRY};
    use crate::qemu::QemuConfig;
    use crate::serial::LineSplitter;

    fn config(disk: &DiskImage) -> ModelConfig {
        ModelConfig {
            disk: disk.path().to_owned(),
            halt_after_epoch: None,
            interval: NonZeroU64::new(3).unwrap(),
            tick_pause: Duration::ZERO,
            write_pause: Duration::ZERO,
            fault: None,
            disk_fault: None,
            write_log: None,
            max_ticks: None,
        }
    }

    fn blank() -> (tempfile::TempDir, DiskImage) {
        let dir = tempfile::tempdir().unwrap();
        let image = DiskImage::create_blank(dir.path().join("disk.img"), DEFAULT_GEOMETRY).unwrap();
        (dir, image)
    }

    /// Runs the model in this process and returns its exit and the lines it printed.
    fn run_model(config: &ModelConfig) -> (ModelExit, Vec<String>) {
        let mut serial = Vec::new();
        let exit = run(config, &mut serial).unwrap();
        let mut splitter = LineSplitter::new();
        let lines = splitter
            .push(&serial)
            .iter()
            .map(ToString::to_string)
            .collect();
        assert!(splitter.finish().is_empty());
        (exit, lines)
    }

    #[test]
    fn the_model_reads_the_command_line_of_the_harness() {
        let args = QemuConfig::new("/tmp/t,x.iso", "/tmp/my,disk.img")
            .halt_after_epoch(Some(Epoch(5)))
            .args();
        let config = ModelConfig::from_command_line(&args, |_| None).unwrap();
        assert_eq!(config.disk, PathBuf::from("/tmp/my,disk.img"));
        assert_eq!(config.halt_after_epoch, Some(Epoch(5)));
        assert_eq!(config.interval.get(), 20);
        assert_eq!(config.tick_pause, Duration::from_micros(200));
        assert_eq!((config.fault, config.max_ticks), (None, None));

        let args = QemuConfig::new("/tmp/t.iso", "/tmp/d.img").args();
        let env = |name: &str| {
            Some(
                match name {
                    MODEL_INTERVAL_ENV => "7",
                    MODEL_TICK_MICROS_ENV => "0",
                    MODEL_WRITE_MICROS_ENV => "1500",
                    _ => "early-ack",
                }
                .to_owned(),
            )
        };
        let config = ModelConfig::from_command_line(&args, env).unwrap();
        assert_eq!(config.halt_after_epoch, None);
        assert_eq!(config.interval.get(), 7);
        assert_eq!(config.tick_pause, Duration::ZERO);
        assert_eq!(config.write_pause, Duration::from_micros(1500));
        assert_eq!(config.fault, Some(ModelFault::EarlyAck));
        let forget = |name: &str| (name == MODEL_FAULT_ENV).then(|| "forget-checkpoint".to_owned());
        let config = ModelConfig::from_command_line(&args, forget).unwrap();
        assert_eq!(config.fault, Some(ModelFault::ForgetCheckpoint));
        let exact =
            |name: &str| (name == MODEL_FAULT_ENV).then(|| "halt-at-exact-epoch".to_owned());
        let config = ModelConfig::from_command_line(&args, exact).unwrap();
        assert_eq!(config.fault, Some(ModelFault::HaltAtExactEpoch));
        let probe =
            |name: &str| (name == MODEL_FAULT_ENV).then(|| "boot-writes-sector-0".to_owned());
        let config = ModelConfig::from_command_line(&args, probe).unwrap();
        assert_eq!(config.fault, Some(ModelFault::BootWritesSectorZero));
        let empty = |name: &str| (name == MODEL_FAULT_ENV).then(String::new);
        assert_eq!(
            ModelConfig::from_command_line(&args, empty).unwrap().fault,
            None
        );
    }

    #[test]
    fn bad_command_lines_and_values_are_refused() {
        let good = QemuConfig::new("/tmp/t.iso", "/tmp/d.img").args();
        let os = |args: &[&str]| args.iter().map(OsString::from).collect::<Vec<_>>();
        assert!(
            ModelConfig::from_command_line(&os(&["-drive", "file=x,id=cd"]), |_| None).is_err()
        );
        assert!(ModelConfig::from_command_line(&os(&["-drive", "id=disk0"]), |_| None).is_err());
        assert!(ModelConfig::from_command_line(&[], |_| None).is_err());
        let mut bad_knob = good.clone();
        bad_knob.extend(os(&[
            "-fw_cfg",
            "name=opt/tardis/halt_after_epoch,string=soon",
        ]));
        assert!(ModelConfig::from_command_line(&bad_knob, |_| None).is_err());
        let mut other_item = good.clone();
        other_item.extend(os(&["-fw_cfg", "name=opt/other,string=1"]));
        let config = ModelConfig::from_command_line(&other_item, |_| None).unwrap();
        assert_eq!(config.halt_after_epoch, None);
        for (name, value) in [
            (MODEL_INTERVAL_ENV, "0"),
            (MODEL_INTERVAL_ENV, "many"),
            (MODEL_TICK_MICROS_ENV, "-1"),
            (MODEL_FAULT_ENV, "explode"),
        ] {
            let env = |asked: &str| (asked == name).then(|| value.to_owned());
            assert!(
                ModelConfig::from_command_line(&good, env).is_err(),
                "{name}={value}"
            );
        }
    }

    #[test]
    fn option_lists_are_split_at_single_commas() {
        assert_eq!(
            option_value("file=a,,b,id=x", "file").as_deref(),
            Some("a,b")
        );
        assert_eq!(option_value("file=a,,b,id=x", "id").as_deref(), Some("x"));
        assert_eq!(option_value("file=a,id=x", "format"), None);
        assert_eq!(option_value("noequals", "file"), None);
        assert_eq!(option_value("file=end,,", "file").as_deref(), Some("end,"));
    }

    #[test]
    fn a_first_boot_counts_commits_and_halts() {
        let (_dir, disk) = blank();
        let mut config = config(&disk);
        config.halt_after_epoch = Some(Epoch(2));
        let (exit, lines) = run_model(&config);
        assert_eq!(exit, ModelExit::Halted(Epoch(2)));
        assert_eq!(
            lines,
            [
                "NO VALID CHECKPOINT",
                "# checkpoint device looked blank",
                "TICK 1",
                "TICK 2",
                "TICK 3",
                "COMMIT 1 3",
                "TICK 4",
                "TICK 5",
                "TICK 6",
                "COMMIT 2 6",
                "HALT 2",
            ]
        );
        let (slot, image) = disk.recover().unwrap().unwrap();
        assert_eq!((slot, image.epoch), (SlotId::B, Epoch(2)));
        assert_eq!(counter_of(&image).unwrap(), Counter(6));
    }

    #[test]
    fn a_second_boot_resumes_and_keeps_counting() {
        let (_dir, disk) = blank();
        let mut config = config(&disk);
        config.halt_after_epoch = Some(Epoch(1));
        run_model(&config);
        config.halt_after_epoch = None;
        config.max_ticks = Some(4);
        let (exit, lines) = run_model(&config);
        assert_eq!(exit, ModelExit::OutOfTicks);
        assert_eq!(
            lines,
            [
                "RESUME 1 3",
                "TICK 4",
                "TICK 5",
                "TICK 6",
                "COMMIT 2 6",
                "TICK 7"
            ]
        );
    }

    #[test]
    fn damage_to_both_slots_is_reported_as_damage() {
        let (_dir, disk) = blank();
        let mut config = config(&disk);
        config.halt_after_epoch = Some(Epoch(2));
        run_model(&config);
        disk.corrupt(SlotId::A, Region::Header, Damage::Flip)
            .unwrap();
        disk.corrupt(SlotId::B, Region::Payload, Damage::Flip)
            .unwrap();
        config.halt_after_epoch = None;
        config.max_ticks = Some(1);
        let (_, lines) = run_model(&config);
        assert_eq!(
            lines,
            [
                "NO VALID CHECKPOINT",
                "# checkpoint device looked damaged",
                "TICK 1"
            ]
        );
    }

    #[test]
    fn the_faults_break_the_contract() {
        let (_dir, disk) = blank();
        let mut config = config(&disk);
        config.halt_after_epoch = Some(Epoch(1));
        run_model(&config);

        config.fault = Some(ModelFault::ForgetCheckpoint);
        config.halt_after_epoch = Some(Epoch(2));
        let (_, lines) = run_model(&config);
        assert_eq!(lines[0], "NO VALID CHECKPOINT");
        assert_eq!(lines[2], "TICK 1");
        assert_eq!(lines.last().unwrap(), "HALT 2");

        config.fault = Some(ModelFault::EarlyAck);
        config.halt_after_epoch = Some(Epoch(3));
        let (_, lines) = run_model(&config);
        assert_eq!(lines[0], "RESUME 2 3");
        assert_eq!(lines[lines.len() - 2], "COMMIT 3 6");

        // Epoch 4 is reported as failed on a healthy device and epoch 6 is committed.
        config.fault = Some(ModelFault::SpuriousCommitFailure);
        config.halt_after_epoch = Some(Epoch(4));
        let (exit, lines) = run_model(&config);
        assert_eq!(exit, ModelExit::Halted(Epoch(6)));
        assert_eq!(
            &lines[lines.len() - 3..],
            [
                "# COMMIT FAILED epoch 4 counter 9: nothing failed",
                "COMMIT 6 9",
                "HALT 6"
            ]
        );
    }

    #[test]
    fn the_model_halts_at_the_first_epoch_at_or_after_the_knob() {
        let (_dir, disk) = blank();
        let mut config = config(&disk);
        config.halt_after_epoch = Some(Epoch(1));
        run_model(&config);

        // The final flush of the first commit (flush 3: the block, the payload, the
        // header) fails: epoch 2 is on the device and is never acknowledged, and the
        // knob names it.
        config.halt_after_epoch = Some(Epoch(2));
        config.disk_fault = Some(DiskFault::FlushFailsOnce(
            std::num::NonZeroU32::new(3).unwrap(),
        ));
        let (exit, lines) = run_model(&config);
        assert_eq!(exit, ModelExit::Halted(Epoch(3)));
        assert_eq!(&lines[lines.len() - 2..], ["COMMIT 3 9", "HALT 3"]);
        assert!(!lines.iter().any(|line| line.starts_with("COMMIT 2 ")));

        // A knob below the epoch on the device: the first commit halts.
        config.disk_fault = None;
        config.halt_after_epoch = Some(Epoch(1));
        assert_eq!(run_model(&config).0, ModelExit::Halted(Epoch(4)));

        // The faulty model waits for the knob's epoch itself.
        config.fault = Some(ModelFault::HaltAtExactEpoch);
        config.max_ticks = Some(9);
        assert_eq!(run_model(&config).0, ModelExit::OutOfTicks);
        config.halt_after_epoch = Some(Epoch(8));
        config.max_ticks = None;
        assert_eq!(run_model(&config).0, ModelExit::Halted(Epoch(8)));
    }

    #[test]
    fn a_write_log_is_read_from_the_command_line_and_kept() {
        let (dir, disk) = blank();
        let log = dir.path().join("disk.log");
        let args = QemuConfig::new("/tmp/t.iso", disk.path())
            .write_log(Some(log.clone()))
            .args();
        let mut config = ModelConfig::from_command_line(&args, |_| None).unwrap();
        assert_eq!(
            (config.disk.as_path(), config.disk_fault, &config.write_log),
            (disk.path(), None, &Some(log.clone()))
        );
        let nameless: Vec<OsString> = ["-drive", "driver=blklogwrites,id=disk0"]
            .map(OsString::from)
            .to_vec();
        assert!(ModelConfig::from_command_line(&nameless, |_| None).is_err());
        let logless: Vec<OsString> = ["-drive", "driver=blklogwrites,file.filename=d,id=disk0"]
            .map(OsString::from)
            .to_vec();
        let error = ModelConfig::from_command_line(&logless, |_| None).unwrap_err();
        assert!(error.to_string().contains("no log file"), "{error}");

        // One commit of the model: a block in the arena, its payload, the header last,
        // and the three flushes that have something to flush.
        config.interval = NonZeroU64::new(3).unwrap();
        config.tick_pause = Duration::ZERO;
        config.halt_after_epoch = Some(Epoch(1));
        run_model(&config);
        let requests = crate::writelog::read_write_log(&log).unwrap();
        let writes: Vec<u64> = requests
            .iter()
            .filter_map(|request| match request {
                crate::writelog::LoggedRequest::Write { lba, sectors: 1 } => Some(lba.0),
                _ => None,
            })
            .collect();
        let arena = 2 * DEFAULT_GEOMETRY.slot_sectors;
        assert_eq!(&writes[..8], (arena..arena + 8).collect::<Vec<_>>());
        assert_eq!(writes[8], 1);
        assert_eq!(writes.last(), Some(&0));
        assert_eq!(writes.iter().filter(|lba| **lba == 0).count(), 1);
        assert_eq!(requests.iter().filter(|r| !r.is_write()).count(), 3);
        assert!(!requests[8].is_write());

        // The faulty model writes sector 0 before it reports, and changes no byte.
        let before = disk.read_bytes().unwrap();
        config.fault = Some(ModelFault::BootWritesSectorZero);
        config.halt_after_epoch = None;
        config.max_ticks = Some(1);
        run_model(&config);
        assert_eq!(disk.read_bytes().unwrap(), before);
        assert_eq!(
            crate::writelog::read_write_log(&log).unwrap(),
            [crate::writelog::LoggedRequest::Write {
                lba: Lba(0),
                sectors: 1
            }]
        );
        config.write_log = Some(dir.path().join("no/such/dir.log"));
        assert!(run(&config, &mut Vec::new()).is_err());
    }

    #[test]
    fn a_missing_image_and_a_foreign_checkpoint_are_errors() {
        let (dir, disk) = blank();
        let mut absent = config(&disk);
        absent.disk = dir.path().join("absent.img");
        assert!(run(&absent, &mut Vec::new()).is_err());

        // A checkpoint without the model's counter cell.
        let mut device = FileDevice::open(disk.path()).unwrap();
        let foreign = CheckpointImage {
            epoch: Epoch(1),
            cells: vec![(CellId(9), vec![1, 2, 3])],
        };
        commit_exec(&mut device, &foreign).unwrap();
        assert!(run(&config(&disk), &mut Vec::new()).is_err());
        let short = CheckpointImage {
            epoch: Epoch(2),
            cells: vec![(CellId(0), vec![1, 2, 3])],
        };
        commit_exec(&mut device, &short).unwrap();
        assert!(run(&config(&disk), &mut Vec::new()).is_err());
    }

    /// A stream that accepts `room` bytes and then fails.
    struct Full {
        room: usize,
    }

    impl Write for Full {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            if self.room < bytes.len() {
                return Err(std::io::ErrorKind::BrokenPipe.into());
            }
            self.room -= bytes.len();
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn a_closed_serial_stream_stops_the_model() {
        let (_dir, disk) = blank();
        for room in [0, 25, 60, 90] {
            let error = run(&config(&disk), &mut Full { room }).unwrap_err();
            assert!(error.to_string().contains("serial"), "room {room}: {error}");
        }
    }
}

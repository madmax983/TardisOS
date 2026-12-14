//! The model machine: a host program that stands in for QEMU and the kernel.
//!
//! It takes the command line the harness gives QEMU, finds the disk image and the
//! `halt_after_epoch` and `resume_epoch` knobs in it, and then behaves as the serial
//! contract says a kernel of Milestone 1 must. It recovers with
//! `tardis_epoch::recover_epoch` (the named epoch, or the newest), reports, lists the
//! retained epochs with `RETAIN` lines, counts with `TICK` lines, commits a delta with
//! `tardis_epoch::commit_epoch` and acknowledges with `COMMIT`. Its "machine steps" are
//! ticks.
//!
//! Its store has [`MODEL_CELLS`] cells of one block each: a state page with the counter
//! in its first eight bytes, and table pages of 512 lines of eight bytes. Tick `c`
//! writes `c` into line `(c - 1) % 4096` of the tables, so a commit after a few ticks
//! changes the state page and one or two table pages, and its delta writes two or three
//! blocks. It retains [`DEFAULT_RETENTION`] epochs, as the kernel does by default.
//!
//! It exists so that the harness and the QEMU test scenarios can be tested without QEMU
//! (`tests/model`). It is not a simulation of the kernel: nothing here says anything
//! about the kernel's correctness.
//!
//! A [`DiskFault`] in the command line (a `blkdebug:` drive) makes flushes of the model's
//! device fail as QEMU would make them fail. A commit that fails is reported with a
//! `# COMMIT FAILED` line and not acknowledged; the next commit asks for the epoch after
//! the one the device holds by then. As on QEMU, a flush with nothing to flush does not
//! reach the image, so the flushes of a healthy commit are numbered as the kernel's
//! are: 1 after the blocks, 2 after the root's payload, 3 the final flush.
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
use tardis_epoch::arena::read_block;
use tardis_epoch::{
    commit_epoch, read_root, recover_epoch, Damage, EntryImage, EpochError, Layout, Recovery,
    Retention, RootImage, Snapshot, BLOCK_BYTES, BLOCK_SECTORS,
};
use tardis_slot::axioms::hash_exec;
use tardis_slot::codec::SECTOR_SIZE;
use tardis_slot::{BlockDevice, CellId, DevError, Epoch, Geometry, Lba};

use crate::check::{COMMIT_FAILED, DEFAULT_RETENTION, PANIC};
use crate::image::{DiskImage, FileDevice};
use crate::qemu::{parse_disk_file, DiskFault, HALT_AFTER_EPOCH_FW_CFG, RESUME_EPOCH_FW_CFG};
use crate::serial::{Counter, SerialEvent};
use crate::writelog::WriteLogWriter;

/// Environment variable: ticks between two commits of the model. Default 20.
pub const MODEL_INTERVAL_ENV: &str = "TARDIS_MODEL_N";

/// Environment variable: microseconds the model sleeps after each tick. Default 200.
pub const MODEL_TICK_MICROS_ENV: &str = "TARDIS_MODEL_TICK_MICROS";

/// Environment variable: microseconds the model sleeps before each sector write of a
/// commit. Default 0. With a pause, a commit lasts long enough for a kill to land in it.
pub const MODEL_WRITE_MICROS_ENV: &str = "TARDIS_MODEL_WRITE_MICROS";

/// Environment variable: the name of a [`ModelFault`], as [`ModelFault::name`] gives it.
pub const MODEL_FAULT_ENV: &str = "TARDIS_MODEL_FAULT";

/// The exit code after `HALT`, as the `isa-debug-exit` device produces for the value
/// `0x10`: `(0x10 << 1) | 1`.
pub const HALT_EXIT_CODE: u8 = 33;

/// The number of cells of the model's store: the state page and eight table pages.
pub const MODEL_CELLS: u64 = 9;

/// The cell that holds the counter.
const STATE_CELL: CellId = CellId(0);

/// Lines of eight bytes in one table page.
const LINES_PER_PAGE: u64 = (BLOCK_BYTES / 8) as u64;

/// How long a model with [`ModelFault::EarlyAck`] waits between printing `COMMIT` and
/// committing.
const EARLY_ACK_GAP: Duration = Duration::from_millis(300);

/// A way for the model to break the serial contract.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModelFault {
    /// At boot, ignore a valid root: print `NO VALID CHECKPOINT` and count from 0.
    ForgetCheckpoint,
    /// Print `COMMIT` before the commit is made, and commit a moment later.
    EarlyAck,
    /// Print `COMMIT` for a commit although the device failed it.
    AckFailedCommit,
    /// After a failed commit, ask for the same epoch again. When the failed commit left
    /// its root on the device, every later commit is refused.
    RetrySameEpoch,
    /// At boot, when the device holds a root: print a `# PANIC` line and leave with an
    /// error, without a boot report.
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
    /// print a `# COMMIT FAILED` line for that epoch, then commit three times and
    /// acknowledge only the third, two epochs further. No acknowledged epoch is lost;
    /// the machine claims failures that did not happen and its epochs jump further
    /// than a failure allows.
    SpuriousCommitFailure,
    /// Print the counter of every retained epoch one higher than its state page holds.
    RetainWrongCounter,
    /// Print the parent of every retained epoch as the epoch before it, as a kernel
    /// that does not record the parent would guess it. Wrong only after a boot into
    /// the past.
    RetainWrongParent,
    /// Print a `RETAIN` line for the newest retained epoch only.
    RetainOnlyNewest,
    /// Retain one epoch more than K.
    KeepOneMore,
    /// Ignore the `resume_epoch` knob: always resume the newest epoch.
    IgnoreResumeKnob,
    /// When the named epoch is not retained, resume the newest instead of refusing.
    FallBackToNewest,
    /// Report the named epoch, but resume the store of the newest one.
    ResumeNewestStore,
    /// Commit every cell, not only those that changed.
    RewriteEveryCell,
    /// Before each commit after the first, write the changed cells into the blocks
    /// their parent's values occupy, as a store that updates in place would. The
    /// commit itself is made correctly, but the parent epoch no longer reads back.
    WriteInPlace,
    /// Print no `# DAMAGED BLOCK` line: damage the boot steps around goes unreported.
    SilentDamage,
    /// After `NO VALID CHECKPOINT` over a root none of whose epochs reads back whole,
    /// print no `RETAIN` line, as a kernel that drops the root of a fresh start before
    /// listing it does. The first commit is still one past the newest epoch.
    NoRetainAfterDamage,
}

impl ModelFault {
    /// Every fault.
    pub const ALL: [Self; 20] = [
        Self::ForgetCheckpoint,
        Self::EarlyAck,
        Self::AckFailedCommit,
        Self::RetrySameEpoch,
        Self::DieOnResume,
        Self::UnexplainedFreshStart,
        Self::HaltAtExactEpoch,
        Self::BootWritesSectorZero,
        Self::SpuriousCommitFailure,
        Self::RetainWrongCounter,
        Self::RetainWrongParent,
        Self::RetainOnlyNewest,
        Self::KeepOneMore,
        Self::IgnoreResumeKnob,
        Self::FallBackToNewest,
        Self::ResumeNewestStore,
        Self::RewriteEveryCell,
        Self::WriteInPlace,
        Self::SilentDamage,
        Self::NoRetainAfterDamage,
    ];

    /// The name of the fault in [`MODEL_FAULT_ENV`].
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::ForgetCheckpoint => "forget-checkpoint",
            Self::EarlyAck => "early-ack",
            Self::AckFailedCommit => "ack-failed-commit",
            Self::RetrySameEpoch => "retry-same-epoch",
            Self::DieOnResume => "die-on-resume",
            Self::UnexplainedFreshStart => "unexplained-fresh-start",
            Self::HaltAtExactEpoch => "halt-at-exact-epoch",
            Self::BootWritesSectorZero => "boot-writes-sector-0",
            Self::SpuriousCommitFailure => "spurious-commit-failure",
            Self::RetainWrongCounter => "retain-wrong-counter",
            Self::RetainWrongParent => "retain-wrong-parent",
            Self::RetainOnlyNewest => "retain-only-newest",
            Self::KeepOneMore => "keep-one-more",
            Self::IgnoreResumeKnob => "ignore-resume-knob",
            Self::FallBackToNewest => "fall-back-to-newest",
            Self::ResumeNewestStore => "resume-newest-store",
            Self::RewriteEveryCell => "rewrite-every-cell",
            Self::WriteInPlace => "write-in-place",
            Self::SilentDamage => "silent-damage",
            Self::NoRetainAfterDamage => "no-retain-after-damage",
        }
    }
}

/// How the model is run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelConfig {
    /// The disk image.
    pub disk: PathBuf,
    /// Stop after the first acknowledged commit whose epoch is this one or later.
    pub halt_after_epoch: Option<Epoch>,
    /// Resume this epoch rather than the newest.
    pub resume_epoch: Option<Epoch>,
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
        let knob = |name: &str| {
            values_of("-fw_cfg")
                .find(|item| option_value(item, "name").as_deref() == Some(name))
                .map(|item| {
                    option_value(item, "string")
                        .and_then(|text| text.parse().ok())
                        .map(Epoch)
                        .with_context(|| format!("bad {name} item {item:?}"))
                })
                .transpose()
        };
        let halt_after_epoch = knob(HALT_AFTER_EPOCH_FW_CFG)?;
        let resume_epoch = knob(RESUME_EPOCH_FW_CFG)?;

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
            Some(name) => Some(
                ModelFault::ALL
                    .into_iter()
                    .find(|fault| fault.name() == name)
                    .with_context(|| format!("{MODEL_FAULT_ENV}={name:?} names no fault"))?,
            ),
        };
        Ok(Self {
            disk,
            halt_after_epoch,
            resume_epoch,
            interval,
            tick_pause,
            write_pause,
            fault,
            disk_fault,
            write_log,
            max_ticks: None,
        })
    }

    /// Whether the model halts after acknowledging `acknowledged`: when its epoch is the
    /// halt knob's or later. The knob's epoch itself may have been skipped after a
    /// failed commit, which a model with [`ModelFault::HaltAtExactEpoch`] ignores.
    fn halt_is_due(&self, acknowledged: Epoch) -> bool {
        self.halt_after_epoch.is_some_and(|halt_after| {
            if self.has(ModelFault::HaltAtExactEpoch) {
                acknowledged == halt_after
            } else {
                acknowledged >= halt_after
            }
        })
    }

    /// Whether the model exhibits `fault`.
    fn has(&self, fault: ModelFault) -> bool {
        self.fault == Some(fault)
    }
}

/// The layout of the model's store on `geometry`, retaining `retention` epochs.
///
/// # Errors
///
/// When the device is too small for it.
pub fn model_layout(geometry: Geometry, retention: u64) -> Result<Layout> {
    let k = Retention::new(retention).context("a retention of 0 epochs")?;
    let cells = (0..MODEL_CELLS).map(CellId).collect();
    Layout::new(geometry, k, cells).map_err(|error| anyhow::anyhow!("the model's layout: {error}"))
}

/// The store of the model in RAM: one block per cell.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Store {
    cells: Vec<Vec<u8>>,
}

impl Store {
    /// The store of a task that has not run.
    fn fresh() -> Self {
        Self {
            cells: (0..MODEL_CELLS).map(|_| vec![0; BLOCK_BYTES]).collect(),
        }
    }

    /// The store a recovered snapshot holds.
    fn restore(snapshot: &Snapshot) -> Result<Self> {
        let cells: Vec<Vec<u8>> = snapshot
            .cells()
            .iter()
            .map(|(_, value)| value.clone())
            .collect();
        ensure!(
            cells.len() as u64 == MODEL_CELLS,
            "epoch {} has {} cells, not the model's {MODEL_CELLS}",
            snapshot.epoch(),
            cells.len()
        );
        Ok(Self { cells })
    }

    /// The counter in the state page.
    fn counter(&self) -> Counter {
        counter_in(&self.cells[0]).unwrap_or(Counter(0))
    }

    /// One tick: the counter goes up, and its line of the tables receives it.
    fn tick(&mut self) -> Counter {
        let next = Counter(self.counter().0.wrapping_add(1));
        self.cells[0][..8].copy_from_slice(&next.0.to_le_bytes());
        let line = next.0.wrapping_sub(1) % (LINES_PER_PAGE * (MODEL_CELLS - 1));
        let page = usize::try_from(1 + line / LINES_PER_PAGE).unwrap_or(1);
        let at = usize::try_from((line % LINES_PER_PAGE) * 8).unwrap_or(0);
        self.cells[page][at..at + 8].copy_from_slice(&next.0.to_le_bytes());
        next
    }

    /// The cells to commit.
    fn cells(&self) -> Vec<(CellId, Vec<u8>)> {
        (0..MODEL_CELLS)
            .map(CellId)
            .zip(self.cells.iter().cloned())
            .collect()
    }
}

/// The counter in a state page: its first eight bytes.
fn counter_in(page: &[u8]) -> Option<Counter> {
    let bytes = <[u8; 8]>::try_from(page.get(..8)?).ok()?;
    Some(Counter(u64::from_le_bytes(bytes)))
}

/// Prints one line and flushes it, so that a kill loses nothing that was printed.
fn print(serial: &mut impl Write, event: &SerialEvent) -> Result<()> {
    serial
        .write_all(format!("{event}\n").as_bytes())
        .and_then(|()| serial.flush())
        .context("writing the serial stream")
}

/// Prints a `# ` line.
fn say(serial: &mut impl Write, text: String) -> Result<()> {
    print(serial, &SerialEvent::Diagnostic(text))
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
        if config.has(ModelFault::BootWritesSectorZero) {
            let sector = device.read_sector(Lba(0)).context("probing sector 0")?;
            device
                .write_sector(Lba(0), &sector)
                .context("probing sector 0")?;
        }
        Ok(device)
    }

    /// Writes `value` over arena block `block`, outside any commit.
    fn write_block(&mut self, block: u64, value: &[u8]) -> Result<()> {
        let first = 2 * self.geometry().slot_sectors + block * BLOCK_SECTORS;
        for (lba, sector) in (first..).zip(value.chunks(SECTOR_SIZE)) {
            let mut data = [0; SECTOR_SIZE];
            data[..sector.len()].copy_from_slice(sector);
            self.write_sector(Lba(lba), &data)
                .context("writing a block in place")?;
        }
        Ok(())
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

/// What the text of a `# DAMAGED BLOCK` line says happens to the epoch.
#[derive(Clone, Copy)]
enum Consequence {
    /// A newer epoch recovery skipped.
    Skipped,
    /// The epoch cannot be resumed.
    Unreadable,
    /// Its state page is damaged, so it has no `RETAIN` line.
    NotListed,
}

/// The text of a `# DAMAGED BLOCK` line, as the kernel prints it.
fn damage_line(damage: Damage, consequence: Consequence) -> String {
    let consequence = match consequence {
        Consequence::Skipped => "skipped; an older whole epoch is resumed",
        Consequence::Unreadable => "cannot be resumed",
        Consequence::NotListed => "has no RETAIN line: its counter is unreadable",
    };
    format!(
        "DAMAGED BLOCK {} of cell {:#x} in epoch {} fails its check; epoch {} {consequence}",
        damage.block.0, damage.cell.0, damage.epoch, damage.epoch
    )
}

/// The model during one boot.
struct Model<'a, W: Write> {
    config: &'a ModelConfig,
    serial: &'a mut W,
    device: ModelDevice,
    layout: Layout,
}

/// Where the task starts after the boot report.
struct Start {
    /// The store the task runs on.
    store: Store,
    /// The store the next commit is a delta against.
    base: Snapshot,
    /// The newest epoch on the device.
    newest: Epoch,
}

impl<W: Write> Model<'_, W> {
    /// Prints a `# DAMAGED BLOCK` line, unless the model hides damage.
    fn damaged(&mut self, damage: Damage, consequence: Consequence) -> Result<()> {
        if self.config.has(ModelFault::SilentDamage) {
            return Ok(());
        }
        say(self.serial, damage_line(damage, consequence))
    }

    /// The counter in the state page of a retained epoch, read from the arena and
    /// checked; `Err` for a page that fails its check.
    fn retained_counter(&mut self, entry: &EntryImage) -> Result<Result<Counter, Damage>> {
        let (cell, reference) = entry
            .cells
            .iter()
            .find(|(id, _)| *id == STATE_CELL)
            .context("an entry without the state cell")?;
        let value = read_block(&mut self.device, &self.layout, reference.block.0)
            .map_err(|error| anyhow::anyhow!("reading a state page: {error}"))?;
        let damage = Damage {
            epoch: entry.epoch,
            cell: *cell,
            block: reference.block,
        };
        let whole = value.len() as u64 == reference.len && hash_exec(&value) == reference.hash;
        Ok(counter_in(&value).filter(|_| whole).ok_or(damage))
    }

    /// Prints the `RETAIN` lines of `root`, oldest first.
    fn list_retained(&mut self, root: &RootImage) -> Result<()> {
        let entries = root.entries();
        let shown = if self.config.has(ModelFault::RetainOnlyNewest) {
            &entries[entries.len().saturating_sub(1)..]
        } else {
            entries
        };
        for entry in shown {
            match self.retained_counter(entry)? {
                Ok(counter) => {
                    let counter = if self.config.has(ModelFault::RetainWrongCounter) {
                        Counter(counter.0 + 1)
                    } else {
                        counter
                    };
                    let parent = if self.config.has(ModelFault::RetainWrongParent) {
                        Epoch(entry.epoch.0.saturating_sub(1))
                    } else {
                        entry.parent
                    };
                    print(
                        self.serial,
                        &SerialEvent::Retain {
                            epoch: entry.epoch,
                            parent,
                            counter,
                        },
                    )?;
                }
                Err(damage) => self.damaged(damage, Consequence::NotListed)?,
            }
        }
        Ok(())
    }

    /// Prints `NO VALID CHECKPOINT` and the line that says why.
    fn no_checkpoint(&mut self, blank: bool) -> Result<()> {
        print(self.serial, &SerialEvent::NoValidCheckpoint)?;
        let looked = if self.config.has(ModelFault::UnexplainedFreshStart) {
            "uncommitted"
        } else if blank {
            "blank"
        } else {
            "damaged"
        };
        say(self.serial, format!("checkpoint device looked {looked}"))
    }

    /// Lists the retained epochs and halts without committing, as a boot that cannot
    /// resume the epoch it named does.
    fn refuse(&mut self, root: &RootImage) -> Result<ModelExit> {
        self.list_retained(root)?;
        let newest = root.newest();
        print(self.serial, &SerialEvent::Halt(newest))?;
        Ok(ModelExit::Halted(newest))
    }

    /// Recovers and prints the boot report and the `RETAIN` lines. `Err(exit)` is a
    /// boot that refused and halted.
    fn boot(&mut self, blank: bool) -> Result<std::result::Result<Start, ModelExit>> {
        let fresh = |newest| Start {
            store: Store::fresh(),
            base: Snapshot::blank(),
            newest,
        };
        let epoch_error = |error: EpochError| anyhow::anyhow!("recovering: {error}");
        let wanted = self
            .config
            .resume_epoch
            .filter(|_| !self.config.has(ModelFault::IgnoreResumeKnob));
        let mut recovery =
            recover_epoch(&mut self.device, &self.layout, wanted).map_err(epoch_error)?;
        if recovery != Recovery::NoCheckpoint && self.config.has(ModelFault::DieOnResume) {
            say(
                self.serial,
                format!("{PANIC} the model dies when it finds a checkpoint"),
            )?;
            bail!("the model dies when it finds a checkpoint");
        }
        if matches!(recovery, Recovery::NotRetained { .. })
            && self.config.has(ModelFault::FallBackToNewest)
        {
            recovery = recover_epoch(&mut self.device, &self.layout, None).map_err(epoch_error)?;
        }
        match recovery {
            Recovery::NoCheckpoint => {
                self.no_checkpoint(blank)?;
                Ok(Ok(fresh(Epoch(0))))
            }
            Recovery::Resumed { root, .. } if self.config.has(ModelFault::ForgetCheckpoint) => {
                self.no_checkpoint(false)?;
                Ok(Ok(fresh(root.newest())))
            }
            Recovery::Resumed {
                root,
                snapshot,
                skipped,
            } => {
                for damage in skipped {
                    self.damaged(damage, Consequence::Skipped)?;
                }
                let epoch = snapshot.epoch();
                let snapshot = if self.config.has(ModelFault::ResumeNewestStore) {
                    match recover_epoch(&mut self.device, &self.layout, None)
                        .map_err(epoch_error)?
                    {
                        Recovery::Resumed { snapshot, .. } => snapshot,
                        _ => snapshot,
                    }
                } else {
                    snapshot
                };
                let store = Store::restore(&snapshot)?;
                print(
                    self.serial,
                    &SerialEvent::Resume {
                        epoch,
                        counter: store.counter(),
                    },
                )?;
                self.list_retained(&root)?;
                Ok(Ok(Start {
                    store,
                    base: snapshot,
                    newest: root.newest(),
                }))
            }
            Recovery::NotRetained { root, wanted } => {
                print(self.serial, &SerialEvent::NoSuchEpoch(wanted))?;
                self.refuse(&root).map(Err)
            }
            Recovery::Damaged { root, damage } => {
                print(self.serial, &SerialEvent::NoValidCheckpoint)?;
                for found in damage {
                    self.damaged(found, Consequence::Unreadable)?;
                }
                if let Some(epoch) = wanted {
                    say(
                        self.serial,
                        format!(
                            "DISK DAMAGED: epoch {epoch}, which the boot named, has a damaged \
                             block; nothing is resumed and nothing is committed"
                        ),
                    )?;
                    return self.refuse(&root).map(Err);
                }
                self.fresh_over_damage(&root)?;
                Ok(Ok(fresh(root.newest())))
            }
        }
    }

    /// Says that no epoch of `root` reads back whole and lists them, before a fresh start
    /// whose first commit is one past the newest.
    fn fresh_over_damage(&mut self, root: &RootImage) -> Result<()> {
        say(
            self.serial,
            format!(
                "DISK DAMAGED: none of the {} retained epochs reads back whole; the task \
                 starts from counter 0 and its first commit is epoch {}",
                root.entries().len(),
                root.newest().0 + 1
            ),
        )?;
        if self.config.has(ModelFault::NoRetainAfterDamage) {
            return Ok(());
        }
        self.list_retained(root)
    }

    /// Writes the cells of `store` that differ from `base` into the blocks the parent's
    /// values occupy, as [`ModelFault::WriteInPlace`] does.
    fn write_in_place(&mut self, base: &Snapshot, store: &Store) -> Result<()> {
        let Some(root) = read_root(&mut self.device, &self.layout)
            .map_err(|error| anyhow::anyhow!("reading the root: {error}"))?
        else {
            return Ok(());
        };
        let Some(entry) = root.entry(base.epoch()).cloned() else {
            return Ok(());
        };
        for ((id, old), new) in base.cells().iter().zip(&store.cells) {
            if old == new {
                continue;
            }
            if let Some((_, reference)) = entry.cells.iter().find(|(cell, _)| cell == id) {
                self.device.write_block(reference.block.0, new)?;
            }
        }
        Ok(())
    }
}

/// Runs the model until it halts or runs out of ticks. Serial output goes to `serial`.
///
/// # Errors
///
/// When the image cannot be used or the serial stream cannot be written, and for
/// [`ModelFault::DieOnResume`].
// One loop that mirrors the kernel's boot and its commits; splitting it would hide the
// order of the lines.
#[allow(clippy::too_many_lines)]
pub fn run(config: &ModelConfig, serial: &mut impl Write) -> Result<ModelExit> {
    // Blank means that every sector is zero, as the kernel reads it.
    let blank = DiskImage::open(&config.disk)?
        .read_bytes()?
        .iter()
        .all(|byte| *byte == 0);
    let device = ModelDevice::open(config)?;
    let retention = if config.has(ModelFault::KeepOneMore) {
        DEFAULT_RETENTION + 1
    } else {
        DEFAULT_RETENTION
    };
    let layout = model_layout(device.geometry(), retention)?;
    let mut model = Model {
        config,
        serial,
        device,
        layout,
    };
    let Start {
        mut store,
        mut base,
        mut newest,
    } = match model.boot(blank)? {
        Ok(start) => start,
        Err(exit) => return Ok(exit),
    };

    let mut ticks = 0;
    // Whether a commit failed since the last one that succeeded.
    let mut uncertain = false;
    // The epoch the last failed commit asked for.
    let mut failed_plan: Option<Epoch> = None;
    loop {
        if config.max_ticks.is_some_and(|max| ticks >= max) {
            return Ok(ModelExit::OutOfTicks);
        }
        // The line is complete before the counter is stored, so a recovered counter
        // was always reported by a TICK.
        let counter = Counter(store.counter().0 + 1);
        print(model.serial, &SerialEvent::Tick(counter))?;
        store.tick();
        ticks += 1;
        std::thread::sleep(config.tick_pause);

        if ticks % config.interval.get() != 0 {
            continue;
        }
        // After a failed commit the device may hold the epoch that was not
        // acknowledged; the next commit is for the epoch after what it holds now.
        if uncertain {
            match read_root(&mut model.device, &model.layout) {
                Ok(found) => {
                    let found = found.map_or(Epoch(0), |root| root.newest());
                    if config.has(ModelFault::RetrySameEpoch)
                        && failed_plan.is_some_and(|plan| found >= plan)
                    {
                        let plan = failed_plan.unwrap_or(found);
                        let text = format!(
                            "{COMMIT_FAILED} epoch {plan} counter {counter}: the device already \
                             holds it"
                        );
                        say(model.serial, text)?;
                        continue;
                    }
                    if found > newest {
                        say(
                            model.serial,
                            format!(
                                "DEVICE holds epoch {found}, which a failed commit wrote and did \
                                 not acknowledge; the next commit is for the epoch after it"
                            ),
                        )?;
                        newest = found;
                    }
                }
                Err(error) => {
                    let text = format!(
                        "{COMMIT_FAILED} counter {counter}: reading the device after a failed \
                         commit: {error}"
                    );
                    say(model.serial, text)?;
                    continue;
                }
            }
        }
        let planned = Epoch(newest.0 + 1);
        if config.has(ModelFault::RewriteEveryCell) {
            base = Snapshot::blank();
        }
        if config.has(ModelFault::WriteInPlace) {
            model.write_in_place(&base, &store)?;
        }
        let spurious = config.has(ModelFault::SpuriousCommitFailure) && planned.0.is_multiple_of(2);
        if spurious {
            let text = format!("{COMMIT_FAILED} epoch {planned} counter {counter}: nothing failed");
            say(model.serial, text)?;
        }
        let silent = if spurious { 2 } else { 0 };
        let early = config.has(ModelFault::EarlyAck);
        if early {
            print(
                model.serial,
                &SerialEvent::Commit {
                    epoch: planned,
                    counter,
                },
            )?;
            std::thread::sleep(EARLY_ACK_GAP);
        }
        let mut committed =
            commit_epoch(&mut model.device, &model.layout, &mut base, store.cells());
        for _ in 0..silent {
            if committed.is_err() {
                break;
            }
            committed = commit_epoch(&mut model.device, &model.layout, &mut base, store.cells());
        }
        let acknowledged = committed.is_ok() || config.has(ModelFault::AckFailedCommit);
        let epoch = committed.map_or(planned, |done| done.epoch);
        if acknowledged && !early {
            print(model.serial, &SerialEvent::Commit { epoch, counter })?;
        }
        match committed {
            Ok(done) => {
                say(
                    model.serial,
                    format!(
                        "DELTA epoch {} parent {}: {} of {MODEL_CELLS} cells written",
                        done.epoch, done.parent, done.blocks_written
                    ),
                )?;
                newest = done.epoch;
                uncertain = false;
                failed_plan = None;
            }
            Err(error) => {
                let text = format!("{COMMIT_FAILED} epoch {planned} counter {counter}: {error}");
                say(model.serial, text)?;
                uncertain = true;
                failed_plan = Some(planned);
            }
        }
        if acknowledged && config.halt_is_due(epoch) {
            print(model.serial, &SerialEvent::Halt(epoch))?;
            return Ok(ModelExit::Halted(epoch));
        }
    }
}

#[cfg(test)]
mod tests {
    use tardis_slot::{commit_exec, CheckpointImage, SlotId};

    use super::*;
    use crate::image::{Damage, Region, DEFAULT_GEOMETRY};
    use crate::qemu::QemuConfig;
    use crate::serial::LineSplitter;

    fn config(disk: &DiskImage) -> ModelConfig {
        ModelConfig {
            disk: disk.path().to_owned(),
            halt_after_epoch: None,
            resume_epoch: None,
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
            .resume_epoch(Some(Epoch(3)))
            .args();
        let config = ModelConfig::from_command_line(&args, |_| None).unwrap();
        assert_eq!(config.disk, PathBuf::from("/tmp/my,disk.img"));
        assert_eq!(config.halt_after_epoch, Some(Epoch(5)));
        assert_eq!(config.resume_epoch, Some(Epoch(3)));
        for fault in ModelFault::ALL {
            let named = |name: &str| (name == MODEL_FAULT_ENV).then(|| fault.name().to_owned());
            let config = ModelConfig::from_command_line(&args, named).unwrap();
            assert_eq!(config.fault, Some(fault));
        }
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
        assert_eq!((config.halt_after_epoch, config.resume_epoch), (None, None));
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
        let mut bad_resume = good.clone();
        bad_resume.extend(os(&["-fw_cfg", "name=opt/tardis/resume_epoch,string=x"]));
        assert!(ModelConfig::from_command_line(&bad_resume, |_| None).is_err());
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
                "# DELTA epoch 1 parent 0: 9 of 9 cells written",
                "TICK 4",
                "TICK 5",
                "TICK 6",
                "COMMIT 2 6",
                "# DELTA epoch 2 parent 1: 2 of 9 cells written",
                "HALT 2",
            ]
        );
        let (slot, image) = disk.recover().unwrap().unwrap();
        assert_eq!((slot, image.epoch), (SlotId::B, Epoch(2)));
        let entries = disk.root_entries().unwrap().unwrap();
        assert_eq!(
            entries
                .iter()
                .map(|entry| (entry.epoch, entry.parent))
                .collect::<Vec<_>>(),
            [(Epoch(1), Epoch(0)), (Epoch(2), Epoch(1))]
        );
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
                "RETAIN 1 0 3",
                "TICK 4",
                "TICK 5",
                "TICK 6",
                "COMMIT 2 6",
                "# DELTA epoch 2 parent 1: 2 of 9 cells written",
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
        assert_eq!(&lines[..3], ["RESUME 2 3", "RETAIN 1 0 3", "RETAIN 2 0 3"]);
        assert_eq!(lines[lines.len() - 3], "COMMIT 3 6");

        // Epoch 4 is reported as failed on a healthy device and epoch 6 is committed.
        config.fault = Some(ModelFault::SpuriousCommitFailure);
        config.halt_after_epoch = Some(Epoch(4));
        let (exit, lines) = run_model(&config);
        assert_eq!(exit, ModelExit::Halted(Epoch(6)));
        assert_eq!(
            &lines[lines.len() - 4..],
            [
                "# COMMIT FAILED epoch 4 counter 9: nothing failed",
                "COMMIT 6 9",
                "# DELTA epoch 6 parent 5: 0 of 9 cells written",
                "HALT 6"
            ]
        );
    }

    /// Runs the model on `disk` with `fault` until it halts at `halt`, or only its boot
    /// when there is no `halt`.
    fn again(
        disk: &DiskImage,
        fault: Option<ModelFault>,
        resume: Option<u64>,
        halt: Option<u64>,
    ) -> (ModelExit, Vec<String>) {
        let mut config = config(disk);
        config.fault = fault;
        config.resume_epoch = resume.map(Epoch);
        config.halt_after_epoch = halt.map(Epoch);
        config.max_ticks = halt.is_none().then_some(0);
        run_model(&config)
    }

    #[test]
    fn the_model_goes_into_the_past_and_refuses_what_it_does_not_retain() {
        let (_dir, disk) = blank();
        // Epochs 1 to 10 at counters 3, 6, ..., 30: 3 to 10 are retained.
        assert_eq!(
            again(&disk, None, None, Some(10)).0,
            ModelExit::Halted(Epoch(10))
        );
        let (exit, lines) = again(&disk, None, Some(4), Some(11));
        assert_eq!(exit, ModelExit::Halted(Epoch(11)));
        assert_eq!(&lines[..2], ["RESUME 4 12", "RETAIN 3 2 9"]);
        assert!(lines.contains(&"# DELTA epoch 11 parent 4: 2 of 9 cells written".to_owned()));

        // Aged out, and never committed: the retained epochs, and a halt.
        for wanted in [2, 12] {
            let (exit, lines) = again(&disk, None, Some(wanted), None);
            assert_eq!(exit, ModelExit::Halted(Epoch(11)));
            assert_eq!(lines[0], format!("NO SUCH EPOCH {wanted}"));
            assert_eq!(lines[1], "RETAIN 4 3 12");
            assert_eq!(lines.len(), 10);
        }

        // Faults of the boot report and the list.
        let first = |fault, resume| again(&disk, Some(fault), resume, None).1[..2].to_vec();
        assert_eq!(
            first(ModelFault::IgnoreResumeKnob, Some(5)),
            ["RESUME 11 15", "RETAIN 4 3 12"]
        );
        assert_eq!(
            first(ModelFault::FallBackToNewest, Some(1)),
            ["RESUME 11 15", "RETAIN 4 3 12"]
        );
        assert_eq!(
            first(ModelFault::ResumeNewestStore, Some(5)),
            ["RESUME 5 15", "RETAIN 4 3 12"]
        );
        assert_eq!(
            first(ModelFault::RetainWrongCounter, None),
            ["RESUME 11 15", "RETAIN 4 3 13"]
        );
        assert_eq!(
            first(ModelFault::RetainOnlyNewest, None),
            ["RESUME 11 15", "RETAIN 11 4 15"]
        );
        let parents = again(&disk, Some(ModelFault::RetainWrongParent), None, None).1;
        assert!(parents.contains(&"RETAIN 11 10 15".to_owned()));
    }

    #[test]
    fn the_model_reports_damaged_blocks_and_steps_around_them() {
        let (_dir, disk) = blank();
        again(&disk, None, None, Some(3));
        let entries = disk.root_entries().unwrap().unwrap();
        // A table block only epoch 3 refers to.
        let only_newest = entries[2]
            .cells
            .iter()
            .map(|(_, reference)| reference.block)
            .find(|block| {
                entries[..2]
                    .iter()
                    .all(|entry| entry.cells.iter().all(|(_, other)| other.block != *block))
            })
            .unwrap();
        disk.corrupt_block(only_newest, Damage::Flip).unwrap();
        let (_, lines) = again(&disk, None, None, None);
        assert!(lines[0].starts_with("# DAMAGED BLOCK "), "{lines:?}");
        assert!(lines[0].ends_with("epoch 3 skipped; an older whole epoch is resumed"));
        assert_eq!(lines[1], "RESUME 2 6");
        let (_, silent) = again(&disk, Some(ModelFault::SilentDamage), None, None);
        assert_eq!(silent[0], "RESUME 2 6");

        // Named, it is refused.
        let (_dirb, named) = blank();
        again(&named, None, None, Some(3));
        named.corrupt_block(only_newest, Damage::Flip).unwrap();
        let (exit, lines) = again(&named, None, Some(3), None);
        assert_eq!(exit, ModelExit::Halted(Epoch(3)));
        assert_eq!(lines[0], "NO VALID CHECKPOINT");
        assert!(lines[2].starts_with("# DISK DAMAGED: epoch 3"), "{lines:?}");

        // A state page every epoch shares does not exist, but the first epoch's table
        // pages beyond the first are shared by all three: every epoch is damaged.
        let shared = entries[0].cells[8].1.block;
        assert!(entries.iter().all(|entry| entry.cells[8].1.block == shared));
        named.corrupt_block(shared, Damage::Flip).unwrap();
        let (exit, lines) = again(&named, None, None, Some(4));
        assert_eq!(exit, ModelExit::Halted(Epoch(4)));
        assert_eq!(lines[0], "NO VALID CHECKPOINT");
        assert!(
            lines[4].starts_with("# DISK DAMAGED: none of the 3"),
            "{lines:?}"
        );
        assert_eq!(lines[5], "RETAIN 1 0 3");
        assert!(lines.contains(&"COMMIT 4 3".to_owned()));

        // A damaged state page: no RETAIN line for its epoch.
        let state = entries[0].cells[0].1.block;
        named.corrupt_block(state, Damage::Flip).unwrap();
        let (_, lines) = again(&named, None, None, None);
        assert!(lines
            .iter()
            .any(|line| line.ends_with("has no RETAIN line: its counter is unreadable")));
    }

    #[test]
    fn the_store_faults_change_what_a_commit_writes() {
        let (_dir, disk) = blank();
        again(&disk, None, None, Some(1));
        let (_, lines) = again(&disk, Some(ModelFault::RewriteEveryCell), None, Some(2));
        assert!(lines.contains(&"# DELTA epoch 2 parent 0: 9 of 9 cells written".to_owned()));

        let (_dirb, in_place) = blank();
        again(&in_place, None, None, Some(1));
        again(&in_place, Some(ModelFault::WriteInPlace), None, Some(2));
        let read = in_place
            .read_back(Retention::new(DEFAULT_RETENTION).unwrap())
            .unwrap()
            .unwrap();
        assert!(
            matches!(read[0].store, Err(EpochError::Damaged(_))),
            "{read:?}"
        );
        assert!(read[1].store.is_ok());

        let (_dirc, more) = blank();
        let mut config = config(&more);
        config.fault = Some(ModelFault::KeepOneMore);
        config.halt_after_epoch = Some(Epoch(10));
        run_model(&config);
        let (_, lines) = again(&more, Some(ModelFault::KeepOneMore), None, None);
        assert_eq!(
            lines
                .iter()
                .filter(|line| line.starts_with("RETAIN "))
                .count(),
            9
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
        assert_eq!(
            &lines[lines.len() - 3..lines.len() - 1],
            [
                "COMMIT 3 9",
                "# DELTA epoch 3 parent 1: 2 of 9 cells written"
            ]
        );
        assert!(lines.contains(&"# DEVICE holds epoch 2, which a failed commit wrote and did not acknowledge; the next commit is for the epoch after it".to_owned()));
        assert_eq!(lines.last().unwrap(), "HALT 3");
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

        // One commit of the model: nine blocks in the arena, the root's payload, the
        // header last, and the three flushes that have something to flush.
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
        assert_eq!(&writes[..72], (arena..arena + 72).collect::<Vec<_>>());
        assert_eq!(writes[72], 1);
        assert_eq!(writes.last(), Some(&0));
        assert_eq!(writes.iter().filter(|lba| **lba == 0).count(), 1);
        assert_eq!(requests.iter().filter(|r| !r.is_write()).count(), 3);
        assert!(!requests[72].is_write());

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

        // A checkpoint that is not a root of the model's layout.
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

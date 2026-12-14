//! The QEMU launcher: the fixed command line, and the running process.
//!
//! Every flag is explained in `docs/adr/0001-milestone-0-decisions.md`. In short: one
//! TCG CPU with instruction counting makes the guest's timers count instructions, the
//! checkpoint disk is a raw file whose flushes reach the host, and the serial port is
//! the standard output of the process, where the harness reads it.
use std::ffi::{OsStr, OsString};
use std::fmt::Write as _;
use std::num::NonZeroU32;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};

use anyhow::{ensure, Context, Result};
use tardis_slot::Epoch;
use tokio::io::AsyncReadExt;
use tokio::process::{Child, ChildStdout, Command};
use tokio::task::JoinHandle;

/// The environment variable that names the ISO to boot.
pub const ISO_ENV: &str = "TARDIS_ISO";

/// The environment variable that names the QEMU binary to run.
pub const QEMU_ENV: &str = "TARDIS_QEMU";

/// The QEMU binary run when [`QEMU_ENV`] is not set.
pub const DEFAULT_QEMU: &str = "qemu-system-x86_64";

/// The `fw_cfg` file through which a test asks the kernel to stop after an epoch.
pub const HALT_AFTER_EPOCH_FW_CFG: &str = "opt/tardis/halt_after_epoch";

/// The `fw_cfg` file through which a test asks the kernel to resume a retained epoch
/// other than the newest.
pub const RESUME_EPOCH_FW_CFG: &str = "opt/tardis/resume_epoch";

/// Where `scripts/build-kernel.sh` puts the ISO, relative to the Cargo target directory.
const ISO_IN_TARGET: &str = "tardis/tardis.iso";

/// The ISO path for the given values of `TARDIS_ISO` and `CARGO_TARGET_DIR`.
///
/// `TARDIS_ISO` wins. Otherwise the ISO is `tardis/tardis.iso` in the Cargo target
/// directory: `CARGO_TARGET_DIR`, or `target` in the workspace root. Empty values count
/// as unset.
#[must_use]
pub fn iso_path_from(tardis_iso: Option<OsString>, cargo_target_dir: Option<OsString>) -> PathBuf {
    let set = |value: Option<OsString>| value.filter(|v| !v.is_empty());
    if let Some(iso) = set(tardis_iso) {
        return PathBuf::from(iso);
    }
    let target = set(cargo_target_dir).map_or_else(
        || Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target"),
        PathBuf::from,
    );
    target.join(ISO_IN_TARGET)
}

/// The ISO the harness boots: `TARDIS_ISO`, or the output of `scripts/build-kernel.sh`.
#[must_use]
pub fn default_iso_path() -> PathBuf {
    iso_path_from(
        std::env::var_os(ISO_ENV),
        std::env::var_os("CARGO_TARGET_DIR"),
    )
}

/// The QEMU binary the harness runs: `TARDIS_QEMU`, or `qemu-system-x86_64`.
#[must_use]
pub fn default_qemu_program() -> PathBuf {
    std::env::var_os(QEMU_ENV)
        .filter(|v| !v.is_empty())
        .map_or_else(|| PathBuf::from(DEFAULT_QEMU), PathBuf::from)
}

/// Fails with the instruction to build the kernel when the ISO does not exist.
///
/// # Errors
///
/// When `iso` is not a file.
pub fn ensure_iso_exists(iso: &Path) -> Result<()> {
    ensure!(
        iso.is_file(),
        "kernel ISO not found at {}: build it with scripts/build-kernel.sh, or set {ISO_ENV} \
         to an existing ISO",
        iso.display()
    );
    Ok(())
}

/// Doubles the commas of a path, as QEMU's option parser requires inside `key=value`
/// lists.
fn escape_commas(path: &Path) -> OsString {
    let mut escaped = Vec::new();
    for &byte in path.as_os_str().as_bytes() {
        escaped.push(byte);
        if byte == b',' {
            escaped.push(byte);
        }
    }
    OsString::from_vec(escaped)
}

/// A fault QEMU injects into the checkpoint device, through its `blkdebug` driver.
///
/// A kill cannot make a device request fail, so the kernel's handling of a commit that
/// returns an error needs a device that fails on purpose.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiskFault {
    /// Every flush that reaches the image fails with an I/O error. Reads and writes
    /// succeed.
    FlushFails,
    /// Only the n-th flush that reaches the image in this boot fails with an I/O error;
    /// 1 is the first. Every other request succeeds, so the device is healthy again
    /// right after.
    ///
    /// QEMU answers a flush itself, without asking the image, when nothing was written
    /// since the last flush that succeeded or since the image was opened. A commit asks
    /// for three flushes: one before its first write, one after the payload, and the
    /// final one after the header. On a device whose last commit succeeded the first
    /// of them has nothing to flush, so two reach the image: 1 fails the flush after
    /// the payload of the first commit of the boot, and 2 fails its final flush, when
    /// the header is already on the device.
    FlushFailsOnce(NonZeroU32),
}

/// The first line of every `blkdebug` configuration the harness writes, before the
/// name of the fault. QEMU reads it as a comment; the model machine reads the fault
/// from it.
const FAULT_MARKER: &str = "# tardis-harness disk fault: ";

impl DiskFault {
    /// The name of the fault in the first line of its configuration.
    fn name(self) -> String {
        match self {
            Self::FlushFails => "flush-fails".to_owned(),
            Self::FlushFailsOnce(nth) => format!("flush-fails-once {nth}"),
        }
    }

    /// The `blkdebug` configuration that injects the fault.
    ///
    /// For [`DiskFault::FlushFailsOnce`] the configuration counts flushes with the
    /// state of `blkdebug`: the state starts at 1, every flush that reaches the image
    /// moves it up by one, and the error is injected in the state of the n-th flush.
    #[must_use]
    pub fn blkdebug_config(self) -> String {
        let mut text = format!("{FAULT_MARKER}{}\n", self.name());
        match self {
            Self::FlushFails => text.push_str(
                "[inject-error]\nevent = \"flush_to_disk\"\nerrno = \"5\"\nonce = \"off\"\n",
            ),
            Self::FlushFailsOnce(nth) => {
                let _ = write!(
                    text,
                    "[inject-error]\nevent = \"flush_to_disk\"\nstate = \"{nth}\"\nerrno = \"5\"\n\
                     once = \"on\"\n"
                );
                for state in 1..=nth.get() {
                    let _ = write!(
                        text,
                        "\n[set-state]\nevent = \"flush_to_disk\"\nstate = \"{state}\"\n\
                         new_state = \"{}\"\n",
                        u64::from(state) + 1
                    );
                }
            }
        }
        text
    }

    /// The fault a configuration written by [`blkdebug_config`](Self::blkdebug_config)
    /// injects; `None` for any other text.
    #[must_use]
    pub fn from_blkdebug_config(text: &str) -> Option<Self> {
        let name = text.lines().next()?.strip_prefix(FAULT_MARKER)?;
        let fault = match name.split_once(' ') {
            None if name == "flush-fails" => Self::FlushFails,
            Some(("flush-fails-once", nth)) => Self::FlushFailsOnce(nth.parse().ok()?),
            _ => return None,
        };
        (fault.blkdebug_config() == text).then_some(fault)
    }

    /// Whether the `flush`-th flush that reaches the image in a boot fails; 1 is the
    /// first.
    #[must_use]
    pub const fn fails_flush(self, flush: u64) -> bool {
        match self {
            Self::FlushFails => true,
            Self::FlushFailsOnce(nth) => flush == nth.get() as u64,
        }
    }
}

/// The image path and the fault in the `file=` value of the checkpoint drive: a plain
/// path, or `blkdebug:<configuration>:<image>`.
///
/// # Errors
///
/// When the configuration of a `blkdebug:` value cannot be read or was not written by
/// [`DiskFault::blkdebug_config`].
pub fn parse_disk_file(file: &str) -> Result<(PathBuf, Option<DiskFault>)> {
    let Some(rest) = file.strip_prefix("blkdebug:") else {
        return Ok((PathBuf::from(file), None));
    };
    let (config, image) = rest
        .split_once(':')
        .with_context(|| format!("{file:?} is not blkdebug:<configuration>:<image>"))?;
    let text = std::fs::read_to_string(config).with_context(|| format!("reading {config}"))?;
    let fault = DiskFault::from_blkdebug_config(&text)
        .with_context(|| format!("{config} is not a fault configuration of the harness"))?;
    Ok((PathBuf::from(image), Some(fault)))
}

/// Everything that varies between two QEMU runs of the harness.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QemuConfig {
    program: PathBuf,
    iso: PathBuf,
    disk: PathBuf,
    halt_after_epoch: Option<Epoch>,
    resume_epoch: Option<Epoch>,
    qmp_socket: Option<PathBuf>,
    disk_fault: Option<DiskFault>,
    write_log: Option<PathBuf>,
    env: Vec<(OsString, OsString)>,
}

impl QemuConfig {
    /// A machine that boots `iso` with `disk` as its checkpoint device, run with
    /// [`default_qemu_program`].
    #[must_use]
    pub fn new(iso: impl Into<PathBuf>, disk: impl Into<PathBuf>) -> Self {
        Self {
            program: default_qemu_program(),
            iso: iso.into(),
            disk: disk.into(),
            halt_after_epoch: None,
            resume_epoch: None,
            qmp_socket: None,
            disk_fault: None,
            write_log: None,
            env: Vec::new(),
        }
    }

    /// Makes the checkpoint device fail as `fault` describes. `None` is a healthy
    /// device.
    ///
    /// [`spawn`](Self::spawn) writes the `blkdebug` configuration to
    /// [`blkdebug_config_path`](Self::blkdebug_config_path).
    #[must_use]
    pub const fn disk_fault(mut self, fault: Option<DiskFault>) -> Self {
        self.disk_fault = fault;
        self
    }

    /// Where the `blkdebug` configuration of a [`DiskFault`] is written: next to the
    /// disk image, with `.blkdebug` appended to its name.
    #[must_use]
    pub fn blkdebug_config_path(&self) -> PathBuf {
        let mut path = self.disk.clone().into_os_string();
        path.push(".blkdebug");
        PathBuf::from(path)
    }

    /// Records every write and flush request that reaches the image in a file at `log`,
    /// for [`crate::writelog::read_write_log`]. `None` records nothing.
    ///
    /// QEMU's `blklogwrites` driver is put over the image; [`spawn`](Self::spawn)
    /// starts the log file empty. A write log and a [`DiskFault`] cannot be combined.
    #[must_use]
    pub fn write_log(mut self, log: Option<PathBuf>) -> Self {
        self.write_log = log;
        self
    }

    /// Runs `program` in place of QEMU. It receives the same command line.
    #[must_use]
    pub fn program(mut self, program: impl Into<PathBuf>) -> Self {
        self.program = program.into();
        self
    }

    /// Asks the kernel to print `HALT <epoch>` and leave QEMU right after it
    /// acknowledged the commit of `epoch`. `None` lets it run until it is killed.
    #[must_use]
    pub const fn halt_after_epoch(mut self, epoch: Option<Epoch>) -> Self {
        self.halt_after_epoch = epoch;
        self
    }

    /// Asks the kernel to resume the retained epoch `epoch` in place of the newest one.
    /// When the device does not retain it, the kernel prints `NO SUCH EPOCH`, lists the
    /// retained epochs and halts. `None` resumes the newest.
    #[must_use]
    pub const fn resume_epoch(mut self, epoch: Option<Epoch>) -> Self {
        self.resume_epoch = epoch;
        self
    }

    /// Opens a QMP server on a Unix socket at `socket`, for [`crate::qmp::QmpClient`].
    #[must_use]
    pub fn qmp_socket(mut self, socket: Option<PathBuf>) -> Self {
        self.qmp_socket = socket;
        self
    }

    /// Sets an environment variable of the process.
    #[must_use]
    pub fn env(mut self, key: impl Into<OsString>, value: impl Into<OsString>) -> Self {
        self.env.push((key.into(), value.into()));
        self
    }

    /// The program that is run.
    #[must_use]
    pub fn program_path(&self) -> &Path {
        &self.program
    }

    /// The ISO that is booted.
    #[must_use]
    pub fn iso_path(&self) -> &Path {
        &self.iso
    }

    /// The command line, without the program.
    #[must_use]
    pub fn args(&self) -> Vec<OsString> {
        let mut args: Vec<OsString> = [
            // Determinism: single-threaded TCG, a fixed CPU model, virtual time that is
            // the instruction count, and an RTC that follows virtual time.
            "-accel",
            "tcg",
            "-smp",
            "1",
            "-cpu",
            "qemu64",
            "-icount",
            "shift=0,sleep=off,align=off",
            "-rtc",
            "base=2026-01-01T00:00:00,clock=vm",
            // No devices but the ones named here, no window, and no reset loop: a
            // triple fault ends the process.
            "-nodefaults",
            "-display",
            "none",
            "-no-reboot",
            "-machine",
            "pc",
            "-m",
            "128M",
            // A VGA device, so that Limine hands the kernel a framebuffer.
            "-vga",
            "std",
            // COM1 on standard output; nothing is read from standard input.
            "-serial",
            "stdio",
            // The clean stop: a write to port 0xf4 ends the process.
            "-device",
            "isa-debug-exit,iobase=0xf4,iosize=0x04",
            // The firmware boots from the devices with a boot index and sets up no
            // other disk. The checkpoint device has none, so it is no BIOS disk and
            // nothing before the kernel can read or write it.
            "-boot",
            "strict=on",
        ]
        .into_iter()
        .map(OsString::from)
        .collect();

        let mut cdrom = OsString::from("file=");
        cdrom.push(escape_commas(&self.iso));
        cdrom.push(",format=raw,if=none,id=cd0,media=cdrom,readonly=on");
        args.extend([
            "-drive".into(),
            cdrom,
            "-device".into(),
            "ide-cd,drive=cd0,bus=ide.1,unit=0,bootindex=0".into(),
        ]);

        // The checkpoint device: a raw image, so a completed guest write is a completed
        // write to the file, and a guest flush is an fdatasync.
        let mut disk = OsString::new();
        if let Some(log) = &self.write_log {
            // `blklogwrites` over the image file: the same bytes reach the image, and
            // every request is recorded on its way.
            disk.push("driver=blklogwrites,log.driver=file,log.filename=");
            disk.push(escape_commas(log));
            disk.push(",log-super-update-interval=1,file.driver=file,file.filename=");
            disk.push(escape_commas(&self.disk));
            disk.push(",if=none,id=disk0,cache=writethrough");
        } else {
            disk.push(self.plain_disk_drive());
        }
        args.extend([
            "-drive".into(),
            disk,
            "-device".into(),
            "virtio-blk-pci,drive=disk0".into(),
        ]);

        if let Some(epoch) = self.halt_after_epoch {
            args.extend([
                "-fw_cfg".into(),
                format!("name={HALT_AFTER_EPOCH_FW_CFG},string={epoch}").into(),
            ]);
        }
        if let Some(epoch) = self.resume_epoch {
            args.extend([
                "-fw_cfg".into(),
                format!("name={RESUME_EPOCH_FW_CFG},string={epoch}").into(),
            ]);
        }
        if let Some(socket) = &self.qmp_socket {
            let mut qmp = OsString::from("unix:");
            qmp.push(escape_commas(socket));
            qmp.push(",server=on,wait=off");
            args.extend(["-qmp".into(), qmp]);
        }
        args
    }

    /// The `-drive` value of the checkpoint device without a write log.
    fn plain_disk_drive(&self) -> OsString {
        let mut disk = OsString::from("file=");
        if self.disk_fault.is_some() {
            // `blkdebug:<configuration>:<image>` puts the fault injector under the raw
            // format driver.
            disk.push("blkdebug:");
            disk.push(escape_commas(&self.blkdebug_config_path()));
            disk.push(":");
        }
        disk.push(escape_commas(&self.disk));
        disk.push(",format=raw,if=none,id=disk0,cache=writethrough");
        disk
    }

    /// Starts the process.
    ///
    /// # Errors
    ///
    /// When the program cannot be started, the configuration of a [`DiskFault`] or the
    /// empty write log cannot be written, or both a fault and a write log are asked for.
    pub fn spawn(&self) -> Result<Machine> {
        if let Some(log) = &self.write_log {
            ensure!(
                self.disk_fault.is_none(),
                "a write log and a disk fault cannot be combined in one boot"
            );
            std::fs::File::create(log).with_context(|| format!("creating {}", log.display()))?;
        }
        if let Some(fault) = self.disk_fault {
            let config = self.blkdebug_config_path();
            ensure!(
                !config.as_os_str().as_bytes().contains(&b':'),
                "a disk fault needs an image path without a colon, which separates the \
                 parts of a blkdebug file name: {}",
                self.disk.display()
            );
            std::fs::write(&config, fault.blkdebug_config())
                .with_context(|| format!("writing {}", config.display()))?;
        }
        let mut command = Command::new(&self.program);
        command
            .args(self.args())
            .envs(self.env.iter().map(|(k, v)| (k, v)))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let mut child = command
            .spawn()
            .with_context(|| format!("starting {}", self.program.display()))?;
        let serial = child
            .stdout
            .take()
            .context("the child has no standard output")?;
        let mut stderr = child
            .stderr
            .take()
            .context("the child has no standard error")?;
        let stderr = tokio::spawn(async move {
            let mut text = Vec::new();
            // What was read before a failure is still worth reporting.
            let _ = stderr.read_to_end(&mut text).await;
            String::from_utf8_lossy(&text).into_owned()
        });
        Ok(Machine {
            child,
            serial: Some(serial),
            stderr,
        })
    }
}

/// A running QEMU process.
///
/// Dropping it kills the process.
#[derive(Debug)]
pub struct Machine {
    child: Child,
    serial: Option<ChildStdout>,
    stderr: JoinHandle<String>,
}

impl Machine {
    /// The serial output of the guest. Reading returns end of file once the process is
    /// gone and everything it wrote was read.
    ///
    /// # Errors
    ///
    /// When the stream was taken before.
    pub fn take_serial(&mut self) -> Result<ChildStdout> {
        self.serial
            .take()
            .context("the serial stream was already taken")
    }

    /// Sends `SIGKILL` to the process. Killing a process that already exited is not an
    /// error.
    ///
    /// # Errors
    ///
    /// When the signal cannot be sent.
    pub fn kill(&mut self) -> Result<()> {
        match self.child.start_kill() {
            Ok(()) => Ok(()),
            // The process exited and was reaped already.
            Err(error) if error.kind() == std::io::ErrorKind::InvalidInput => Ok(()),
            Err(error) => Err(error).context("killing the machine"),
        }
    }

    /// Waits for the process to end and returns its status and what it wrote to
    /// standard error.
    ///
    /// # Errors
    ///
    /// When waiting fails.
    pub async fn wait(mut self) -> Result<(ExitStatus, String)> {
        let status = self.child.wait().await.context("waiting for the machine")?;
        let stderr = self.stderr.await.context("collecting standard error")?;
        Ok((status, stderr))
    }
}

/// Whether `args` holds `flag` followed by a value for which `accept` holds.
#[must_use]
pub fn has_flag_value(args: &[OsString], flag: &str, accept: impl Fn(&OsStr) -> bool) -> bool {
    args.windows(2)
        .any(|pair| pair[0] == flag && accept(&pair[1]))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> QemuConfig {
        QemuConfig::new("/tmp/t.iso", "/tmp/disk.img").program("qemu-system-x86_64")
    }

    fn joined(config: &QemuConfig) -> String {
        config
            .args()
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join(" ")
    }

    #[test]
    fn the_command_line_is_the_fixed_one() {
        assert_eq!(
            joined(&config()),
            "-accel tcg -smp 1 -cpu qemu64 -icount shift=0,sleep=off,align=off \
             -rtc base=2026-01-01T00:00:00,clock=vm -nodefaults -display none -no-reboot \
             -machine pc -m 128M -vga std -serial stdio \
             -device isa-debug-exit,iobase=0xf4,iosize=0x04 -boot strict=on \
             -drive file=/tmp/t.iso,format=raw,if=none,id=cd0,media=cdrom,readonly=on \
             -device ide-cd,drive=cd0,bus=ide.1,unit=0,bootindex=0 \
             -drive file=/tmp/disk.img,format=raw,if=none,id=disk0,cache=writethrough \
             -device virtio-blk-pci,drive=disk0"
        );
    }

    #[test]
    fn the_halt_knob_and_the_qmp_socket_are_optional() {
        let config = config()
            .halt_after_epoch(Some(Epoch(4)))
            .resume_epoch(Some(Epoch(2)))
            .qmp_socket(Some("/tmp/q.sock".into()));
        let line = joined(&config);
        assert!(line.ends_with(
            " -fw_cfg name=opt/tardis/halt_after_epoch,string=4 \
             -fw_cfg name=opt/tardis/resume_epoch,string=2 \
             -qmp unix:/tmp/q.sock,server=on,wait=off"
        ));
        let args = config.args();
        assert!(has_flag_value(&args, "-fw_cfg", |v| v
            .to_string_lossy()
            .ends_with("string=4")));
        assert!(!has_flag_value(&args, "-fw_cfg", OsStr::is_empty));
        assert!(!has_flag_value(&self::config().args(), "-qmp", |_| true));
    }

    #[test]
    fn a_disk_fault_puts_blkdebug_under_the_image() {
        let config = config().disk_fault(Some(DiskFault::FlushFails));
        assert_eq!(
            config.blkdebug_config_path(),
            Path::new("/tmp/disk.img.blkdebug")
        );
        assert!(joined(&config).contains(
            "-drive file=blkdebug:/tmp/disk.img.blkdebug:/tmp/disk.img,format=raw,if=none,\
             id=disk0,cache=writethrough -device virtio-blk-pci,drive=disk0"
        ));
        assert_eq!(joined(&config.disk_fault(None)), joined(&self::config()));
    }

    #[test]
    fn a_write_log_puts_blklogwrites_over_the_image() {
        let config = config().write_log(Some("/tmp/a,b.log".into()));
        assert!(joined(&config).contains(
            "-drive driver=blklogwrites,log.driver=file,log.filename=/tmp/a,,b.log,\
             log-super-update-interval=1,file.driver=file,file.filename=/tmp/disk.img,\
             if=none,id=disk0,cache=writethrough -device virtio-blk-pci,drive=disk0"
        ));
        assert_eq!(joined(&config.write_log(None)), joined(&self::config()));
    }

    #[tokio::test]
    async fn a_write_log_starts_empty_and_excludes_a_disk_fault() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("disk.log");
        std::fs::write(&log, b"the log of an earlier boot").unwrap();
        let logged = QemuConfig::new("/tmp/t.iso", dir.path().join("disk.img"))
            .program("true")
            .write_log(Some(log.clone()));
        logged.spawn().unwrap().wait().await.unwrap();
        assert!(std::fs::read(&log).unwrap().is_empty());

        let message = logged
            .clone()
            .disk_fault(Some(DiskFault::FlushFails))
            .spawn()
            .unwrap_err()
            .to_string();
        assert!(message.contains("cannot be combined"), "{message}");
        let nowhere = logged.write_log(Some("/no/such/dir/disk.log".into()));
        assert!(nowhere
            .spawn()
            .unwrap_err()
            .to_string()
            .contains("disk.log"));
    }

    #[tokio::test]
    async fn a_disk_fault_writes_its_configuration_at_spawn() {
        let dir = tempfile::tempdir().unwrap();
        let disk = dir.path().join("disk.img");
        let faulty = QemuConfig::new("/tmp/t.iso", &disk)
            .program("true")
            .disk_fault(Some(DiskFault::FlushFails));
        let machine = faulty.spawn().unwrap();
        machine.wait().await.unwrap();
        let text = std::fs::read_to_string(faulty.blkdebug_config_path()).unwrap();
        assert!(text.starts_with("# tardis-harness disk fault: flush-fails\n[inject-error]\n"));
        assert!(text.contains("event = \"flush_to_disk\""));

        let colon = QemuConfig::new("/tmp/t.iso", dir.path().join("a:b.img"))
            .program("true")
            .disk_fault(Some(DiskFault::FlushFails));
        let message = colon.spawn().unwrap_err().to_string();
        assert!(message.contains("without a colon"));

        let nowhere = QemuConfig::new("/tmp/t.iso", "/no/such/dir/disk.img")
            .program("true")
            .disk_fault(Some(DiskFault::FlushFails));
        let message = nowhere.spawn().unwrap_err().to_string();
        assert!(message.contains("disk.img.blkdebug"));
    }

    #[test]
    fn a_single_failing_flush_is_counted_with_blkdebug_states() {
        let third = DiskFault::FlushFailsOnce(NonZeroU32::new(3).unwrap());
        let text = third.blkdebug_config();
        assert_eq!(
            text,
            "# tardis-harness disk fault: flush-fails-once 3\n\
             [inject-error]\nevent = \"flush_to_disk\"\nstate = \"3\"\nerrno = \"5\"\nonce = \"on\"\n\
             \n[set-state]\nevent = \"flush_to_disk\"\nstate = \"1\"\nnew_state = \"2\"\n\
             \n[set-state]\nevent = \"flush_to_disk\"\nstate = \"2\"\nnew_state = \"3\"\n\
             \n[set-state]\nevent = \"flush_to_disk\"\nstate = \"3\"\nnew_state = \"4\"\n"
        );
        assert_eq!(
            (1..=5).map(|n| third.fails_flush(n)).collect::<Vec<_>>(),
            [false, false, true, false, false]
        );
        assert!(DiskFault::FlushFails.fails_flush(1) && DiskFault::FlushFails.fails_flush(99));
    }

    #[test]
    fn a_fault_is_read_back_from_its_configuration_only() {
        for fault in [
            DiskFault::FlushFails,
            DiskFault::FlushFailsOnce(NonZeroU32::MIN),
            DiskFault::FlushFailsOnce(NonZeroU32::new(7).unwrap()),
        ] {
            let text = fault.blkdebug_config();
            assert_eq!(DiskFault::from_blkdebug_config(&text), Some(fault));
            // Anything changed after the first line is not the harness's configuration.
            assert_eq!(DiskFault::from_blkdebug_config(&format!("{text}\n")), None);
        }
        for text in [
            "",
            "[inject-error]\n",
            "# tardis-harness disk fault: explode\n",
            "# tardis-harness disk fault: flush-fails-once 0\n",
            "# tardis-harness disk fault: flush-fails-once\n",
            "# tardis-harness disk fault: flush-fails now\n",
        ] {
            assert_eq!(DiskFault::from_blkdebug_config(text), None, "{text:?}");
        }
    }

    #[test]
    fn the_disk_file_value_names_the_image_and_the_fault() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            parse_disk_file("/tmp/disk.img").unwrap(),
            (PathBuf::from("/tmp/disk.img"), None)
        );
        let config = dir.path().join("disk.img.blkdebug");
        std::fs::write(&config, DiskFault::FlushFails.blkdebug_config()).unwrap();
        let value = format!("blkdebug:{}:/tmp/disk.img", config.display());
        assert_eq!(
            parse_disk_file(&value).unwrap(),
            (PathBuf::from("/tmp/disk.img"), Some(DiskFault::FlushFails))
        );
        std::fs::write(&config, "[inject-error]\n").unwrap();
        let foreign = parse_disk_file(&value).unwrap_err().to_string();
        assert!(foreign.contains("not a fault configuration"), "{foreign}");
        assert!(parse_disk_file("blkdebug:/no/such/file:/tmp/disk.img").is_err());
        assert!(parse_disk_file("blkdebug:only-one-part").is_err());
    }

    #[test]
    fn commas_in_paths_are_doubled() {
        let config = QemuConfig::new("/tmp/a,b.iso", "/tmp/c,,d.img");
        let line = joined(&config);
        assert!(line.contains("file=/tmp/a,,b.iso,format=raw,if=none,id=cd0"));
        assert!(line.contains("file=/tmp/c,,,,d.img,format=raw,if=none"));
        assert_eq!(escape_commas(Path::new("plain")), "plain");
        assert_eq!(escape_commas(Path::new("end,")), "end,,");
    }

    #[test]
    fn accessors_return_what_was_set() {
        let config = config().program("/opt/qemu").env("A", "b");
        assert_eq!(config.program_path(), Path::new("/opt/qemu"));
        assert_eq!(config.iso_path(), Path::new("/tmp/t.iso"));
        assert_eq!(config.env, vec![("A".into(), "b".into())]);
    }

    #[test]
    fn the_iso_is_found_through_the_environment() {
        assert_eq!(
            iso_path_from(Some("/x/my.iso".into()), Some("/t".into())),
            Path::new("/x/my.iso")
        );
        assert_eq!(
            iso_path_from(None, Some("/t".into())),
            Path::new("/t/tardis/tardis.iso")
        );
        assert_eq!(
            iso_path_from(Some(OsString::new()), Some("/t".into())),
            Path::new("/t/tardis/tardis.iso")
        );
        let fallback = iso_path_from(None, Some(OsString::new()));
        assert!(fallback.ends_with("../../target/tardis/tardis.iso"));
        assert!(fallback.starts_with(env!("CARGO_MANIFEST_DIR")));
        // Whatever the environment of this test run, the defaults are not empty.
        assert!(default_iso_path().ends_with("tardis.iso") || std::env::var_os(ISO_ENV).is_some());
        assert!(!default_qemu_program().as_os_str().is_empty());
    }

    #[test]
    fn a_missing_iso_says_how_to_build_it() {
        let dir = tempfile::tempdir().unwrap();
        let iso = dir.path().join("tardis.iso");
        let message = ensure_iso_exists(&iso).unwrap_err().to_string();
        assert!(message.contains("kernel ISO not found at"));
        assert!(message.contains("scripts/build-kernel.sh"));
        assert!(message.contains("TARDIS_ISO"));
        std::fs::write(&iso, b"iso").unwrap();
        ensure_iso_exists(&iso).unwrap();
    }

    #[tokio::test]
    async fn a_process_is_started_read_and_reaped() {
        // `sh` ignores the QEMU flags after `-c <script>`.
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("machine.sh");
        std::fs::write(
            &script,
            "#!/bin/sh\necho \"TICK $GREETING\"\necho oops >&2\nexit 3\n",
        )
        .unwrap();
        let mut permissions = std::fs::metadata(&script).unwrap().permissions();
        std::os::unix::fs::PermissionsExt::set_mode(&mut permissions, 0o755);
        std::fs::set_permissions(&script, permissions).unwrap();

        let mut machine = config()
            .program(&script)
            .env("GREETING", "7")
            .spawn()
            .unwrap();
        let mut serial = machine.take_serial().unwrap();
        assert!(machine.take_serial().is_err());
        let mut output = String::new();
        serial.read_to_string(&mut output).await.unwrap();
        assert_eq!(output, "TICK 7\n");
        let (status, stderr) = machine.wait().await.unwrap();
        assert_eq!(status.code(), Some(3));
        assert_eq!(stderr, "oops\n");
    }

    #[tokio::test]
    async fn a_kill_ends_the_process_and_may_be_repeated() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("sleeper.sh");
        std::fs::write(&script, "#!/bin/sh\nexec sleep 600\n").unwrap();
        let mut permissions = std::fs::metadata(&script).unwrap().permissions();
        std::os::unix::fs::PermissionsExt::set_mode(&mut permissions, 0o755);
        std::fs::set_permissions(&script, permissions).unwrap();

        let mut machine = config().program(&script).spawn().unwrap();
        machine.kill().unwrap();
        machine.kill().unwrap();
        let (status, _) = machine.wait().await.unwrap();
        assert_eq!(
            std::os::unix::process::ExitStatusExt::signal(&status),
            Some(9)
        );
    }

    #[tokio::test]
    async fn a_program_that_does_not_exist_is_an_error() {
        let error = config().program("/no/such/qemu").spawn().unwrap_err();
        assert!(error.to_string().contains("/no/such/qemu"));
    }
}

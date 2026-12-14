//! Host-side test harness for TardisOS.
//!
//! The harness boots the kernel under QEMU, kills the virtual machine at chosen moments,
//! reads the kernel's serial output and damages disk images on purpose. Its tests are the
//! observable half of the Milestone 0 and Milestone 1 boundaries: what the proofs in
//! `tardis-slot` and `tardis-epoch` cannot reach is checked here against a running
//! kernel.
//!
//! The QEMU flags the harness must use, and the reasons for each, are recorded in
//! `docs/adr/0001-milestone-0-decisions.md`.
//!
//! # Modules
//!
//! | Module | Contents |
//! |---|---|
//! | [`serial`] | The serial contract: [`SerialEvent`], [`parse_line`], [`LineSplitter`] |
//! | [`qemu`] | The fixed QEMU command line ([`QemuConfig`]) and the running [`Machine`] |
//! | [`qmp`] | A QMP client for screendumps |
//! | [`screen`] | Reading the kernel's text back from a screendump: [`Picture`], [`ScreenStatus`] |
//! | [`kill`] | When to kill: [`KillPlan`], [`KillTracker`], seeded [`KillSchedule`]s |
//! | [`image`] | Disk images: [`DiskImage`], slot inspection, [`Region`]s and [`Damage`] |
//! | [`session`] | [`BootSession`]: boot, observe, kill or halt; returns [`BootTranscript`]s |
//! | [`check`] | The observable properties as pure functions over transcripts |
//! | [`campaign`] | The resumable log of a long run of kill schedules |
//! | [`model`] | A host program that stands in for QEMU and the kernel, for the harness's own tests |
//!
//! # A boot, start to end
//!
//! ```no_run
//! use tardis_harness::{
//!     check_all, BootRequest, BootSession, CheckOptions, DiskImage, EventKind, KillPlan,
//!     DEFAULT_GEOMETRY,
//! };
//! use tardis_slot::Epoch;
//!
//! # async fn demo() -> anyhow::Result<()> {
//! let disk = DiskImage::create_blank("/tmp/slots.img", DEFAULT_GEOMETRY)?;
//! let session = BootSession::new(disk);
//! // Let the kernel commit twice and stop cleanly, then pull the plug on a second boot.
//! let first = session.boot(&BootRequest::halt_after(Epoch(2))).await?;
//! let second = session
//!     .boot(&BootRequest::kill(KillPlan::at_first(EventKind::Commit)))
//!     .await?;
//! let third = session
//!     .boot(&BootRequest::kill(KillPlan::at_first(EventKind::BootReport)))
//!     .await?;
//! assert_eq!(check_all(&[first, second, third], CheckOptions::default()), vec![]);
//! # Ok(())
//! # }
//! ```
//!
//! The harness runs on Unix hosts only: a kill is a `SIGKILL`.

pub mod campaign;
pub mod check;
pub mod image;
pub mod kill;
pub mod model;
pub mod qemu;
pub mod qmp;
pub mod screen;
pub mod serial;
pub mod session;
pub mod writelog;

pub use campaign::{ScheduleLog, ScheduleOutcome};
pub use check::{
    check_all, check_boot_shape, check_epochs_monotone, check_no_failed_commits,
    check_resume_bounds, check_retained, check_zero_only_without_commit, CheckOptions, Violation,
    CHECK_UPPER_BOUND, DEFAULT_RETENTION,
};
pub use image::{
    Damage, DiskImage, DiskReport, FileDevice, ReadBack, Region, SlotDigests, SlotState,
    DEFAULT_GEOMETRY, DEFAULT_SLOT_SECTORS,
};
pub use kill::{
    past_epoch, KillPlan, KillSchedule, KillTracker, ScheduleShape, Seed, SeededRng, DISK_POLL,
};
pub use qemu::{default_iso_path, default_qemu_program, DiskFault, Machine, QemuConfig};
pub use qmp::QmpClient;
pub use screen::{check_status, reported_states, Picture, ScreenStatus, TextRow};
pub use serial::{parse_line, Counter, EventKind, LineSplitter, SerialEvent};
pub use session::{
    classify_landing, BootEnd, BootRequest, BootSession, BootTranscript, KillLanding, Retained,
    Screendump,
};
pub use writelog::{read_write_log, LoggedRequest};

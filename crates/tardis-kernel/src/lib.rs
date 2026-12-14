//! The TardisOS kernel library: everything except the entry point.
//!
//! A `no_std` `x86_64` kernel booted by Limine and run under QEMU (`docs/milestone-0.md`,
//! `docs/milestone-1.md`). It boots to a serial line, brings up the virtio-blk device
//! behind `tardis_slot::BlockDevice`, runs `tardis_epoch`'s recovery, and then runs one
//! task, the counter, which it stops every N machine steps to commit the task's pages
//! and registers as a new epoch. A commit writes only the cells that changed since the
//! epoch it was derived from, and the device keeps the last K epochs. After a power cut
//! the next boot resumes the newest acknowledged epoch, or a retained older one if the
//! boot asks for it.
//!
//! The kernel only runs on `x86_64-unknown-none`. The binary (`src/main.rs`) holds the
//! entry point `kmain` and the Limine requests; this library holds the drivers, so that
//! its API is public and documented. The library also builds for the host, for its unit
//! tests only (`cargo test -p tardis-kernel --lib`): they test the pure parts and run
//! nothing privileged.
//!
//! | Module | Contents |
//! |---|---|
//! | [`arch`] | Port I/O, CPU registers, GDT and TSS, IDT and trap frames, PIC, paging, the local APIC timer |
//! | [`serial`] | COM1 and [`serial_println!`], the test oracle |
//! | [`debug_exit`] | Leaving QEMU through isa-debug-exit |
//! | [`mem`], [`heap`], [`cell`] | Address types and translations, the heap, boot-time statics |
//! | [`pci`], [`virtio_blk`] | PCI configuration space and the block driver behind `BlockDevice` |
//! | [`fw_cfg`] | The `opt/tardis/halt_after_epoch` and `opt/tardis/resume_epoch` knobs |
//! | [`storage`] | Recovery at boot, the boot report, the `RETAIN` lines |
//! | [`framebuffer`], [`font`] | Text on the framebuffer |
//! | [`region`] | The page layout of the task's region, shared with `build.rs` |
//! | [`task`] | The counter task: its region, code, register context, and the resume path |
//! | [`trigger`] | "N machine steps": the trigger boundary and the QEMU implementation |
//! | [`machine`] | Start or resume the task; the stop-the-task commit |
//! | [`config`] | Build-time settings: the checkpoint interval N, K, the image geometry |
//! | `timer_probe` | Optional feature, off by default |
#![cfg_attr(not(test), no_std)]

extern crate alloc;

pub mod arch;
pub mod cell;
pub mod config;
pub mod debug_exit;
pub mod font;
pub mod framebuffer;
pub mod fw_cfg;
pub mod heap;
pub mod machine;
pub mod mem;
#[cfg(not(test))]
mod panic;
pub mod pci;
/// The page layout of the task's region: page numbers, the task's cell count and the
/// default K. Plain constants, so that `build.rs` can include the file to size the
/// checkpoint disk.
pub mod region;
pub mod serial;
pub mod storage;
pub mod task;
#[cfg(feature = "timer-probe")]
pub mod timer_probe;
pub mod trigger;
pub mod virtio_blk;

use tardis_epoch::Layout;
use tardis_slot::Epoch;

/// What the boot path hands to whatever runs next.
#[derive(Debug)]
pub struct Booted {
    /// The local APIC, with its timer masked and the divider set to 1.
    pub lapic: arch::lapic::Lapic,
    /// The `opt/tardis/halt_after_epoch` test knob, if the harness set it.
    pub halt_after_epoch: Option<Epoch>,
    /// The checkpoint device.
    pub device: virtio_blk::VirtioBlk,
    /// The layout of the checkpoint device: its geometry, K and the task's cells.
    pub layout: Layout,
    /// What recovery decided, with its report printed.
    pub boot: storage::Boot,
    /// The screen, when the bootloader provided a usable one.
    pub framebuffer: Option<framebuffer::Framebuffer>,
}

//! The TardisOS kernel library: everything except the entry point.
//!
//! A `no_std` `x86_64` kernel booted by Limine and run under QEMU. This stage (build-order
//! step 5 of `docs/milestone-0.md`) boots to a serial line, brings up the virtio-blk
//! device behind `tardis_slot::BlockDevice`, runs recovery and reports what it found.
//! The counter task, the checkpoint trigger and resumption build on it.
//!
//! The crate only builds for `x86_64-unknown-none`. The binary (`src/main.rs`) holds the
//! entry point `kmain` and the Limine requests; this library holds the drivers, so that
//! the API the next stage needs is public and documented.
//!
//! | Module | Contents |
//! |---|---|
//! | [`arch`] | Port I/O, CPU registers, GDT and TSS, IDT and trap frames, PIC, paging, the local APIC timer |
//! | [`serial`] | COM1 and [`serial_println!`], the test oracle |
//! | [`debug_exit`] | Leaving QEMU through isa-debug-exit |
//! | [`mem`], [`heap`], [`cell`] | Address types and translations, the heap, boot-time statics |
//! | [`pci`], [`virtio_blk`] | PCI configuration space and the block driver behind `BlockDevice` |
//! | [`fw_cfg`] | The `opt/tardis/halt_after_epoch` test knob |
//! | [`storage`] | Recovery at boot and the `NO VALID CHECKPOINT` report |
//! | [`framebuffer`], [`font`] | Text on the framebuffer |
//! | [`config`] | Build-time settings: the checkpoint interval N, the slot size |
//! | `selftest`, `timer_probe` | Optional features, off by default |
#![no_std]

extern crate alloc;

pub mod arch;
pub mod cell;
pub mod config;
pub mod debug_exit;
pub mod font;
pub mod framebuffer;
pub mod fw_cfg;
pub mod heap;
pub mod mem;
mod panic;
pub mod pci;
#[cfg(feature = "selftest")]
pub mod selftest;
pub mod serial;
pub mod storage;
#[cfg(feature = "timer-probe")]
pub mod timer_probe;
pub mod virtio_blk;

use tardis_slot::{CheckpointImage, Epoch, SlotId};

/// What the boot path hands to whatever runs next.
#[derive(Debug)]
pub struct Booted {
    /// The local APIC, with its timer masked and the divider set to 1.
    pub lapic: arch::lapic::Lapic,
    /// The `opt/tardis/halt_after_epoch` test knob, if the harness set it.
    pub halt_after_epoch: Option<Epoch>,
    /// The checkpoint device.
    pub device: virtio_blk::VirtioBlk,
    /// The checkpoint recovery found, with the slot that holds it.
    pub recovered: Option<(SlotId, CheckpointImage)>,
    /// The screen, when the bootloader provided a usable one.
    pub framebuffer: Option<framebuffer::Framebuffer>,
}

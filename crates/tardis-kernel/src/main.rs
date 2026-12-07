//! The TardisOS kernel: entry point and boot flow. The drivers are in the library crate.
//!
//! # Boot flow
//!
//! 1. COM1, then a banner.
//! 2. GDT, TSS, IDT; the legacy interrupt controllers are masked.
//! 3. Memory layout from Limine, the heap, the framebuffer.
//! 4. The local APIC, mapped and with its timer masked.
//! 5. The test knob `opt/tardis/halt_after_epoch` from `fw_cfg`.
//! 6. virtio-blk, then recovery: `NO VALID CHECKPOINT` and a `# DISK` line, or a
//!    `# CHECKPOINT` line for a valid slot.
//! 7. Optional features `timer-probe` and `selftest`.
//! 8. Idle.
//!
//! # Panics
//!
//! The kernel panics, which prints `# PANIC` and leaves QEMU with exit status 35, only
//! where it cannot go on and going on would risk a silent fresh start. Each site is in
//! `kmain`:
//!
//! - the bootloader does not support the Limine base revision the kernel needs, or did
//!   not answer the memory-layout requests;
//! - the local APIC cannot be set up (there would be no checkpoint trigger);
//! - the virtio-blk device is missing or unusable;
//! - recovery fails with a device error or an unusable geometry. Starting from epoch 0
//!   on a device that could not be read would be the silent fresh start the design
//!   forbids.
#![no_std]
#![no_main]

mod boot;

use tardis_kernel::arch;
use tardis_kernel::arch::lapic::{Lapic, LAPIC_VIRT};
use tardis_kernel::framebuffer::{Rgb, TextRow};
use tardis_kernel::virtio_blk::VirtioBlk;
use tardis_kernel::{config, fw_cfg, heap, mem, serial, serial_println, storage, Booted};
use tardis_slot::{BlockDevice, Epoch};

/// The kernel entry point. Limine jumps here in 64-bit mode with interrupts disabled, on
/// the stack the kernel requested.
#[no_mangle]
extern "C" fn kmain() -> ! {
    serial::init();
    serial_println!(
        "# TardisOS kernel {} N={} slot_sectors={}",
        env!("CARGO_PKG_VERSION"),
        config::CHECKPOINT_INTERVAL.0,
        config::SLOT_SECTORS
    );

    assert!(
        boot::base_revision_supported(),
        "the bootloader does not support Limine base revision 3"
    );
    // SAFETY: first and only call, on the boot CPU, with interrupts still disabled.
    unsafe {
        arch::gdt::init();
        arch::idt::init();
    }
    arch::pic::remap_and_mask();

    let Some(layout) = boot::memory_layout() else {
        panic!("the bootloader did not report the direct map and the kernel address");
    };
    mem::init(layout);
    // SAFETY: first and only call, before any allocation.
    unsafe { heap::init() };

    let mut framebuffer = boot::framebuffer();
    match framebuffer.as_mut() {
        Some(screen) => {
            let geometry = screen.layout();
            serial_println!(
                "# FRAMEBUFFER {}x{} 32 bpp",
                geometry.width,
                geometry.height
            );
            screen.clear(Rgb::BLACK);
            screen.draw_text(TextRow(0), "TARDISOS", Rgb::AMBER);
            screen.draw_labelled_number(TextRow(1), "N", config::CHECKPOINT_INTERVAL.0);
        }
        None => serial_println!("# FRAMEBUFFER none usable; serial only"),
    }

    // SAFETY: first and only call, after `mem::init` and `idt::init`.
    let lapic = match unsafe { Lapic::init() } {
        Ok(lapic) => lapic,
        Err(error) => panic!("local APIC: {error}"),
    };
    serial_println!(
        "# LAPIC mapped at {}, timer one-shot, divide by 1",
        LAPIC_VIRT
    );

    let halt_after_epoch = read_halt_knob();

    let mut device = match VirtioBlk::init() {
        Ok(device) => device,
        Err(error) => panic!("block device: {error}"),
    };
    let slot_sectors = device.geometry().slot_sectors;
    serial_println!(
        "# DISK virtio-blk at {} io={:#x} features={} capacity={} slot_sectors={}",
        device.pci_address(),
        device.io_base().0,
        device.offered_features(),
        device.capacity(),
        slot_sectors
    );
    if slot_sectors != config::SLOT_SECTORS {
        serial_println!(
            "# DISK geometry differs from the build: the device has {} sectors per slot, \
             slot-sectors.txt says {}; using the device",
            slot_sectors,
            config::SLOT_SECTORS
        );
    }

    let recovered = match storage::recover_and_report(&mut device) {
        Ok(recovered) => recovered,
        Err(error) => panic!("recovery: {error}"),
    };
    if let Some((slot, image)) = &recovered {
        let payload_bytes: usize = image.cells.iter().map(|(_, bytes)| bytes.len()).sum();
        serial_println!(
            "# CHECKPOINT slot={slot:?} epoch={} cells={} cell_bytes={payload_bytes}",
            image.epoch,
            image.cells.len()
        );
    }
    if let Some(screen) = framebuffer.as_mut() {
        let epoch = recovered
            .as_ref()
            .map_or(Epoch(0), |(_, image)| image.epoch);
        screen.draw_labelled_number(TextRow(2), "EPOCH", epoch.0);
    }

    #[allow(unused_mut)]
    let mut booted = Booted {
        lapic,
        halt_after_epoch,
        device,
        recovered,
        framebuffer,
    };
    #[cfg(feature = "timer-probe")]
    tardis_kernel::timer_probe::run(&mut booted);
    finish(booted)
}

/// Runs the self-test and leaves QEMU with its verdict.
#[cfg(feature = "selftest")]
fn finish(mut booted: Booted) -> ! {
    let verdict = tardis_kernel::selftest::run(&mut booted);
    tardis_kernel::debug_exit::exit(verdict)
}

/// Nothing left to do until the counter task exists: say so and stop the CPU. The boot
/// state is taken by value so that the device is not touched again.
#[cfg(not(feature = "selftest"))]
fn finish(booted: Booted) -> ! {
    drop(booted);
    serial_println!("# IDLE");
    tardis_kernel::arch::cpu::halt_forever()
}

/// Reads the `halt_after_epoch` knob and reports it. A knob that is present but
/// unreadable is reported and ignored, never guessed.
fn read_halt_knob() -> Option<Epoch> {
    match fw_cfg::halt_after_epoch() {
        Ok(Some(epoch)) => {
            serial_println!("# FWCFG {}={epoch}", fw_cfg::HALT_AFTER_EPOCH);
            Some(epoch)
        }
        Ok(None) => {
            serial_println!("# FWCFG {} not set", fw_cfg::HALT_AFTER_EPOCH);
            None
        }
        Err(error) => {
            serial_println!("# FWCFG {} ignored: {error}", fw_cfg::HALT_AFTER_EPOCH);
            None
        }
    }
}

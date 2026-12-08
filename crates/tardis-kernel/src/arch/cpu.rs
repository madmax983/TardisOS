//! Control registers, model-specific registers, the time-stamp counter and halting.
use core::arch::asm;

use crate::mem::VirtAddr;

/// The number of a model-specific register.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Msr(pub u32);

/// `IA32_APIC_BASE`: physical base and enable bits of the local APIC.
pub const IA32_APIC_BASE: Msr = Msr(0x1b);

/// Reads a model-specific register.
///
/// # Safety
///
/// `msr` must exist on this CPU; reading one that does not raises a general protection
/// fault.
#[must_use]
pub unsafe fn rdmsr(msr: Msr) -> u64 {
    let (low, high): (u32, u32);
    // SAFETY: `rdmsr` touches no memory; the caller vouches that the register exists.
    unsafe {
        asm!("rdmsr", in("ecx") msr.0, out("eax") low, out("edx") high,
             options(nomem, nostack, preserves_flags));
    }
    (u64::from(high) << 32) | u64::from(low)
}

/// Writes a model-specific register.
///
/// # Safety
///
/// `msr` must exist and `value` must be valid for it, and the caller must intend the
/// effect on the CPU.
pub unsafe fn wrmsr(msr: Msr, value: u64) {
    // Truncation is the point: the register is written as two halves.
    #[allow(clippy::cast_possible_truncation)]
    let (low, high) = (value as u32, (value >> 32) as u32);
    // SAFETY: `wrmsr` touches no memory; the caller vouches for register and value.
    unsafe {
        asm!("wrmsr", in("ecx") msr.0, in("eax") low, in("edx") high,
             options(nomem, nostack, preserves_flags));
    }
}

/// The physical address of the top-level page table, from `CR3`.
#[must_use]
pub fn read_cr3() -> u64 {
    let value: u64;
    // SAFETY: reading CR3 in ring 0 has no side effect.
    unsafe {
        asm!("mov {}, cr3", out(reg) value, options(nomem, nostack, preserves_flags));
    }
    value
}

/// The faulting address of the last page fault, from `CR2`.
#[must_use]
pub fn read_cr2() -> u64 {
    let value: u64;
    // SAFETY: reading CR2 in ring 0 has no side effect.
    unsafe {
        asm!("mov {}, cr2", out(reg) value, options(nomem, nostack, preserves_flags));
    }
    value
}

/// The time-stamp counter.
///
/// Under QEMU's `-icount shift=0` this is the virtual clock in nanoseconds, which is the
/// number of instructions executed plus the idle warps. It is a measuring tool only:
/// nothing derived from it may enter a checkpoint (ADR 0001, decision 4).
#[must_use]
pub fn rdtsc() -> u64 {
    let (low, high): (u32, u32);
    // SAFETY: `rdtsc` has no side effect and is permitted in ring 0.
    unsafe {
        asm!("rdtsc", out("eax") low, out("edx") high, options(nomem, nostack, preserves_flags));
    }
    (u64::from(high) << 32) | u64::from(low)
}

/// Invalidates the TLB entry of the page that contains `address`.
pub fn invlpg(address: VirtAddr) {
    // SAFETY: `invlpg` only drops a cached translation.
    unsafe {
        asm!("invlpg [{}]", in(reg) address.0, options(nostack, preserves_flags));
    }
}

/// Enables maskable interrupts.
///
/// # Safety
///
/// The IDT must be loaded and every interrupt source that can fire must have a handler
/// that leaves the interrupted code's state intact.
pub unsafe fn enable_interrupts() {
    // SAFETY: the caller vouches for the handlers.
    unsafe {
        asm!("sti", options(nomem, nostack));
    }
}

/// Disables maskable interrupts.
pub fn disable_interrupts() {
    // SAFETY: masking interrupts cannot break memory safety.
    unsafe {
        asm!("cli", options(nomem, nostack));
    }
}

/// Stops the CPU for good: interrupts off, then `hlt` in a loop.
pub fn halt_forever() -> ! {
    disable_interrupts();
    loop {
        // SAFETY: `hlt` with interrupts masked only stops the CPU.
        unsafe {
            asm!("hlt", options(nomem, nostack, preserves_flags));
        }
    }
}

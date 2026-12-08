//! The local APIC one-shot timer: the checkpoint trigger under QEMU.
//!
//! Under `-icount shift=0` one instruction advances QEMU's virtual clock by 1 ns, and the
//! local APIC timer runs on that clock. With divide-by-1 it fires `count + 1` virtual
//! nanoseconds after the initial-count register is written (measured; see the crate
//! README), so the interrupt lands a fixed number of instructions after the arming write.
//!
//! The timer is one-shot on purpose. It is armed when the task is resumed and has expired
//! when the task is stopped, so the varying number of instructions a commit takes never
//! counts toward the next interval (ADR 0001, decision 4).
//!
//! The APIC is used in xAPIC (memory-mapped) mode; QEMU 8.2's TCG does not offer x2APIC.
//! Limine's direct map does not cover device memory, so the register page is mapped at
//! [`LAPIC_VIRT`].
use super::cpu::{rdmsr, wrmsr, IA32_APIC_BASE};
use super::idt::Vector;
use super::paging::{self, MapError};
use crate::mem::{PhysAddr, VirtAddr};

/// Where the register page is mapped: the first page of the last gigabyte, which neither
/// Limine nor the kernel image uses.
pub const LAPIC_VIRT: VirtAddr = VirtAddr(0xffff_ffff_c000_0000);

/// Vector of the timer interrupt.
pub const TIMER_VECTOR: Vector = Vector(0x40);
/// Vector of the spurious interrupt. Nothing should raise it; it has no handler, so it
/// would be reported as an unexpected interrupt.
pub const SPURIOUS_VECTOR: Vector = Vector(0xff);

const APIC_BASE_ENABLE: u64 = 1 << 11;
const APIC_BASE_X2APIC: u64 = 1 << 10;
const APIC_BASE_ADDRESS: u64 = 0x000f_ffff_ffff_f000;

const REG_EOI: usize = 0x0b0;
const REG_SPURIOUS: usize = 0x0f0;
const REG_LVT_TIMER: usize = 0x320;
const REG_INITIAL_COUNT: usize = 0x380;
const REG_CURRENT_COUNT: usize = 0x390;
const REG_DIVIDE: usize = 0x3e0;

const SPURIOUS_SOFTWARE_ENABLE: u32 = 1 << 8;
const LVT_MASKED: u32 = 1 << 16;
/// Divide configuration `0b1011`: divide by 1.
const DIVIDE_BY_1: u32 = 0b1011;

/// The value written to the initial-count register. The interrupt is raised `count + 1`
/// virtual nanoseconds, hence instructions at `shift=0`, after the write.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct TimerCount(pub u32);

/// Why the local APIC could not be set up.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum LapicError {
    /// The APIC is in x2APIC mode, which this driver does not speak.
    #[error("the local APIC is in x2APIC mode")]
    X2ApicMode,
    /// The register page could not be mapped.
    #[error("cannot map the local APIC registers: {0}")]
    Map(#[from] MapError),
}

/// A handle on the local APIC of the boot CPU.
///
/// A value exists only once the register page is mapped. It is a plain pointer and can
/// be copied into interrupt handlers.
#[derive(Clone, Copy, Debug)]
pub struct Lapic {
    registers: *mut u32,
}

const REGISTERS: *mut u32 = LAPIC_VIRT.0 as *mut u32;

impl Lapic {
    /// Enables the local APIC, maps its registers and leaves the timer masked with the
    /// divider set to 1.
    ///
    /// # Errors
    ///
    /// [`LapicError`] when the APIC is in x2APIC mode or the mapping fails.
    ///
    /// # Safety
    ///
    /// Must be called once, on the boot CPU, after [`crate::mem::init`] and
    /// [`super::idt::init`].
    pub unsafe fn init() -> Result<Self, LapicError> {
        // SAFETY: every x86_64 CPU has `IA32_APIC_BASE`.
        let base = unsafe { rdmsr(IA32_APIC_BASE) };
        if base & APIC_BASE_X2APIC != 0 {
            return Err(LapicError::X2ApicMode);
        }
        if base & APIC_BASE_ENABLE == 0 {
            // SAFETY: setting the global enable bit of an existing MSR.
            unsafe { wrmsr(IA32_APIC_BASE, base | APIC_BASE_ENABLE) };
        }
        let phys = PhysAddr(base & APIC_BASE_ADDRESS);
        // SAFETY: `phys` is the APIC register page and `LAPIC_VIRT` is reserved for it.
        unsafe { paging::map_device_page(phys, LAPIC_VIRT)? };
        let lapic = Self {
            registers: REGISTERS,
        };
        lapic.write(REG_LVT_TIMER, LVT_MASKED);
        lapic.write(REG_INITIAL_COUNT, 0);
        // The reset value of the divider is not relied on (ADR 0001).
        lapic.write(REG_DIVIDE, DIVIDE_BY_1);
        lapic.write(
            REG_SPURIOUS,
            SPURIOUS_SOFTWARE_ENABLE | u32::from(SPURIOUS_VECTOR.0),
        );
        Ok(lapic)
    }

    /// A handle for code that cannot be passed one, such as an interrupt handler.
    ///
    /// # Safety
    ///
    /// [`init`](Self::init) must have returned `Ok` earlier in this boot.
    #[must_use]
    pub const unsafe fn assume_init() -> Self {
        Self {
            registers: REGISTERS,
        }
    }

    /// Unmasks the timer in one-shot mode on [`TIMER_VECTOR`] without starting it.
    ///
    /// After this, a write of a non-zero count to the address returned by
    /// [`initial_count_register`](Self::initial_count_register), or a call to
    /// [`arm_one_shot`](Self::arm_one_shot), starts the countdown.
    pub fn prepare_one_shot(self) {
        // Mode bits 17 and 18 clear: one-shot.
        self.write(REG_LVT_TIMER, u32::from(TIMER_VECTOR.0));
    }

    /// Starts the countdown: the timer interrupt is raised `count.0 + 1` instructions
    /// after the register write inside this function. Call
    /// [`prepare_one_shot`](Self::prepare_one_shot) first.
    pub fn arm_one_shot(self, count: TimerCount) {
        self.write(REG_INITIAL_COUNT, count.0);
    }

    /// Address of the initial-count register, for code that must place the arming write
    /// a fixed number of instructions before the code being timed. Write it with a
    /// single 32-bit store.
    #[must_use]
    pub const fn initial_count_register(self) -> *mut u32 {
        self.registers.wrapping_byte_add(REG_INITIAL_COUNT)
    }

    /// Stops the timer and masks it. A pending timer interrupt is not withdrawn.
    pub fn disarm(self) {
        self.write(REG_INITIAL_COUNT, 0);
        self.write(REG_LVT_TIMER, LVT_MASKED);
    }

    /// What is left of the countdown; zero once a one-shot timer has fired.
    #[must_use]
    pub fn current_count(self) -> TimerCount {
        TimerCount(self.read(REG_CURRENT_COUNT))
    }

    /// Signals the end of the interrupt being served. Call once per timer interrupt.
    pub fn end_of_interrupt(self) {
        self.write(REG_EOI, 0);
    }

    fn write(self, register: usize, value: u32) {
        // SAFETY: a `Lapic` exists only once the register page is mapped, and every
        // register offset used in this module is below 4096 and 4-byte aligned.
        unsafe { self.registers.byte_add(register).write_volatile(value) };
    }

    fn read(self, register: usize) -> u32 {
        // SAFETY: as for `write`.
        unsafe { self.registers.byte_add(register).read_volatile() }
    }
}

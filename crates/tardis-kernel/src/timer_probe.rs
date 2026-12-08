//! The one-shot timer determinism measurement of ADR 0001.
//!
//! Compiled only with the `timer-probe` feature. Question: under the fixed `-icount`
//! flags, does a one-shot timer armed `count` virtual nanoseconds ahead interrupt the
//! running code at the same instruction on every run?
//!
//! One sample arms the local APIC timer with a single store and falls into a three
//! instruction loop that counts in `RAX`. The interrupt handler records `RAX` and `RIP`
//! of the interrupted loop and the time-stamp counter. Each sample prints
//!
//! ```text
//! # TIMER-PROBE lapic count=<count> iterations=<RAX> rip_offset=<RIP - loop start> tsc_delta=<ns>
//! ```
//!
//! where `tsc_delta` runs from six instructions before the arming store to the first
//! instructions of the handler. `iterations` and `rip_offset` together name the exact
//! instruction that was interrupted. The answer is yes when these lines are the same on
//! every boot; the measured numbers are in the crate README.
use core::arch::asm;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use tardis_slot::{BlockDevice, Lba};

use crate::arch::cpu::rdtsc;
use crate::arch::idt::{self, TrapFrame};
use crate::arch::lapic::{Lapic, TimerCount, TIMER_VECTOR};
use crate::serial_println;
use crate::Booted;

static FIRED: AtomicBool = AtomicBool::new(false);
static INTERRUPTED_RAX: AtomicU64 = AtomicU64::new(0);
static INTERRUPTED_RIP: AtomicU64 = AtomicU64::new(0);
static HANDLER_TSC: AtomicU64 = AtomicU64::new(0);

/// Counts to try. Each fires `count + 1` instructions after the arming store.
const COUNTS: [TimerCount; 5] = [
    TimerCount(999),
    TimerCount(9_999),
    TimerCount(99_999),
    TimerCount(999_999),
    TimerCount(9_999_999),
];
/// The count repeated within one boot and around disk requests.
const REPEATED: TimerCount = TimerCount(99_999);

fn on_timer(frame: &mut TrapFrame) {
    HANDLER_TSC.store(rdtsc(), Ordering::SeqCst);
    INTERRUPTED_RAX.store(frame.rax, Ordering::SeqCst);
    INTERRUPTED_RIP.store(frame.rip, Ordering::SeqCst);
    FIRED.store(true, Ordering::SeqCst);
    // SAFETY: the handler is registered by `run`, which holds an initialised `Lapic`.
    unsafe { Lapic::assume_init() }.end_of_interrupt();
}

/// Runs the measurement and prints one line per sample.
///
/// Between two groups of samples it issues block requests, whose duration in guest
/// instructions varies from run to run, to show that time spent before the arming store
/// does not move the interrupt.
pub fn run(booted: &mut Booted) {
    let lapic = booted.lapic;
    let device = &mut booted.device;
    idt::set_handler(TIMER_VECTOR, on_timer);
    for count in COUNTS {
        sample(lapic, count);
    }
    for _ in 0..3 {
        sample(lapic, REPEATED);
    }
    for round in 0..3u64 {
        let before = rdtsc();
        let result = device.read_sector(Lba(round)).and_then(|_| device.flush());
        let spent = rdtsc().wrapping_sub(before);
        serial_println!(
            "# TIMER-PROBE disk read+flush ok={} took_ns={spent} (not deterministic)",
            result.is_ok()
        );
        sample(lapic, REPEATED);
    }
    lapic.disarm();
}

fn sample(lapic: Lapic, count: TimerCount) {
    FIRED.store(false, Ordering::SeqCst);
    lapic.prepare_one_shot();
    let register = lapic.initial_count_register();
    let fired = FIRED.as_ptr();
    let loop_start: u64;
    let armed_tsc: u64;
    // SAFETY: the IDT is loaded and the only unmasked interrupt source is the APIC
    // timer, whose handler `on_timer` preserves the interrupted context. `register` is
    // the mapped initial-count register and `fired` points to a static. Interrupts are
    // enabled only between `sti` and `cli`, and the handler has run by the time the loop
    // ends, so none is pending afterwards.
    unsafe {
        asm!(
            "sti",
            "lea {loop_start}, [rip + 2f]",
            "rdtsc",
            "shl rdx, 32",
            "or rdx, rax",
            "mov {armed_tsc}, rdx",
            "xor eax, eax",
            "mov dword ptr [{register}], {count:e}", // the arming store
            "2:",
            "inc rax",
            "cmp byte ptr [{fired}], 0",
            "je 2b",
            "cli",
            loop_start = out(reg) loop_start,
            armed_tsc = out(reg) armed_tsc,
            register = in(reg) register,
            count = in(reg) count.0,
            fired = in(reg) fired,
            out("rax") _,
            out("rdx") _,
        );
    }
    serial_println!(
        "# TIMER-PROBE lapic count={} iterations={} rip_offset={} tsc_delta={}",
        count.0,
        INTERRUPTED_RAX.load(Ordering::SeqCst),
        INTERRUPTED_RIP
            .load(Ordering::SeqCst)
            .wrapping_sub(loop_start),
        HANDLER_TSC.load(Ordering::SeqCst).wrapping_sub(armed_tsc)
    );
}

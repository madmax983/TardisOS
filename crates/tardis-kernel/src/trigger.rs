//! The checkpoint trigger: "stop the task after N machine steps".
//!
//! The design fixes what triggers a checkpoint (an instruction count, never wall-clock
//! time) and leaves the source of the count open. [`StepTrigger`] is that boundary. The
//! rest of the kernel asks a trigger for an [`Arming`], performs it at the fixed place in
//! the resume path (`task::enter`), and is interrupted on the trigger's vector when the
//! steps have elapsed.
//!
//! [`LapicTrigger`] is the implementation for QEMU. Under
//! `-icount shift=0,sleep=off,align=off` the virtual clock advances by one nanosecond
//! per executed instruction, and the local APIC's one-shot timer runs on that clock. It
//! interrupts after `count + 1` instructions have run since the store to its
//! initial-count register (measured; see the crate README). With `p` instructions
//! between that store and the task's first instruction, the task has run exactly N
//! instructions at the interrupt when `count = N - 1 + p`.
//!
//! The timer is one-shot: it has expired when the task is stopped and is armed again
//! when the task is resumed, so the instructions a commit takes, which vary with the
//! host's disk, are never counted (ADR 0001, decision 4).
//!
//! Real hardware would implement the trait with another source, for example a
//! performance counter of retired instructions. A source that is armed by something
//! other than one 32-bit store needs its own resume routine next to `task::enter`.
use crate::arch::idt::Vector;
use crate::arch::lapic::{Lapic, TIMER_VECTOR};
use crate::config::MachineSteps;

/// Instructions between the arming store and the first instruction of the task.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResumePath(pub u32);

/// How to start the count: store `value` to `register` with one 32-bit move.
#[derive(Clone, Copy, Debug)]
pub struct Arming {
    /// The register to write.
    pub register: *mut u32,
    /// The value to write.
    pub value: u32,
}

/// Why a trigger cannot count the steps asked of it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum TriggerError {
    /// The interval does not fit the source's counter, or is zero.
    #[error("{steps} machine steps with a resume path of {path} instructions do not fit the trigger's 32-bit counter")]
    OutOfRange {
        /// The interval asked for.
        steps: u64,
        /// The resume path it was asked for.
        path: u32,
    },
}

/// A source of "N machine steps have elapsed" interrupts.
pub trait StepTrigger {
    /// The interrupt vector the trigger raises.
    fn vector(&self) -> Vector;

    /// Gets the source ready. Nothing is counted until an [`Arming`] is performed.
    fn prepare(&mut self);

    /// The store after which the trigger interrupts once exactly `steps` instructions of
    /// the task have run, when `path` instructions lie between the store and the task's
    /// first instruction.
    ///
    /// # Errors
    ///
    /// [`TriggerError`] when the source cannot count that far.
    fn arming(&self, steps: MachineSteps, path: ResumePath) -> Result<Arming, TriggerError>;

    /// Called in the trigger's interrupt handler, once per interrupt. Afterwards the
    /// source is idle until the next [`Arming`].
    fn acknowledge(&mut self);
}

/// The local APIC one-shot timer as the step trigger. Only meaningful under QEMU's
/// instruction counting, where the timer's clock is the instruction count.
#[derive(Clone, Copy, Debug)]
pub struct LapicTrigger {
    lapic: Lapic,
}

impl LapicTrigger {
    /// A trigger on the timer of `lapic`.
    #[must_use]
    pub const fn new(lapic: Lapic) -> Self {
        Self { lapic }
    }
}

impl StepTrigger for LapicTrigger {
    fn vector(&self) -> Vector {
        TIMER_VECTOR
    }

    fn prepare(&mut self) {
        self.lapic.prepare_one_shot();
    }

    fn arming(&self, steps: MachineSteps, path: ResumePath) -> Result<Arming, TriggerError> {
        let out_of_range = TriggerError::OutOfRange {
            steps: steps.0,
            path: path.0,
        };
        // The interrupt comes `count + 1` instructions after the store.
        let count = steps
            .0
            .checked_sub(1)
            .and_then(|rest| rest.checked_add(u64::from(path.0)))
            .ok_or(out_of_range)?;
        // A count of zero never fires, and zero steps would stop the task before it ran.
        if steps.0 == 0 || count == 0 {
            return Err(out_of_range);
        }
        Ok(Arming {
            register: self.lapic.initial_count_register(),
            value: u32::try_from(count).map_err(|_| out_of_range)?,
        })
    }

    fn acknowledge(&mut self) {
        // A one-shot timer that has fired counts nothing until it is written again.
        self.lapic.end_of_interrupt();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn arming(steps: u64, path: u32) -> Result<u32, TriggerError> {
        // SAFETY: the registers are never accessed: `arming` only computes the address
        // of one and the value to store there.
        let trigger = LapicTrigger::new(unsafe { Lapic::assume_init() });
        let arming = trigger.arming(MachineSteps(steps), ResumePath(path))?;
        assert_eq!(arming.register, trigger.lapic.initial_count_register());
        Ok(arming.value)
    }

    const fn out_of_range(steps: u64, path: u32) -> Result<u32, TriggerError> {
        Err(TriggerError::OutOfRange { steps, path })
    }

    #[test]
    fn the_count_is_the_steps_less_one_plus_the_resume_path() {
        // The timer fires `count + 1` instructions after the store, `path` of which are
        // the kernel's.
        assert_eq!(arming(10_000_000, 16), Ok(10_000_015));
        assert_eq!(arming(2, 16), Ok(17));
        assert_eq!(arming(1, 16), Ok(16));
        assert_eq!(arming(5, 0), Ok(4));
        // The largest interval the build script accepts.
        assert_eq!(arming((1 << 32) - 16, 16), Ok(u32::MAX));
    }

    #[test]
    fn intervals_the_counter_cannot_hold_are_refused() {
        assert_eq!(arming(0, 16), out_of_range(0, 16));
        // One step and no resume path would be a count of zero, which never fires.
        assert_eq!(arming(1, 0), out_of_range(1, 0));
        assert_eq!(arming((1 << 32) - 15, 16), out_of_range((1 << 32) - 15, 16));
        assert_eq!(arming(1 << 32, 1), out_of_range(1 << 32, 1));
        assert_eq!(arming(u64::MAX, 16), out_of_range(u64::MAX, 16));
        assert_eq!(arming(u64::MAX, 0), out_of_range(u64::MAX, 0));
    }

    #[test]
    fn the_trigger_uses_the_timer_vector() {
        // SAFETY: as in `arming`.
        let trigger = LapicTrigger::new(unsafe { Lapic::assume_init() });
        assert_eq!(trigger.vector(), TIMER_VECTOR);
    }
}

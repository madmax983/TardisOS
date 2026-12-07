//! The checkpointed machine: start or resume the task, and commit it every N steps.
//!
//! [`run`] takes over from the boot path. It loads the task, from the recovered
//! checkpoint or fresh, prints `RESUME` for the former, and enters it. From then on the
//! kernel runs only in the trigger's interrupt handler:
//!
//! 1. Acknowledge the trigger. It is one-shot, so nothing counts during the commit.
//! 2. Take the task's register context from the interrupt frame.
//! 3. Print a `TICK` line for every line the task published since the last stop.
//! 4. Build the checkpoint image: the context cell and the task's pages, stamped with
//!    the next epoch.
//! 5. `tardis_slot::commit_exec` through the virtio-blk device.
//! 6. Only if that returned `Ok`: print `COMMIT <epoch> <counter>`, update the screen,
//!    and honour the `halt_after_epoch` knob: halt if the epoch is the knob's or later.
//! 7. Arm the trigger and resume the task, through `task::enter`.
//!
//! # What may influence a checkpoint
//!
//! The image is a function of the task's pages and registers and of the epoch, nothing
//! else. The task's pages are written by the task alone (the trigger's interrupt runs on
//! a stack of its own), and the task runs exactly N instructions between two stops.
//! Serial output, the screen, the block device and the test knob are touched only while
//! the task is stopped and the trigger is idle, so however long they take, the task does
//! not see it.
//!
//! # A failed commit
//!
//! When `commit_exec` returns an error the kernel prints `# COMMIT FAILED` with the
//! epoch and the reason, does not print `COMMIT`, and resumes the task. Work since the
//! last acknowledged commit stays at risk for as long as commits fail, and every failure
//! is reported.
//!
//! A failed commit may still have put its checkpoint on the device: when the header
//! write went through and only the final flush failed, the device reads back the new
//! epoch, which was never acknowledged. `commit_exec` refuses an epoch that is not later
//! than the one the device holds, so asking for the same epoch again would fail at every
//! later stop. The kernel therefore keeps two things apart: the epoch it last
//! acknowledged, and the epoch to ask for. After a failed commit the next stop reads the
//! device with `recover_exec` and asks for the epoch after the later of the two. `COMMIT`
//! epochs then skip the unacknowledged one; they count up by one otherwise. The
//! unacknowledged checkpoint is never reported as acknowledged; the first flush of the
//! next `commit_exec` makes it durable before anything is written, and a reboot before
//! that may resume from it or from the acknowledged one.
//!
//! # Panics
//!
//! All of these end the run with `# PANIC` and exit status 35. None is a silent fresh
//! start.
//!
//! - The task's region cannot be mapped, or the task's code does not fit its page: the
//!   kernel image is broken.
//! - The checkpoint interval does not fit the trigger: `build.rs` refuses such a build,
//!   so this means the two disagree.
//! - Recovery returned a checkpoint that is valid on the device but is not a task of
//!   this kernel's layout (another cell layout, or a context that points outside the
//!   region). Starting fresh would overwrite it; resuming it is impossible.
//! - The trigger's interrupt arrived while something other than the task was running,
//!   or before [`run`] installed the machine: a kernel bug.
use alloc::vec::Vec;

use tardis_slot::{CheckpointImage, Epoch, SlotError};

use crate::arch::gdt::TRIGGER_IST;
use crate::arch::idt::{self, TrapFrame};
use crate::cell::BootCell;
use crate::config::CHECKPOINT_INTERVAL;
use crate::debug_exit::{self, ExitCode};
use crate::framebuffer::{Framebuffer, TextRow};
use crate::task::{self, Counter, LineIndex, TaskContext};
use crate::trigger::{Arming, LapicTrigger, StepTrigger};
use crate::virtio_blk::VirtioBlk;
use crate::{serial_println, Booted};

/// Screen row of the epoch.
pub const EPOCH_ROW: TextRow = TextRow(2);
/// Screen row of the counter.
pub const COUNTER_ROW: TextRow = TextRow(3);

/// Everything the trigger's handler needs. Kernel state: none of it enters a checkpoint.
struct Machine {
    device: VirtioBlk,
    trigger: LapicTrigger,
    /// The arming for one interval, computed once.
    arming: Arming,
    framebuffer: Option<Framebuffer>,
    halt_after_epoch: Option<Epoch>,
    /// The epoch of the last checkpoint known to be durable: recovered or acknowledged.
    epoch: Epoch,
    /// Whether a commit failed since that checkpoint. The device may then hold a later
    /// epoch that was never acknowledged, and must be read before the next commit.
    commit_failed: bool,
    /// Lines of the task printed on the serial port so far.
    printed: Counter,
}

static MACHINE: BootCell<Option<Machine>> = BootCell::new(None);

/// Starts or resumes the task and never returns.
///
/// # Panics
///
/// See the [module documentation](self#panics).
///
/// # Safety
///
/// Call once, at the end of boot, with interrupts disabled, after `gdt::init`,
/// `idt::init`, `mem::init` and `heap::init`.
pub unsafe fn run(booted: Booted) -> ! {
    let Booted {
        lapic,
        halt_after_epoch,
        device,
        recovered,
        framebuffer,
    } = booted;

    // SAFETY: first and only call, after `mem::init` (the caller's contract).
    if let Err(error) = unsafe { task::map_region() } {
        panic!("task region: {error}");
    }
    let trigger = LapicTrigger::new(lapic);
    let arming = match trigger.arming(CHECKPOINT_INTERVAL, task::RESUME_PATH) {
        Ok(arming) => arming,
        Err(error) => panic!("checkpoint trigger: {error}"),
    };

    let (epoch, context) = match recovered {
        Some((slot, image)) => {
            // SAFETY: the region is mapped and the task is not running yet.
            let context = match unsafe { task::restore(&image.cells) } {
                Ok(context) => context,
                Err(error) => panic!(
                    "the checkpoint of epoch {} in slot {slot:?} is valid on the device but is \
                     not a task of this kernel: {error}",
                    image.epoch
                ),
            };
            // SAFETY: as above.
            let counter = unsafe { task::counter() };
            serial_println!("RESUME {} {counter}", image.epoch);
            serial_println!(
                "# RESUMED from slot {slot:?}: {} cells, rip={:#x} rsp={:#x}",
                image.cells.len(),
                context.rip,
                context.rsp
            );
            (image.epoch, context)
        }
        None => {
            // SAFETY: the region is mapped and the task is not running yet.
            match unsafe { task::load_fresh() } {
                Ok(context) => (Epoch(0), context),
                Err(error) => panic!("task: {error}"),
            }
        }
    };

    // SAFETY: the region is mapped and the task is not running yet.
    let printed = unsafe { task::counter() };
    let mut machine = Machine {
        device,
        trigger,
        arming,
        framebuffer,
        halt_after_epoch,
        epoch,
        commit_failed: false,
        printed,
    };
    machine.show(printed);

    let vector = machine.trigger.vector();
    // SAFETY: interrupts are off and `gdt::init` set up the trigger's stack (the
    // caller's contract).
    unsafe { idt::set_interrupt_stack(vector, TRIGGER_IST) };
    idt::set_handler(vector, on_trigger);
    machine.trigger.prepare();
    serial_println!(
        "# TASK {} at epoch {epoch}, counter {printed}; a checkpoint every {} steps",
        if epoch == Epoch(0) {
            "starts"
        } else {
            "resumes"
        },
        CHECKPOINT_INTERVAL.0
    );
    // SAFETY: interrupts are off and the handler is not entered before `task::enter`,
    // so nothing else reads the cell during this write.
    unsafe { *MACHINE.as_ptr() = Some(machine) };
    // SAFETY: interrupts are off, the handler is installed on its own stack, the
    // context comes from `restore` or `load_fresh` just above, and the arming was
    // computed for `task::RESUME_PATH`.
    unsafe { task::enter(&context, arming) }
}

/// The trigger's interrupt handler: one stop of the task.
fn on_trigger(frame: &mut TrapFrame) {
    // SAFETY: the handler runs with interrupts off on the one CPU, and `run`, the only
    // other code that touches the cell, finished before the trigger was first armed.
    let Some(machine) = (unsafe { (*MACHINE.as_ptr()).as_mut() }) else {
        panic!("the checkpoint trigger fired before the machine was set up");
    };
    machine.trigger.acknowledge();
    let context = match TaskContext::from_trap(frame) {
        Ok(context) => context,
        Err(error) => {
            panic!("the checkpoint trigger interrupted code that is not the task: {error}")
        }
    };
    machine.checkpoint(&context);
    let arming = machine.arming;
    // SAFETY: interrupts are off; this handler is the trigger's, on its own stack; the
    // context is the one the interrupt just stopped and the region was not written
    // since; the arming is the one `run` computed.
    unsafe { task::enter(&context, arming) }
}

/// Whether the machine stops after acknowledging `acknowledged`, given the
/// `halt_after_epoch` knob: at the first acknowledged commit whose epoch is the knob's
/// or later.
///
/// Not equality: after a failed commit the next `COMMIT` may skip an epoch, and a knob
/// that names the skipped one would otherwise never match.
#[must_use]
pub fn halt_is_due(knob: Option<Epoch>, acknowledged: Epoch) -> bool {
    knob.is_some_and(|halt_after| acknowledged >= halt_after)
}

impl Machine {
    /// Prints what the task published, commits it, and acknowledges the commit.
    fn checkpoint(&mut self, context: &TaskContext) {
        let counter = self.print_new_lines();
        let on_device = match self.epoch_on_device() {
            Ok(epoch) => epoch,
            Err(error) => {
                serial_println!(
                    "# COMMIT FAILED counter {counter}: reading the device after a failed \
                     commit: {error}; the last acknowledged epoch is still {}",
                    self.epoch
                );
                return;
            }
        };
        let Some(next) = on_device.0.checked_add(1).map(Epoch) else {
            serial_println!(
                "# COMMIT FAILED epoch space exhausted at {on_device}; counter {counter} is not \
                 durable"
            );
            return;
        };
        match self.commit(next, context) {
            Ok(()) => {
                // The last flush of the commit has returned: this is the acknowledgement.
                serial_println!("COMMIT {next} {counter}");
                self.epoch = next;
                self.commit_failed = false;
                self.show(counter);
                if halt_is_due(self.halt_after_epoch, next) {
                    serial_println!("HALT {next}");
                    debug_exit::exit(ExitCode::SUCCESS);
                }
            }
            Err(error) => {
                self.commit_failed = true;
                serial_println!(
                    "# COMMIT FAILED epoch {next} counter {counter}: {error}; the last \
                     acknowledged epoch is still {}",
                    self.epoch
                );
            }
        }
    }

    /// The epoch the next commit must be later than: the acknowledged one, or a later
    /// one that a failed commit left on the device without an acknowledgement.
    ///
    /// The device is read only after a failed commit. While commits succeed it holds
    /// what was acknowledged.
    fn epoch_on_device(&mut self) -> Result<Epoch, SlotError> {
        if !self.commit_failed {
            return Ok(self.epoch);
        }
        let found =
            tardis_slot::recover_exec(&mut self.device)?.map_or(Epoch(0), |(_, image)| image.epoch);
        if found > self.epoch {
            serial_println!(
                "# DEVICE holds epoch {found}, which a failed commit wrote and did not \
                 acknowledge; the next commit is for the epoch after it"
            );
        }
        Ok(found.max(self.epoch))
    }

    /// Makes the stopped task durable as epoch `epoch`.
    fn commit(&mut self, epoch: Epoch, context: &TaskContext) -> Result<(), SlotError> {
        // SAFETY: the region is mapped and the task is stopped: this runs in the
        // trigger's handler.
        let cells: Vec<_> = unsafe { task::capture(context) };
        let image = CheckpointImage { epoch, cells };
        tardis_slot::commit_exec(&mut self.device, &image)
    }

    /// Prints a `TICK` line for every line the task published since the last call and
    /// returns the task's counter.
    fn print_new_lines(&mut self) -> Counter {
        // SAFETY: the region is mapped and the task is stopped.
        let counter = unsafe { task::counter() };
        let mut first = LineIndex(self.printed.0);
        let oldest = task::oldest_line(counter);
        if first < oldest {
            serial_println!(
                "# TICK lines lost: the task printed {} lines since the last stop and its ring \
                 holds the last {}",
                counter.0.saturating_sub(first.0),
                counter.0.saturating_sub(oldest.0)
            );
            first = oldest;
        }
        for index in first.0..counter.0 {
            // SAFETY: as above; the line is between the oldest one and the counter.
            let value = unsafe { task::line(LineIndex(index)) };
            serial_println!("TICK {value}");
        }
        self.printed = counter;
        counter
    }

    /// Shows the epoch and the counter on the screen, if there is one.
    fn show(&mut self, counter: Counter) {
        if let Some(screen) = self.framebuffer.as_mut() {
            screen.draw_labelled_number(EPOCH_ROW, "EPOCH", self.epoch.0);
            screen.draw_labelled_number(COUNTER_ROW, "COUNTER", counter.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn without_the_knob_the_machine_never_halts() {
        assert!(!halt_is_due(None, Epoch(0)));
        assert!(!halt_is_due(None, Epoch(u64::MAX)));
    }

    #[test]
    fn the_machine_halts_at_the_first_epoch_at_or_after_the_knob() {
        let knob = Some(Epoch(3));
        assert!(!halt_is_due(knob, Epoch(1)));
        assert!(!halt_is_due(knob, Epoch(2)));
        assert!(halt_is_due(knob, Epoch(3)));
        // Epoch 3 was written by a commit that failed and was never acknowledged.
        assert!(halt_is_due(knob, Epoch(4)));
        assert!(halt_is_due(Some(Epoch(0)), Epoch(1)));
    }
}

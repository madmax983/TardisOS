//! The checkpointed machine: start or resume the task, and commit it every N steps.
//!
//! [`run`] takes over from the boot path. It loads the task, from the recovered epoch or
//! fresh, prints `RESUME` for the former, lists the retained epochs (`RETAIN` lines),
//! and enters it. A boot that named an epoch it cannot resume lists them and halts
//! instead. From then on the kernel runs only in the trigger's interrupt handler:
//!
//! 1. Acknowledge the trigger. It is one-shot, so nothing counts during the commit.
//! 2. Take the task's register context from the interrupt frame.
//! 3. Print a `TICK` line for every line the task published since the last stop.
//! 4. Capture the store: the context page and the task's pages.
//! 5. `tardis_epoch::commit_epoch` through the virtio-blk device, against the RAM copy
//!    of the store the task was last resumed from or committed (`Machine::base`). It
//!    writes only the cells whose bytes differ, then commits the new root.
//! 6. Only if that returned `Ok`: print `COMMIT <epoch> <counter>`, update the screen,
//!    and honour the `halt_after_epoch` knob: halt if the epoch is the knob's or later.
//! 7. Arm the trigger and resume the task, through `task::enter`.
//!
//! # What may influence a checkpoint
//!
//! The store is a function of the task's pages and registers, nothing else; the root is
//! a function of the root on the device, the epoch resumed from, its store and the new
//! store (invariant J6 of the design). The task's pages are written by the task alone
//! (the trigger's interrupt runs on a stack of its own), and the task runs exactly N
//! instructions between two stops. Serial output, the screen, the block device and the
//! knobs are touched only while the task is stopped and the trigger is idle, so however
//! long they take, the task does not see it. The `resume_epoch` knob picks the store the
//! task resumes from, and so the parent of the next commit; that is its only effect.
//!
//! # A failed commit
//!
//! When `commit_epoch` returns an error the kernel prints `# COMMIT FAILED` with the
//! epoch it planned and the reason, does not print `COMMIT`, and resumes the task. Work
//! since the last acknowledged commit stays at risk for as long as commits fail, and
//! every failure is reported.
//!
//! A failed commit may still have put its root on the device: when the header write went
//! through and only the final flush failed, the device reads back the new epoch, which
//! was never acknowledged. `commit_epoch` reads the root back and flushes before it plans,
//! so the next commit is planned on what the device holds and gets the epoch after it.
//! The kernel reads the device too after a failure (`Machine::planned_epoch`), so that
//! the epoch it reports is the one the commit will get, and says so with a `# DEVICE`
//! line when an unacknowledged epoch is there. `COMMIT` epochs then skip the
//! unacknowledged one; they count up by one otherwise. The base the next commit compares
//! with stays the store last acknowledged (or resumed): it is what `commit_epoch` left
//! unchanged on the error.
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
//! - Recovery returned an epoch that reads back whole but is not a task of this
//!   kernel's layout (a context that points outside the region, or bytes after the
//!   registers in the context page). Starting fresh would overwrite it; resuming it is
//!   impossible.
//! - Listing the retained epochs failed with a device error.
//! - The trigger's interrupt arrived while something other than the task was running,
//!   or before [`run`] installed the machine: a kernel bug.
use alloc::vec::Vec;

use tardis_epoch::{commit_epoch, read_root, EpochError, Layout, RootImage, Snapshot};
use tardis_slot::Epoch;

use crate::arch::gdt::TRIGGER_IST;
use crate::arch::idt::{self, TrapFrame};
use crate::cell::BootCell;
use crate::config::CHECKPOINT_INTERVAL;
use crate::debug_exit::{self, ExitCode};
use crate::framebuffer::{Framebuffer, TextRow};
use crate::storage::{self, Boot};
use crate::task::{self, Counter, LineIndex, TaskContext};
use crate::trigger::{Arming, LapicTrigger, StepTrigger};
use crate::virtio_blk::VirtioBlk;
use crate::{serial_println, Booted};

/// Screen row of the epoch.
pub const EPOCH_ROW: TextRow = TextRow(2);
/// Screen row of the counter.
pub const COUNTER_ROW: TextRow = TextRow(3);

/// Everything the trigger's handler needs. Kernel state: none of it enters a checkpoint
/// except `base`, the store the next commit compares with.
struct Machine {
    device: VirtioBlk,
    layout: Layout,
    trigger: LapicTrigger,
    /// The arming for one interval, computed once.
    arming: Arming,
    framebuffer: Option<Framebuffer>,
    halt_after_epoch: Option<Epoch>,
    /// The store of the epoch the task was resumed from or last committed: the RAM copy
    /// of the parent store that `commit_epoch` compares the next store with.
    base: Snapshot,
    /// The epoch of the task's state as last resumed or acknowledged; 0 for a fresh
    /// start. Shown on the screen.
    epoch: Epoch,
    /// The newest epoch known to be on the device: the newest retained one at boot, or
    /// the last acknowledged. A failed commit may leave a newer one, which is why
    /// `commit_failed` makes the next stop read the device.
    newest: Epoch,
    /// Whether a commit failed since the last acknowledged one.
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
        mut device,
        layout,
        boot,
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

    let (root, start) = match boot {
        Boot::Refused { root } => {
            list_retained(&mut device, &layout, &root);
            let newest = root.newest();
            serial_println!("HALT {newest}");
            debug_exit::exit(ExitCode::SUCCESS);
        }
        Boot::Resume { root, snapshot } => {
            // SAFETY: the region is mapped and the task is not running yet.
            let context = match unsafe { task::restore(snapshot.cells()) } {
                Ok(context) => context,
                Err(error) => panic!(
                    "epoch {} reads back whole but is not a task of this kernel: {error}",
                    snapshot.epoch()
                ),
            };
            // SAFETY: as above.
            let counter = unsafe { task::counter() };
            let epoch = snapshot.epoch();
            serial_println!("RESUME {epoch} {counter}");
            let parent = root.entry(epoch).map_or(Epoch(0), |entry| entry.parent);
            serial_println!(
                "# RESUMED epoch {epoch} (parent {parent}) of {} retained, the newest {}: {} \
                 cells, rip={:#x} rsp={:#x}",
                root.entries().len(),
                root.newest(),
                snapshot.cells().len(),
                context.rip,
                context.rsp
            );
            (Some(root), (epoch, snapshot, context))
        }
        Boot::Fresh { root } => {
            // SAFETY: the region is mapped and the task is not running yet.
            match unsafe { task::load_fresh() } {
                Ok(context) => (root, (Epoch(0), Snapshot::blank(), context)),
                Err(error) => panic!("task: {error}"),
            }
        }
    };
    let (epoch, base, context) = start;
    let newest = root.as_ref().map_or(Epoch(0), RootImage::newest);
    if let Some(root) = &root {
        list_retained(&mut device, &layout, root);
    }
    drop(root);

    // SAFETY: the region is mapped and the task is not running yet.
    let printed = unsafe { task::counter() };
    let mut machine = Machine {
        device,
        layout,
        trigger,
        arming,
        framebuffer,
        halt_after_epoch,
        base,
        epoch,
        newest,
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
        "# TASK {} at epoch {epoch}, counter {printed}; a checkpoint every {} steps, the next \
         is epoch {}",
        if epoch == Epoch(0) {
            "starts"
        } else {
            "resumes"
        },
        CHECKPOINT_INTERVAL.0,
        newest.0.saturating_add(1)
    );
    // SAFETY: interrupts are off and the handler is not entered before `task::enter`,
    // so nothing else reads the cell during this write.
    unsafe { *MACHINE.as_ptr() = Some(machine) };
    // SAFETY: interrupts are off, the handler is installed on its own stack, the
    // context comes from `restore` or `load_fresh` just above, and the arming was
    // computed for `task::RESUME_PATH`.
    unsafe { task::enter(&context, arming) }
}

/// Prints the `RETAIN` lines of `root`.
fn list_retained(device: &mut VirtioBlk, layout: &Layout, root: &RootImage) {
    if let Err(error) = storage::report_retained(device, layout, root) {
        panic!("listing the retained epochs: {error}");
    }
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

/// The epoch the next commit gets: one past the newest on the device.
#[must_use]
pub fn next_epoch(newest: Epoch) -> Option<Epoch> {
    newest.0.checked_add(1).map(Epoch)
}

impl Machine {
    /// Prints what the task published, commits it, and acknowledges the commit.
    fn checkpoint(&mut self, context: &TaskContext) {
        let counter = self.print_new_lines();
        let planned = match self.planned_epoch() {
            Ok(Some(epoch)) => epoch,
            Ok(None) => {
                serial_println!(
                    "# COMMIT FAILED epoch space exhausted at {}; counter {counter} is not \
                     durable",
                    self.newest
                );
                return;
            }
            Err(error) => {
                serial_println!(
                    "# COMMIT FAILED counter {counter}: reading the device after a failed \
                     commit: {error}; the last acknowledged epoch is still {}",
                    self.epoch
                );
                return;
            }
        };
        // SAFETY: the region is mapped and the task is stopped: this runs in the
        // trigger's handler.
        let cells: Vec<_> = unsafe { task::capture(context) };
        let cell_count = cells.len();
        match commit_epoch(&mut self.device, &self.layout, &mut self.base, cells) {
            Ok(committed) => {
                // The last flush of the commit has returned: this is the acknowledgement.
                let epoch = committed.epoch;
                serial_println!("COMMIT {epoch} {counter}");
                serial_println!(
                    "# DELTA epoch {epoch} parent {}: {} of {cell_count} cells written",
                    committed.parent,
                    committed.blocks_written
                );
                self.epoch = epoch;
                self.newest = epoch;
                self.commit_failed = false;
                self.show(counter);
                if halt_is_due(self.halt_after_epoch, epoch) {
                    serial_println!("HALT {epoch}");
                    debug_exit::exit(ExitCode::SUCCESS);
                }
            }
            Err(error) => {
                self.commit_failed = true;
                serial_println!(
                    "# COMMIT FAILED epoch {planned} counter {counter}: {error}; the last \
                     acknowledged epoch is still {}",
                    self.epoch
                );
            }
        }
    }

    /// The epoch the next commit gets: one past the newest on the device, `None` when
    /// there is none.
    ///
    /// The device is read only after a failed commit, which may have left an epoch that
    /// was never acknowledged. While commits succeed it holds what was acknowledged.
    fn planned_epoch(&mut self) -> Result<Option<Epoch>, EpochError> {
        if self.commit_failed {
            let found =
                read_root(&mut self.device, &self.layout)?.map_or(Epoch(0), |root| root.newest());
            if found > self.newest {
                serial_println!(
                    "# DEVICE holds epoch {found}, which a failed commit wrote and did not \
                     acknowledge; the next commit is for the epoch after it"
                );
                self.newest = found;
            }
        }
        Ok(next_epoch(self.newest))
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
                "# TICK lines lost: the task printed {} lines since the last stop and its table \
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
    fn the_next_epoch_is_one_past_the_newest() {
        assert_eq!(next_epoch(Epoch(0)), Some(Epoch(1)));
        assert_eq!(next_epoch(Epoch(41)), Some(Epoch(42)));
        assert_eq!(next_epoch(Epoch(u64::MAX)), None);
    }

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

//! Runs a schedule of commits and crashes against the simulated device and records,
//! for every step, what recovery returned before and after.

use tardis_slot::{commit_exec, recover_exec, CheckpointImage, Epoch, SlotError, SlotId};

use crate::oracle::{self, epoch_of, Recovered};
use crate::sim::SimDevice;
use crate::strategies::{Cells, Step, SLOT_SECTORS};

/// What one step of a schedule did.
#[derive(Clone, Debug)]
pub struct Observation {
    /// `recover_exec` before the commit.
    pub pre: Recovered,
    /// The oracle's recovery over the same durable bytes.
    pub oracle_pre: Recovered,
    /// The checkpoint the step tried to commit.
    pub next: CheckpointImage,
    /// The slot the commit must use: the one recovery did not choose.
    pub target: SlotId,
    /// What `commit_exec` returned.
    pub result: Result<(), SlotError>,
    /// Writes still unflushed when `commit_exec` returned.
    pub pending_at_return: usize,
    /// Whether the durable bytes of the other slot were the same after the crash.
    pub good_slot_untouched: bool,
    /// `recover_exec` after the crash and reboot.
    pub post: Recovered,
    /// The oracle's recovery over the same durable bytes.
    pub oracle_post: Recovered,
    /// The highest epoch acknowledged so far, this step included; 0 when none.
    pub acked: u64,
}

impl Observation {
    /// What recovery finds when the commit took effect.
    pub fn committed(&self) -> (SlotId, CheckpointImage) {
        (self.target, self.next.clone())
    }
}

/// Runs `schedule` from a blank device.
pub fn run(schedule: &[Step]) -> Vec<Observation> {
    let mut dev = SimDevice::blank(SLOT_SECTORS);
    let mut acked = 0;
    let mut stores: Vec<Cells> = Vec::new();
    let mut observations = Vec::new();
    for step in schedule {
        let cells = match &step.reuse {
            Some(index) if !stores.is_empty() => stores[index.index(stores.len())].clone(),
            _ => step.cells.clone(),
        };
        stores.push(cells.clone());

        let oracle_pre = oracle::recover(dev.image(), SLOT_SECTORS);
        let pre = recover_exec(&mut dev).expect("recovery on a healthy device");
        let next = CheckpointImage {
            epoch: Epoch(epoch_of(&pre) + step.bump),
            cells,
        };
        let target = pre.as_ref().map_or(SlotId::A, |(slot, _)| slot.other());
        let good_before = dev.slot_image(target.other()).to_vec();

        if let Some(n) = step.cut {
            dev.cut_power_after(n);
        }
        let result = commit_exec(&mut dev, &next);
        let pending_at_return = dev.pending_len();
        if result.is_ok() {
            acked = next.epoch.0;
        }

        dev = dev.crash(&step.fates);
        let good_slot_untouched = dev.slot_image(target.other()) == good_before.as_slice();
        let oracle_post = oracle::recover(dev.image(), SLOT_SECTORS);
        let post = recover_exec(&mut dev).expect("recovery after a reboot");

        observations.push(Observation {
            pre,
            oracle_pre,
            next,
            target,
            result,
            pending_at_return,
            good_slot_untouched,
            post,
            oracle_post,
            acked,
        });
    }
    observations
}

/// An image with two cells whose contents depend on `epoch`, so that checkpoints of
/// different epochs never share payload bytes by accident. It needs two payload sectors.
pub fn patterned(epoch: u64) -> CheckpointImage {
    let byte = epoch.to_le_bytes()[0];
    CheckpointImage {
        epoch: Epoch(epoch),
        cells: vec![
            (tardis_slot::CellId(1), epoch.to_le_bytes().to_vec()),
            (tardis_slot::CellId(2), vec![byte ^ 0xA5; 600]),
        ],
    }
}

/// `recover_exec` on a device that is expected to answer.
pub fn recovered(dev: &mut SimDevice) -> Recovered {
    recover_exec(dev).expect("recovery on a healthy device")
}

/// A device of `slot_sectors` per slot on which `images` were committed in order, with
/// an empty request log.
pub fn device_with(slot_sectors: u64, images: &[CheckpointImage]) -> SimDevice {
    let mut dev = SimDevice::blank(slot_sectors);
    for image in images {
        commit_exec(&mut dev, image).expect("commit on a healthy device");
    }
    dev.clear_ops();
    dev
}

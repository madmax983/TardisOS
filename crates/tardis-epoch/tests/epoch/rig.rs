//! The test rig: layouts, stores, a recording oracle and the checks every scenario uses.
//!
//! The oracle never looks at the device. It remembers the store each commit attempt
//! asked for under the epoch the attempt would get, which epochs were acknowledged, and
//! compares what `tardis-epoch` reads back against that.

use std::collections::{BTreeMap, BTreeSet};

use tardis_epoch::{
    commit_epoch, read_epoch, read_root, recover_epoch, Committed, EpochError, Layout, Recovery,
    Retention, RootImage, Snapshot, BLOCK_BYTES, BLOCK_SECTORS,
};
use tardis_slot::{encode_checkpoint, CellId, Epoch, Geometry};

use crate::sim::{Fate, SimDevice, SECTOR};

/// Cells in executable form.
pub type Cells = Vec<(CellId, Vec<u8>)>;

/// The smallest accepted device for `k` epochs of `cells` cells: slots just large
/// enough for a full root, and an arena of exactly `(k + 1) * cells` blocks.
pub fn layout(k: u64, cells: u64) -> Layout {
    let slot_sectors = Layout::required_slot_sectors(k, cells).unwrap();
    let arena_sectors = Layout::required_arena_sectors(k, cells).unwrap();
    Layout::new(
        Geometry {
            slot_sectors,
            arena_sectors,
        },
        Retention::new(k).unwrap(),
        cell_ids(cells),
    )
    .unwrap()
}

/// The cell ids of a layout of `n` cells: spread out, so ids are not positions.
pub fn cell_ids(n: u64) -> Vec<CellId> {
    (0..n).map(|i| CellId(3 * i + 1)).collect()
}

/// A blank device for `layout`.
pub fn device(layout: &Layout) -> SimDevice {
    SimDevice::blank_with_arena(layout.slot_sectors(), layout.blocks() * BLOCK_SECTORS)
}

/// A page whose bytes depend on `seed`: pages of different seeds differ.
pub fn page(seed: u64) -> Vec<u8> {
    (0..BLOCK_BYTES)
        .map(|i| {
            let x = ((i as u64) ^ (seed << 32)).wrapping_mul(0x9E37_79B9_7F4A_7C15);
            x.to_le_bytes()[7]
        })
        .collect()
}

/// A store over the layout's cells with page `seeds[i]` in cell `i`.
pub fn store(layout: &Layout, seeds: &[u64]) -> Cells {
    layout
        .cells()
        .iter()
        .zip(seeds)
        .map(|(id, seed)| (*id, page(*seed)))
        .collect()
}

/// The arena blocks written since the device's log was last cleared, in order.
pub fn blocks_written(dev: &SimDevice) -> Vec<u64> {
    let start = dev.arena_start();
    let mut blocks: Vec<u64> = dev
        .written_lbas()
        .into_iter()
        .filter(|lba| *lba >= start)
        .map(|lba| (lba - start) / BLOCK_SECTORS)
        .collect();
    blocks.dedup();
    blocks
}

/// What a read of `dev` sees now, pending writes included, on a fresh device that has
/// no fault armed: probing the device must not consume or trip its faults.
pub fn view(dev: &SimDevice) -> SimDevice {
    dev.clone().crash(&[Fate::Kept])
}

/// What survives a crash now: the durable contents alone.
pub fn durable(dev: &SimDevice) -> SimDevice {
    dev.clone().crash(&[Fate::Dropped])
}

/// The live image: the root's checkpoint bytes and the bytes of every block it refers
/// to, in the order the root lists them. Free blocks are not part of it.
pub fn live_image(dev: &SimDevice, layout: &Layout) -> Vec<u8> {
    let mut probe = view(dev);
    let Some(root) = read_root(&mut probe, layout).unwrap() else {
        return Vec::new();
    };
    let mut out = encode_checkpoint(root.checkpoint()).unwrap();
    let start = usize::try_from(dev.arena_start()).unwrap() * SECTOR;
    for entry in root.entries() {
        for (_, r) in &entry.cells {
            let at = start + usize::try_from(r.block.0).unwrap() * BLOCK_BYTES;
            out.extend_from_slice(&dev.image()[at..at + BLOCK_BYTES]);
        }
    }
    out
}

/// What the oracle knows about the history of one device.
#[derive(Clone, Debug, Default)]
pub struct Oracle {
    /// The store of the latest commit attempt under each epoch number.
    pub attempted: BTreeMap<u64, Cells>,
    /// Epochs whose commit was acknowledged.
    pub acked: BTreeSet<u64>,
    /// The newest epoch of any durable root seen so far. The root a read sees can be
    /// newer than the durable one (a failed flush leaves the header pending), and a
    /// crash may then drop it; the durable root never goes back.
    pub newest_seen: u64,
}

impl Oracle {
    /// Records an attempt to commit `cells` as epoch `epoch`.
    pub fn attempt(&mut self, epoch: u64, cells: &Cells) {
        self.attempted.insert(epoch, cells.clone());
    }
}

/// The epoch the next commit on `dev` gets: one past the newest epoch of the root the
/// device reads back, 1 on a device with no root.
pub fn next_epoch(dev: &SimDevice, layout: &Layout) -> u64 {
    let mut probe = view(dev);
    read_root(&mut probe, layout)
        .unwrap()
        .map_or(1, |root| root.newest().0 + 1)
}

/// Commits `next` on top of `base`, recording the attempt in the oracle first.
pub fn commit(
    dev: &mut SimDevice,
    layout: &Layout,
    base: &mut Snapshot,
    next: &Cells,
    oracle: &mut Oracle,
) -> Result<Committed, EpochError> {
    let epoch = next_epoch(dev, layout);
    oracle.attempt(epoch, next);
    let result = commit_epoch(dev, layout, base, next.clone());
    if let Ok(done) = &result {
        assert_eq!(done.epoch, Epoch(epoch), "commit got an unexpected epoch");
        oracle.acked.insert(epoch);
        assert_eq!(base.epoch(), Epoch(epoch));
        assert_eq!(base.cells(), next.as_slice());
    }
    result
}

/// Reads the root the device reads back and checks it against the oracle: every
/// retained epoch reads as the store attempted under it, at most K are retained, every
/// acknowledged epoch at least as new as the oldest retained one is retained, and the
/// newest epoch of the durable root never goes back. Returns the root.
pub fn check_device(dev: &SimDevice, layout: &Layout, oracle: &mut Oracle) -> Option<RootImage> {
    let mut probe = view(dev);
    let root = read_root(&mut probe, layout).unwrap();
    let Some(root) = root else {
        assert!(
            oracle.acked.is_empty(),
            "no root, but epochs {:?} were acknowledged",
            oracle.acked
        );
        return None;
    };
    let epochs: Vec<u64> = root.entries().iter().map(|e| e.epoch.0).collect();
    assert!(!epochs.is_empty());
    assert!(epochs.len() <= usize::try_from(layout.retention().get()).unwrap());
    assert!(epochs.windows(2).all(|w| w[0] < w[1]), "epochs {epochs:?}");
    for epoch in &epochs {
        let snapshot = read_epoch(&mut probe, layout, &root, Epoch(*epoch))
            .unwrap_or_else(|e| panic!("retained epoch {epoch} does not read back: {e}"));
        assert_eq!(snapshot.epoch(), Epoch(*epoch));
        let want = oracle
            .attempted
            .get(epoch)
            .unwrap_or_else(|| panic!("epoch {epoch} was never attempted"));
        assert!(
            snapshot.cells() == want.as_slice(),
            "epoch {epoch} reads back a store that was not committed under it"
        );
    }
    let oldest = epochs[0];
    let newest = *epochs.last().unwrap();
    for acked in oracle.acked.range(oldest..) {
        assert!(
            epochs.contains(acked),
            "acknowledged epoch {acked} is missing from {epochs:?}"
        );
    }
    if let Some(top) = oracle.acked.last() {
        assert!(
            newest >= *top,
            "acknowledged epoch {top} lost: root {epochs:?}"
        );
    }
    let durable_newest = read_root(&mut durable(dev), layout)
        .unwrap()
        .map_or(0, |r| r.newest().0);
    assert!(newest >= durable_newest);
    assert!(
        durable_newest >= oracle.newest_seen,
        "the durable root went back from epoch {} to {durable_newest}",
        oracle.newest_seen
    );
    oracle.newest_seen = durable_newest;
    Some(root)
}

/// Boots: recovers, into `wanted` or the newest epoch, and checks the snapshot against
/// the oracle. Returns the snapshot to resume from (blank when there is no root).
pub fn boot(
    dev: &mut SimDevice,
    layout: &Layout,
    wanted: Option<Epoch>,
    oracle: &mut Oracle,
) -> Snapshot {
    check_device(dev, layout, oracle);
    match recover_epoch(dev, layout, wanted).unwrap() {
        Recovery::NoCheckpoint => {
            assert!(oracle.acked.is_empty());
            Snapshot::blank()
        }
        Recovery::Resumed {
            root,
            snapshot,
            skipped,
        } => {
            assert!(skipped.is_empty(), "nothing is damaged: {skipped:?}");
            match wanted {
                Some(epoch) => assert_eq!(snapshot.epoch(), epoch),
                None => assert_eq!(snapshot.epoch(), root.newest()),
            }
            let want = &oracle.attempted[&snapshot.epoch().0];
            assert!(
                snapshot.cells() == want.as_slice(),
                "the snapshot of epoch {} is not the store committed under it",
                snapshot.epoch().0
            );
            snapshot
        }
        other => panic!("unexpected recovery {other:?}"),
    }
}

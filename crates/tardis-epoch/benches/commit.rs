//! Instruction-count benchmark of a delta commit, so the cost of a commit has a
//! deterministic baseline next to `tardis-slot`'s encode benchmark.
//!
//! Run with `cargo bench -p tardis-epoch --bench commit`. It needs `valgrind` and an
//! `iai-callgrind-runner` of the same version as the `iai-callgrind` dependency.
//!
//! Each case commits one epoch on top of a device that already holds epoch 1 of a
//! store of 64 page cells, with K = 3, on a device in memory. Only the commit is
//! measured: building the device and the stores happens in the argument expressions.
//! The cases differ in how many cells changed, which is what decides the blocks a
//! commit writes and hashes.
// The iai-callgrind macros generate public modules and functions without doc comments.
#![allow(missing_docs)]

use std::hint::black_box;

use iai_callgrind::{library_benchmark, library_benchmark_group, main};
use tardis_epoch::{commit_epoch, Committed, EpochError, Layout, Retention, Snapshot, BLOCK_BYTES};
use tardis_slot::{BlockDevice, CellId, DevError, Geometry, Lba};

/// Bytes in a sector.
const SECTOR: usize = 512;

/// Cells in the store: 64 pages, 256 KiB.
const CELLS: u64 = 64;

/// Epochs retained.
const K: u64 = 3;

/// A device in memory whose writes are durable at once; it never fails.
struct RamDevice {
    geometry: Geometry,
    bytes: Vec<u8>,
}

impl RamDevice {
    fn new(layout: &Layout) -> Self {
        let geometry = Geometry {
            slot_sectors: layout.slot_sectors(),
            arena_sectors: layout.blocks() * tardis_epoch::BLOCK_SECTORS,
        };
        let sectors = geometry.slot_sectors * 2 + geometry.arena_sectors;
        let len = usize::try_from(sectors).unwrap_or(0) * SECTOR;
        Self {
            geometry,
            bytes: vec![0; len],
        }
    }

    fn range(lba: Lba) -> std::ops::Range<usize> {
        let start = usize::try_from(lba.0).unwrap_or(usize::MAX / 2) * SECTOR;
        start..start + SECTOR
    }
}

impl BlockDevice for RamDevice {
    fn geometry(&self) -> Geometry {
        self.geometry
    }

    fn read_sector(&mut self, lba: Lba) -> Result<[u8; SECTOR], DevError> {
        let mut out = [0; SECTOR];
        out.copy_from_slice(self.bytes.get(Self::range(lba)).ok_or(DevError::Io)?);
        Ok(out)
    }

    fn write_sector(&mut self, lba: Lba, data: &[u8; SECTOR]) -> Result<(), DevError> {
        self.bytes
            .get_mut(Self::range(lba))
            .ok_or(DevError::Io)?
            .copy_from_slice(data);
        Ok(())
    }

    fn flush(&mut self) -> Result<(), DevError> {
        Ok(())
    }
}

/// The smallest accepted layout for `K` epochs of `CELLS` cells.
fn layout() -> Layout {
    let geometry = Geometry {
        slot_sectors: Layout::required_slot_sectors(K, CELLS).unwrap_or(0),
        arena_sectors: Layout::required_arena_sectors(K, CELLS).unwrap_or(0),
    };
    let ids = (0..CELLS).map(CellId).collect();
    let retention = Retention::new(K).unwrap_or_else(|| unreachable!("K is not 0"));
    Layout::new(geometry, retention, ids).unwrap_or_else(|e| unreachable!("layout: {e}"))
}

/// A store whose cell `i` is a page filled from `seed + i` when `i < changed`, and
/// from `i` otherwise: `store(s, n)` differs from `store(0, 0)` in its first `n` cells
/// when `s` is not 0.
fn store(seed: u64, changed: u64) -> Vec<(CellId, Vec<u8>)> {
    (0..CELLS)
        .map(|i| {
            let fill = if i < changed { seed + i } else { i };
            let page = (0..BLOCK_BYTES)
                .map(|b| (b as u64 ^ fill.wrapping_mul(0x9E37_79B9)).to_le_bytes()[0])
                .collect();
            (CellId(i), page)
        })
        .collect()
}

/// A device holding epoch 1 of `store(0, 0)`, the snapshot of it, and the next store,
/// in which the first `changed` cells differ.
fn after_one_commit(changed: u64) -> (RamDevice, Layout, Snapshot, Vec<(CellId, Vec<u8>)>) {
    let layout = layout();
    let mut dev = RamDevice::new(&layout);
    let mut base = Snapshot::blank();
    if let Err(e) = commit_epoch(&mut dev, &layout, &mut base, store(0, 0)) {
        unreachable!("the first commit failed: {e}");
    }
    (dev, layout, base, store(1000, changed))
}

/// A blank device: the first commit writes every cell.
fn blank() -> (RamDevice, Layout, Snapshot, Vec<(CellId, Vec<u8>)>) {
    let layout = layout();
    let dev = RamDevice::new(&layout);
    (dev, layout, Snapshot::blank(), store(0, 0))
}

#[library_benchmark]
#[bench::first_commit_all_cells(blank())]
#[bench::unchanged(after_one_commit(0))]
#[bench::one_cell_changed(after_one_commit(1))]
#[bench::eight_cells_changed(after_one_commit(8))]
#[bench::all_cells_changed(after_one_commit(CELLS))]
fn commit(
    (mut dev, layout, mut base, next): (RamDevice, Layout, Snapshot, Vec<(CellId, Vec<u8>)>),
) -> Result<Committed, EpochError> {
    black_box(commit_epoch(
        black_box(&mut dev),
        black_box(&layout),
        black_box(&mut base),
        black_box(next),
    ))
}

library_benchmark_group!(name = delta_commit; benchmarks = commit);

main!(library_benchmark_groups = delta_commit);

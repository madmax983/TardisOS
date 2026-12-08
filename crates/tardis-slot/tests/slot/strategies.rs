//! proptest generators shared by the property tests.

use proptest::collection::{btree_map, vec};
use proptest::prelude::*;
use proptest::sample::Index;
use tardis_slot::{CellId, CheckpointImage, Epoch};

use crate::sim::{Fate, SECTOR};

/// Slot size of the devices the property tests use: a header sector and three payload
/// sectors. Every generated cell list fits: at most 4 cells of 16 + 300 bytes.
pub const SLOT_SECTORS: u64 = 4;

/// Cells in executable form.
pub type Cells = Vec<(CellId, Vec<u8>)>;

/// A cell value: empty, a few bytes, or long enough to cross a sector boundary.
pub fn value() -> impl Strategy<Value = Vec<u8>> {
    prop_oneof![
        Just(Vec::new()),
        vec(any::<u8>(), 1..=8),
        vec(any::<u8>(), 9..=300)
    ]
}

/// A cell id: clustered low so ids collide between checkpoints, or anything.
pub fn cell_id() -> impl Strategy<Value = u64> {
    prop_oneof![0u64..8, any::<u64>()]
}

/// Between `min` and four cells in strictly ascending id order.
pub fn cells_at_least(min: usize) -> impl Strategy<Value = Cells> {
    btree_map(cell_id(), value(), min..=4)
        .prop_map(|map| map.into_iter().map(|(id, v)| (CellId(id), v)).collect())
}

/// Up to four cells in strictly ascending id order.
pub fn cells() -> impl Strategy<Value = Cells> {
    cells_at_least(0)
}

/// A well-formed image at any non-zero epoch.
pub fn image() -> impl Strategy<Value = CheckpointImage> {
    (1..=u64::MAX, cells()).prop_map(|(epoch, cells)| CheckpointImage {
        epoch: Epoch(epoch),
        cells,
    })
}

/// What a crash does to one pending write.
pub fn fate() -> impl Strategy<Value = Fate> {
    prop_oneof![
        Just(Fate::Kept),
        Just(Fate::Dropped),
        (0..=SECTOR).prop_map(Fate::TornPrefix),
        (0..=SECTOR).prop_map(Fate::TornSuffix),
        (0..=SECTOR, 0..=SECTOR).prop_map(|(a, b)| Fate::TornWindow(a.min(b), a.max(b))),
        // Tears along the header fields: magic, epoch, length, the two hashes.
        (0usize..5, 1usize..6).prop_map(|(a, b)| {
            let edges = [0, 8, 16, 24, 56, 88, SECTOR];
            Fate::TornWindow(edges[a], edges[(a + b).min(6)])
        }),
        any::<u64>().prop_map(Fate::Scattered),
        any::<u64>().prop_map(Fate::Garbage),
    ]
}

/// The fates a crash hands out, cycled over the pending writes.
pub fn fates() -> impl Strategy<Value = Vec<Fate>> {
    vec(fate(), 0..6)
}

/// One commit attempt of a schedule, followed by a crash or a clean power cycle.
#[derive(Clone, Debug)]
pub struct Step {
    /// The store to commit.
    pub cells: Cells,
    /// When set, commit the store of an earlier step again instead of `cells`. A store
    /// that comes back is how a stale header can meet its old payload.
    pub reuse: Option<Index>,
    /// How far the epoch advances past the recovered one; at least 1.
    pub bump: u64,
    /// Cut the power after this many writes and flushes; `None` lets the commit finish.
    pub cut: Option<usize>,
    /// What the crash does to the writes still pending.
    pub fates: Vec<Fate>,
}

/// One step. The power cut lands anywhere in a commit of up to three payload sectors
/// (nine writes and flushes at most), or after it.
pub fn step() -> impl Strategy<Value = Step> {
    (
        cells(),
        proptest::option::weighted(0.25, any::<Index>()),
        1u64..=3,
        proptest::option::weighted(0.7, 0usize..10),
        fates(),
    )
        .prop_map(|(cells, reuse, bump, cut, fates)| Step {
            cells,
            reuse,
            bump,
            cut,
            fates,
        })
}

/// A sequence of commit attempts and crashes.
pub fn schedule() -> impl Strategy<Value = Vec<Step>> {
    vec(step(), 1..10)
}

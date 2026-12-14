//! Checks shared by the fuzz targets of `tardis-epoch`.
//!
//! The harness never trusts the decoder's own idea of validity: it re-derives every
//! field of an entry from the input bytes, following the table in `src/entry.rs`, and
//! checks a decoded root against the layout itself.

use tardis_epoch::{decode_entry, encode_entry, EntryImage, Layout, RootImage};
use tardis_slot::{CellId, CheckpointImage, Epoch};

/// Bytes before the first cell of an entry: epoch, parent and cell count.
pub const ENTRY_FIXED: usize = 24;

/// Bytes per cell of an entry: id, block, length and the 32-byte hash.
pub const ENTRY_CELL: usize = 56;

fn u64_at(bytes: &[u8], at: usize) -> Option<u64> {
    let raw: [u8; 8] = bytes.get(at..at + 8)?.try_into().ok()?;
    Some(u64::from_le_bytes(raw))
}

/// Runs `decode_entry` on `data` and panics if it accepted something it must not.
///
/// `decode_entry` must never panic. When it returns an entry, then:
///
/// - the input is exactly `24 + 56 n` bytes for the cell count `n` at bytes 16..24;
/// - the epoch, the parent and every cell's id, block, length and hash are the bytes
///   the table places them at;
/// - the ids are strictly ascending;
/// - encoding the entry again gives exactly the input.
///
/// Returns the entry, so a target can tell how deep it got.
///
/// # Panics
///
/// When the decoder accepted input that fails one of the checks above.
#[must_use]
pub fn check_entry(data: &[u8]) -> Option<EntryImage> {
    let entry = decode_entry(data)?;
    let n = u64_at(data, 16).and_then(|n| usize::try_from(n).ok());
    assert_eq!(
        n.and_then(|n| n.checked_mul(ENTRY_CELL))
            .and_then(|c| c.checked_add(ENTRY_FIXED)),
        Some(data.len()),
        "decoded an entry whose length is not 24 + 56 n"
    );
    assert_eq!(Some(entry.epoch.0), u64_at(data, 0), "epoch");
    assert_eq!(Some(entry.parent.0), u64_at(data, 8), "parent");
    assert_eq!(Some(entry.cells.len()), n, "cell count");
    for (i, (id, r)) in entry.cells.iter().enumerate() {
        let at = ENTRY_FIXED + ENTRY_CELL * i;
        assert_eq!(Some(id.0), u64_at(data, at), "id of cell {i}");
        assert_eq!(Some(r.block.0), u64_at(data, at + 8), "block of cell {i}");
        assert_eq!(Some(r.len), u64_at(data, at + 16), "length of cell {i}");
        assert_eq!(&r.hash[..], &data[at + 24..at + 56], "hash of cell {i}");
    }
    assert!(
        entry.cells.windows(2).all(|w| w[0].0 .0 < w[1].0 .0),
        "decoded an entry whose ids are not strictly ascending"
    );
    assert_eq!(
        encode_entry(&entry).ok().as_deref(),
        Some(data),
        "a decoded entry does not encode back to its bytes"
    );
    Some(entry)
}

/// Runs `RootImage::decode` on `checkpoint` and panics if it accepted a root that is
/// not of the layout's shape.
///
/// It must never panic. When it returns a root, then:
///
/// - the root keeps the checkpoint it was decoded from;
/// - it has between 1 and K entries, with strictly ascending epochs, the newest the
///   checkpoint's epoch;
/// - each entry is the decoding of the checkpoint cell with its own epoch as id, and
///   that cell's bytes pass [`check_entry`];
/// - each entry has the layout's cell ids in order, blocks inside the arena and a
///   parent older than its epoch.
///
/// Returns whether it decoded.
///
/// # Panics
///
/// When the decoder accepted a root that fails one of the checks above.
#[must_use]
pub fn check_root(layout: &Layout, checkpoint: &CheckpointImage) -> bool {
    let Ok(root) = RootImage::decode(layout, checkpoint.clone()) else {
        return false;
    };
    assert_eq!(
        root.checkpoint(),
        checkpoint,
        "the root lost its checkpoint"
    );
    let entries = root.entries();
    let k = usize::try_from(layout.retention().get()).unwrap_or(usize::MAX);
    assert!(
        (1..=k).contains(&entries.len()),
        "a root of {} entries with K = {k}",
        entries.len()
    );
    assert_eq!(entries.len(), checkpoint.cells.len(), "one entry per cell");
    assert!(
        entries.windows(2).all(|w| w[0].epoch < w[1].epoch),
        "epochs not ascending"
    );
    assert_eq!(root.newest(), checkpoint.epoch, "newest epoch");
    assert_eq!(
        entries.last().map(|e| e.epoch),
        Some(checkpoint.epoch),
        "the newest entry is not the checkpoint's epoch"
    );
    let ids: Vec<CellId> = layout.cells().to_vec();
    for (entry, (id, bytes)) in entries.iter().zip(&checkpoint.cells) {
        assert_eq!(Epoch(id.0), entry.epoch, "entry stored under another epoch");
        assert_eq!(check_entry(bytes).as_ref(), Some(entry), "entry bytes");
        assert!(entry.parent < entry.epoch, "parent not older");
        let entry_ids: Vec<CellId> = entry.cells.iter().map(|(id, _)| *id).collect();
        assert_eq!(entry_ids, ids, "entry cells are not the layout's");
        assert!(
            entry.cells.iter().all(|(_, r)| r.block.0 < layout.blocks()),
            "a block outside the arena"
        );
    }
    true
}

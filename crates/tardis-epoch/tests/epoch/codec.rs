//! The entry codec and the root decoder: canonical round trips both ways, the byte
//! layout checked against an independent encoder, and every shape check of a root.

use proptest::collection::{btree_map, vec};
use proptest::prelude::*;
use tardis_epoch::{
    decode_entry, encode_entry, BlockNo, BlockRef, EntryImage, EpochError, RootImage,
};
use tardis_slot::{CellId, CheckpointImage, Epoch};

use crate::rig::layout;

/// The entry layout, written out independently of the crate: epoch, parent, count,
/// then per cell its id, block, length and hash, all integers `u64` little-endian.
fn oracle_encode(e: &EntryImage) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&e.epoch.0.to_le_bytes());
    out.extend_from_slice(&e.parent.0.to_le_bytes());
    out.extend_from_slice(&(e.cells.len() as u64).to_le_bytes());
    for (id, r) in &e.cells {
        out.extend_from_slice(&id.0.to_le_bytes());
        out.extend_from_slice(&r.block.0.to_le_bytes());
        out.extend_from_slice(&r.len.to_le_bytes());
        out.extend_from_slice(&r.hash);
    }
    out
}

fn block_ref() -> impl Strategy<Value = BlockRef> {
    (
        prop_oneof![0u64..20, any::<u64>()],
        any::<u64>(),
        any::<[u8; 32]>(),
    )
        .prop_map(|(block, len, hash)| BlockRef {
            block: BlockNo(block),
            len,
            hash,
        })
}

fn entry() -> impl Strategy<Value = EntryImage> {
    (
        any::<u64>(),
        any::<u64>(),
        btree_map(prop_oneof![0u64..10, any::<u64>()], block_ref(), 0..6),
    )
        .prop_map(|(epoch, parent, cells)| EntryImage {
            epoch: Epoch(epoch),
            parent: Epoch(parent),
            cells: cells.into_iter().map(|(id, r)| (CellId(id), r)).collect(),
        })
}

proptest! {
    #[test]
    fn decoding_inverts_encoding(e in entry()) {
        let bytes = encode_entry(&e).unwrap();
        prop_assert_eq!(&bytes, &oracle_encode(&e));
        prop_assert_eq!(bytes.len(), 24 + 56 * e.cells.len());
        prop_assert_eq!(decode_entry(&bytes), Some(e));
    }

    #[test]
    fn whatever_decodes_encodes_back_to_the_same_bytes(
        e in entry(),
        edits in vec((any::<prop::sample::Index>(), any::<u8>()), 0..4),
        cut in prop::option::of(any::<prop::sample::Index>()),
    ) {
        let mut bytes = encode_entry(&e).unwrap();
        for (at, value) in edits {
            if !bytes.is_empty() {
                let i = at.index(bytes.len());
                bytes[i] = value;
            }
        }
        if let Some(cut) = cut {
            bytes.truncate(cut.index(bytes.len() + 1));
        }
        if let Some(decoded) = decode_entry(&bytes) {
            prop_assert_eq!(encode_entry(&decoded).unwrap(), bytes);
        }
    }

    #[test]
    fn arbitrary_bytes_never_panic_the_decoder(bytes in vec(any::<u8>(), 0..300)) {
        if let Some(decoded) = decode_entry(&bytes) {
            prop_assert_eq!(encode_entry(&decoded).unwrap(), bytes);
        }
    }
}

fn sample(cells: &[u64]) -> EntryImage {
    EntryImage {
        epoch: Epoch(5),
        parent: Epoch(4),
        cells: cells
            .iter()
            .map(|id| {
                (
                    CellId(*id),
                    BlockRef {
                        block: BlockNo(*id),
                        len: 4096,
                        hash: [u8::try_from(*id).unwrap(); 32],
                    },
                )
            })
            .collect(),
    }
}

#[test]
fn non_canonical_entries_are_rejected() {
    let good = encode_entry(&sample(&[1, 4])).unwrap();
    assert!(decode_entry(&good).is_some());
    // Too short for the fixed fields, and every length that is not 24 + 56 n.
    for len in 0..good.len() {
        assert_eq!(decode_entry(&good[..len]), None, "length {len}");
    }
    let mut longer = good.clone();
    longer.push(0);
    assert_eq!(decode_entry(&longer), None);
    // A count that disagrees with the length.
    let mut count = good.clone();
    count[16] = 3;
    assert_eq!(decode_entry(&count), None);
    // Cell ids equal or descending.
    let mut equal = good.clone();
    equal[24 + 56..24 + 56 + 8].copy_from_slice(&1u64.to_le_bytes());
    assert_eq!(decode_entry(&equal), None);
    let mut descending = good;
    descending[24 + 56..24 + 56 + 8].copy_from_slice(&0u64.to_le_bytes());
    assert_eq!(decode_entry(&descending), None);
    // The encoder refuses what the decoder would refuse.
    assert_eq!(
        encode_entry(&sample(&[4, 1])),
        Err(EpochError::CellsNotAscending)
    );
}

/// A root checkpoint of `entries` for a layout of K = 3 and two cells (ids 1 and 4).
fn root_checkpoint(entries: &[EntryImage]) -> CheckpointImage {
    CheckpointImage {
        epoch: entries.last().map_or(Epoch(1), |e| e.epoch),
        cells: entries
            .iter()
            .map(|e| (CellId(e.epoch.0), encode_entry(e).unwrap()))
            .collect(),
    }
}

fn entry_at(epoch: u64, parent: u64) -> EntryImage {
    let mut e = sample(&[1, 4]);
    e.epoch = Epoch(epoch);
    e.parent = Epoch(parent);
    e
}

#[test]
fn a_root_decodes_only_with_every_shape_check_passing() {
    let layout = layout(3, 2);
    let ok = root_checkpoint(&[entry_at(2, 1), entry_at(3, 2), entry_at(7, 3)]);
    let root = RootImage::decode(&layout, ok.clone()).unwrap();
    assert_eq!(root.newest(), Epoch(7));
    assert_eq!(root.checkpoint(), &ok);
    assert_eq!(root.entries().len(), 3);
    assert_eq!(root.entry(Epoch(3)).map(|e| e.parent), Some(Epoch(2)));
    assert!(root.entry(Epoch(4)).is_none());

    let foreign = |c: CheckpointImage| {
        assert_eq!(RootImage::decode(&layout, c), Err(EpochError::ForeignRoot));
    };
    // No entries.
    foreign(CheckpointImage {
        epoch: Epoch(1),
        cells: Vec::new(),
    });
    // More than K entries.
    foreign(root_checkpoint(&[
        entry_at(1, 0),
        entry_at(2, 1),
        entry_at(3, 2),
        entry_at(4, 3),
    ]));
    // The checkpoint epoch is not the newest entry.
    let mut c = ok.clone();
    c.epoch = Epoch(8);
    foreign(c);
    // An entry stored under another epoch.
    let mut c = ok.clone();
    c.cells[1].1 = encode_entry(&entry_at(4, 2)).unwrap();
    foreign(c);
    // A cell value that is not an entry.
    let mut c = ok;
    c.cells[0].1.push(0);
    foreign(c);
    // A parent that is not older than its epoch.
    foreign(root_checkpoint(&[entry_at(2, 2)]));
    // Cells other than the layout's.
    let mut e = sample(&[1, 5]);
    e.epoch = Epoch(2);
    foreign(root_checkpoint(&[e]));
    let mut e = sample(&[1]);
    e.epoch = Epoch(2);
    foreign(root_checkpoint(&[e]));
    // A block outside the arena.
    let mut e = entry_at(2, 1);
    e.cells[1].1.block = BlockNo(layout.blocks());
    foreign(root_checkpoint(&[e]));
}

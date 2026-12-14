//! Fuzz target: the root decoder never panics and accepts only roots of the layout's
//! shape.
//!
//! The input is read as a small program, so the fuzzer reaches the checks behind the
//! entry decoder instead of failing at the first byte:
//!
//! - byte 0: K (1 to 4) in bits 0..2, the number of cells (1 to 4) in bits 2..4, and in
//!   bit 4 whether the checkpoint's epoch is taken from the last cell's id;
//! - byte 1: the number of checkpoint cells (0 to 7);
//! - then, per cell: one byte `m`; when bit 7 of `m` is clear, a well-formed entry is
//!   built from the next bytes (epoch, parent and blocks are small numbers) and its
//!   encoding is the cell value, with `m & 0x7F` selecting one byte to corrupt (0 means
//!   none); when it is set, the cell value is the next `m & 0x7F` raw bytes and its id
//!   the byte after them.
//!
//! ```sh
//! cd crates/tardis-epoch && cargo +nightly fuzz run decode_root
//! ```
#![no_main]

use libfuzzer_sys::fuzz_target;
use tardis_epoch::{encode_entry, BlockNo, BlockRef, EntryImage, Layout, Retention};
use tardis_epoch_fuzz::check_root;
use tardis_slot::{CellId, CheckpointImage, Epoch, Geometry};

/// Reads input bytes, giving zeros past the end.
struct Input<'a>(&'a [u8]);

impl Input<'_> {
    const fn byte(&mut self) -> u8 {
        let Some((first, rest)) = self.0.split_first() else {
            return 0;
        };
        self.0 = rest;
        *first
    }

    fn take(&mut self, n: usize) -> Vec<u8> {
        let n = n.min(self.0.len());
        let (head, rest) = self.0.split_at(n);
        self.0 = rest;
        head.to_vec()
    }
}

fn layout(k: u64, cells: u64) -> Option<Layout> {
    let geometry = Geometry {
        slot_sectors: Layout::required_slot_sectors(k, cells)?,
        arena_sectors: Layout::required_arena_sectors(k, cells)?,
    };
    let ids = (0..cells).map(|i| CellId(2 * i + 1)).collect();
    Layout::new(geometry, Retention::new(k)?, ids).ok()
}

fn entry(input: &mut Input, layout: &Layout, corrupt: u8) -> (CellId, Vec<u8>) {
    let epoch = u64::from(input.byte());
    let parent = u64::from(input.byte());
    let cells = layout
        .cells()
        .iter()
        .map(|id| {
            let block = u64::from(input.byte());
            let len = u64::from(input.byte()) * 64;
            let mut hash = [0u8; 32];
            hash[0] = input.byte();
            (
                *id,
                BlockRef {
                    block: BlockNo(block),
                    len,
                    hash,
                },
            )
        })
        .collect();
    let image = EntryImage {
        epoch: Epoch(epoch),
        parent: Epoch(parent),
        cells,
    };
    let mut bytes = encode_entry(&image).unwrap_or_default();
    if corrupt != 0 && !bytes.is_empty() {
        let at = usize::from(corrupt) % bytes.len();
        bytes[at] ^= input.byte() | 1;
    }
    (CellId(epoch), bytes)
}

fuzz_target!(|data: &[u8]| {
    let mut input = Input(data);
    let shape = input.byte();
    let Some(layout) = layout(u64::from(shape & 3) + 1, u64::from((shape >> 2) & 3) + 1) else {
        return;
    };
    let count = input.byte() & 7;
    let mut cells = Vec::new();
    for _ in 0..count {
        let m = input.byte();
        if m & 0x80 == 0 {
            cells.push(entry(&mut input, &layout, m & 0x7F));
        } else {
            let value = input.take(usize::from(m & 0x7F));
            cells.push((CellId(u64::from(input.byte())), value));
        }
    }
    let epoch = if shape & 0x10 != 0 {
        cells.last().map_or(Epoch(0), |(id, _)| Epoch(id.0))
    } else {
        Epoch(u64::from(input.byte()))
    };
    let checkpoint = CheckpointImage { epoch, cells };
    // Whether it decoded does not matter here: the checks are in `check_root`.
    let _decoded = check_root(&layout, &checkpoint);
});

//! Instruction-count benchmark of checkpoint encoding, so the cost of a commit has a
//! deterministic baseline (`docs/milestone-0.md`, house rules).
//!
//! Run with `cargo bench -p tardis-slot --bench encode`. It needs `valgrind` and an
//! `iai-callgrind-runner` of the same version as the `iai-callgrind` dependency.
//!
//! The stores are the shapes Milestone 0 commits: a checkpoint is the task's pages plus
//! its saved register context, written as a full image every time.
// The iai-callgrind macros generate public modules and functions without doc comments.
#![allow(missing_docs)]

use std::hint::black_box;

use iai_callgrind::{library_benchmark, library_benchmark_group, main};
use tardis_slot::{encode_checkpoint, CellId, CheckpointImage, Epoch, SlotError};

/// Bytes in a page of task memory.
const PAGE: usize = 4096;

/// Bytes of saved register context.
const CONTEXT: usize = 512;

/// A store of one register-context cell and `pages` page cells, with contents that
/// depend on the cell id so no two cells are alike.
fn task_image(pages: u64) -> CheckpointImage {
    let fill = |id: u64, len: usize| {
        (0..len)
            .map(|i| i.to_le_bytes()[0] ^ id.to_le_bytes()[0])
            .collect()
    };
    let mut cells = vec![(CellId(0), fill(0, CONTEXT))];
    cells.extend((1..=pages).map(|id| (CellId(id), fill(id, PAGE))));
    CheckpointImage {
        epoch: Epoch(1),
        cells,
    }
}

/// A store of many small cells: the cost per cell rather than per byte.
fn small_cells(count: u64) -> CheckpointImage {
    let cells = (0..count)
        .map(|id| (CellId(id), id.to_le_bytes().to_vec()))
        .collect();
    CheckpointImage {
        epoch: Epoch(1),
        cells,
    }
}

#[library_benchmark]
#[bench::empty_store(small_cells(0))]
#[bench::context_only(task_image(0))]
#[bench::one_page(task_image(1))]
#[bench::four_pages(task_image(4))]
#[bench::sixty_four_pages(task_image(64))]
#[bench::thousand_small_cells(small_cells(1000))]
fn encode(image: CheckpointImage) -> Result<Vec<u8>, SlotError> {
    black_box(encode_checkpoint(black_box(&image)))
}

library_benchmark_group!(name = checkpoint_encode; benchmarks = encode);

main!(library_benchmark_groups = checkpoint_encode);

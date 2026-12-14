# Milestone 1: coverage of every crate, and the instruction-count benchmarks

Definition of done: "Host crates meet the coverage floor, and CI is green end to end" and
"The iai-callgrind baseline covers a delta commit next to the full encode". The floor is
85% of lines (`docs/milestone-0.md`, "House rules"; `.github/workflows/ci.yml`).

The Milestone 0 figures are in [`coverage.md`](coverage.md) and were not measured again
there.

## Coverage

Measured 2026-12-14 in the development container (4 CPUs, Linux 6.18.44) with
`cargo-llvm-cov 0.9.4` and Rust 1.97.0, on the sources of commit `cd4b5a7`; the later
commits of this close-out change no file that these figures count (`src/` of each crate;
the harness examples are not counted). The first three commands are the ones CI runs.

```sh
cargo llvm-cov -p tardis-slot --fail-under-lines 85
cargo llvm-cov -p tardis-epoch --fail-under-lines 85
cargo llvm-cov -p tardis-harness --lib --bins --test model --fail-under-lines 85
cargo llvm-cov -p tardis-kernel --lib          # no floor: see below
```

| Crate | Lines | Missed | Line coverage | Floor |
|---|---|---|---|---|
| `tardis-slot` | 480 | 5 | 98.96% | 85%, met |
| `tardis-epoch` | 775 | 11 | 98.58% | 85%, met |
| `tardis-harness` | 5,639 | 76 | 98.65% | 85%, met |
| `tardis-kernel`, host unit tests only | 1,826 | 1,154 | 36.80% | none |

`tardis-slot`, by file:

| File | Lines | Missed | Line coverage |
|---|---|---|---|
| `axioms.rs` | 3 | 0 | 100.00% |
| `image.rs` | 186 | 1 | 99.46% |
| `slot.rs` | 280 | 4 | 98.57% |
| `types.rs` | 11 | 0 | 100.00% |

`tardis-epoch`, by file:

| File | Lines | Missed | Line coverage |
|---|---|---|---|
| `arena.rs` | 27 | 0 | 100.00% |
| `commit.rs` | 109 | 0 | 100.00% |
| `error.rs` | 25 | 0 | 100.00% |
| `image.rs` | 200 | 3 | 98.50% |
| `layout.rs` | 79 | 1 | 98.73% |
| `planner.rs` | 225 | 5 | 97.78% |
| `recover.rs` | 96 | 2 | 97.92% |
| `types.rs` | 14 | 0 | 100.00% |

`tardis-harness`, by file:

| File | Lines | Missed | Line coverage |
|---|---|---|---|
| `bin/tardis-model-machine.rs` | 13 | 1 | 92.31% |
| `campaign.rs` | 103 | 4 | 96.12% |
| `check.rs` | 1,453 | 3 | 99.79% |
| `image.rs` | 796 | 26 | 96.73% |
| `kill.rs` | 345 | 3 | 99.13% |
| `model.rs` | 974 | 28 | 97.13% |
| `qemu.rs` | 556 | 3 | 99.46% |
| `qmp.rs` | 171 | 2 | 98.83% |
| `screen.rs` | 323 | 1 | 99.69% |
| `serial.rs` | 257 | 0 | 100.00% |
| `session.rs` | 467 | 3 | 99.36% |
| `writelog.rs` | 170 | 1 | 99.41% |
| `../tardis-kernel/src/font.rs` (compiled into `screen.rs` by path) | 11 | 1 | 90.91% |

`tardis-kernel`, by file, host unit tests only (29 tests):

| File | Lines | Missed | Line coverage |
|---|---|---|---|
| `task.rs` | 409 | 71 | 82.64% |
| `trigger.rs` | 57 | 6 | 89.47% |
| `storage.rs` | 305 | 118 | 61.31% |
| `fw_cfg.rs` | 109 | 59 | 45.87% |
| `arch/lapic.rs` | 51 | 43 | 15.69% |
| `machine.rs` | 186 | 162 | 12.90% |
| `virtio_blk.rs` | 228 | 214 | 6.14% |
| every other file (`arch/cpu.rs`, `gdt.rs`, `idt.rs`, `paging.rs`, `pic.rs`, `port.rs`, `cell.rs`, `config.rs`, `debug_exit.rs`, `font.rs`, `framebuffer.rs`, `heap.rs`, `mem.rs`, `pci.rs`, `serial.rs`) | 481 | 481 | 0.00% |

What the numbers mean:

- For `tardis-slot` and `tardis-epoch` only executable code counts. Specifications and
  proofs are ghost code, erased before the compiler sees them; Verus checks those.
- For `tardis-harness` the QEMU tests are left out on purpose: the figure is what the
  unit tests and the scenarios against the model machine reach, without QEMU.
- `tardis-kernel` is not a host crate and has no floor. Its host figure counts only the
  pure code its unit tests reach; port I/O, page tables, interrupt entry and the drivers
  run only under QEMU, where the 32 tests of `tests/qemu` exercise them and line
  coverage is not measured.
- "CI is green end to end" is not shown here: it needs a CI run on GitHub of the
  Milestone 1 head (see the definition of done in `docs/milestone-1.md`).

## The benchmarks

- `crates/tardis-epoch/benches/commit.rs`: five cases of `commit_epoch` on a store of 64
  page cells, K = 3, a device in memory. Committed baseline:
  `crates/tardis-epoch/benches/commit.baseline.txt`.
- `crates/tardis-slot/benches/encode.rs`: the six cases of the full encode, unchanged
  since Milestone 0. Committed baseline: `crates/tardis-slot/benches/encode.baseline.txt`.

```sh
cargo bench -p tardis-epoch --bench commit
cargo bench -p tardis-slot --bench encode
```

Run again on 2026-12-14 (`iai-callgrind-runner` 0.16.2, valgrind 3.22.0): iai-callgrind
reported "No change" for the instruction count of every case of both benchmarks, against
the baselines.

| `commit_epoch` case | Instructions |
|---|---|
| `first_commit_all_cells:blank()` | 6,879,905 |
| `unchanged:after_one_commit(0)` | 2,220,221 |
| `one_cell_changed:after_one_commit(1)` | 2,309,123 |
| `eight_cells_changed:after_one_commit(8)` | 2,852,903 |
| `all_cells_changed:after_one_commit(CELLS)` | 7,174,110 |

| `encode_checkpoint` case | Instructions |
|---|---|
| `empty_store:small_cells(0)` | 5,969 |
| `context_only:task_image(0)` | 15,165 |
| `one_page:task_image(1)` | 82,694 |
| `four_pages:task_image(4)` | 299,873 |
| `sixty_four_pages:task_image(64)` | 4,624,107 |
| `thousand_small_cells:small_cells(1000)` | 728,479 |

The delta next to the full commit: a commit of one changed cell out of 64 costs
2,309,123 instructions, a third of the 7,174,110 of a commit that changes all 64. Each
changed cell adds 77,000 to 89,000 instructions (one BLAKE3 hash of a page and eight
sector writes); the floor of 2.2 million is the read of the root and the byte compare of
every cell with the base, which an unchanged store still pays. For comparison, encoding a
64-page checkpoint as Milestone 0 did is 4,624,107 instructions, and a Milestone 0
commit wrote every page every time.

CI does not run the benchmarks; a change of these numbers is seen only by running them.

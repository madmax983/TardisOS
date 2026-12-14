# tardis-epoch

Verified epoch model for TardisOS Milestone 1: the last K committed states kept across a
pulled plug, with commits that write only the cells that changed. The design is in
[`docs/milestone-1.md`](../../docs/milestone-1.md), the decisions in
[ADR 0002](../../docs/adr/0002-milestone-1-decisions.md).

The crate is complete for Milestone 1: the abstract model with lemmas 1 to 8, the host
tests and fuzz targets, and the executable commit and recovery over `tardis-slot` and
`BlockDevice`, verified against the model, with lemma 9 (`bytes_refine_epochs`) tying the
bytes on the device to the machine. The kernel commits through `commit_epoch` and
recovers through `recover_epoch`; the harness's model machine uses the same two
functions. Evidence for the definition of done: an hour of each fuzz target without a
finding ([`docs/evidence/milestone-1-fuzz-one-hour.md`](../../docs/evidence/milestone-1-fuzz-one-hour.md)),
coverage and the benchmark ([`docs/evidence/milestone-1-coverage.md`](../../docs/evidence/milestone-1-coverage.md)).

## API

| Item | What it does |
|---|---|
| `Layout::new(geometry, retention, cells)` | Checks the device: K stores and one delta fit in the arena, a root of K entries fits a slot |
| `Layout::required_slot_sectors`, `required_arena_sectors` | The smallest accepted device for K and S |
| `commit_epoch(dev, layout, &mut base, next)` | Reads the root back, plans by comparing `next` with `base` byte by byte, flushes, writes one block per changed cell into the lowest free blocks, flushes, commits the new root. On `Ok`, `base` becomes `next` |
| `commit_epoch_traced` | The same, with the refinement postcondition: every device state of the commit is covered by a reachable machine state |
| `read_root(dev, layout)` | The root `tardis-slot` recovers, decoded; `None` on a device with no checkpoint |
| `read_epoch(dev, layout, root, epoch)` | The store of one retained epoch; each block is checked against the length and hash in its entry |
| `recover_epoch(dev, layout, wanted)` | Boot-time recovery: a named epoch or nothing (no substitute), or the newest whole epoch with every damaged one skipped |
| `encode_entry`, `decode_entry` | The entry codec; decoding accepts exactly what encoding produces |

Errors are `EpochError` (and `Damage` for a block that fails its check). A cell is one
4 KiB page in one block (`BLOCK_BYTES`, `BLOCK_SECTORS`). The crate is `no_std` with
`alloc`.

## Verify

```sh
scripts/verify.sh          # what CI runs: cargo verus verify -p tardis-slot -p tardis-epoch
scripts/verify.sh --fast   # cargo verus focus, skips re-verifying vstd
cargo verus focus -p tardis-epoch   # this crate alone, about 30 seconds
```

The script fails if a proof obligation fails, if either crate verifies fewer items than
its floor, or if this crate's sources contain `assume`, `admit`, `unsafe`, any trusted
item or any `verifier::` attribute at all (the strict mode of the guard;
`scripts/test-verify-guard.sh` tests it). This crate adds nothing to `tardis-slot`'s
trusted surface.

## Build and test

```sh
cargo build -p tardis-epoch
cargo build -p tardis-epoch --target x86_64-unknown-none
cargo test -p tardis-epoch
cargo clippy --all-targets -- -D warnings
cargo fmt --all --check && verusfmt --check crates/tardis-epoch/src/*.rs
cargo llvm-cov -p tardis-epoch --fail-under-lines 85
cargo bench -p tardis-epoch --bench commit   # iai-callgrind; baseline in benches/commit.baseline.txt
```

Fuzz targets (nightly, not workspace members; see `fuzz/Cargo.toml`):

```sh
cd crates/tardis-epoch && cargo +nightly fuzz run decode_entry
cd crates/tardis-epoch && cargo +nightly fuzz run decode_root
```

Format `src/` with `verusfmt crates/tardis-epoch/src/*.rs`, then `cargo fmt --all`.

## The model

The machine is `tardis-slot`'s abstract disk of two slots, whose checkpoints decode to
roots, together with the arena:

- A **root** maps each retained epoch to an **entry**: its parent epoch and, for every
  cell, a `CellRef` (block, length, hash). It is stored as a `tardis-slot` checkpoint
  with one cell per epoch; the entry codec is a parameter (`Codec`) here.
- The **arena** is a sequence of block values. `arena` is durable, `cur` is what reads
  return, `dirty` holds the blocks with a write pending.
- The **slots** are `Quiet` (nothing pending) or `Pending` (a slot commit returned an
  error; all that is known is `tardis-slot`'s contract: every observable disk is a
  `commit_outcome` of the disk it started from).
- A commit is the steps `Start` (protocol steps 1 to 5: read the root from what reads
  return, flush, plan), `WriteOk` / `WriteFailed` (step 6), `FlushBlocks` (step 7),
  `SlotOk` / `SlotFailed` (step 8). `Abort` and `Crash` can happen anywhere.
- The **base** of a commit is the store of the epoch it resumed from. When the good root
  no longer retains that epoch (a commit after a boot into the oldest epoch reached its
  commit point unacknowledged, and is retried), the plan uses the empty base: every cell
  is written and nothing is shared. A base not older than the new epoch is refused
  (`BaseTooNew`), on a blank device too.

## Invariants

| # | Statement | Where |
|---|---|---|
| J1 | Every entry of every root a crash or a read can find reads, in every arena a crash or a read can find, as the store committed under its epoch | `inv` (`reads_back`), `reads_back_anywhere` |
| J2 | The new store is the resumed store with `delta_of` applied; a commit writes one block per changed cell and nothing else | `delta_apply`, `commit_reads_back`, `alloc_is_free_and_total` |
| J3 | A commit writes only blocks the good root does not refer to | `alloc_is_free_and_total`, `commit_writes_only_free`, `retry_plans_on_durable` |
| J4 | The good root holds the last K epochs that reached their commit point (became the durable root); every acknowledged epoch at least as new as a retained one is retained | `inv` (`sound`), `retention_window` |
| J5 | With `(K + 1) * S` blocks, allocation always succeeds; with slots of `root_slot_bytes(K, S)` bytes, the new root always fits a slot, so `commit_epoch` never returns `SlotError::TooLarge` | `alloc_is_free_and_total`, `lemma_plan_fits`, `lemma_checkpoint_fits_slot` |
| J6 | The new root, the block writes and the checkpoint are functions of the good root, the resumed epoch, its store (what the live image reads) and the new store | `root_canonical`, `lemma_base_is_live` |
| J7 | A commit after a boot into a retained epoch E has an epoch above every epoch that ever reached its commit point, and parent E | `past_boot_extends`, `epochs_never_regress` |

## Lemmas (proof order of the design)

| # | Lemma | Module |
|---|---|---|
| 1 | `delta_apply`, `lemma_delta_from_empty` | `delta` |
| 2 | `alloc_is_free_and_total` | `alloc` |
| 3 | `block_write_frames_root`, `lemma_write_frames_root` | `root` |
| 4 | `retained_epochs_stable` (with `lemma_step_inv`, `lemma_trace_inv`) | `proofs` |
| 5 | `commit_reads_back`, `reads_back_anywhere`, `retry_plans_on_durable` | `proofs` |
| 6 | `retention_window` (on `tardis-slot`'s `ack_implies_durable`) | `proofs` |
| 7 | `past_boot_extends`, `epochs_never_regress` (on `epochs_monotone`) | `proofs` |
| 8 | `root_canonical`, `lemma_root_decodes`; at the byte level `lemma_dec_enc`, `lemma_enc_dec` | `plan`, `root`, `entry` |
| 9 | `bytes_refine_epochs`; for the commit, the postcondition of `commit_epoch_traced`; where a chain of commits starts, `lemma_blank_hyp`, `lemma_boot_hyp` | `refinement`, `commit`, `start` |

Lemma 9 states: from a device that refines a reachable machine state, after any crash the
bytes decode to a root that is the good root of a reachable machine state satisfying the
invariant, and every retained epoch reads back from the arena as the store committed
under it. The executable side of it is the verified postconditions of `read_root` (the
decoded root is `rec_root` of the device) and `read_epoch` (the store read is `read` of
the arena at the entry).

The commit's half holds under `commit_hyp`, which every commit re-establishes. `start`
discharges it where a chain starts: `lemma_blank_hyp` on a quiescent device with no valid
checkpoint (the initial machine, empty parent), `lemma_boot_hyp` on the device a boot finds
after a crash anywhere in a commit (the crashed machine state, with the parent
`recover_epoch` resumed). `witness_blank_device` shows a concrete all-zero device meets the
first, so the hypothesis is not vacuous.

`witness` builds a concrete image and trace from a blank device (a commit, a failed
commit, its retry) that meets the preconditions of the lemmas, and shows with
`witness_flush_is_needed` that planning without the flush of step 2 would let a crash
destroy a retained epoch.

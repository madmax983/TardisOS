# tardis-epoch

Verified epoch model for TardisOS Milestone 1: the last K committed states kept across a
pulled plug, with commits that write only the cells that changed. The design is in
[`docs/milestone-1.md`](../../docs/milestone-1.md), the decisions in
[ADR 0002](../../docs/adr/0002-milestone-1-decisions.md).

This build step (step 2 of the design's build order) is the abstract layer only:
specifications and proofs, lemmas 1 to 8 of the proof order. The executable commit and
recovery over `tardis-slot` and `BlockDevice`, the byte-level entry codec, the root
decoder fuzz target and the refinement proof (lemma 9) come next. The only executable
code is the two newtypes `BlockNo` and `Retention`.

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

## Invariants

| # | Statement | Where |
|---|---|---|
| J1 | Every entry of every root a crash or a read can find reads, in every arena a crash or a read can find, as the store committed under its epoch | `inv` (`reads_back`), `reads_back_anywhere` |
| J2 | The new store is the resumed store with `delta_of` applied; a commit writes one block per changed cell and nothing else | `delta_apply`, `commit_reads_back`, `alloc_is_free_and_total` |
| J3 | A commit writes only blocks the good root does not refer to | `alloc_is_free_and_total`, `commit_writes_only_free`, `retry_plans_on_durable` |
| J4 | The good root holds the last K epochs that reached their commit point (became the durable root); every acknowledged epoch at least as new as a retained one is retained | `inv` (`sound`), `retention_window` |
| J5 | With `(K + 1) * S` blocks, allocation always succeeds | `alloc_is_free_and_total`, `lemma_plan_fits` |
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
| 8 | `root_canonical`, `lemma_root_decodes` | `plan`, `root` |

`witness` builds a concrete image and trace from a blank device (a commit, a failed
commit, its retry) that meets the preconditions of the lemmas, and shows with
`witness_flush_is_needed` that planning without the flush of step 2 would let a crash
destroy a retained epoch.

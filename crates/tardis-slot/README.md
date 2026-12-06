# tardis-slot

Verified two-slot checkpoint storage for TardisOS. The design is in
[`docs/milestone-0.md`](../../docs/milestone-0.md).

## Verify

```sh
scripts/verify.sh          # what CI runs: cargo verus verify -p tardis-slot
scripts/verify.sh --fast   # cargo verus focus -p tardis-slot, skips re-verifying vstd
```

Run from the repository root. The script needs `verus` and `cargo-verus` 0.2026.12.06 on
`PATH`; that release matches the pinned `vstd` (`=0.0.0-2026-12-06-0432`) and brings its
own Rust toolchain (1.100.1). The script fails if any proof obligation fails, if the
source contains `assume` or `admit`, or if a trusted item (`axiom fn`, `external_body`)
appears outside `src/axioms.rs`.

## Build and test

```sh
cargo build -p tardis-slot                                # host
cargo build -p tardis-slot --target x86_64-unknown-none   # kernel, no_std + alloc
cargo test -p tardis-slot
cargo clippy --all-targets -- -D warnings
cargo fmt --all --check && cargo verus fmt --check
```

An ordinary build erases all ghost code. Verus is not needed to build or test.

## What is proved

| Invariant | Lemma | Where |
|---|---|---|
| I1 Always one good slot | `commit_step_safe`, `commit_trace_safe` | `src/proofs.rs` |
| I2 Recovery is pure and maximal | `recover_is_max` | `src/proofs.rs` |
| I3 No torn state | `commit_step_safe`, `commit_trace_safe` | `src/proofs.rs` |
| I4 Bounded loss | `epochs_monotone`, `ack_implies_durable` | `src/proofs.rs` |
| I5 Determinism (storage layer) | `encode_canonical` | `src/codec.rs` |

Lemma 7 (`bytes_refine_slots`), which connects the device contract to the abstract
model, comes with the executable code.

## What is trusted

Everything trusted is in `src/axioms.rs`:

1. A crash only damages sectors that were being written (`axiom fn`).
2. A write is durable once a flush after it returns (the `flush` postcondition).
3. The checksum never accepts damaged bytes, stated for header sectors after a crash
   (`axiom fn`). The hash is never assumed injective.
4. The `blake3` crate computes a function of its input (`external_body` wrapper).

`src/witness.rs` proves that the lemmas have satisfiable preconditions and that the two
`axiom fn`s have a non-empty model.

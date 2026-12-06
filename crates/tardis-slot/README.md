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

## Tests, fuzzing and benchmark

The host tests were written before the executable code (build-order step 2 of the
design). Until `encode_checkpoint`, `decode_slot`, `recover_exec` and `commit_exec`
exist, `tests/`, `benches/` and `fuzz/` do not compile; that is the expected RED state.

```sh
cargo test -p tardis-slot                              # all host tests
cargo test -p tardis-slot --test slot crash::          # one module
PROPTEST_CASES=20000 cargo test -p tardis-slot --test slot crash::   # a longer property run
cargo bench -p tardis-slot --bench encode              # iai-callgrind; needs valgrind
cd crates/tardis-slot && cargo +nightly fuzz run decode_slot           # arbitrary bytes
cd crates/tardis-slot && cargo +nightly fuzz run decode_slot_rehashed  # hashes made valid
```

`tests/slot/` is one test binary:

| Module | Contents |
|---|---|
| `sim` | `SimDevice`: buffers unflushed writes; a crash keeps, drops, tears at a byte offset or replaces each with garbage; injects read, write and flush errors; cuts power after n requests |
| `oracle` | Plain-Rust encoder, decoder and `recover`, sharing no code with the crate |
| `strategies`, `driver` | proptest generators, and the runner for commit/crash schedules |
| `sim_self_test` | Tests of the device and the oracle themselves |
| `codec` | Layout, determinism (I5), round trip, every `DecodeError` |
| `commit` | Happy path, boundaries, rejected requests, protocol order |
| `crash` | A crash at every step with every fate; random schedules (I1, I3, I4) |
| `damage` | Damage to one slot, to both, and commits after damage |
| `io_errors` | Every read, write and flush failing in turn |

The fuzz crate in `fuzz/` is outside the workspace and needs a nightly toolchain. The
benchmark needs `iai-callgrind-runner` at the version of the `iai-callgrind` dependency.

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

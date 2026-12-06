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
cargo fmt --all --check && verusfmt --check crates/tardis-slot/src/*.rs
```

An ordinary build erases all ghost code. Verus is not needed to build or test.

Format `src/` with `verusfmt crates/tardis-slot/src/*.rs`, then `cargo fmt --all`. Do not
run `cargo verus fmt` without paths: it also rewrites `tests/`, `benches/` and `fuzz/`,
which `cargo fmt` owns.

## Tests, fuzzing and benchmark

The host tests were written before the executable code (build-order step 2 of the
design) and are unchanged since.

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

### Benchmark baseline

`benches/encode.baseline.txt` is the committed baseline: the output of one run of
`cargo bench -p tardis-slot --bench encode`, with the toolchain it was measured on.
The instruction counts (`Ir`) are deterministic for a given compiler and dependency
set, because the BLAKE3 build is the portable one with CPU dispatch switched off.
iai-callgrind keeps its own comparison data under `$CARGO_TARGET_DIR/iai`, which is
not committed; after an intended change, replace the baseline file with the new output.

## What is proved

| Invariant | Lemma | Where |
|---|---|---|
| I1 Always one good slot | `commit_step_safe`, `commit_trace_safe` | `src/proofs.rs` |
| I2 Recovery is pure and maximal | `recover_is_max` | `src/proofs.rs` |
| I3 No torn state | `commit_step_safe`, `commit_trace_safe` | `src/proofs.rs` |
| I4 Bounded loss | `epochs_monotone`, `ack_implies_durable` | `src/proofs.rs` |
| I5 Determinism (storage layer) | `encode_canonical` | `src/codec.rs` |

The executable code is tied to those lemmas as follows.

| Statement | Where |
|---|---|
| `encode_checkpoint` returns `codec::encode` of the image | `src/image.rs` |
| `decode_slot` returns `Ok` exactly when `codec::decode_checkpoint` accepts, with that checkpoint | `src/image.rs` |
| `recover_exec` returns `recover(decode(current contents))` and the slot `latest` chooses | `src/slot.rs` |
| Lemma 7, `bytes_refine_slots`: in every device state of a commit, the bytes any crash leaves behind decode to a disk one `commit_step` from the disk before the commit | `src/refine.rs` |
| `commit_exec` (`commit_traced`): every device state it goes through is such a state, and `Ok` means nothing is pending and recovery returns `next` | `src/slot.rs` |
| `acknowledged_commits_stay_durable`: over any sequence of commits with crashes anywhere, an acknowledged epoch is never lost. This is lemma 5 applied to the contract of `commit_exec` | `src/refine.rs` |

The protocol has one step the design document does not list. If the target slot is
invalid but its header sector still passes the header checks, the header is overwritten
with zeros and flushed before the payload is written. Without it, a leftover header of
any epoch could validate against a payload that a crash leaves behind. The module
documentation of `src/refine.rs` has the details.

## What is trusted

Everything trusted is in `src/axioms.rs`, whose module documentation is the complete
list:

1. A crash only damages sectors that were being written (`axiom fn`).
2. A write is durable once a flush after it returns (the `flush` postcondition).
3. The checksum never accepts damaged bytes, stated for header sectors after a crash
   (`axiom fn`). The hash is never assumed injective.
4. The `blake3` crate computes a function of its input (`hash_exec`, the only
   `external_body`).
5. Implementations of `BlockDevice` meet the trait's contract, and `commit_exec` is
   called on a device with no unflushed writes.
6. `vstd`, Verus, Z3 and the Rust compiler.

`src/witness.rs` proves that the lemmas have satisfiable preconditions and that the two
`axiom fn`s have a non-empty model.

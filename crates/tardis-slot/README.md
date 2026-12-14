# tardis-slot

Verified two-slot checkpoint storage for TardisOS. The design is in
[`docs/milestone-0.md`](../../docs/milestone-0.md).

## Verify

```sh
scripts/verify.sh          # what CI runs: cargo verus verify -p tardis-slot -p tardis-epoch
scripts/verify.sh --fast   # cargo verus focus, skips re-verifying vstd
```

Run from the repository root. The script needs `verus` and `cargo-verus` 0.2026.12.06 on
`PATH`; that release matches the pinned `vstd` (`=0.0.0-2026-12-06-0432`) and brings its
own Rust toolchain (1.100.1). The script fails if any proof obligation fails, if the
source contains `assume`, `admit` or `unsafe`, if a trusted item (`axiom fn`,
`external_body` and the like) appears outside `src/axioms.rs`, or if any `verifier::`
attribute appears that is not on the script's allow-list (`external_body` and `opaque`
in `src/axioms.rs`, `external_derive` in `src/error.rs`). `scripts/test-verify-guard.sh`
tests that guard.

## Build and test

```sh
cargo build -p tardis-slot                                # host
cargo build -p tardis-slot --target x86_64-unknown-none   # kernel, no_std + alloc
cargo test -p tardis-slot
cargo clippy --all-targets -- -D warnings
cargo fmt --all --check && verusfmt --check crates/tardis-slot/src/*.rs
```

An ordinary build erases all ghost code. Verus is not needed to build or test.

The fuzz crate has its own workspace, so the commands above do not see it:

```sh
cd crates/tardis-slot/fuzz
cargo fmt --check
cargo +nightly clippy --all-targets -- -D warnings
cd .. && cargo +nightly fuzz build
```

`.github/workflows/ci.yml` runs all of the above and the coverage floor
(`cargo llvm-cov -p tardis-slot --fail-under-lines 85`). The workflow has not run yet:
it was written in a container that cannot reach GitHub, so its Verus build step in
particular is untested.

Format `src/` with `verusfmt crates/tardis-slot/src/*.rs`, then `cargo fmt --all`. Do not
run `cargo verus fmt` without paths: it also rewrites `tests/`, `benches/` and `fuzz/`,
which `cargo fmt` owns.

## Tests, fuzzing and benchmark

The host tests were written before the executable code (build-order step 2 of the
design). Review of the first implementation then found defects those tests had missed;
each has a regression test in `tests/slot/regress.rs`, and the tests that named the
exact requests of a commit were updated for the two requests the fixes added (a flush
before the first write, and zeros over the old header).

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
| `sim` | `SimDevice` (two slots, then an optional arena): buffers unflushed writes; a crash keeps or drops each, tears it at a byte offset or over a window of bytes, mixes it byte by byte with the old contents, or replaces it with garbage; injects read, write and flush errors; cuts power after n requests |
| `oracle` | Plain-Rust encoder, decoder and `recover`, sharing no code with the crate |
| `strategies`, `driver` | proptest generators, and the runner for commit/crash schedules |
| `sim_self_test` | Tests of the device and the oracle themselves |
| `codec` | Layout, determinism (I5), round trip, every `DecodeError` |
| `commit` | Happy path, boundaries, rejected requests, protocol order |
| `crash` | A crash at every step with every fate; the same again starting from every device image those crashes leave, three levels deep; random schedules (I1, I3, I4) |
| `damage` | Damage to one slot, to both, and commits after damage |
| `io_errors` | Every read, write and flush failing in turn |
| `regress` | One test per defect found in review: abandoned headers reassembled by two tears, a retry without a reboot, a geometry that overflows |
| `arena` | Milestone 1's arena after the slots: never read or written by the slot code, left as it was by a crash at any step of a commit, ignored by recovery; an empty arena behaves as Milestone 0 |

The rows of the RED table in [`docs/milestone-0.md`](../../docs/milestone-0.md) that are
host tests of this crate (`cargo test -p tardis-slot`, names as in `tests/slot`):

| Row | Test |
|---|---|
| Slot codec model test | `crash::commit_crash_recover_sequences_match_the_oracle`, and for the decoder alone `codec::decode_matches_the_oracle_*` |
| Abandoned header reassembled | `regress::two_torn_header_writes_do_not_resurrect_an_abandoned_checkpoint` |
| Multi-crash enumeration | `crash::crashes_of_commits_started_from_post_crash_images_are_safe` |
| Retry without a reboot | `regress::a_retry_without_a_reboot_never_loses_the_acknowledged_checkpoint` |
| Geometry that does not fit | `regress::a_geometry_that_does_not_fit_is_refused_not_overflowed` |
| Decoder fuzz | `fuzz/fuzz_targets/decode_slot.rs` and `decode_slot_rehashed.rs`; not a `cargo test`, see `docs/evidence/fuzz-one-hour.md` |

The other rows are tests of the kernel under QEMU and of the harness; their map is in
`crates/tardis-harness/README.md`.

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

Those lemmas are about the abstract model. `commit_step_safe` and `commit_trace_safe`
are model-only; the module documentation of `src/proofs.rs` says which lemma carries
each invariant to the executable code.

The executable code is tied to those lemmas as follows.

| Statement | Where |
|---|---|
| `encode_checkpoint` returns `codec::encode` of the image | `src/image.rs` |
| `decode_slot` returns `Ok` exactly when `codec::decode_checkpoint` accepts, with that checkpoint | `src/image.rs` |
| `recover_exec` returns `recover(decode(current contents))` and the slot `latest` chooses | `src/slot.rs` |
| Lemma 7, `bytes_refine_slots`: in every device state of a commit, the bytes any crash leaves behind decode to a disk one `commit_step` from the disk before the commit | `src/refine.rs` |
| `commit_exec` (`commit_traced`): every device state it goes through after its first flush is such a state, and `Ok` means nothing is pending and recovery returns `next` | `src/slot.rs` |
| `commit_exec_recovers_old_or_new`: whatever is found on the device after `commit_exec`, after a crash or read back without one, recovers exactly the pre-commit checkpoint or exactly `next` (I1, I3 for the device) | `src/refine.rs` |
| `recovered_epochs_never_decrease`: over any sequence of commits with crashes anywhere, the recovered epoch never goes backward. Lemma 4 applied to the contract of `commit_exec` | `src/refine.rs` |
| `acknowledged_commits_stay_durable`: over any such sequence an acknowledged epoch is never lost. Lemma 5 applied to the contract of `commit_exec` | `src/refine.rs` |

The protocol has three requests the design document does not list.

- A flush before the first write. `commit_exec` plans from what the device reads back,
  and after a call that failed with a device error that may include writes a crash
  could still take away. The flush makes them durable or stops the commit, so the
  precondition "nothing unflushed" is established by the code and not asked of the
  caller.
- Zeros over the target's header sector, in the same flush as the payload. A new header
  is written only over durable zeros. Written over the remnant of an earlier torn
  header, a second tear could reassemble that earlier header, and the checkpoint of an
  abandoned commit would be recovered.
- If the target slot is invalid but its header sector still passes the header checks,
  that header is zeroed and flushed before the payload is touched. Such a header can
  carry any epoch and could validate against a payload that a crash leaves behind.

So a commit is three flushes and one write more than the design's sketch. The module
documentation of `src/refine.rs` and of `src/axioms.rs` has the details.

Epochs: `commit_exec` accepts any epoch later than the recovered one, not only the next
one. `u64::MAX` is therefore terminal.

Types: `Epoch`, `Lba`, `SlotId` and `CellId` are newtypes. Sector and byte counts
(`Geometry::slot_sectors`, `HeaderFields::payload_len`, the fields of
`SlotError::TooLarge`) are plain `u64`s.

## What is trusted

Everything trusted is in `src/axioms.rs`, whose module documentation is the complete
list:

1. A crash only damages sectors that were being written (`axiom fn`).
2. A write is durable once a flush after it returns (the `flush` postcondition).
3. The checksum never accepts damaged bytes, stated for header sectors written under
   the discipline above (zeros or headers only, a header only over durable zeros):
   after a crash (`axiom fn`), and for what reads return after a write that failed (a
   clause of `after_failed_write`). The hash is never assumed injective. Outside that
   discipline the statement is false for ordinary torn writes, which is the defect
   `tests/slot/regress.rs` reproduces.
4. The `blake3` crate computes a function of its input (`hash_exec`, the only
   `external_body`).
5. Implementations of `BlockDevice` meet the trait's contract.
6. `vstd`, Verus, Z3 and the Rust compiler.

`src/witness.rs` proves that the lemmas have satisfiable preconditions and that the two
`axiom fn`s have a non-empty model.

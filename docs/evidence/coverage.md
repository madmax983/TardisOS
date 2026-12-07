# Coverage of the host crates, and the encode benchmark

Definition of done: "Host crates meet the coverage floor, and CI is green end to end"
and "The iai-callgrind baseline for checkpoint encode is committed". The floor is 85% of
lines (design, "House rules").

## Coverage

Measured 2026-12-07 in the development container with `cargo-llvm-cov 0.9.4` and Rust
1.97.0, at the commit that adds the row "Spurious failed commit" to the RED table. The
commands are the ones CI runs.

```sh
cargo llvm-cov -p tardis-slot --fail-under-lines 85
cargo llvm-cov -p tardis-harness --lib --bins --test model --fail-under-lines 85
```

| Crate | Lines | Missed | Line coverage |
|---|---|---|---|
| `tardis-slot` | 479 | 5 | 98.96% |
| `tardis-harness` | 3,917 | 32 | 99.18% |

`tardis-slot`, by file:

| File | Lines | Missed | Line coverage |
|---|---|---|---|
| `axioms.rs` | 3 | 0 | 100.00% |
| `image.rs` | 186 | 1 | 99.46% |
| `slot.rs` | 279 | 4 | 98.57% |
| `types.rs` | 11 | 0 | 100.00% |

`tardis-harness`, by file:

| File | Lines | Missed | Line coverage |
|---|---|---|---|
| `bin/tardis-model-machine.rs` | 13 | 1 | 92.31% |
| `campaign.rs` | 103 | 4 | 96.12% |
| `check.rs` | 639 | 0 | 100.00% |
| `image.rs` | 506 | 6 | 98.81% |
| `kill.rs` | 279 | 3 | 98.92% |
| `model.rs` | 559 | 8 | 98.57% |
| `qemu.rs` | 543 | 3 | 99.45% |
| `qmp.rs` | 171 | 2 | 98.83% |
| `screen.rs` | 328 | 1 | 99.70% |
| `serial.rs` | 214 | 0 | 100.00% |
| `session.rs` | 381 | 2 | 99.48% |
| `writelog.rs` | 170 | 1 | 99.41% |
| `../tardis-kernel/src/font.rs` (compiled into `screen.rs` by path) | 11 | 1 | 90.91% |

What the numbers mean:

- For `tardis-slot` only executable code counts. The specifications and proofs are ghost
  code, erased before the compiler sees them; Verus checks those.
- For `tardis-harness` the QEMU tests are left out on purpose: the figure is what the
  unit tests and the scenarios against the model machine reach, without QEMU.
- `tardis-kernel` is not a host crate and has no floor. Its pure code has 20 host unit
  tests (`cargo test -p tardis-kernel --lib`); the rest is tested under QEMU.

On GitHub the same two commands passed in run
<https://github.com/madmax983/TardisOS/actions/runs/47740724469> (commit `3a35d7c`):
98.96% of the lines of `tardis-slot` and 99.08% of `tardis-harness` (3,166 lines then). All three jobs of that run were green: "fmt,
clippy, tests, no_std build, coverage", "Verus", and "fuzz crate (clippy, build)". The
job "kill schedules" runs only when the workflow is started by hand and was skipped.

Commits after `3a35d7c` were not on GitHub when this was written: CI has not run them.
They change the QEMU command line, add tests that need QEMU's `blklogwrites` driver and
a screendump, and add a `cargo doc` step to the workflow itself. Every command of the
host job and `scripts/verify.sh` pass in the development container at the head; that is
not a CI run, and the box "CI is green end to end" of the definition of done stays open
until the branch is pushed and the run on its head is green.

## The encode benchmark

- Benchmark: `crates/tardis-slot/benches/encode.rs`, six cases of `encode_checkpoint`.
- Committed baseline: `crates/tardis-slot/benches/encode.baseline.txt`, the output of
  one run, with the toolchain it was measured on.

```sh
cargo install iai-callgrind-runner --version 0.16.2   # once; and valgrind from the system
cargo bench -p tardis-slot --bench encode
```

Run again on 2026-12-07 (valgrind 3.22.0): the instruction counts of all six cases are
the ones in the baseline file.

| Case | Instructions |
|---|---|
| `empty_store:small_cells(0)` | 5,969 |
| `context_only:task_image(0)` | 15,165 |
| `one_page:task_image(1)` | 82,694 |
| `four_pages:task_image(4)` | 299,873 |
| `sixty_four_pages:task_image(64)` | 4,624,107 |
| `thousand_small_cells:small_cells(1000)` | 728,479 |

CI does not run the benchmark; a change of these numbers is seen only by running it.

# TardisOS

An operating system whose state survives the plug. Milestone 0, "The Counter That
Survives the Plug", proves the persistence core end to end: a kernel boots under QEMU,
runs a task that counts, and resumes that task from a committed checkpoint after power is
cut at any instant.

Milestone 1 keeps the last K epochs: a commit writes only the cells that changed, into
blocks of an arena after the two slots, and a boot can resume any retained epoch.

- Design: [`docs/milestone-0.md`](docs/milestone-0.md), [`docs/milestone-1.md`](docs/milestone-1.md)
- Decisions and checked tool facts: [`docs/adr/0001-milestone-0-decisions.md`](docs/adr/0001-milestone-0-decisions.md), [`docs/adr/0002-milestone-1-decisions.md`](docs/adr/0002-milestone-1-decisions.md)

## The demo

```sh
scripts/build-kernel.sh            # kernel + ISO at ${CARGO_TARGET_DIR:-target}/tardis/tardis.iso
scripts/make-disk.sh /tmp/slots.img
```

Boot it, watch the counter climb, kill QEMU at any moment (Ctrl-C or `kill -9`), and
boot the same image again:

```sh
qemu-system-x86_64 -accel tcg -smp 1 -cpu qemu64 \
  -icount shift=0,sleep=off,align=off -rtc base=2026-01-01T00:00:00,clock=vm \
  -nodefaults -display none -no-reboot -machine pc -m 128M -vga std \
  -serial stdio -device isa-debug-exit,iobase=0xf4,iosize=0x04 -boot strict=on \
  -drive file=${CARGO_TARGET_DIR:-target}/tardis/tardis.iso,format=raw,if=none,id=cd0,media=cdrom,readonly=on \
  -device ide-cd,drive=cd0,bus=ide.1,unit=0,bootindex=0 \
  -drive file=/tmp/slots.img,format=raw,if=none,id=disk0,cache=writethrough \
  -device virtio-blk-pci,drive=disk0
```

```text
NO VALID CHECKPOINT                     RESUME 3 28
# DISK BLANK: ...                       # RESUMED epoch 3 (parent 2) of 3 retained, ...
TICK 1                                  RETAIN 1 0 9
...                                     RETAIN 2 1 19
COMMIT 3 28         -- kill -->         RETAIN 3 2 28
...                                     TICK 29
                                        COMMIT 4 38
```

Replace `-display none` with `-display gtk` (or take a screendump through QMP) to see the
counter and the epoch on the framebuffer. The serial line is the test oracle.

`scripts/record-demo.sh` does all of this by itself and records it; the result is in
[`docs/demo/`](docs/demo/README.md):

![The counter on the framebuffer, a kill, and the counter going on](docs/demo/demo.gif)

The Milestone 1 demo, `scripts/record-history-demo.sh`, adds a boot into the past: after a
kill and a resume of the newest epoch, a boot asks for the oldest retained epoch
(`opt/tardis/resume_epoch`), comes back at its counter and commits on above every epoch
on the device; the next boot lists that commit with the old epoch as its parent. The
result is in [`docs/demo/milestone-1/`](docs/demo/milestone-1/README.md):

![Four boots of one disk: counting, a kill, a resume, a boot into epoch 15, and its child](docs/demo/milestone-1/demo.gif)

| QEMU flag | Why |
|---|---|
| `-accel tcg -smp 1 -icount shift=0,sleep=off,align=off` | The virtual clock is the instruction count, so the checkpoint trigger counts instructions |
| `-cpu qemu64`, `-rtc ...,clock=vm`, `-nodefaults` | Nothing in the machine depends on the host or on wall-clock time |
| `-boot strict=on` + `ide-cd,...,bootindex=0` | The firmware sets up only the CD-ROM it boots from. The checkpoint disk is no BIOS disk, so neither SeaBIOS nor Limine can touch it before the kernel does |
| `-drive ...,format=raw,cache=writethrough` + `virtio-blk-pci` | The checkpoint device: a guest flush is an `fdatasync` of the image |
| `-vga std` | Limine hands the kernel a framebuffer |
| `-device isa-debug-exit,...` | A clean stop for tests (`HALT <epoch>`, exit status 33) |
| `-fw_cfg name=opt/tardis/halt_after_epoch,string=E` | Optional test knob: stop after the first acknowledged commit of epoch E or later |
| `-fw_cfg name=opt/tardis/resume_epoch,string=E` | Optional: boot into retained epoch E. The next commit is the epoch after the newest, with E as its parent; an epoch that is not retained gives `NO SUCH EPOCH E` and `HALT <newest>` |

## Crates

| Crate | Role | Checked by |
|---|---|---|
| [`crates/tardis-slot`](crates/tardis-slot/README.md) | Two-slot checkpoint storage: codec, `recover_exec`, `commit_exec`, the `BlockDevice` trait. `no_std` | Verus proofs, host tests against a tearing device, fuzzing |
| [`crates/tardis-epoch`](crates/tardis-epoch/README.md) | Milestone 1: retained roots and delta commits over `tardis-slot`. The verified model, and the executable commit and recovery verified against it; the kernel commits and recovers through it. `no_std` | Verus proofs, host tests against a tearing device, fuzzing, an instruction-count benchmark |
| [`crates/tardis-kernel`](crates/tardis-kernel/README.md) | The kernel: boot, serial, virtio-blk, the counter task with its table of past values, the instruction-count trigger, commit and recovery through `tardis-epoch`, the framebuffer | Booted under QEMU by the harness; host unit tests for its pure code |
| [`crates/tardis-harness`](crates/tardis-harness/README.md) | QEMU launcher, kill scheduler, serial parser, image corrupter, property checkers | Its own unit tests and a model machine |

```mermaid
flowchart LR
    subgraph host [Host]
        H[tardis-harness<br/>launch, kill, corrupt, check]
        IMG[(checkpoint image<br/>slot A, slot B, arena of blocks)]
    end
    subgraph qemu [QEMU, instruction counting]
        subgraph kernel [tardis-kernel]
            T[counter task<br/>own pages and stack]
            TR[trigger<br/>N machine steps]
            M[machine<br/>stop, commit, resume]
            E[tardis-epoch<br/>verified delta commit and recovery<br/>of the last K epochs]
            S[tardis-slot<br/>verified slot commit and recovery]
            V[virtio-blk driver]
        end
    end
    TR -- interrupt --> M
    M -- pages + registers --> E
    E -- changed cells --> V
    E -- root --> S
    S -- BlockDevice --> V
    V -- write, flush --> IMG
    M -- resume --> T
    kernel -- serial: TICK, COMMIT, RESUME, RETAIN --> H
    H -- SIGKILL, damage --> IMG
    H -- fw_cfg: halt_after_epoch, resume_epoch --> kernel
```

### Data flow of one checkpoint, and of a recovery

```mermaid
flowchart TD
    A[Task runs exactly N instructions] --> B[Trigger interrupt, on its own stack]
    B --> C[Registers from the interrupt frame]
    C --> D[Print TICK for each line the task published]
    D --> E[Cells: context page + 36 task pages, ascending cell ids]
    E --> F[tardis_epoch::commit_epoch against the RAM copy of the parent:<br/>read the root, flush, changed cells into blocks free in that root, flush,<br/>new root of the last K epochs into the older slot with commit_exec]
    F -->|Ok| G[COMMIT epoch counter]
    F -->|Err| X[# COMMIT FAILED, not acknowledged<br/>the next commit reads the root again and commits past its newest epoch]
    G --> A
    X --> A
    K((kill at any instant)) -.-> R
    R[Boot: tardis_epoch::recover_epoch,<br/>the epoch named by resume_epoch or the newest] -->|epoch whole| P[Restore pages and registers<br/>RESUME epoch counter, RETAIN lines]
    R -->|no root, or no epoch whole| Z[NO VALID CHECKPOINT + blank or damaged<br/>RETAIN lines of a damaged root, fresh task]
    R -->|named epoch not retained or damaged| N[NO SUCH EPOCH or NO VALID CHECKPOINT<br/>RETAIN lines, HALT newest]
    P --> A
    Z --> A
```

## Build, verify, test

Stable Rust is pinned by `rust-toolchain.toml` (with the `x86_64-unknown-none` target).
The kernel ISO needs `xorriso`, the `limine` host tool and the Limine v8 BIOS binaries
(`LIMINE_DIR`, see `scripts/build-kernel.sh`); the QEMU tests need `qemu-system-x86_64`.

```sh
# Formatting and lints (pedantic and nursery are errors)
cargo fmt --all --check
cargo clippy --all-targets -- -D warnings
cargo clippy -p tardis-kernel --target x86_64-unknown-none -- -D warnings
cargo clippy -p tardis-kernel --target x86_64-unknown-none --all-features -- -D warnings
cargo clippy -p tardis-kernel --lib --tests -- -D warnings

# Proofs (needs Verus 0.2026.12.06)
scripts/verify.sh

# Host tests: the slot and epoch crates, the harness, and the scenarios against a model machine
cargo test -p tardis-slot
cargo test -p tardis-epoch
cargo build -p tardis-epoch --target x86_64-unknown-none   # the epoch crate is no_std
cargo test -p tardis-harness --lib --test model
cargo test -p tardis-kernel --lib          # the kernel's pure code, on the host

# The kernel under QEMU: every QEMU row of the RED table
scripts/build-kernel.sh
cargo test -p tardis-harness --test qemu
```

A bare `cargo test` runs all of the above test binaries, so it needs the ISO. Do not pass
`--workspace` to host commands: the kernel binary only builds for `x86_64-unknown-none`.

Longer runs:

```sh
# 1,000 kill schedules, resumable, in ten parts
for part in 0 1 2 3 4 5 6 7 8 9; do
  TARDIS_KILL_SEED=$part TARDIS_KILL_SCHEDULES=100 TARDIS_KILL_LOG=$PWD/kill-schedules.log \
    cargo test -p tardis-harness --test qemu kill -- --nocapture || break
done
grep -c '^ok seed=' kill-schedules.log

# Decoder fuzzing (nightly), and the instruction-count benchmarks (valgrind)
(cd crates/tardis-slot && cargo +nightly fuzz run decode_slot)
(cd crates/tardis-epoch && cargo +nightly fuzz run decode_root)
cargo bench -p tardis-slot --bench encode
cargo bench -p tardis-epoch --bench commit

# Determinism against the committed digests (the two-host check)
cargo test -p tardis-harness --test qemu determinism
```

`TARDIS_N=<steps> scripts/build-kernel.sh` builds a kernel with another checkpoint
interval (default 10,000,000 instructions), `TARDIS_K=<epochs>` one with another
retention (default 8; a larger K needs a larger `crates/tardis-harness/arena-sectors.txt`,
which `build.rs` says).

## Where the proofs and the evidence live

| Claim | Where |
|---|---|
| At every instant of a commit one slot holds a complete checkpoint; recovery returns the old or the new one, never a blend; epochs never go back; an acknowledged commit stays durable | Verus: `crates/tardis-slot/src/proofs.rs`, `refine.rs`, `slot.rs` |
| Equal checkpoints encode to equal bytes | Verus: `crates/tardis-slot/src/codec.rs` (`encode_canonical`) |
| What is assumed, not proved | `crates/tardis-slot/src/axioms.rs` |
| Milestone 1, abstract layer: every retained epoch reads back after a crash anywhere, a retry after a failed commit included; a commit writes only blocks free in the durable root; the root keeps the last K epochs; allocation never fails in an accepted geometry; a boot into the past extends history | Verus: `crates/tardis-epoch/src/proofs.rs` and the modules it names (no trusted item of its own) |
| Milestone 1, executable layer: the commit and recovery on a real device refine that model; after any crash the bytes decode to a root of a reachable machine state and every retained epoch reads back as committed, with no assumption that a hash identifies its data | Verus: `crates/tardis-epoch/src/refinement.rs` (`bytes_refine_epochs`), `commit.rs`, `recover.rs`; host tests in `crates/tardis-epoch/tests/epoch` |
| The counter resumes at or after the last acknowledged commit, resets only when nothing was committed, survives damage to one slot, reports damage to both | QEMU tests: `crates/tardis-harness/tests/qemu`, scenarios in `tests/scenarios` |
| Milestone 1 under QEMU: the last K epochs are listed with their parents and counters, each can be resumed by name, a commit writes only the cells that changed, damage to a block or a slot is reported and loses only the epochs that refer to it, kills inside a commit lose no retained epoch, and the live image is deterministic | QEMU tests: `crates/tardis-harness/tests/qemu` (`history::*`, `determinism::golden_history`), judged by the history-aware checkers in `crates/tardis-harness/src/check.rs` |
| Nothing but a commit writes the checkpoint disk, and a commit writes only its target slot and arena blocks free in the root it falls back to | `writes::only_commits_write_the_image` in the same tests, from QEMU's log of every write request to the image |
| The screen shows the epoch and the counter of the last acknowledged commit, also after a kill and a reboot | `display::the_screen_follows_the_counter_across_a_kill` in the same tests, read back from a screendump with the kernel's font |
| Two runs give byte-identical slots; so does a run with a reboot in the middle | `determinism::*` in the same tests, and `tests/golden/slots-epoch-4.txt` |
| The trigger interrupts after exactly N instructions of the task | Measured: `crates/tardis-kernel/README.md`, "Timer determinism" and "The trigger and the commit" |

## Status

**Milestone 0** is done: all eleven boxes of the definition of done in
[`docs/milestone-0.md`](docs/milestone-0.md) are ticked, each with a pointer to its
evidence. CI run [47762166092](https://github.com/madmax983/TardisOS/actions/runs/47762166092) at commit `f5ddfe9` is green; it is also the second host of
the determinism test, with the current QEMU command line.

| Milestone 0 evidence | Where |
|---|---|
| The recorded demo: the counter on the framebuffer, a kill, the counter going on | [`docs/demo/`](docs/demo/README.md) |
| 1,000 kill schedules without a failure | `docs/evidence/kill-schedules-1000.log` |
| One hour of each decoder fuzz target without a finding | [`docs/evidence/fuzz-one-hour.md`](docs/evidence/fuzz-one-hour.md) |
| The determinism test on two hosts | [`docs/evidence/determinism-two-hosts.md`](docs/evidence/determinism-two-hosts.md) |
| Coverage of the host crates, the encode benchmark | [`docs/evidence/coverage.md`](docs/evidence/coverage.md) |

**Milestone 1** has nine of the eleven boxes of its definition of done in
[`docs/milestone-1.md`](docs/milestone-1.md) ticked. The two left need a CI run on
GitHub of the Milestone 1 head: the second host of the determinism test with history,
and "CI is green end to end". Every gate is green on the development container.

| Milestone 1 evidence | Where |
|---|---|
| The recorded demo: a kill, a resume of the newest epoch, a boot into an older epoch that commits on | [`docs/demo/milestone-1/`](docs/demo/milestone-1/README.md) |
| 1,000 kill schedules with history without a failure | `docs/evidence/milestone-1-kill-schedules-1000.log` |
| One hour of the entry and root decoder fuzz targets without a finding | [`docs/evidence/milestone-1-fuzz-one-hour.md`](docs/evidence/milestone-1-fuzz-one-hour.md) |
| The determinism test with history: three local runs, the second host still to come | [`docs/evidence/milestone-1-determinism.md`](docs/evidence/milestone-1-determinism.md) |
| Coverage of every crate, the delta-commit and encode benchmarks | [`docs/evidence/milestone-1-coverage.md`](docs/evidence/milestone-1-coverage.md) |

What it does not show is in the ADRs, sections "Trusted, and not covered by a proof or a
test", "Not verified" and "Trusted, and not covered by a proof": real hardware, a host
crash, a second QEMU version, and (Milestone 1, decision 9) damage to a block that every
epoch shares, which is reported but not survived.

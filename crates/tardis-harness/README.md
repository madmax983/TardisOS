# tardis-harness

The host-side test harness of TardisOS: it boots the kernel under QEMU, reads its serial
output, kills the machine at chosen moments and damages disk images on purpose. Its tests
are the observable half of the Milestone 0 boundary ([design](../../docs/milestone-0.md),
[decisions](../../docs/adr/0001-milestone-0-decisions.md)).

## Commands

```sh
# Without QEMU: unit tests, and every QEMU scenario against the model machine.
cargo test -p tardis-harness --lib --test model
cargo llvm-cov -p tardis-harness --lib --bins --test model --fail-under-lines 85

# With QEMU: the RED table rows, against the kernel.
scripts/build-kernel.sh
cargo test -p tardis-harness --test qemu

cargo clippy -p tardis-harness --all-targets -- -D warnings
```

`cargo test -p tardis-harness` runs both. The QEMU tests fail with
`kernel ISO not found at ...` until the ISO is built.

## The serial contract

COM1 is the test oracle. One event per line, ended by a line feed, numbers in decimal
without sign or leading zeros:

| Line | Meaning |
|---|---|
| `TICK <counter>` | The task counted |
| `COMMIT <epoch> <counter>` | Printed only after the last flush of the commit returned |
| `RESUME <epoch> <counter>` or `NO VALID CHECKPOINT` | Exactly one of them at boot, before any `TICK` |
| `HALT <epoch>` | Clean stop after acknowledging the epoch in `opt/tardis/halt_after_epoch` |
| `# <text>` | Diagnostics, ignored by the checkers |

What the tests require beyond those shapes:

- After `NO VALID CHECKPOINT`, a `# ` line contains the word `blank` when the device was
  never committed to, and the word `damaged` otherwise (any letter case), never both.
- A `RESUME` counter is at most the last `TICK` printed before. So the task must finish
  printing `TICK c`, line feed included, before `c` can be part of a checkpoint.
- A line is never interleaved with another: a `COMMIT` printed in the middle of a `TICK`
  line makes two garbage lines, which `check_boot_shape` reports.
- The first `TICK` after `NO VALID CHECKPOINT` carries 0 or 1. `TICK` and `COMMIT`
  counters never go back within a boot; `COMMIT` epochs count up by one from the epoch of
  the boot report.
- After `HALT` the kernel leaves through `isa-debug-exit` (I/O port 0xf4), so the exit
  code of QEMU is odd.
- A reboot is invisible in the slot bytes: resumed by recovery, the task takes the same
  steps to the next commit as it does when resumed after a commit.

A line cut by a kill has no line feed. It is never parsed and is returned as the `tail`
of the transcript.

## Layout

| Path | Contents |
|---|---|
| `src/serial.rs` | `SerialEvent`, `parse_line`, `LineSplitter` |
| `src/qemu.rs` | `QemuConfig` (the fixed command line), `Machine` |
| `src/qmp.rs` | `QmpClient`: screendumps |
| `src/kill.rs` | `KillPlan`, `KillTracker`, seeded `KillSchedule` |
| `src/image.rs` | `DiskImage`, `DiskReport`, `Region`, `Damage`, `FileDevice` |
| `src/session.rs` | `BootSession`, `BootRequest`, `BootTranscript` |
| `src/check.rs` | The properties as pure functions; `CHECK_UPPER_BOUND` |
| `src/campaign.rs` | `ScheduleLog`: the resumable log of a long kill run |
| `src/model.rs`, `src/bin/` | The model machine, a stand-in for QEMU and kernel |
| `slot-sectors.txt` | Sectors per slot: read by the harness and `scripts/make-disk.sh` |
| `tests/scenarios/` | The RED table rows, written against a `Rig` |
| `tests/model/` | The scenarios and the session against the model machine |
| `tests/qemu/` | The scenarios against the kernel under QEMU |
| `tests/golden/` | Digests of the slots at epoch 4, for determinism across hosts |

## The RED table rows

| Row | Test in `tests/qemu` |
|---|---|
| Clean reboot | `clean_reboot` |
| Kill before first commit | `kill::before_first_commit` |
| Kill anywhere | `kill::anywhere` |
| Epochs never regress | `kill::epochs_never_regress` |
| Torn target slot | `fault::torn_target_slot` |
| Damaged latest slot | `fault::damaged_latest_slot` |
| Both slots damaged | `fault::both_slots_damaged` |
| Determinism | `determinism::two_runs_are_identical`, `a_reboot_changes_no_bytes`, `a_recommit_reproduces_the_bytes`, `golden` |

`display::a_screendump_shows_the_framebuffer` is not a row: it checks that the harness can
take a picture through QMP.

`kill::anywhere` and `kill::epochs_never_regress` judge the same schedules, which are run
once. The module documentation of `tests/qemu/main.rs` lists the environment variables
and the command for the 1,000-schedule run.

## The golden digests

`tests/golden/slots-epoch-4.txt` holds the BLAKE3 digests of the two slots after a run
from a blank image to `HALT 4`, for the default checkpoint interval. `determinism::golden`
fails when the file is absent or differs. Write it on one host and let another check it:

```sh
TARDIS_BLESS_GOLDEN=1 cargo test -p tardis-harness --test qemu determinism::golden
```

Write it again after an intended change to the kernel, to the default N or to
`slot-sectors.txt`. With `TARDIS_N` set in the environment of the test, the comparison is
skipped with a note.

## The upper bound

`check_resume_bounds` also requires a `RESUME` counter to be at most the last `TICK` seen.
That assumes no serial output is lost when QEMU is killed. If it proves flaky, the design
allows dropping it: set `CHECK_UPPER_BOUND` in `src/check.rs` to `false`.

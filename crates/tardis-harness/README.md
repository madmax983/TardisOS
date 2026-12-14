# tardis-harness

The host-side test harness of TardisOS: it boots the kernel under QEMU, reads its serial
output, kills the machine at chosen moments and damages disk images on purpose. Its tests
are the observable half of the Milestone 0 boundary ([design](../../docs/milestone-0.md),
[decisions](../../docs/adr/0001-milestone-0-decisions.md)). Milestone 1
([design](../../docs/milestone-1.md)) adds the arena and the retained epochs; the
harness reads their serial lines and their images, judges them with history-aware
checkers, and runs a scenario for every QEMU row of that milestone's RED table.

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
| `RESUME <epoch> <counter>`, `NO VALID CHECKPOINT` or `NO SUCH EPOCH <epoch>` | Exactly one of them at boot, before any `TICK`. `NO SUCH EPOCH` answers an `opt/tardis/resume_epoch` the root does not retain |
| `RETAIN <epoch> <parent> <counter>` | After the boot report, one per retained epoch, oldest first |
| `HALT <epoch>` | Clean stop after the first acknowledged commit whose epoch is the one in `opt/tardis/halt_after_epoch` or later; `<epoch>` is the epoch acknowledged. After a boot that refuses the epoch it was asked for, `HALT <newest retained>` with no commit |
| `# <text>` | Diagnostics; the checkers read the three kinds below and ignore the rest |

What the tests require beyond those shapes:

- After `NO VALID CHECKPOINT` and before the first `TICK`, a `# ` line contains the word
  `blank` when every sector of the device is zero, and the word `damaged` otherwise (any
  letter case), never both and never neither. Zero header sectors over data are damage:
  that is what wiped headers leave, and also a first commit cut before its commit point.
- A commit that is not acknowledged is reported with a line that starts with
  `# COMMIT FAILED`. Such a commit never gets a `COMMIT`, before or after that line.
- A line that starts with `# PANIC` is a violation in any boot.
- The machine leaves by itself only after `HALT`. Any other exit is a violation, also
  when the boot printed no report.
- A `RESUME` counter is at most the last `TICK` printed before. So the task must finish
  printing `TICK c`, line feed included, before `c` can be part of a checkpoint.
- A line is never interleaved with another: a `COMMIT` printed in the middle of a `TICK`
  line makes two garbage lines, which `check_boot_shape` reports.
- The first `TICK` after `NO VALID CHECKPOINT` carries 0 or 1. `TICK` and `COMMIT`
  counters never go back within a boot; `COMMIT` epochs count up by one, starting after
  the epoch of the boot report or the newest `RETAIN` epoch, whichever is larger (a
  boot into an older epoch commits after the newest). Only the first `COMMIT` after a `# COMMIT FAILED` line may skip
  epochs: the failed commit may have left its checkpoint on the device. It may skip at
  most one epoch for each such line since the last `COMMIT` or the boot report.
- A boot whose device was given no `DiskFault` prints no `# COMMIT FAILED` line
  (`check_no_failed_commits`; not part of `check_all`, which also judges boots with a
  fault). The kill schedules and every scenario boot without a fault require it.
- After `HALT` the kernel leaves through `isa-debug-exit` (I/O port 0xf4), so the exit
  code of QEMU is odd.
- A `RETAIN` line before the boot report is a violation. After a `RESUME` or a
  `NO SUCH EPOCH`, a boot that goes on (a `TICK`, a `COMMIT` or a `HALT` follows)
  printed its whole list first. A boot killed while it listed has printed the oldest
  epochs only, and only what it printed is judged.
- History (`check_retained`, with K from `CheckOptions::retention`): the lines are
  ascending, at most K, and each names an epoch that was acknowledged, with the parent
  and counter of its `COMMIT`, or one a commit that may have reached its commit point
  unacknowledged explains (after a `# COMMIT FAILED` line, or in a boot cut before it
  halted: the epoch after the newest, the parent the boot resumed or last committed, a
  counter between its own and the last `TICK`). Such an epoch, once listed, is listed
  the same way ever after. The newest line is never behind the last `COMMIT`; the last
  K acknowledged epochs up to it are listed, and every acknowledged one while fewer
  than K are.
- A boot that names no epoch resumes the newest it lists. A boot that names one
  (`BootTranscript::resume_epoch`) resumes exactly that one or answers
  `NO SUCH EPOCH` for it, and only when it does not list it; a refused boot counts and
  commits nothing. A resumed epoch that was acknowledged comes back with the counter
  of its `COMMIT`, and is listed with the counter it resumed.
- The newest epoch on the device (the last `RETAIN`) never regresses, and no `COMMIT`
  epoch repeats one an earlier boot reached.
- A reboot is invisible in the slot bytes: resumed by recovery, the task takes the same
  steps to the next commit as it does when resumed after a commit.

A line cut by a kill has no line feed. It is never parsed and is returned as the `tail`
of the transcript.

## Layout

| Path | Contents |
|---|---|
| `src/serial.rs` | `SerialEvent`, `parse_line`, `LineSplitter` |
| `src/qemu.rs` | `QemuConfig` (the fixed command line), `DiskFault` (`blkdebug`), `Machine` |
| `src/writelog.rs` | `read_write_log`, `LoggedRequest`: every write and flush request that reached the image (`blklogwrites`); `WriteLogWriter` for the model machine |
| `src/qmp.rs` | `QmpClient`: screendumps |
| `src/screen.rs` | `Picture`, `ScreenStatus`: the kernel's text read back from a screendump with the kernel's font; `check_status` |
| `src/kill.rs` | `KillPlan` (timed, on a serial event, on a change of the image), `KillTracker`, seeded `KillSchedule` |
| `src/image.rs` | `DiskImage`, `DiskReport`, `Region`, `Damage`, `FileDevice`; the geometry (`DEFAULT_GEOMETRY` from `slot-sectors.txt` and `arena-sectors.txt`, `geometry_for_len`, `arena_range`); the root on an image (`root_entries`, `root_blocks`, `read_back`, `live_digest`) and `corrupt_block` |
| `src/session.rs` | `BootSession`, `BootRequest`, `BootTranscript`, `KillLanding` |
| `src/check.rs` | The properties as pure functions; `CHECK_UPPER_BOUND` |
| `src/campaign.rs` | `ScheduleLog`: the resumable log of a long kill run |
| `src/model.rs`, `src/bin/` | The model machine, a stand-in for QEMU and kernel |
| `slot-sectors.txt` | Sectors per slot: read by the harness and `scripts/make-disk.sh` |
| `tests/scenarios/` | The RED table rows, written against a `Rig` |
| `tests/model/` | The scenarios and the session against the model machine |
| `tests/qemu/` | The scenarios against the kernel under QEMU |
| `examples/record_demo.rs` | The Milestone 0 recorder behind `scripts/record-demo.sh` and `docs/demo/` |
| `examples/record_history_demo.rs` | The Milestone 1 recorder behind `scripts/record-history-demo.sh` and `docs/demo/milestone-1/`: a kill, a resume of the newest epoch, a boot into the oldest retained epoch, and a boot that lists the new epoch as its child |
| `examples/recorder/mod.rs` | What the two recorders share: one boot with screendumps from the first `TICK` and a kill at a host-clock instant |
| `tests/golden/` | Digests of the slots at epoch 4, and of the live image after a run with a boot into the past, for determinism across hosts |

## The RED table rows

| Row | Test in `tests/qemu`, unless another place is named |
|---|---|
| Clean reboot | `clean_reboot` |
| Kill before first commit | `kill::before_first_commit` |
| Kill anywhere | `kill::anywhere` |
| Epochs never regress | `kill::epochs_never_regress` |
| Torn target slot | `fault::torn_target_slot` |
| Damaged latest slot | `fault::damaged_latest_slot` |
| Both slots damaged | `fault::both_slots_damaged` |
| Failed commit | `fault::a_failed_commit_is_not_acknowledged` |
| One failed flush | `fault::commits_resume_after_one_failed_flush` |
| Halt epoch skipped | `fault::the_halt_knob_survives_a_skipped_epoch` |
| Writes outside a commit | `writes::only_commits_write_the_image` |
| Headers wiped, first commit cut | `fault::both_slots_damaged` (the `both-headers-zero` case), `kill::inside_first_commit` |
| A boot that dies | `kill::anywhere` judges it; shown by `tests/model`, `a_machine_that_dies_at_boot_fails_the_kill_schedules` |
| Unexplained fresh start | `kill::anywhere`, and every scenario that calls the checkers |
| Kills meet commits | `kill::anywhere` (from 50 schedules on), `kill::inside_first_commit` |
| Determinism | `determinism::two_runs_are_identical` |
| Determinism across a reboot | `determinism::a_reboot_changes_no_bytes` |
| Determinism of a re-commit | `determinism::a_recommit_reproduces_the_bytes` |
| Golden digests | `determinism::golden` |
| Spurious failed commit | `kill::anywhere` and every scenario without a device fault judge it; shown by `tests/model`, `a_machine_that_fails_spuriously_and_jumps_fails_the_kill_schedules`, and by `check::tests::a_commit_may_skip_epochs_only_after_a_failed_commit` and `a_failed_commit_is_a_violation_where_no_fault_was_injected` in `src/check.rs` |

### Milestone 1

| Row | Test in `tests/qemu`, unless another place is named |
|---|---|
| Milestone 0 rows | The rows above, judged by the restated checkers |
| Retained epochs listed | `history::retained_epochs_are_listed` |
| Fewer than K commits | `history::fewer_than_k_commits` |
| Boot into the past | `history::boot_into_the_past` |
| Epoch not retained | `history::an_epoch_not_retained_is_refused` |
| Delta is small | `history::a_commit_writes_only_the_cells_that_changed` (the write log) |
| Read back every epoch | `history::every_retained_epoch_reads_back` |
| Kill anywhere, with history | `kill::anywhere`, `kill::epochs_never_regress`: about one boot in four names a retained epoch, or one just past the window (`KillSchedule::past`) |
| Kill inside a delta write | `history::kills_inside_a_commit_keep_the_history`; `kill::anywhere` counts `InBlockWrites` landings and fails from 50 schedules on without one |
| Retry without a reboot, with an arena | `fault::commits_resume_after_one_failed_flush` reads every retained epoch back after the retry |
| Failed commit, then the past | `history::a_failed_commit_then_the_past` |
| Halt knob after a boot into the past | `history::the_halt_knob_after_a_boot_into_the_past` |
| Naming the newest epoch | `history::naming_the_newest_changes_no_bytes` |
| Abandoned commit | `history::an_abandoned_commit_changes_no_live_bytes` |
| Damaged block, No epoch is whole, RETAIN lines over a damaged root | `history::a_damaged_block_is_reported` |
| Damaged slot, with history | `history::a_damaged_slot_keeps_the_history` |
| Determinism, with history | `determinism::golden_history` |

The other Milestone 1 rows are host tests of `tardis-epoch`, mapped in
`docs/milestone-1.md`.

The rows that are host tests of the slot crate (Slot codec model test, Abandoned header
reassembled, Multi-crash enumeration, Retry without a reboot, Geometry that does not
fit, Decoder fuzz) are mapped in `crates/tardis-slot/README.md`.

`display::a_screendump_shows_the_framebuffer` is not a row: it checks that the harness can
take a picture through QMP. `display::the_screen_follows_the_counter_across_a_kill` is
not a row either; it is the test behind the recorded demo of the Milestone 0 definition of done. It
reads the epoch and the counter off screendumps (`src/screen.rs`) and requires each to be
a state the serial line reported in the same boot, and the picture after a kill and a
reboot to show a counter at or after the last acknowledged commit. Both run only under
QEMU: the model machine has no display. The judgement, `check_status`, is pure and has
unit tests with wrong screens.

Every scenario also runs in `tests/model` against the model machine, and each defect a
scenario was written for is shown there by a model machine that has it
(`TARDIS_MODEL_FAULT`): `retry-same-epoch`, `ack-failed-commit`, `die-on-resume`,
`unexplained-fresh-start`, `forget-checkpoint`, `early-ack`, `halt-at-exact-epoch`,
`boot-writes-sector-0`, `spurious-commit-failure`, and for history
`retain-wrong-counter`, `retain-wrong-parent`, `retain-only-newest`, `keep-one-more`,
`ignore-resume-knob`, `fall-back-to-newest`, `resume-newest-store`,
`rewrite-every-cell`, `write-in-place`, `silent-damage` and `no-retain-after-damage`.

The model machine commits and recovers through `tardis-epoch` as the kernel does: a
store of nine one-block cells (a state page with the counter, and table pages that
the ticks fill), K = 8, `RETAIN` lines, the `resume_epoch` knob and the kernel's
`# DAMAGED BLOCK` lines. It is a test double for the harness, not a specification of
the kernel.

`kill::anywhere` and `kill::epochs_never_regress` judge the same schedules, which are run
once. The module documentation of `tests/qemu/main.rs` lists the environment variables
and the command for the 1,000-schedule run.

## Where the kills land

A kill timed from a serial line seldom meets a write: the kernel prints while the task
is stopped and writes the image only during a commit, a few milliseconds every interval.
So three kills in ten of a random schedule are `KillPlan::AfterDiskChange`: they wait
for the boot report or a `COMMIT`, then for the image to be seen to change (the session
compares it with its last look every 250 µs), and fire then or a short random delay
later.

After every kill of a schedule the image is classified (`KillLanding`): between commits,
in the block writes of a commit (arena blocks changed that the root on the image does
not refer to, and no slot was torn), inside a commit before its commit point (a slot
the boot wrote is not valid), or after the commit point and unacknowledged (the image
holds a later epoch than the boot printed, listed or acknowledged). Each log line has
`kills-in-commit=<n>/<kills>`, the run prints the totals, and a run of 50 schedules or
more fails if no kill landed inside a commit, or none in the block writes of one.

A boot of a schedule that names an epoch (`@past<d>` in its description) asks for the
retained epoch `d` places before the newest on the image when the boot starts, or for
one just outside the window when `d` is past it.

```sh
grep -o 'kills-in-commit=[0-9]*' kill-schedules.log | cut -d= -f2 | paste -sd+ | bc
```

## Disk faults

`DiskFault` makes QEMU's `blkdebug` driver fail requests of the checkpoint device for
one boot: `FlushFails` fails every flush that reaches the image, `FlushFailsOnce(n)`
only the n-th of the boot, counted with `blkdebug` states. A commit asks for five
flushes; QEMU answers the ones with nothing to flush itself (the one after the root is
read and the first of `commit_exec`), so on a healthy device three reach the image:
`FlushFailsOnce(1)` fails the flush after the first commit's arena blocks,
`FlushFailsOnce(2)` the one after its root's payload, and `FlushFailsOnce(3)` its final
flush, when the header is already on the device. The model machine reads the same
configuration file and fails the same flushes, because it commits through
`tardis_epoch::commit_epoch` as the kernel does.

## The write log

`BootRequest::with_write_log(file)` puts QEMU's `blklogwrites` driver over the image for
one boot. It records every write and flush request of the block layer, whichever
device model or guest code issued it, in the `dm-log-writes` format, which
`read_write_log` reads. This is the oracle for writes that change no byte: a kill and a
comparison of the image cannot show a sector that was written back unchanged.

`writes::only_commits_write_the_image` uses it twice. A boot killed at its boot report,
whose image is byte-identical afterwards, must have logged no write. And a boot through
one commit must have logged writes, all of them inside the target slot or inside arena
blocks that the root on the image before the boot does not refer to
(`DiskImage::root_blocks`). Limine's BIOS
stage writes sector 0 of every BIOS disk; the command line keeps the checkpoint disk
out of the BIOS disk list (`-boot strict=on`, a boot index on the CD-ROM only), and
this test fails if that is undone. The model machine writes the same log, and its fault
`boot-writes-sector-0` shows that the scenario notices such a write.

## The golden digests

`tests/golden/slots-epoch-4.txt` holds the BLAKE3 digests of the two slots after a run
from a blank image to `HALT 4`, for the default checkpoint interval. `determinism::golden`
fails when the file is absent or differs. Write it on one host and let another check it:

```sh
TARDIS_BLESS_GOLDEN=1 cargo test -p tardis-harness --test qemu determinism::golden
```

Write it again after an intended change to the kernel, to the default N or K, or to
`slot-sectors.txt` or `arena-sectors.txt`. The digests cover the slots only; the roots
in them hold the hashes of the arena blocks they refer to. With `TARDIS_N` set in the environment of the test, the comparison is
skipped with a note.

`tests/golden/live-with-history.txt` holds the BLAKE3 digest of the live image (both
slots, then every arena block a valid root refers to) after a run to epoch 4, a boot
into epoch 2 and a run to epoch 6. `determinism::golden_history` compares it, and
writes it under the same variable; the comparison is skipped with `TARDIS_N` or
`TARDIS_K` set.

## The upper bound

`check_resume_bounds` also requires a `RESUME` counter to be at most the last `TICK` seen.
That assumes no serial output is lost when QEMU is killed. If it proves flaky, the design
allows dropping it: set `CHECK_UPPER_BOUND` in `src/check.rs` to `false`.

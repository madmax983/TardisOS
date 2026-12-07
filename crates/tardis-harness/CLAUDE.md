# tardis-harness: notes for agents

Read `README.md` in this directory first. It has the commands, the serial contract and
the map from RED table rows to tests.

## Rules specific to this crate

- The QEMU command line is fixed by `docs/adr/0001-milestone-0-decisions.md`.
  `qemu::tests::the_command_line_is_the_fixed_one` pins it; change both together.
- A scenario is written once, in `tests/scenarios/mod.rs`, against a `Rig`. It must pass
  against the model machine in `tests/model` before it is trusted against QEMU. Do not
  write a QEMU-only scenario.
- No test may depend on wall-clock speed. Kills are anchored on serial events; a kill
  that must land before something proves it from the image (`ensure_no_checkpoint`) and
  retries. The only timeout ends a hung boot.
- A line without a line feed is not an event. Never parse `BootTranscript::tail`.
- The checkers in `src/check.rs` are pure and judge only transcripts. Fault-injection
  tests assert their expectations directly, because damage breaks the assumptions of
  the checkers.
- A checker must not skip a boot because it has no boot report. A boot the harness
  killed before the report is fine; a boot that left by itself is a violation
  (`ExitWithoutHalt`). When you add a property, ask what a machine that dies early
  does to it.
- A new scenario for a defect comes with a model machine that has the defect
  (`ModelFault`) and a test in `tests/model` that shows the scenario fails for it.
- A long kill run must say where its kills landed (`KillLanding`). Do not remove the
  `AfterDiskChange` share from `random_plan`: without it nine kills in ten miss the
  commits.
- The model machine is a test double for the harness, not a specification of the
  kernel. Do not cite a model test as evidence about the kernel.
- `anyhow` for errors; `thiserror` only for `Violation`. No `unwrap()` outside tests.
- Seeds must stay reproducible: `SeededRng` is written out in `src/kill.rs`, pinned by
  reference vectors, and must not be replaced by a crate whose stream may change.
- Coverage counts only the non-QEMU tests:
  `cargo llvm-cov -p tardis-harness --lib --bins --test model --fail-under-lines 85`.

## Things that bite

- `proptest`'s `TestRunner::run` takes a `Fn`. State changed by a case lives in a `Cell`
  or `RefCell`, and async code runs through `scenarios::block_on`, so such tests are
  plain `#[test]`s, not `#[tokio::test]`s.
- `-nodefaults` removes the default CD-ROM drive; the ISO is attached with
  `-drive if=ide,index=2,media=cdrom`. It also removes the serial port and the VGA card,
  which the command line adds back.
- QEMU option lists split at commas; a comma in a path is doubled (`escape_commas`).
- Changing `random_plan` changes which schedule a seed names. A log written before the
  change then records other schedules under the same seeds; start a new log.
- `blkdebug` counts flushes with its state, which starts at 1. The firmware and Limine
  issue no guest flush, so the n-th flush of a boot is the kernel's n-th.
- A `SIGKILL` of QEMU cannot lose a completed write (the host page cache survives), so
  these tests cannot detect a missing flush and rarely produce a torn sector. Those
  faults belong to the simulated device in `crates/tardis-slot/tests/slot`.
- `cargo test` at the workspace root runs `tests/qemu` too and needs the ISO.
- `RUST_BACKTRACE` makes the failure of a QEMU test long; the message is the first line
  after `panicked at`.

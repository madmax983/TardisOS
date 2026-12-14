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
- `check_all` holds whatever fault the device was given. `check_no_failed_commits`
  holds only without a `DiskFault`; a scenario applies it to every boot that has none
  (`ensure_no_violations`, `ensure_no_failed_commits`), and the kill schedules apply it
  to all their boots. Without it a kernel that invents failures passes.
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
  `-drive if=none,id=cd0,media=cdrom` and `-device ide-cd,...,bootindex=0`. It also
  removes the serial port and the VGA card, which the command line adds back.
- `-boot strict=on` and the boot index on the CD-ROM alone keep the checkpoint disk out
  of the firmware's hands: SeaBIOS skips a virtio-blk device that is not in the boot
  order, so Limine never sees it and cannot write its sector 0. Removing either brings
  that write back; `writes::only_commits_write_the_image` fails then.
- A write that puts back the bytes it found is invisible in the image. The write log
  (`BootRequest::with_write_log`, QEMU's `blklogwrites`) shows it. It cannot be combined
  with a `DiskFault`.
- A screendump can catch the kernel between the two rows of a screen update or in the
  middle of a glyph. `Picture::status` or `check_status` refuses such a picture; take
  another one, as `display::the_screen_follows_the_counter_across_a_kill` and the demo
  recorder do. The screen changes only at the boot report and after a `COMMIT`. The
  boot's first screen is drawn after the `RETAIN` lines, so a picture taken at the
  boot report can catch a screen not drawn yet; take it at the first `TICK`.
- The two demo recorders (`examples/record_demo.rs`, `examples/record_history_demo.rs`)
  share `examples/recorder/mod.rs` as a module. Do not rename it to
  `examples/recorder.rs` or give the directory a `main.rs`: Cargo would build it as an
  example of its own. `cargo clippy --all-targets` lints all three.
- `src/screen.rs` compiles the kernel's `font.rs` by path and repeats the layout
  constants of the kernel's `framebuffer.rs`. Change the layout in both.
- QEMU option lists split at commas; a comma in a path is doubled (`escape_commas`).
- Changing `random_plan` changes which schedule a seed names. A log written before the
  change then records other schedules under the same seeds; start a new log.
- `blkdebug` counts the flushes that reach the image with its state, which starts at 1.
  QEMU answers a flush itself when nothing was written since the last one, so the
  flushes a commit asks for before its block writes and before its root's payload are
  not counted on a healthy device: flush 1 of a boot is the one after the first
  commit's arena blocks, flush 2 the one after its root's payload, flush 3 its final
  flush. (In Milestone 0 there were no blocks: 1 was after the payload, 2 the final
  flush.) The model machine counts the same way: it commits through `commit_epoch`.
- The model machine commits and recovers through `tardis-epoch` with K =
  `DEFAULT_RETENTION` and nine cells. Its delta is two or three blocks, the kernel's
  three of 37; scenarios compare cells by hash and never by count.
- A boot killed while it printed its `RETAIN` lines has listed only the oldest epochs.
  The checkers judge the newest epoch, the window and "the resumed epoch is listed"
  only for a boot that printed a `TICK`, `COMMIT` or `HALT` after its report
  (`BootTranscript::listed_all`).
- The kernel commits about every ten `TICK`s and the model every twenty: a scenario
  that counts epochs must not assume the two age out the same epochs. Take epoch
  numbers from the image (`root_entries`) or the transcript.
- `TARDIS_K` tells the scenarios the retention the ISO was built with (default 8).
- `KillSchedule::past` is drawn after the plans, so adding it did not change which
  plans a seed names; a log written before it records schedules without boots into the
  past.
- `KillLanding::InBlockWrites` compares with the image before the boot: changed arena
  blocks the root after the boot does not refer to. When a boot committed so often that
  one of its own epochs aged out, its blocks cannot be told apart and the kill reads as
  `BetweenCommits`.
- The image geometry is two slots of `slot-sectors.txt` and an arena of
  `arena-sectors.txt`; `DiskImage::open` takes the slot size from the file and the
  arena from the file length. `DiskImage::digests` covers the slots only.
- A `SIGKILL` of QEMU cannot lose a completed write (the host page cache survives), so
  these tests cannot detect a missing flush and rarely produce a torn sector. Those
  faults belong to the simulated device in `crates/tardis-slot/tests/slot`.
- `cargo test` at the workspace root runs `tests/qemu` too and needs the ISO.
- `RUST_BACKTRACE` makes the failure of a QEMU test long; the message is the first line
  after `panicked at`.

# Milestone 1: the entry and root decoder fuzz targets, one hour each, no findings

Definition of done: "The root decoder fuzz target has run for an hour with no findings."
The RED row "Root decoder fuzz": arbitrary bytes never decode to a root that refers
outside the arena, repeats an epoch, or breaks ordering.

Both targets of `crates/tardis-epoch/fuzz` ran for an hour at the same time. The logs
are committed in full, unedited: [`milestone-1-fuzz-decode_entry.log`](milestone-1-fuzz-decode_entry.log)
and [`milestone-1-fuzz-decode_root.log`](milestone-1-fuzz-decode_root.log), the standard
output and error of `cargo fuzz run`. The Milestone 0 targets of `tardis-slot` are in
[`fuzz-one-hour.md`](fuzz-one-hour.md).

| | `decode_entry` | `decode_root` |
|---|---|---|
| What it feeds | arbitrary bytes to `decode_entry` | a small program that builds a checkpoint of 0 to 7 cells for a layout with K from 1 to 4 and 1 to 4 cells, from well-formed entries with one byte corrupted or from raw bytes, and gives it to `RootImage::decode` |
| libFuzzer seed | 629951846 | 630115767 |
| Corpus at the start | 12 files | 101 files |
| Runs | 533,571,903 | 116,347,737 |
| Time | 3,701 s | 3,701 s |
| Crashes, leaks, timeouts, out-of-memory | none | none |
| Coverage counters, start and end | 192, 193 | 388, 388 |

- Started 2026-12-14 08:22:48 UTC, both targets at the same time, ended 09:24:30 UTC,
  in the development container (4 CPUs, Linux 6.18.44), while the 1,000-schedule kill
  run and other gates ran on the same machine.
- Source fuzzed: `crates/tardis-epoch/src`, `crates/tardis-epoch/fuzz` and
  `crates/tardis-slot/src` as of commit `cd4b5a7`. The last commit to change any of them
  is `51f41c6`; no commit of this close-out changes them.
- Toolchain: `cargo-fuzz 0.13.2`, nightly Rust (`cargo 1.102.0-nightly 2026-11-27`); the
  fuzz crate is its own workspace.
- After the run `crates/tardis-epoch/fuzz/artifacts/decode_entry/` and
  `.../decode_root/` were empty: libFuzzer wrote no `crash-*`, `leak-*`, `oom-*`,
  `timeout-*` or `slow-unit-*` file. Each log ends with `Done ... runs in 3701
  second(s)`; a finding would end it with a stack trace and `SUMMARY: libFuzzer`.
- What a finding would be (`fuzz/src/lib.rs`): a panic in either decoder; an entry
  whose fields are not the bytes the encoding table puts them at, whose ids are not
  strictly ascending, or that does not encode back to exactly its input; a root with no
  entry or more than K, with epochs not strictly ascending, whose newest is not the
  checkpoint's epoch, with an entry stored under another epoch, a parent not older than
  its epoch, cell ids other than the layout's, or a block outside the arena.
- Coverage did not grow during the hour: the corpus came from the ten-minute runs of
  build step 3 and earlier shorter runs, and had reached the counters the targets can
  reach. The hour shows that 650 million more inputs around that corpus found nothing,
  not that it reached new code.
- What cannot be checked from the repository: the corpus directories are not committed
  (`.gitignore`), so a run with the same seed does not repeat these runs exactly.

## Commands

```sh
cd crates/tardis-epoch
cargo +nightly fuzz run decode_entry -- -max_total_time=3700
cargo +nightly fuzz run decode_root  -- -max_total_time=3700
```

The libFuzzer command lines, from the logs:

```text
Running `/workspace/target/x86_64-unknown-linux-gnu/release/decode_entry -artifact_prefix=/home/user/TardisOS/crates/tardis-epoch/fuzz/artifacts/decode_entry/ -max_total_time=3700 /home/user/TardisOS/crates/tardis-epoch/fuzz/corpus/decode_entry`
Running `/workspace/target/x86_64-unknown-linux-gnu/release/decode_root -artifact_prefix=/home/user/TardisOS/crates/tardis-epoch/fuzz/artifacts/decode_root/ -max_total_time=3700 /home/user/TardisOS/crates/tardis-epoch/fuzz/corpus/decode_root`
```

CI formats, lints and builds the fuzz crate (job "fuzz crates (clippy, build)"); it does
not run it.

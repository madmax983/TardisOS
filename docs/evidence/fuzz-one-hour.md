# Decoder fuzz targets: one hour each, no findings

Definition of done: "The decoder fuzz target has run for an hour with no findings."

Two runs of an hour each were made. The logs of the second are committed in full:
[`fuzz-decode_slot.log`](fuzz-decode_slot.log) and
[`fuzz-decode_slot_rehashed.log`](fuzz-decode_slot_rehashed.log), the standard error of
`cargo fuzz run`, unedited.

| Second run (logs committed) | `decode_slot` | `decode_slot_rehashed` |
|---|---|---|
| What it feeds the decoder | arbitrary bytes | arbitrary bytes with the hashes made valid |
| libFuzzer seed | 3613565795 | 3607179188 |
| Corpus at the start | 55 files | 130 files |
| Runs | 423,868,821 | 123,581,033 |
| Time | 3,701 s | 3,701 s |
| Crashes, leaks, timeouts, out-of-memory | none | none |
| Coverage counters at the end | 214 | 487 |

| First run (logs not kept, excerpts below) | `decode_slot` | `decode_slot_rehashed` |
|---|---|---|
| libFuzzer seed | 2065898407 | 2056522883 |
| Runs | 416,223,780 | 116,914,984 |
| Time | 3,701 s | 3,701 s |
| Crashes, leaks, timeouts, out-of-memory | none | none |
| Coverage counters at the end | 214 | 486 |

- Second run: started 2026-12-07 04:53 UTC, ended 05:55 UTC, both targets at the same
  time, in the development container (4 CPUs, Intel Xeon 2.10 GHz, Linux 6.18.44), while
  the test gates and kill schedules of the same day ran on the same machine.
- First run: started 2026-12-06 23:46 UTC, ended 2026-12-07 00:47 UTC, both targets at
  the same time, same machine.
- Source fuzzed: `crates/tardis-slot/src` as of commit `858abae`. No later commit
  changes that directory or `crates/tardis-slot/fuzz`
  (`git log 858abae..HEAD -- crates/tardis-slot/src crates/tardis-slot/fuzz` is empty).
- Toolchain: `cargo-fuzz 0.13.2`, nightly Rust (the fuzz crate is its own workspace).
- After each run `crates/tardis-slot/fuzz/artifacts/decode_slot/` and
  `crates/tardis-slot/fuzz/artifacts/decode_slot_rehashed/` were empty: libFuzzer wrote
  no `crash-*`, `leak-*`, `oom-*`, `timeout-*` or `slow-unit-*` file. A finding would
  also end the log with a stack trace and `SUMMARY: libFuzzer`, not with `Done`.
- What a finding would be: a panic in the decoder, or an input that decodes as valid
  with a hash that does not match (`fuzz_targets/*.rs` assert that).
- What cannot be checked from the repository: the corpus directories are not committed
  (`.gitignore`), so a run with the same seed does not repeat these runs exactly.

## Commands

The `cargo fuzz` lines are the ones that produce the libFuzzer command lines below; the
logs hold only the latter.

```sh
cd crates/tardis-slot
cargo +nightly fuzz run decode_slot          -- -max_total_time=3700
cargo +nightly fuzz run decode_slot_rehashed -- -max_total_time=3700
```

The libFuzzer command lines, from the logs:

```text
Running `/workspace/target/x86_64-unknown-linux-gnu/release/decode_slot -artifact_prefix=/home/user/TardisOS/crates/tardis-slot/fuzz/artifacts/decode_slot/ -max_total_time=3700 /home/user/TardisOS/crates/tardis-slot/fuzz/corpus/decode_slot`
Running `/workspace/target/x86_64-unknown-linux-gnu/release/decode_slot_rehashed -artifact_prefix=/home/user/TardisOS/crates/tardis-slot/fuzz/artifacts/decode_slot_rehashed/ -max_total_time=3700 /home/user/TardisOS/crates/tardis-slot/fuzz/corpus/decode_slot_rehashed`
```

The corpus directories are not committed (`.gitignore`); the first run started from
the corpus earlier, shorter runs had left there (13 and 79 files), the second from what
the first had left (55 and 130 files).

## First run, `decode_slot`: start and end of the log

```text
INFO: Running with entropic power schedule (0xFF, 100).
INFO: Seed: 2065898407
INFO: Loaded 1 modules   (2395 inline 8-bit counters): 2395 [0x562328654070, 0x5623286549cb),
INFO: Loaded 1 PC tables (2395 PCs): 2395 [0x5623286549d0,0x56232865df80),
INFO:       13 files found in /home/user/TardisOS/crates/tardis-slot/fuzz/corpus/decode_slot
INFO: -max_len is not provided; libFuzzer will not generate inputs larger than 4096 bytes
INFO: seed corpus: files: 13 min: 1b max: 512b total: 6145b rss: 33Mb
#14	INITED cov: 137 ft: 137 corp: 13/6145b exec/s: 0 rss: 35Mb
#262144	pulse  cov: 137 ft: 137 corp: 13/6145b lim: 3111 exec/s: 131072 rss: 242Mb
#524288	pulse  cov: 137 ft: 137 corp: 13/6145b lim: 4096 exec/s: 131072 rss: 424Mb
...
#268435456	pulse  cov: 214 ft: 244 corp: 55/27Kb lim: 4096 exec/s: 127522 rss: 456Mb
#270877679	REDUCE cov: 214 ft: 244 corp: 55/27Kb lim: 4096 exec/s: 126993 rss: 456Mb L: 515/515 MS: 2 ShuffleBytes-EraseBytes-
#273572305	REDUCE cov: 214 ft: 244 corp: 55/27Kb lim: 4096 exec/s: 126595 rss: 456Mb L: 512/512 MS: 1 EraseBytes-
#416223780	DONE   cov: 214 ft: 244 corp: 55/27Kb lim: 4096 exec/s: 112462 rss: 456Mb
Done 416223780 runs in 3701 second(s)
```

## First run, `decode_slot_rehashed`: start and end of the log

```text
INFO: Running with entropic power schedule (0xFF, 100).
INFO: Seed: 2056522883
INFO: Loaded 1 modules   (2674 inline 8-bit counters): 2674 [0x55af92093010, 0x55af92093a82),
INFO: Loaded 1 PC tables (2674 PCs): 2674 [0x55af92093a88,0x55af9209e1a8),
INFO:       79 files found in /home/user/TardisOS/crates/tardis-slot/fuzz/corpus/decode_slot_rehashed
INFO: -max_len is not provided; libFuzzer will not generate inputs larger than 4096 bytes
INFO: seed corpus: files: 79 min: 1b max: 3586b total: 64846b rss: 33Mb
#80	INITED cov: 470 ft: 1187 corp: 55/44Kb exec/s: 0 rss: 39Mb
#65536	pulse  cov: 470 ft: 1187 corp: 55/44Kb lim: 4096 exec/s: 21845 rss: 304Mb
#131072	pulse  cov: 470 ft: 1187 corp: 55/44Kb lim: 4096 exec/s: 26214 rss: 404Mb
...
#103398368	REDUCE cov: 486 ft: 1364 corp: 80/63Kb lim: 4096 exec/s: 32403 rss: 540Mb L: 590/3586 MS: 2 ChangeBit-EraseBytes-
#105952751	REDUCE cov: 486 ft: 1364 corp: 80/63Kb lim: 4096 exec/s: 32361 rss: 540Mb L: 556/3586 MS: 3 PersAutoDict-EraseBytes-PersAutoDict- DE: ")\005\000\000\
#111079009	REDUCE cov: 486 ft: 1364 corp: 80/63Kb lim: 4096 exec/s: 32299 rss: 540Mb L: 615/3586 MS: 3 EraseBytes-ShuffleBytes-PersAutoDict- DE: "\001\000\000\0
#116914984	DONE   cov: 486 ft: 1364 corp: 80/63Kb lim: 4096 exec/s: 31590 rss: 540Mb
Done 116914984 runs in 3701 second(s)
```

Lines are cut at 160 columns. Between the two excerpts the logs hold only `pulse`,
`NEW` and `REDUCE` lines; after `DONE` libFuzzer prints its recommended dictionary.

# Milestone 1: the determinism test with history

Definition of done: "The determinism test with history passes on two separate hosts."

Status: **two hosts.** Three runs in the development container pass and match the
committed digests, and so does CI run 49255512654 on a GitHub-hosted runner (section
"The second host").

## What the tests check

`cargo test -p tardis-harness --test qemu determinism` runs five tests
(`crates/tardis-harness/tests/qemu`, scenarios in `tests/scenarios`):

| Test | What it compares |
|---|---|
| `determinism::golden_history` | Two runs from a blank image to epoch 4, a boot into epoch 2 and a run to epoch 6: byte-identical devices, and the BLAKE3 digest of the live image (both slots, then every arena block a valid root refers to) equal to `crates/tardis-harness/tests/golden/live-with-history.txt` |
| `determinism::golden` | The slots after a run to `HALT 4` equal to `tests/golden/slots-epoch-4.txt` |
| `determinism::two_runs_are_identical` | Two runs to `HALT 4` give byte-identical images |
| `determinism::a_reboot_changes_no_bytes` | A run with a reboot in the middle gives the bytes of a run without it |
| `determinism::a_recommit_reproduces_the_bytes` | After damage, the lost epoch is committed again with the same bytes |

The committed digests, written on this host when the Milestone 1 kernel changed the
checkpoint bytes (commits `7e9b84b` and `f654a13`):

```text
live 2453eb53d186c89782d4b4a20b825bf6962a395a41c1d7af52d60da918630378
epoch 4
slot_a a4d4a03064275176183129609d90ad716f92198bed9ba48926072d43c7a62639
slot_b 58bea1b3f7033aa88729a2d03438647288316844044e1cbdfbee0990f5085bfb
```

## Three local runs

| Run | Started (UTC) | Result |
|---|---|---|
| 1 | 2026-12-14 08:32:27 | `test result: ok. 5 passed; 0 failed`, 11.93 s |
| 2 | 2026-12-14 08:32:39 | `test result: ok. 5 passed; 0 failed`, 13.31 s |
| 3 | 2026-12-14 08:32:53 | `test result: ok. 5 passed; 0 failed`, 12.95 s |

- Host: the development container, 4 CPUs (`Intel(R) Xeon(R) Processor @ 2.30GHz`),
  Linux 6.18.44, QEMU 8.2.2 (`Debian 1:8.2.2+ds-0ubuntu1.20`), SeaBIOS 1.16.3-2,
  Limine 8.7.0 (branch `v8.x-binary`), Rust 1.97.0.
- ISO: `scripts/build-kernel.sh` at commit `cd4b5a7`, default N and K, SHA-256
  `f633492273d0f0d643dc016fe640a2025fa8e6e23042c54704b532dc5d2e377b`. No later commit
  of the close-out changes the kernel or the scenarios.
- `TARDIS_N`, `TARDIS_K` and `TARDIS_BLESS_GOLDEN` were not set, so both golden files
  were compared and neither was written.
- The runs were made while the 1,000-schedule kill run and both fuzz targets ran on the
  same machine: the result does not depend on the load, because the guest's clock is
  its instruction count.

The full suite `cargo test -p tardis-harness --test qemu` (32 tests, these five
included) passed on the same host before each commit of the close-out.

## The second host

`.github/workflows/ci.yml`, job "fmt, clippy, tests, no_std build, coverage", runs
`scripts/build-kernel.sh` and `cargo test`, which includes all five tests, on a
GitHub-hosted `ubuntu-24.04` runner that checks out the same golden files. A green run
of that job at the Milestone 1 head is the second host.

### Recorded

- Run: <https://github.com/madmax983/TardisOS/actions/runs/49255512654>, job
  <https://github.com/madmax983/TardisOS/actions/runs/49255512654/job/151536022087>, at
  commit `57c6565`, on 2026-12-14.
- Runner image `ubuntu-24.04`, version 20261111.635; QEMU package
  `qemu-system-x86 1:8.2.2+ds-0ubuntu1.20`.
- The log shows `determinism::golden ... ok`, `determinism::golden_history ... ok`,
  `determinism::two_runs_are_identical ... ok`, `determinism::a_reboot_changes_no_bytes
  ... ok` and `determinism::a_recommit_reproduces_the_bytes ... ok`, and
  `test result: ok. 32 passed; 0 failed` for the QEMU suite. The golden files it compared
  against were written on the development container, so the two hosts agree byte for
  byte.

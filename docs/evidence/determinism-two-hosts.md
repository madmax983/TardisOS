# The determinism test on two hosts

Definition of done: "The determinism test passes on two separate hosts."

Status: shown for commit `3a35d7c`. Not shown for the head of the branch, whose QEMU
command line differs and which host 2 has not run; see "What this does not cover". The
box of the definition of done is open until host 2 has run the head.

The two hosts never talk to each other. `determinism::golden` boots a blank image to
`HALT 4` and compares the BLAKE3 digests of the two slots with the committed file
`crates/tardis-harness/tests/golden/slots-epoch-4.txt`. The file was written on host 1;
host 2 checked out the same file and its run gave the same digests.

```text
epoch 4
slot_a 33882a026a23587c6c5f0637de9f39ef5799ccae244d555dcb35cda7a219a22d
slot_b 34c60da83091e7e43fac8ad49078fce73de8e236ab005504e0c2a8d167dde79c
```

| | Host 1: development container | Host 2: GitHub-hosted runner |
|---|---|---|
| Machine | Virtual machine, 4 CPUs, `Intel(R) Xeon(R) Processor @ 2.10GHz` | Azure, region `eastus2`; the CPU model is not in the job log |
| Kernel, OS | `Linux vm 6.18.44-fc-v1252 #1 SMP PREEMPT_DYNAMIC x86_64` | Ubuntu 24.04.5 LTS, runner image `ubuntu-24.04` version `20261129.29.1` |
| QEMU | 8.2.2 (`Debian 1:8.2.2+ds-0ubuntu1.20`) | `qemu-system-x86 1:8.2.2+ds-0ubuntu1.20`, installed by the job |
| SeaBIOS | 1.16.3-2 | 1.16.3-2 |
| Limine | 8.7.0, branch `v8.x-binary` | branch `v8.x-binary`, cloned by the job |
| Rust | 1.97.0 (`rust-toolchain.toml`) | the same file |
| Commit tested | `3a35d7c`, and again at the commit that adds this file | `3a35d7c` |
| `determinism::golden` | ok | ok |
| `determinism::two_runs_are_identical` | ok | ok |
| `determinism::a_reboot_changes_no_bytes` | ok | ok |
| `determinism::a_recommit_reproduces_the_bytes` | ok | ok |

Both hosts run the same QEMU package version. A host with another QEMU version or
another CPU vendor was not tried.

## Host 2: the CI run

- Run: <https://github.com/madmax983/TardisOS/actions/runs/47740724469> (pull request 2,
  head `3a35d7c149c6dcbbc76546e70ef3475518db7157`, 2026-12-07, conclusion `success`).
- Job "fmt, clippy, tests, no_std build, coverage", id `146371050069`:
  <https://github.com/madmax983/TardisOS/actions/runs/47740724469/job/146371050069>.

From the log of that job (`gh api repos/madmax983/TardisOS/actions/jobs/146371050069/logs`):

```text
2026-12-07T03:12:09Z Image: ubuntu-24.04
2026-12-07T03:12:09Z Version: 20261129.29.1
2026-12-07T03:16:07Z Setting up qemu-system-x86 (1:8.2.2+ds-0ubuntu1.20) ...
2026-12-07T03:17:31Z test determinism::a_recommit_reproduces_the_bytes ... ok
2026-12-07T03:17:34Z test determinism::golden ... ok
2026-12-07T03:17:34Z test determinism::a_reboot_changes_no_bytes ... ok
2026-12-07T03:17:36Z test determinism::two_runs_are_identical ... ok
2026-12-07T03:18:10Z test result: ok. 16 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 42.57s
```

The runs before it on the same branch: `64e999e` success (run 47739818919), `afcb0aa`
success (47725259637, the first run with the QEMU tests), `b102346` failure
(47724802992 and 47724796073: `cargo test` failed, and the next commit made the workflow
build the kernel ISO).

## Host 1

```sh
scripts/build-kernel.sh
cargo test -p tardis-harness --test qemu determinism
```

The golden file was blessed on this host and has not changed since commit `b102346`.

## What this does not cover

Commits after `3a35d7c` were not on GitHub when this was written, so host 2 has not run
them. One of them changes the QEMU command line (`-boot strict=on` and a boot index on
the CD-ROM, so that Limine no longer writes sector 0 of the checkpoint disk). On host 1
the digests are the same with the old and the new command line, and `determinism::golden`
passes at the commit that adds this file and at the commit that adds the row "Spurious
failed commit" to the RED table (three runs of the four determinism tests in a row). The
kernel sources and the golden file are unchanged since `3a35d7c`. The next CI run is the
check on host 2: its job log must show `determinism::golden ... ok`.

# ADR 0001: Milestone 0 decisions

- **Status:** Accepted
- **Date:** 2026-12-06
- **Scope:** Milestone 0, "The Counter That Survives the Plug" ([design doc](../milestone-0.md))

## Context

The design doc left seven choices open, each with a recommendation, and noted that its
statements about tool behaviour were written from memory. This ADR records the chosen
option for each, and the tool facts that were checked before any code was written.

Every fact below marked **measured** was observed on the development machine with
QEMU 8.2.2, Verus 0.2026.12.06 and Rust 1.97.0. Facts marked **source** were read from
the QEMU v8.2.2 source tree and not exercised. Anything not checked is listed under
[Not verified](#not-verified).

The commandments in the design doc are not reopened here.

## Decisions at a glance

| # | Decision | Chosen |
|---|---|---|
| 1 | Architecture | x86_64 |
| 2 | Bootloader | Limine |
| 3 | Block device | virtio-blk |
| 4 | Instruction-count source | Abstract "N machine steps"; QEMU `-icount` with a one-shot timer under QEMU |
| 5 | What a checkpoint captures | The task's pages plus its saved register context |
| 6 | Full image or delta | Full image per commit |
| 7 | Hash | 256-bit, BLAKE3 |

## The commit protocol

One commit, as the device sees it. The slot that recovery would choose (`good`) is never
written; only the other slot (`target`) is.

```mermaid
sequenceDiagram
    participant T as Task
    participant K as Kernel
    participant D as Block device
    Note over T,K: N machine steps have elapsed
    K->>T: stop, save register context
    K->>D: read both slots
    K->>K: target = the slot recovery would not choose
    K->>D: flush
    D-->>K: done
    Note right of D: what was read is durable now,<br/>also after an earlier commit that failed
    opt target invalid, but its header passes the header checks
        K->>D: write zeros over the header sector of target
        K->>D: flush
        D-->>K: done
    end
    K->>D: write zeros over the header sector of target (unless it is zeros)
    K->>D: write payload sectors of target
    Note right of D: crash here, target invalid or stale, recovery returns good
    K->>D: flush
    D-->>K: done
    K->>D: write header sector of target, over zeros (commit point)
    Note right of D: crash here, target is torn or complete,<br/>recovery returns good or next, never a blend
    K->>D: flush
    D-->>K: done
    K->>K: acknowledge, print COMMIT epoch counter
    K->>T: re-arm the trigger, resume
```

The design document lists five steps: payload, flush, header, flush, acknowledge. The
implementation adds three requests, each for a defect found while proving or reviewing
the protocol.

| Added request | Why |
|---|---|
| Flush before the first write | The commit plans from what the device reads back. After a commit that failed with a device error, that can include writes a crash would still take away; a plan made on them picked the only durable checkpoint as the target and a crash then lost it. The flush makes what was read durable or stops the commit. The caller no longer has to reboot after a device error. |
| Zeros over the target's header sector, flushed with the payload | A torn header write leaves part of a header. A second header written over that remnant and torn again could put the missing bytes back: the header of the first, abandoned commit reappeared intact, and its checkpoint was recovered whenever its payload was a prefix of the new one. No hash collision is involved. A header is therefore written only over a sector that durably holds zeros, where a tear can only yield that header with bytes missing. The hash assumption of the proof is stated for exactly this discipline. |
| Zeros over the header and a flush of its own, when an invalid target still has a header that passes the header checks | Such a header (outside damage to a payload leaves one) can carry any epoch and could validate against payload bytes a crash leaves behind. It must be gone durably before the payload under it is written. |

A commit is thus three flushes, the payload sectors and two writes of the header sector.
The first flush finds nothing to do on a device whose last commit succeeded.

`commit_exec` accepts any epoch later than the recovered one. The kernel advances the
epoch by one per commit; the library does not enforce it, and `u64::MAX` is terminal.

**A commit that fails.** When `commit_exec` returns an error the kernel prints
`# COMMIT FAILED`, prints no `COMMIT`, and goes on running the task; it does not halt.
A failed commit can still have reached the device: if the header write went through
and the final flush failed, the device reads back the new epoch, unacknowledged. So
the kernel keeps the epoch it last acknowledged apart from the epoch to ask for. After
a failure it runs `recover_exec` at the next stop and asks for the epoch after the
later of the two; the first flush of that `commit_exec` makes what was read durable.
`COMMIT` epochs therefore skip one number after such a failure, and count up by one in
every other case. The first version asked for the same epoch again, which
`commit_exec` refuses with `EpochNotNewer` forever (**measured** with `blkdebug`
failing one flush; regression test `fault::commits_resume_after_one_failed_flush`).
Because an epoch can be skipped, the test knob `halt_after_epoch` is not compared for
equality: the kernel halts after the first acknowledged commit whose epoch is the
knob's or later (regression test `fault::the_halt_knob_survives_a_skipped_epoch`; the
first version never halted when the knob named the skipped epoch).

Across commits the two slots swap roles. Each state names what recovery returns.

```mermaid
stateDiagram-v2
    direction LR
    [*] --> Blank
    Blank: A invalid, B invalid<br/>recover = none (epoch 0)
    A1: A = epoch 1, B invalid<br/>recover = A
    A1B2: A = epoch 1, B = epoch 2<br/>recover = B
    A3B2: A = epoch 3, B = epoch 2<br/>recover = A
    A3B4: A = epoch 3, B = epoch 4<br/>recover = B
    Blank --> A1: commit 1 into A
    A1 --> A1B2: commit 2 into B
    A1B2 --> A3B2: commit 3 into A
    A3B2 --> A3B4: commit 4 into B
    A3B4 --> A3B4: commit 2k+1 into A, commit 2k+2 into B
    note right of A1B2
        During every commit the target slot is
        invalid or complete. The other slot is
        untouched, so a crash recovers the
        previous epoch or the new one.
    end note
```

## 1. Architecture: x86_64

**Chosen:** x86_64. **Rejected:** riscv64.

**Rationale.** Any spare PC can later become a test machine, the bootloader supplies a
framebuffer, and the architecture suits a later Cranelift JIT.

**Consequences.**

- The kernel targets `x86_64-unknown-none`, a target with prebuilt `core` on stable Rust.
  No `build-std` and no nightly are needed for the kernel.
- That target is soft-float. SSE and AVX are off in kernel code, which constrains the hash
  crate (decision 7).
- PC legacy (PIC, PIT, legacy virtio I/O ports) is available, and a small kernel may use it.

**Confirmed.** `rustup target add x86_64-unknown-none` is satisfied for Rust 1.97.0, and a
`no_std` library depending on `vstd` and `blake3` builds for it with stable cargo
(**measured**).

## 2. Bootloader: Limine

**Chosen:** Limine. **Rejected:** the `bootloader` crate, hand-rolled UEFI.

**Rationale.** Limine hands over a framebuffer and a memory map and then stays out of the
way. The kernel has no boot-time code of its own to prove or test beyond its entry point.

**Consequences.**

- The boot image is built with `xorriso` and the `limine` host tool, both of which are
  installed. The harness boots that image and attaches the checkpoint disk as a separate
  virtio-blk device, so the checkpoint device holds two slots and nothing else.
- The instructions Limine executes before the kernel starts are outside the determinism
  argument. The trigger design in decision 4 does not depend on how long boot takes.

**Confirmed.** `limine --version` reports 8.7.0. The BIOS and UEFI binaries are in
`/home/user/limine-bootloader/limine` on the development machine. The kernel boots
through Limine's BIOS stage from an ISO under the flags of decision 4 (**measured**:
every QEMU test of the harness does it).

**Limine writes to every BIOS disk, so the checkpoint disk is not one (measured).**
With the checkpoint disk visible to the firmware, the image received a write before
the kernel ran, at every boot (`strace` of QEMU: a `pwrite64` of 512 bytes at offset 0,
identical to what was there, then `fdatasync`, before any kernel output). Sector 0 is
the header sector of slot A. The bytes do not change, so neither a QEMU kill nor the
determinism tests can show it. It is still a write to a slot outside any commit,
possibly to the slot that holds the only good checkpoint, by code the proofs know
nothing about.

- **Who writes (source, Limine v8.7.0, `common/drivers/disk.s2.c`).** Limine's BIOS
  stage, not SeaBIOS. `disk_create_index` walks the int 13h drives from `0x80` up; for
  each one that answers, it reads sector 0 and writes the same buffer back with
  `AH=43h`, and takes a failing write on a drive with 2048-byte sectors to mean an
  optical drive. The write is unconditional. Limine has no configuration option for it,
  and `limine.conf` is read only after the disks were indexed.
- **How it is removed.** The disk is kept out of the firmware's disk list, so Limine
  never sees it. With `-boot strict=on` QEMU ends the firmware's boot order with
  `HALT`, and SeaBIOS then sets up only devices named in that order; the CD-ROM gets
  `bootindex=0` and is the only one. The SeaBIOS log says
  `skipping init of a non-bootable virtio-blk at 00:03.0` (**measured**, SeaBIOS
  1.16.3 as shipped with QEMU 8.2.2, read through `isa-debugcon`). The kernel's driver
  is then the first code to touch the device; it resets the device itself and finds
  the same I/O port and feature word as before.
- **What was tried and does not work.** `-boot order=d,strict=on` with the CD-ROM
  attached as before (`-drive if=ide,index=2`, no boot index): the firmware still set
  up the disk and the write was still there. The boot index on the CD-ROM is needed.
- **Checked.** `strace` of a boot from a blank image through one commit shows on the
  image 41 `pwrite64` (sectors 1 to 41), `fdatasync`, one `pwrite64` (sector 0),
  `fdatasync`, and nothing before them. The harness pins it without `strace`:
  `writes::only_commits_write_the_image` puts QEMU's `blklogwrites` driver over the
  image, which records every write request of the block layer, and requires that a
  boot killed before its first commit logged no write and that a boot through one
  commit wrote only its target slot. With the old boot flags the test fails with
  `Write { lba: Lba(0), sectors: 1 }`.
- **Checkpoint bytes.** Unchanged: the golden digests were not written again and
  `determinism::golden` passes. The firmware and Limine are outside the determinism
  argument (decisions 2 and 4), and the image of a run to epoch 1 has the same SHA-256 with
  both sets of boot flags.
- **A side effect on fault injection.** `blkdebug` counts the flushes that reach the
  image. QEMU answers a guest flush itself when nothing was written since the last
  flush. Limine's write used to make the first flush of a boot a real one (it was the
  `fdatasync` right after that write, which QEMU issues itself for a drive opened with
  `cache=writethrough` until a driver turns the write cache on), so the final flush of the first commit was the third.
  Now the first flush a commit asks for finds nothing to flush, and the final flush of
  the first commit is the second that reaches the image. `DiskFault::FlushFailsOnce`,
  the model machine and the two scenarios that use it count that way.

What this does not cover is listed under
[Trusted, and not covered by a proof or a test](#trusted-and-not-covered-by-a-proof-or-a-test).

## 3. Block device: virtio-blk

**Chosen:** virtio-blk. **Rejected:** NVMe, AHCI.

**Rationale.** It is the smallest driver of the three, and it has an explicit flush request.

**Confirmed facts.**

- `virtio-blk-pci` on both the `pc` and `q35` machines appears as the transitional device
  `1af4:1001` with a legacy I/O BAR (**measured**).
- Its legacy host feature word is `0x79006e54` for every `cache=` mode. Bit 9
  (`VIRTIO_BLK_F_FLUSH`) and bit 11 (`VIRTIO_BLK_F_CONFIG_WCE`) are set (**measured**).
  The device offers flush whatever the cache mode.
- A `VIRTIO_BLK_T_FLUSH` request on a raw image becomes `fdatasync()` on the host file
  (**source**: `block/file-posix.c`, `handle_aiocb_flush`). `cache=unsafe` is the one mode
  that turns flushes into no-ops.
- If the driver negotiates `VIRTIO_BLK_F_FLUSH` and not `VIRTIO_BLK_F_CONFIG_WCE`, QEMU
  turns the device's write cache on, even when the drive was given `cache=writethrough`
  (**source**: `hw/block/virtio-blk.c`, `virtio_blk_set_status`). Writes are then synced
  to the host disk only by the driver's own flush requests. That is the behaviour the
  commit protocol assumes, so the driver negotiates `VIRTIO_BLK_F_FLUSH` and sends a
  flush at steps 3 and 5.

**Disk flags for the harness.**

```
-boot strict=on
-drive file=<iso>,format=raw,if=none,id=cd0,media=cdrom,readonly=on
-device ide-cd,drive=cd0,bus=ide.1,unit=0,bootindex=0
-drive file=<image>,format=raw,if=none,id=disk0,cache=writethrough
-device virtio-blk-pci,drive=disk0
```

- `-boot strict=on` and the boot index on the CD-ROM alone keep the checkpoint disk
  out of the firmware's disk list (decision 2). The disk must never get a boot index.

- `format=raw` is required. A raw image has no QEMU-side metadata cache, so a completed
  guest write is a completed `pwrite()` on the host file. It also lets the harness corrupt
  and compare slots by byte offset.
- `cache=writethrough` is chosen over `cache=directsync`. Both sync on flush.
  `directsync` adds `O_DIRECT`, which some file systems used for scratch space refuse, and
  it buys nothing here.

**What a QEMU kill does and does not test (measured).** A guest wrote one sector, saw the
write complete, and QEMU was then killed with `SIGKILL`. The sector was on the host image
afterwards under `writethrough`, `directsync`, `writeback`, `none` and even `unsafe`. The
reason is that the host page cache outlives the QEMU process. So:

- The requirement "a completed guest flush is on the host image when QEMU is killed" holds.
- A `SIGKILL` cannot lose a write that completed without a flush. The QEMU tests therefore
  cannot detect a missing flush, and they rarely produce a torn sector. Those faults are
  covered by the simulated tearing device in the `tardis-slot` host tests and by the
  proofs, not by the kill tests.

## 4. Instruction-count source: abstract N, QEMU `-icount` underneath

**Chosen:** The trigger is specified as "N machine steps of the task". Under QEMU it is
implemented with QEMU's instruction counter and a one-shot timer. Real hardware is
deferred. **Rejected for now:** performance-counter interrupts, counted safe points.

**Flags.**

```
-accel tcg -smp 1 -cpu qemu64
-icount shift=0,sleep=off,align=off
-rtc base=2026-01-01T00:00:00,clock=vm
-nodefaults -display none -no-reboot
```

| Flag | Why |
|---|---|
| `shift=0` | One instruction advances the virtual clock by 2^0 = 1 ns. Guest timers count instructions directly. |
| `sleep=off` | When the CPU idles, virtual time jumps to the next timer deadline instead of waiting in host time. |
| `align=off` | No attempt to keep virtual time near host time. `align=on` is rejected together with `sleep=off`. |
| `-accel tcg -smp 1` | `-icount` needs single-threaded TCG. `thread=multi` fails with "No MTTCG when icount is enabled". KVM has no instruction counter. |
| `-cpu qemu64` | A fixed CPU model, so CPUID does not vary by host or QEMU build. |
| `-rtc ...,clock=vm` | The RTC otherwise reads the host wall clock. |
| `-nodefaults` | Removes the default network card and other devices that bring outside events. |

**Confirmed facts.**

- The option text in QEMU 8.2 is misleading about `sleep`. The code is authoritative:
  `sleep` defaults to `on`, and `sleep=off` is the mode that warps virtual time to the next
  deadline (**source**: `accel/tcg/icount-common.c`, `icount_start_warp_timer`).
- The PIT, the local APIC timer and the HPET all run on `QEMU_CLOCK_VIRTUAL`, which under
  `-icount` is `instructions << shift` plus the idle warps (**source**). `RDTSC` returns the
  same clock.
- A timer deadline ends the current translation block at the exact instruction, so a timer
  interrupt arrives after a fixed number of instructions (**source**: `docs/devel/tcg-icount.rst`).
- **Measured:** a boot-sector guest counted loop iterations between PIT interrupts and
  printed `RDTSC` at each. Across repeated runs with the flags above, every count and every
  `RDTSC` value was identical, from firmware start up to the guest's first disk write.
  Without `-icount`, and with the default `sleep=on`, the values differed from run to run.
- **Measured:** the `RDTSC` value read immediately after a virtio-blk write returned
  differed between otherwise identical runs. Host I/O completes in host time, so the number
  of instructions a guest spends waiting for a block request is **not deterministic**.
  QEMU makes it reproducible only in record/replay mode, which replays a log and is not a
  property two fresh runs share.
- The local APIC one-shot timer with divide-by-1 (divide configuration `0b1011`) fires
  `initial_count + 1` virtual nanoseconds after the count is written (**source**:
  `hw/intc/apic_common.c`, `apic_next_timer`). At `shift=0` that is `initial_count + 1`
  instructions. The kernel must write the divide configuration itself and not rely on its
  reset value. The PIT also works but has a
  resolution of about 838 ns and a maximum one-shot period of about 54.9 ms.

- **Measured in the kernel** (`--features timer-probe`, kernel README, "Timer
  determinism"): the one-shot timer interrupts `initial_count + 1` instructions after
  the store, the same in every run. With 16 instructions between the arming store and
  the task's first instruction, the kernel arms with `N - 1 + 16`. Checked to the
  instruction: with `TARDIS_N=1050019` the first commit is `COMMIT 1 1`, with
  `TARDIS_N=1050018` it is `COMMIT 1 0`.

**Consequences for the kernel.** These follow from the non-deterministic I/O time and are
requirements on the trigger, not suggestions.

- The trigger is a **one-shot** timer, armed when the task is resumed and expired when the
  task is stopped. A free-running periodic timer would keep counting through the commit,
  and the commit takes a varying number of instructions.
- The instructions between arming the timer and the first task instruction must be a fixed
  number on every path that resumes the task: first start, resume after a commit, and
  resume after recovery.
- Nothing derived from the virtual clock may enter a checkpoint: no `RDTSC` value, no timer
  count, no tick counter. Kernel and driver state is not captured (decision 5), which keeps
  virtio ring state out as well.
- With those rules the checkpoint bytes at epoch k depend only on the initial state and N.
  They do not depend on firmware, on Limine, or on host speed.
- **`TICK` lines are printed in groups, a deliberate deviation.** The contract says
  `TICK <counter>` is printed "as the task counts". A task that wrote to the serial
  port itself would spend a host-dependent number of instructions there and move the
  next checkpoint. The task publishes each line in its own memory, and the kernel
  prints the new lines at each stop, before that stop's commit. What the tests rely on
  still holds: every counter value in a checkpoint was printed as a `TICK` before the
  checkpoint was written.

## 5. What a checkpoint captures: task pages plus saved register context

**Chosen:** The task's pages and its saved register context. **Rejected:** the counter
cell alone.

**Rationale.** Capturing only the counter would make the demo re-initialise a task with a
remembered number. Capturing pages and context makes the second boot resume the same task.

**Consequences.**

- The store's cells are the task's pages plus one cell for the register context. Cell ids
  and their order are fixed at build time, so the encoding is canonical.
- The task's pages must sit at fixed virtual addresses so a restored context is valid.
- The saved context holds general-purpose registers, `RIP`, `RSP` and `RFLAGS`. The task
  uses no floating point or SIMD state, so none is saved.
- Kernel memory is never captured. The kernel is rebuilt from scratch at every boot.

## 6. Full image per commit

**Chosen:** Every commit writes the whole store. **Rejected:** writing only changed cells.

**Rationale.** The store is a few pages. A full image is the delta applied to the empty
store, so the algebra in the design doc is still exercised. Incremental deltas arrive with
epoch retention in Milestone 1.

**Consequences.**

- A slot's payload length is the same at every epoch. Slot size is fixed at image build time.
- Recovery reads one slot and needs nothing from the other.
- Commit cost is proportional to the store size, not to the amount changed. The
  iai-callgrind baseline on checkpoint encoding measures that cost.

## 7. Hash: BLAKE3, 256-bit

**Chosen:** BLAKE3 with its 32-byte output. **Rejected:** CRC32C.

**Rationale.** The proofs assume that damaged bytes never validate. With a 32-bit checksum
a random tear passes about once in four billion tries; with 256 bits the assumption is
honest for any practical purpose.

**Confirmed facts (measured, `blake3` 1.8.9).**

- `default-features = false` removes `std`. The crate then builds for
  `x86_64-unknown-none` on stable Rust 1.97.0.
- In that configuration the build script still assembles the SSE2, SSE4.1, AVX2 and
  AVX-512 back ends with the host C compiler, and the crate picks one at run time through
  CPUID. A kernel that has not enabled SSE state would fault on the first hash.
- The `pure` feature removes the assembly and the C compiler from the build. The
  Rust-intrinsics SIMD back ends are still compiled and still chosen at run time.
- The `no_sse2`, `no_sse41`, `no_avx2` and `no_avx512` features make each run-time check
  return false, leaving the portable implementation.

**Dependency line used by the workspace.**

```toml
blake3 = { version = "1.8.9", default-features = false, features = [
    "pure", "no_sse2", "no_sse41", "no_avx2", "no_avx512",
] }
```

**Consequences.**

- The host tests and the kernel run the same portable code path. The instruction counts
  that iai-callgrind reports do not depend on the host CPU.
- The slot header carries two 32-byte hashes, as the design doc's layout already assumes.
- Verus cannot see into `blake3`. The hash is called through one wrapper marked
  `#[verifier::external_body]`, whose postcondition ties it to an uninterpreted spec
  function. That wrapper is a trusted assumption and belongs in
  `crates/tardis-slot/src/axioms.rs` with the other three.

## How the verified crate is built

`tardis-slot` is one source tree consumed by two toolchains (**measured** with a probe
crate that contained a spec function, a proof, a loop and an external-body call to
`blake3`).

| Use | Command | Toolchain |
|---|---|---|
| Verify, including dependencies | `cargo verus verify -p tardis-slot` | 1.100.1, chosen by `cargo-verus` |
| Verify this crate only | `cargo verus focus -p tardis-slot` | 1.100.1 |
| Host build and tests | `cargo build`, `cargo test` | 1.97.0 from `rust-toolchain.toml` |
| Kernel build | `cargo build -p tardis-slot --target x86_64-unknown-none` | 1.97.0 |

- `vstd` is published on crates.io. Version `0.0.0-2026-12-06-0432` matches the installed
  Verus, and it is pinned exactly. With `default-features = false` it is `no_std` and needs
  no allocator.
- A plain `cargo build` erases ghost code through the `verus!` macro. No Verus binary is
  needed to build, test or ship the crate.
- The crate opts in with `[package.metadata.verus] verify = true` and imports
  `vstd::prelude::*` in its root.
- `cargo verus verify` re-verifies `vstd` on every run, which takes over two minutes.
  `cargo verus focus` skips dependencies and takes about 25 seconds for a small crate. Use
  `focus` while iterating and `verify` in CI.
- `rust-toolchain.toml` does not disturb `cargo verus`.
- Clippy sees the erased executable code inside `verus!` and reports on it as usual.
- `rustfmt` does not format the body of a non-empty `verus!` block. `verusfmt` does
  (installed with `cargo install verusfmt`). Run it on the crate's sources by path,
  `verusfmt crates/tardis-slot/src/*.rs`, then `cargo fmt --all`. Do not run
  `cargo verus fmt` without paths: it also rewrites `tests/`, `benches/` and `fuzz/` in a
  style `cargo fmt --check` rejects.

## Workspace arrangement

One workspace, one lockfile, one set of lints.

- `crates/tardis-slot` and `crates/tardis-harness` are the `default-members`. A bare
  `cargo build`, `cargo test`, `cargo clippy` or `cargo llvm-cov` builds host crates only.
- `crates/tardis-kernel` is listed in `members` and left out of `default-members`. It
  is built with `cargo build -p tardis-kernel --target x86_64-unknown-none`.
- Host commands must not pass `--workspace`, which would build the kernel for the host.

This was preferred to a separate kernel workspace because the kernel and the host tests
must use the same `tardis-slot` and `blake3` versions and features. A second lockfile
could drift.

Clippy `pedantic` and `nursery` are warnings in the workspace lints and errors in CI:

```
cargo fmt --all --check
cargo clippy --all-targets -- -D warnings
```

CI is `.github/workflows/ci.yml`. The host job runs fmt, clippy for the host crates,
clippy for the kernel (for its target with and without `--all-features`, and for its
host unit tests), the kernel ISO build with Limine cloned from its `v8.x-binary`
branch, every test (`cargo test`, which boots the ISO under QEMU and compares the
golden digests, and `cargo test -p tardis-kernel --lib`), the `no_std` build, and
coverage with the 85% floor for `tardis-slot` and for `tardis-harness`. Two more jobs
run Verus (`scripts/verify.sh`) and lint and build the fuzz crate, which is its own
workspace. A fourth job, started by hand (`workflow_dispatch`), runs kill schedules
and uploads their log. See [Not verified](#not-verified) for its status.

The kernel library also builds for the host, for its unit tests only: the pure parts
(register context, trigger arithmetic, the `# DISK` report, the knob parser) are tested
with `cargo test -p tardis-kernel --lib`. Nothing privileged runs in those tests.

## Trusted, and not covered by a proof or a test

Beyond the assumptions in `crates/tardis-slot/src/axioms.rs`:

- **That nothing but the kernel writes the checkpoint disk, outside QEMU with these
  flags** (decision 2). The crash model says a crash damages only sectors a commit was
  writing. Limine's BIOS stage writes sector 0, slot A's header, of every disk the
  firmware offers it. Under the harness's command line the firmware does not offer the
  checkpoint disk, and a test pins that no write reaches the image outside a commit.
  That rests on SeaBIOS skipping devices outside a strict boot order (seen with
  1.16.3; another firmware version or UEFI was not tried, and the test would show a
  regression). On real hardware the firmware lists every disk, the write would be back,
  and a power cut during it could damage slot A's header while slot A holds the newest
  checkpoint. Real hardware is out of scope for Milestone 0. Ways to close it there: a
  bootloader that does not write, or slot A moved off sector 0, which is a geometry
  change.
- **A kernel that asks for a later epoch after a failed commit** relies on
  `recover_exec` reading what a failed commit left, flushed or not. That is the
  contract of `BlockDevice::read_sector` after a failed request; QEMU's `blkdebug`
  behaves that way, a real device has not been tried.

## Not verified

- Durability across a host crash or host power loss. Only a QEMU process kill was tested,
  which is what the harness does.
- Determinism on a host with another QEMU version or another CPU vendor. The two hosts
  of `docs/evidence/determinism-two-hosts.md` both run QEMU 8.2.2 from the same Ubuntu
  package.
- Real hardware: the trigger, the firmware and the device are QEMU's.
- The hand-started CI job for the kill schedules (`kill-campaign`) has never been run on
  GitHub; in every CI run so far it was skipped. The 1,000 schedules of
  `docs/evidence/kill-schedules-1000.log` ran in the development container.

Checked since this record was first written, with the evidence in `docs/evidence/`:
determinism on two hosts through `determinism::golden` (`determinism-two-hosts.md`) and
the CI workflow (green on GitHub, same file), both at commit `3a35d7c` and not yet for
the commits after it, which were not on GitHub when this was written; and one hour of
each decoder fuzz target without a finding (`fuzz-one-hour.md`).

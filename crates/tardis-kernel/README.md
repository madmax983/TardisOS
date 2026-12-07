# tardis-kernel

The TardisOS kernel: a `no_std`, `no_main` x86_64 kernel booted by Limine and run under
QEMU. The design is in [`docs/milestone-0.md`](../../docs/milestone-0.md), the decisions
and the checked tool facts in
[`docs/adr/0001-milestone-0-decisions.md`](../../docs/adr/0001-milestone-0-decisions.md).

**State: build-order step 5.** The kernel boots to a serial line, brings up virtio-blk
behind `tardis_slot::BlockDevice`, runs the verified recovery and reports what it found.
It has no task yet, so it never prints `TICK`, `COMMIT`, `RESUME` or `HALT`; on a disk
with a valid checkpoint it prints a `# CHECKPOINT` line where `RESUME` will go. Steps 6
to 8 (the counter task, the trigger, commit, resumption, the counter on screen) build on
the modules below.

## Build

```sh
scripts/build-kernel.sh                       # kernel + ISO at ${CARGO_TARGET_DIR:-target}/tardis/tardis.iso
TARDIS_N=2000000 scripts/build-kernel.sh      # another checkpoint interval
scripts/build-kernel.sh --features selftest   # extra arguments go to cargo build
cargo build -p tardis-kernel --target x86_64-unknown-none --release   # the kernel only
```

Stable Rust (pinned by `rust-toolchain.toml`), target `x86_64-unknown-none`. The ISO needs
`xorriso`, the `limine` host tool and the Limine BIOS binaries; the script looks in
`$LIMINE_DIR`, then `limine --print-datadir`, then `/home/user/limine-bootloader/limine`
(a clone of the `v8.x-binary` branch of `limine-bootloader/limine`). The ISO is
byte-identical for identical inputs (`SOURCE_DATE_EPOCH` is fixed).

Lint, for each feature set:

```sh
cargo fmt --all --check
cargo clippy -p tardis-kernel --target x86_64-unknown-none -- -D warnings
cargo clippy -p tardis-kernel --target x86_64-unknown-none --all-features -- -D warnings
```

The crate is a workspace member but not a default member: host commands (`cargo test`,
`cargo clippy --all-targets`) never see it, and it has no host tests. It is tested by
booting it.

### Build-time settings

| Setting | Where | Default | Meaning |
|---|---|---|---|
| `TARDIS_N` | environment, read by `build.rs` | `10000000` | Checkpoint interval N in machine steps, `2..=4294967296`. Exposed as `config::CHECKPOINT_INTERVAL`. |
| slot size | `crates/tardis-harness/slot-sectors.txt` | `256` | Sectors per slot of a blank image. Exposed as `config::SLOT_SECTORS`. |

N is fixed at build time because equal N and equal starting state must give byte-identical
checkpoints. The default of ten million was chosen from a measurement: the development
machine runs about 450 to 560 million instructions per second under
`-icount shift=0` (2,000,000,000 instructions took 3.5 to 4.5 s with other jobs running),
so one interval is about 20 ms of host time, a few tens of commits per second.

The slot size has one source of truth, the harness's `slot-sectors.txt`, which
`scripts/make-disk.sh` and the harness also read. The kernel works with the geometry of
the device it finds (half its capacity; the design sizes slots when the image is built)
and prints a `# DISK geometry differs` line if that is not the compiled-in value.

## Run

```sh
scripts/make-disk.sh /tmp/slots.img
qemu-system-x86_64 -accel tcg -smp 1 -cpu qemu64 \
  -icount shift=0,sleep=off,align=off -rtc base=2026-01-01T00:00:00,clock=vm \
  -nodefaults -display none -no-reboot -machine pc -m 128M -vga std \
  -serial stdio -device isa-debug-exit,iobase=0xf4,iosize=0x04 -boot d \
  -drive file=target/tardis/tardis.iso,format=raw,if=ide,index=2,media=cdrom,readonly=on \
  -drive file=/tmp/slots.img,format=raw,if=none,id=disk0,cache=writethrough \
  -device virtio-blk-pci,drive=disk0
```

Optional: `-fw_cfg name=opt/tardis/halt_after_epoch,string=3` (the clean-stop knob) and
`-qmp unix:/tmp/qmp.sock,server=on,wait=off` for screendumps. Boot to the last line takes
about one second. The default build then idles; stop it with a kill.

A blank disk:

```text
# TardisOS kernel 0.1.0 N=10000000 slot_sectors=256
# FRAMEBUFFER 1280x800 32 bpp
# LAPIC mapped at 0xffffffffc0000000, timer one-shot, divide by 1
# FWCFG opt/tardis/halt_after_epoch not set
# DISK virtio-blk at 00:03.0 io=0xc000 features=0x79006e54 capacity=512 slot_sectors=256
NO VALID CHECKPOINT
# DISK BLANK: all 512 sectors are zero; nothing was ever committed
# IDLE
```

## Serial contract

COM1, 115200 8N1, one `\n`-terminated line each, decimal integers. Fixed by the lead and
shared with `tardis-harness`:

| Line | When |
|---|---|
| `RESUME <epoch> <counter>` or `NO VALID CHECKPOINT` | Exactly one, at boot |
| `TICK <counter>` | As the task counts |
| `COMMIT <epoch> <counter>` | Only after the final flush of a commit returned |
| `HALT <epoch>` | Right after `COMMIT` for the epoch named by `opt/tardis/halt_after_epoch`; then the kernel leaves QEMU without starting another commit |
| `# ...` | Diagnostics; anything else the kernel prints starts with `# ` |

`NO VALID CHECKPOINT` is always followed by one `# DISK` line that says what the device
looked like. The kernel reads every sector to decide; it does not guess.

| Line | Meaning |
|---|---|
| `# DISK BLANK` | Every sector is zero: never committed. |
| `# DISK UNCOMMITTED` | Both header sectors are zero, other sectors hold data: a first commit was cut before its commit point, or both headers were wiped. The device cannot tell which. |
| `# DISK DAMAGED: slot A: ...; slot B: ...` | A header sector holds something and neither slot decodes; the reason per slot follows. |

QEMU exit status (isa-debug-exit turns a write of `v` into status `(v << 1) | 1`):

| Status | Meaning |
|---|---|
| 33 | Clean stop (`debug_exit::ExitCode::SUCCESS`) |
| 35 | `# PANIC`, `# EXCEPTION` or `# UNEXPECTED INTERRUPT` (`ExitCode::FAILURE`) |

The kernel panics only where going on would risk a silent fresh start: an unusable
bootloader hand-over, no local APIC, no usable block device, or a recovery that failed
with a device error. `src/main.rs` lists the sites.

## Boot flow

```mermaid
flowchart TD
    L[Limine: 64-bit, higher half, interrupts off] --> S[serial::init, banner]
    S --> G[GDT + TSS, IDT, mask the 8259s]
    G --> M[mem::init from Limine, heap::init]
    M --> F[framebuffer: title, N]
    F --> A[Lapic::init: map registers, timer masked, divide by 1]
    A --> W[fw_cfg: halt_after_epoch]
    W --> V[VirtioBlk::init: PCI scan, legacy transport, FLUSH negotiated]
    V -->|missing or unusable| P[# PANIC, exit status 35]
    V --> R[storage::recover_and_report: tardis_slot::recover_exec]
    R -->|device error| P
    R -->|no valid slot| N[NO VALID CHECKPOINT + # DISK line]
    R -->|valid slot| C[# CHECKPOINT line; RESUME from step 7 on]
    N --> T{features}
    C --> T
    T -->|timer-probe| TP[# TIMER-PROBE lines]
    T -->|selftest| ST[commit, recover, compare; exit 33 or 35]
    T -->|default| I[# IDLE, hlt]
    TP --> I
```

## Layout

The library (`src/lib.rs`) holds the drivers with a documented public API; the binary
(`src/main.rs`, `src/boot.rs`) holds the entry point `kmain` and the Limine requests.

| Path | Contents |
|---|---|
| `src/main.rs` | `kmain`: the boot flow above; the list of panics |
| `src/boot.rs` | Limine requests (base revision 3, stack, direct map, executable address, framebuffer) |
| `src/lib.rs` | Module list; `Booted`, the state boot hands on |
| `src/serial.rs` | COM1 and `serial_println!` |
| `src/debug_exit.rs` | `exit(ExitCode)` through isa-debug-exit |
| `src/panic.rs` | `# PANIC` line, exit status 35 |
| `src/arch/port.rs`, `cpu.rs` | Port I/O; MSRs, `CR2`/`CR3`, `rdtsc`, `sti`/`cli`/`hlt` |
| `src/arch/gdt.rs` | GDT, TSS, a separate stack for double faults and NMIs |
| `src/arch/idt.rs` | 256 entry stubs (generated by `build.rs`), `TrapFrame`, `set_handler`, loud reports for exceptions and unexpected interrupts |
| `src/arch/pic.rs` | Remaps and masks the 8259s |
| `src/arch/paging.rs` | `map_device_page`: adds 4 KiB device mappings to Limine's page tables |
| `src/arch/lapic.rs` | Local APIC one-shot timer: `prepare_one_shot`, `arm_one_shot`, `initial_count_register`, `disarm`, `end_of_interrupt` |
| `src/mem.rs`, `heap.rs`, `cell.rs` | `PhysAddr`/`VirtAddr` and the two translations; a 4 MiB free-list heap; `BootCell` |
| `src/pci.rs` | Configuration mechanism #1: find a device, BAR0, command register |
| `src/virtio_blk.rs` | Legacy virtio-blk, polling, `impl BlockDevice` |
| `src/fw_cfg.rs` | `halt_after_epoch()` |
| `src/storage.rs` | Recovery at boot and the `# DISK` report |
| `src/framebuffer.rs`, `font.rs` | 32-bit framebuffer text; `draw_labelled_number` |
| `src/config.rs` | `CHECKPOINT_INTERVAL`, `SLOT_SECTORS` |
| `src/selftest.rs`, `timer_probe.rs` | The two optional features |
| `build.rs`, `linker.ld`, `limine.conf` | Link script and arguments, build-time settings, interrupt stubs; Limine menu with timeout 0 and no output |

## The block driver and the `BlockDevice` contract

`VirtioBlk` drives QEMU's transitional `virtio-blk-pci` (`1af4:1001`) through its legacy
I/O ports: one virtqueue, one request at a time, completion by polling the used ring. It
negotiates `VIRTIO_BLK_F_FLUSH` only. Leaving `VIRTIO_BLK_F_CONFIG_WCE` alone makes QEMU
run the device with its write cache on, so a write is a `pwrite` on the host file and a
flush is an `fdatasync` (ADR 0001, decision 3).

- `geometry`: half the device capacity per slot. A device with an odd number of sectors
  is refused at boot.
- `read_sector`: the current contents, unflushed writes included; changes nothing.
- `write_sector`: `Ok` only when the device reported success; the write is then visible
  and pending until a flush.
- `flush`: `Ok` only when the device reported success for `VIRTIO_BLK_T_FLUSH`.
- Errors: a sector outside the device is `DevError::OutOfRange` (checked by the driver,
  not left to the device); a request the device fails is `DevError::Io`. A request that
  gets no answer within `POLL_LIMIT` polls is `DevError::Io` too, and the device is then
  reset and fails every later request, because the driver no longer knows what the
  device will do with its buffers.

Checked with `strace` on QEMU during one commit to a blank disk: the nine payload
`pwrite`s (sectors 1 to 9), `fdatasync`, the header `pwrite` (sector 0), `fdatasync`.
No `fdatasync` was seen for the commit's first flush request; the device had no
unsynced write at that point.

## Features

Both are off by default.

**`selftest`** commits one checkpoint (a counter cell and a 4096-byte cell) one epoch
after whatever recovery found, recovers it and compares, checks that a stale epoch and an
out-of-range sector are refused, and leaves QEMU with 33 or 35. Three runs on one disk,
the last with `halt_after_epoch=3`:

```text
NO VALID CHECKPOINT
# DISK BLANK: all 512 sectors are zero; nothing was ever committed
# SELFTEST COMMIT 1 1000
# SELFTEST RECOVER slot=A epoch=1 counter=1000 identical=true
# SELFTEST STALE-EPOCH refused: requested 1, device holds 1
# SELFTEST OUT-OF-RANGE refused: sector 512
# SELFTEST PASS
```
```text
# CHECKPOINT slot=A epoch=1 cells=2 cell_bytes=4104
# SELFTEST COMMIT 2 2000
# SELFTEST RECOVER slot=B epoch=2 counter=2000 identical=true
...
```
```text
# FWCFG opt/tardis/halt_after_epoch=3
# CHECKPOINT slot=B epoch=2 cells=2 cell_bytes=4104
# SELFTEST COMMIT 3 3000
# SELFTEST RECOVER slot=A epoch=3 counter=3000 identical=true
...
# SELFTEST HALT 3
# SELFTEST PASS
```

It is temporary: remove it when the counter task commits for real (step 6).

**`timer-probe`** runs the measurement below.

## Timer determinism (measured)

ADR 0001 left one fact as "source only, not run": that a local APIC one-shot timer
interrupts the running code at a run-to-run identical instruction under the fixed
`-icount` flags. It was measured with the `timer-probe` feature on QEMU 8.2.2.

One sample arms the timer with a single store to the initial-count register and falls
into a three-instruction loop (`inc rax; cmp byte [flag], 0; je`). The handler records
`RAX` and `RIP` of the interrupted loop.

| `count` written | `iterations` (`RAX`) | `rip_offset` | `tsc_delta` |
|---|---|---|---|
| 999 | 334 | 3 | 1036 |
| 9,999 | 3,334 | 3 | 10,036 |
| 99,999 | 33,334 | 3 | 100,036 |
| 999,999 | 333,334 | 3 | 1,000,036 |
| 9,999,999 | 3,333,334 | 3 | 10,000,036 |
| 1,999,999,999 | 666,666,667 | 7 | 2,000,000,036 |

The last row is from a one-off build with that count, four samples in one boot; the
others are the counts the feature ships with.

- **Deterministic: yes.** Eleven samples per boot, ten boots (five with 128-sector and
  five with 256-sector disks): every `# TIMER-PROBE lapic` line was identical in every
  boot. Within a boot, six samples with the same count were identical, three of them
  taken right after a disk read and flush whose duration varied between 224 ns and
  38,962 ns of virtual time from run to run.
- **Exact: the interrupt is taken after `count + 1` instructions following the arming
  store.** With `count = 99,999`: 33,333 whole iterations are 99,999 instructions, the
  100,000th is the `inc` (so `RAX` = 33,334) and the interrupted `RIP` is the `cmp`
  (offset 3). With `count = 1,999,999,999`: 2,000,000,000 = 3 × 666,666,666 + 2, so the
  `inc` and the `cmp` ran and `RIP` is the `je` (offset 7). This confirms the
  `initial_count + 1` reading of `hw/intc/apic_common.c` in the ADR.
- `tsc_delta` is `count + 37`: five instructions from `rdtsc` to the store, `count + 1`
  to the interrupt, and the entry stub and handler prologue up to the handler's `rdtsc`.
- The local APIC is used in xAPIC mode through a mapping the kernel adds
  (`arch::paging`); Limine's direct map at base revision 3 does not cover it. The PIT
  fallback was not needed and is not implemented.

Run it yourself:

```sh
scripts/build-kernel.sh --features timer-probe
# boot it five times with the command line above and compare the `# TIMER-PROBE lapic` lines
```

For the trigger this means: to stop the task after exactly N of its instructions, write
`N - 1 - k` to the initial-count register, where `k` is the fixed number of instructions
between the arming store and the task's first instruction. `Lapic::initial_count_register`
exists so that the store can sit at a fixed place in the resume path.

## Surprises

- **Limine rewrites sector 0 of the checkpoint disk at every boot.** Before the kernel
  runs, the BIOS-stage bootloader reads LBA 0 of each BIOS disk and writes the same bytes
  back (seen with `strace`: reads of offset 0, then a `pwrite` of the identical 512 bytes
  at offset 0 and an `fdatasync`; it also happens with an ISO whose kernel file is missing). Sector 0 is
  slot A's header. The bytes do not change, so under a QEMU kill this is harmless, and
  the determinism test is not affected. On real hardware a power cut during that rewrite
  could damage slot A's header outside any commit, which the crash model ("a crash only
  damages sectors that were being written" by a commit) does not cover. Out of scope for
  Milestone 0 (QEMU only), recorded for the lead.
- A `xorriso` image made with `--protective-msdos-label` is refused by
  `limine bios-install` ("A partition's start sector is less than 63"). The script
  leaves that option out.
- Block requests take a varying number of guest instructions (224 to 38,962 ns of
  virtual time for a read plus a flush here), as the ADR says. The time-stamp counter is
  a measuring tool only; nothing derived from it may enter a checkpoint.
- QEMU 8.2.2's TCG has no x2APIC (`-cpu qemu64,+x2apic` answers "TCG doesn't support
  requested feature"), so the local APIC is driven through its memory-mapped registers.

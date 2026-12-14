# tardis-kernel

The TardisOS kernel: a `no_std`, `no_main` x86_64 kernel booted by Limine and run under
QEMU. The design is in [`docs/milestone-0.md`](../../docs/milestone-0.md) and
[`docs/milestone-1.md`](../../docs/milestone-1.md), the decisions and the checked tool
facts in [`docs/adr/0001-milestone-0-decisions.md`](../../docs/adr/0001-milestone-0-decisions.md)
and [`docs/adr/0002-milestone-1-decisions.md`](../../docs/adr/0002-milestone-1-decisions.md).

It boots to a serial line, brings up virtio-blk behind `tardis_slot::BlockDevice`, runs
the verified recovery of `tardis-epoch`, and then runs one task, the counter with its
table of past values. Every N machine steps it stops the task and commits a checkpoint
of the task's pages and registers with `tardis_epoch::commit_epoch`: the cells that
changed go to blocks of the arena, and a root in one of the two slots lists the last K
epochs. After a kill at any instant the next boot resumes the task from the last
acknowledged checkpoint, or, when the boot names one, from any retained epoch.

## Build

```sh
scripts/build-kernel.sh                       # kernel + ISO at ${CARGO_TARGET_DIR:-target}/tardis/tardis.iso
TARDIS_N=2000000 scripts/build-kernel.sh      # another checkpoint interval
TARDIS_K=4 scripts/build-kernel.sh            # another retention (epochs kept)
scripts/build-kernel.sh --features timer-probe   # extra arguments go to cargo build
cargo build -p tardis-kernel --target x86_64-unknown-none --release   # the kernel only
```

Stable Rust (pinned by `rust-toolchain.toml`), target `x86_64-unknown-none`. The ISO needs
`xorriso`, the `limine` host tool and the Limine BIOS binaries; the script looks in
`$LIMINE_DIR`, then `limine --print-datadir`, then `/home/user/limine-bootloader/limine`
(a clone of the `v8.x-binary` branch of `limine-bootloader/limine`). The ISO is
byte-identical for identical inputs (`SOURCE_DATE_EPOCH` is fixed).

Lint, with and without the optional feature:

```sh
cargo fmt --all --check
cargo clippy -p tardis-kernel --target x86_64-unknown-none -- -D warnings
cargo clippy -p tardis-kernel --target x86_64-unknown-none --all-features -- -D warnings
```

The crate is a workspace member but not a default member: host commands (`cargo test`,
`cargo clippy --all-targets`) never see it. It is tested by booting it,
`cargo test -p tardis-harness --test qemu`, and its pure parts have host unit tests:

```sh
cargo test -p tardis-kernel --lib                      # on the host; nothing privileged runs
cargo clippy -p tardis-kernel --lib --tests -- -D warnings
```

Those cover the register context (`TaskContext` encoding, validation, its page padding,
`from_trap`, the checks of `task::restore` that come before any page is written), the
cell ids and the counter in a checkpoint, the trigger arithmetic
(`LapicTrigger::arming`), the `# DISK` report (`storage::DeviceLook`), the `RETAIN` and
`# DAMAGED BLOCK` lines, the geometry of the device (`virtio_blk::geometry_of`), the
next epoch (`machine::next_epoch`) and the knob parser (`fw_cfg::parse_decimal`). The library builds for the host for these tests only.

### Build-time settings

| Setting | Where | Default | Meaning |
|---|---|---|---|
| `TARDIS_N` | environment, read by `build.rs` | `10000000` | Checkpoint interval N in machine steps, `2..=4294967280`. Exposed as `config::CHECKPOINT_INTERVAL`. |
| `TARDIS_K` | environment, read by `build.rs` | `8` | Retention: the epochs a root lists. At least 1. Exposed as `config::RETENTION`. |
| slot size | `crates/tardis-harness/slot-sectors.txt` | `256` | Sectors per slot. Exposed as `config::SLOT_SECTORS`. |
| arena size | `crates/tardis-harness/arena-sectors.txt` | `2664` | Sectors of the arena of a blank image. Exposed as `config::ARENA_SECTORS`. |

N is fixed at build time because equal N and equal starting state must give byte-identical
checkpoints. The default of ten million was chosen from a measurement: the development
machine runs about 450 to 560 million instructions per second under
`-icount shift=0` (2,000,000,000 instructions took 3.5 to 4.5 s with other jobs running),
so one interval is about 20 ms of host time. With the commit itself that gives about 45
commits per second here. The task counts once per 1,050,020 steps, so the default N is
nine or ten counts per checkpoint.

The geometry has one source of truth, the harness's `slot-sectors.txt` and
`arena-sectors.txt`, which `scripts/make-disk.sh` and the harness also read. `build.rs`
checks both against the task: it includes `src/region.rs` (the page layout, 37 cells)
and asks `tardis_epoch::Layout::required_slot_sectors` and `required_arena_sectors`
what K and 37 cells need. The slot must be large enough for `TARDIS_K`; the arena file
must be exactly what the default K needs (2664 = 9 blocks of 8 sectors for each of 37
cells) and at least what `TARDIS_K` needs, so a build with a larger K refuses to build
until the file is changed. The kernel uses the compiled-in slot size and takes every
sector after the two slots as the arena (`virtio_blk::geometry_of`); it prints a
`# DISK geometry differs` line if the arena is not the compiled-in size, and
`tardis_epoch::Layout::new` refuses a device too small for K.

## Run

```sh
scripts/make-disk.sh /tmp/slots.img
qemu-system-x86_64 -accel tcg -smp 1 -cpu qemu64 \
  -icount shift=0,sleep=off,align=off -rtc base=2026-01-01T00:00:00,clock=vm \
  -nodefaults -display none -no-reboot -machine pc -m 128M -vga std \
  -serial stdio -device isa-debug-exit,iobase=0xf4,iosize=0x04 -boot strict=on \
  -drive file=target/tardis/tardis.iso,format=raw,if=none,id=cd0,media=cdrom,readonly=on \
  -device ide-cd,drive=cd0,bus=ide.1,unit=0,bootindex=0 \
  -drive file=/tmp/slots.img,format=raw,if=none,id=disk0,cache=writethrough \
  -device virtio-blk-pci,drive=disk0
```

Optional: `-fw_cfg name=opt/tardis/halt_after_epoch,string=3` (the clean-stop knob),
`-fw_cfg name=opt/tardis/resume_epoch,string=2` (boot into a retained epoch) and
`-qmp unix:/tmp/qmp.sock,server=on,wait=off` for screendumps. Without the halt knob the
machine runs until it is killed.

### The demo

```sh
scripts/build-kernel.sh && scripts/make-disk.sh /tmp/slots.img
# 1. Boot (command line above) and watch the counter climb on the serial line.
# 2. Kill QEMU at any moment: Ctrl-C, or kill -9 from another terminal.
# 3. Boot again with the same image: RESUME, and the counter goes on.
```

A blank disk, stopped after three commits (`TICK` lines left out):

```text
# TardisOS kernel 0.1.0 N=10000000 K=8 slot_sectors=256 arena_sectors=2664
# FRAMEBUFFER 1280x800 32 bpp
# LAPIC mapped at 0xffffffffc0000000, timer one-shot, divide by 1
# FWCFG opt/tardis/halt_after_epoch=3
# FWCFG opt/tardis/resume_epoch not set
# DISK virtio-blk at 00:03.0 io=0xc000 features=0x79006e54 capacity=3176 slot_sectors=256 arena_sectors=2664
NO VALID CHECKPOINT
# DISK BLANK: all 3176 sectors are zero; nothing was ever committed
# TASK starts at epoch 0, counter 0; a checkpoint every 10000000 steps, the next is epoch 1
COMMIT 1 9
# DELTA epoch 1 parent 0: 37 of 37 cells written
COMMIT 2 19
# DELTA epoch 2 parent 1: 3 of 37 cells written
COMMIT 3 28
# DELTA epoch 3 parent 2: 3 of 37 cells written
HALT 3
```

The next boot of the same disk, with `halt_after_epoch=4`:

```text
RESUME 3 28
# RESUMED epoch 3 (parent 2) of 3 retained, the newest 3: 37 cells, rip=0xffffffffd0000059 rsp=0xffffffffd0024ff0
RETAIN 1 0 9
RETAIN 2 1 19
RETAIN 3 2 28
# TASK resumes at epoch 3, counter 28; a checkpoint every 10000000 steps, the next is epoch 4
COMMIT 4 38
HALT 4
```

Then `resume_epoch=2`, `halt_after_epoch=5`: the task goes on from epoch 2, and its
next commit is epoch 5 with parent 2. It holds the counter epoch 3 held, because the
task is deterministic:

```text
RESUME 2 19
# RESUMED epoch 2 (parent 1) of 4 retained, the newest 4: 37 cells, rip=0xffffffffd000004a rsp=0xffffffffd0024ff0
RETAIN 1 0 9
RETAIN 2 1 19
RETAIN 3 2 28
RETAIN 4 3 38
# TASK resumes at epoch 2, counter 19; a checkpoint every 10000000 steps, the next is epoch 5
COMMIT 5 28
# DELTA epoch 5 parent 2: 3 of 37 cells written
HALT 5
```

And `resume_epoch=9`, which no root holds:

```text
NO SUCH EPOCH 9
RETAIN 1 0 9
RETAIN 2 1 19
RETAIN 3 2 28
RETAIN 4 3 38
RETAIN 5 2 28
HALT 5
```

The screen shows `TARDISOS`, `N`, `EPOCH` and `COUNTER`; the last two are redrawn after
every acknowledged commit.

## Serial contract

COM1, 115200 8N1, one `\n`-terminated line each, decimal integers. Fixed by the lead and
shared with `tardis-harness`:

| Line | When |
|---|---|
| `RESUME <epoch> <counter>`, `NO VALID CHECKPOINT` or `NO SUCH EPOCH <epoch>` | Exactly one, at boot. `NO SUCH EPOCH` only when `opt/tardis/resume_epoch` names an epoch the root does not retain |
| `RETAIN <epoch> <parent> <counter>` | After the boot report, one per epoch the root retains, oldest first; `<parent>` is 0 for an epoch that started fresh |
| `TICK <counter>` | One per count of the task, printed when the task is next stopped, before that stop's commit |
| `COMMIT <epoch> <counter>` | Only after the final flush of a commit returned |
| `HALT <epoch>` | Right after the first `COMMIT` whose epoch is the one named by `opt/tardis/halt_after_epoch` or later (after a `# COMMIT FAILED` the named epoch itself may be skipped); then the kernel leaves QEMU without starting another commit. After `NO SUCH EPOCH`, or a damaged epoch the boot named, `HALT <newest retained>` right after the `RETAIN` lines, with no commit |
| `# ...` | Diagnostics; anything else the kernel prints starts with `# ` |

The first `COMMIT` of a boot is for the epoch after the newest the root retains, whichever
epoch the boot resumed: epochs are never reused, and the resumed one is the parent.

`TICK` lines arrive in groups, one group per checkpoint interval: the task has no serial
port, it publishes its lines in its own memory and the kernel prints them at each stop
(see [The task](#the-task)). Every counter value a checkpoint holds was printed as a
`TICK` before that checkpoint was written. A commit that fails prints
`# COMMIT FAILED epoch <e> counter <c>: <reason>` and no `COMMIT`. `COMMIT` epochs count
up by one, except that the first `COMMIT` after a `# COMMIT FAILED` line may skip one
(see [The trigger and the commit](#the-trigger-and-the-commit)).

`NO VALID CHECKPOINT` is always followed by one `# DISK` line that says what the device
looked like: `BLANK` or `DAMAGED`, one of the two and never both. The kernel reads
every sector to decide; it does not guess.

| Line | Meaning |
|---|---|
| `# DISK BLANK` | Every sector is zero: never written. |
| `# DISK DAMAGED: both header sectors are zero and <n> other sectors hold data; ...` | Both headers of a committed device were wiped, or a first commit was cut before its commit point. The device cannot tell which; the line names the worse reading and says the other is possible. A device that holds anything is never called blank. |
| `# DISK DAMAGED: slot A: ...; slot B: ...` | A header sector holds something and neither slot decodes; the reason per slot follows. |
| `# DISK DAMAGED: none of the <n> retained epochs reads back whole; ...` | A root was found, and every epoch it retains has a block that fails its check. The task starts fresh and its first commit is the epoch after the newest retained, so no epoch number is reused. |
| `# DISK DAMAGED: epoch <e>, which the boot named, has a damaged block; ...` | `resume_epoch` named a retained epoch that cannot be read back. Nothing is resumed or committed: the `RETAIN` lines and `HALT <newest>` follow. |

A block that fails its check (length or hash) is reported as
`# DAMAGED BLOCK <b> of cell <id> in epoch <e> fails its check; epoch <e> <consequence>`.
When the boot named no epoch, recovery skips a damaged epoch for the newest whole one
(consequence `is skipped`); a damaged state block leaves its epoch without a `RETAIN`
line (`has no RETAIN line`). When `resume_epoch` names an epoch and no slot holds a root
at all, the boot is `NO VALID CHECKPOINT`, the task starts fresh, and a
`# RESUME EPOCH <e> was asked for, ...` line says so.

QEMU exit status (isa-debug-exit turns a write of `v` into status `(v << 1) | 1`):

| Status | Meaning |
|---|---|
| 33 | Clean stop (`debug_exit::ExitCode::SUCCESS`) |
| 35 | `# PANIC`, `# EXCEPTION` or `# UNEXPECTED INTERRUPT` (`ExitCode::FAILURE`) |

The kernel panics only where going on would risk a silent fresh start or cannot work
at all: an unusable bootloader hand-over, no local APIC, no usable block device, a
device too small for K, an unreadable `resume_epoch` knob, a recovery that failed with a
device error, a checkpoint that is valid on the device but is not a task of this
kernel's layout, and a trigger interrupt outside the task.
`src/main.rs` and `src/machine.rs` list the sites.

## Boot flow

```mermaid
flowchart TD
    L[Limine: 64-bit, higher half, interrupts off] --> S[serial::init, banner]
    S --> G[GDT + TSS, IDT, mask the 8259s]
    G --> M[mem::init from Limine, heap::init]
    M --> F[framebuffer: title, N]
    F --> A[Lapic::init: map registers, timer masked, divide by 1]
    A --> W[fw_cfg: halt_after_epoch, resume_epoch]
    W --> V[VirtioBlk::init: PCI scan, legacy transport, FLUSH negotiated]
    V -->|missing or unusable| P[# PANIC, exit status 35]
    V --> LY[tardis_epoch::Layout::new: geometry, K, 37 cells]
    LY -->|device too small| P
    LY --> R[storage::recover_and_report: tardis_epoch::recover_epoch]
    R -->|device error| P
    R -->|no root| N[NO VALID CHECKPOINT + # DISK line]
    R -->|no retained epoch whole, none named| N
    N --> FR[task::load_fresh: zero pages, copy the code]
    R -->|named epoch not retained| NS[NO SUCH EPOCH e]
    R -->|named epoch damaged| ND[NO VALID CHECKPOINT + # DAMAGED BLOCK + # DISK DAMAGED]
    NS --> H[RETAIN lines, HALT newest, exit status 33]
    ND --> H
    R -->|epoch whole| RS[task::restore: pages and registers]
    RS -->|not a task of this kernel| P
    RS --> RL[RESUME epoch counter]
    FR --> RT[RETAIN lines]
    RL --> RT
    RT --> E[task::enter: arm the trigger, iretq]
```

With the `timer-probe` feature the `# TIMER-PROBE` lines are printed before the task is
loaded.

## The task

The task is the durable computation. It lives in a region of its own at fixed virtual
addresses, mapped by the kernel onto frames inside the kernel image:

| Page | Address | Contents | In a checkpoint |
|---|---|---|---|
| 0 | `0xffff_ffff_d000_0000` | Code, copied from the kernel image at a fresh start | cell `0xffffffffd0000` |
| 1 | `0xffff_ffff_d000_1000` | Counter (offset 0), work value (offset 8) | cell `0xffffffffd0001` |
| 2 to 33 | `0xffff_ffff_d000_2000` | The table of past values: the last 16,384 numbers printed, at index `counter % 16384` | cells `0xffffffffd0002` to `0xffffffffd0021` |
| 34 | `0xffff_ffff_d002_2000` | Unmapped guard page | no |
| 35, 36 | `0xffff_ffff_d002_3000` | Stack | cells `0xffffffffd0023`, `0xffffffffd0024` |
| | | Registers: 15 general-purpose, `RIP`, `RSP`, `RFLAGS`, 144 bytes, then zeros to a page | cell `0` |

The page numbers are in `src/region.rs`, which `build.rs` includes to size the disk. A
page's cell id is its virtual page number, so the cells are in ascending order by
construction. Every cell is one page, because `tardis-epoch` stores one cell in one
4 KiB block: 37 cells. One checkpoint interval prints about ten numbers, which land in
one page of the table (two at a page boundary), so a commit after the first writes the
context, the state page and one or two table pages: `# DELTA ... 3 of 37 cells
written`. The root in a slot holds, for each of the K retained epochs, its parent and a
reference (block, length, hash) for each of the 37 cells.

- **The code is assembly** (`src/task.rs`), 28 instructions. It runs 150,000 rounds of a
  multiply-add-xorshift over the work value, then prints the next number and counts it,
  and repeats: 1,050,020 instructions per count. Because it is not compiled, and because
  it runs from its own page, checkpoint bytes do not depend on the Rust compiler or on
  where the linker puts things. The same image at epoch 4 came out byte-identical from
  the default build, from a `timer-probe` build, and on a machine without a VGA card.
- **Printing is one store.** The task writes the number into the table and then stores it
  to the counter cell. That store publishes the line and counts it at once, so no
  checkpoint can hold a count without its line or a line without its count.
- **The task has no serial port.** Serial output polls a device, which takes a number of
  instructions that depends on the host. The kernel prints the published lines while
  the task is stopped. While the task runs, nothing else runs.
- **Segments and vector state** are not in the context. The task runs in the kernel's
  flat ring-0 segments and uses no floating point.

On recovery the cells are checked against this layout before any page is written: 37
cells with these ids, each a page, the context's padding zero, `RIP` inside the code page, `RSP` inside the stack and
aligned, `RFLAGS` with interrupts on and nothing but arithmetic flags. A checkpoint that
fails the check is refused with a panic; it is never replaced by a fresh start.

## The trigger and the commit

```mermaid
sequenceDiagram
    participant T as Task (its own pages and stack)
    participant K as Kernel (trigger stack)
    participant D as virtio-blk
    K->>T: task::enter: arming store, 15 pops, iretq
    Note over T: exactly N instructions
    T-->>K: timer interrupt, on interrupt stack 2
    K->>K: acknowledge, read registers from the frame
    K->>K: print TICK for each new line
    K->>K: cells = context page + 36 page cells
    K->>D: tardis_epoch::commit_epoch against the RAM copy of the parent
    Note over K,D: changed cells to free arena blocks, flush; root to the other slot (commit_exec)
    D-->>K: Ok: epoch, parent, blocks written
    K->>K: COMMIT epoch counter, # DELTA, screen, HALT if asked
    K->>T: task::enter again
```

- `trigger::StepTrigger` is the boundary for "N machine steps". `LapicTrigger` is the
  QEMU implementation: the one-shot timer measured below. Other hardware supplies
  another implementation.
- `task::enter` is the only way into the task, on first start, after a commit and after
  recovery. Its second instruction is the arming store; sixteen instructions later the
  task runs. The kernel writes `N - 1 + 16` to the timer, so the interrupt comes after
  exactly N instructions of the task.
- **Checked.** With `TARDIS_N=1050019` the first commit is `COMMIT 1 1`; with
  `TARDIS_N=1050018` it is `COMMIT 1 0`. The store that counts is the task's
  instruction number 1,050,019, so the interval is exact to the instruction. With
  `TARDIS_N=2` the task still advances, two instructions per commit.
- The timer vector uses its own interrupt stack (`gdt::TRIGGER_IST`). The CPU would
  otherwise push the interrupt frame on the task's stack and the commit would run
  there, leaving kernel bytes in checkpointed pages.
- The handler does not return through the interrupt stub. It ends in `task::enter`, and
  the next interrupt starts again at the top of the trigger stack.
- A commit that fails is reported (`# COMMIT FAILED`) and not acknowledged; the task
  goes on. Seen with QEMU's `blkdebug` failing every flush: the task kept counting, no
  `COMMIT` was printed, and the checkpoint on the image was unchanged.
- After a failed commit the kernel does not assume what the device holds. If the header
  write went through and only the final flush failed, the device reads back the new
  epoch, which was never acknowledged, and its number is taken. `commit_epoch` reads the
  root from the device and commits the epoch after its newest, so the next commit skips
  the unacknowledged epoch on its own; the kernel keeps the RAM copy of the store it
  last acknowledged as the base of the next delta. At the next stop the kernel reads the
  root (`tardis_epoch::read_root`), prints `# DEVICE holds epoch
  <e> ...` if it finds a later epoch than it acknowledged, and commits the epoch after
  it. Seen with `blkdebug` failing only the final flush (flush 3: after the blocks,
  after the root's payload, final) of the first commit of a boot that resumed at epoch
  2: `# COMMIT FAILED epoch 3 ...`, then `COMMIT 4`, `COMMIT 5`. Failing flush 1 or 2
  instead gives `# COMMIT FAILED epoch 3 ...`, then `COMMIT 3`. The first version of
  Milestone 0 retried the same number and never committed again until a reboot.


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
| `src/arch/gdt.rs` | GDT, TSS, a stack for double faults and NMIs, a stack for the trigger |
| `src/arch/idt.rs` | 256 entry stubs (generated by `build.rs`), `TrapFrame`, `set_handler`, loud reports for exceptions and unexpected interrupts |
| `src/arch/pic.rs` | Remaps and masks the 8259s |
| `src/arch/paging.rs` | `map_device_page`, `map_memory_page`: add 4 KiB mappings to Limine's page tables |
| `src/arch/lapic.rs` | Local APIC one-shot timer: `prepare_one_shot`, `arm_one_shot`, `initial_count_register`, `disarm`, `end_of_interrupt` |
| `src/mem.rs`, `heap.rs`, `cell.rs` | `PhysAddr`/`VirtAddr` and the two translations; a 4 MiB free-list heap; `BootCell` |
| `src/pci.rs` | Configuration mechanism #1: find a device, BAR0, command register |
| `src/virtio_blk.rs` | Legacy virtio-blk, polling, `impl BlockDevice` |
| `src/fw_cfg.rs` | `halt_after_epoch()`, `resume_epoch()` |
| `src/storage.rs` | Recovery at boot (`recover_and_report`, `Boot`), the `# DISK`, `RETAIN` and `# DAMAGED BLOCK` lines |
| `src/region.rs` | The page layout of the task's region, plain constants that `build.rs` includes |
| `src/task.rs` | The task: region, code, `TaskContext`, `capture`, `restore`, `enter`, the cell ids |
| `src/trigger.rs` | `StepTrigger` and `LapicTrigger` |
| `src/machine.rs` | `run`: start, resume or refuse; the trigger handler and the commit through `commit_epoch` |
| `src/framebuffer.rs`, `font.rs` | 32-bit framebuffer text; `draw_labelled_number` |
| `src/config.rs` | `CHECKPOINT_INTERVAL`, `RETENTION`, `SLOT_SECTORS`, `ARENA_SECTORS` |
| `src/timer_probe.rs` | The optional feature |
| `build.rs`, `linker.ld`, `limine.conf` | Link script and arguments, build-time settings, interrupt stubs; Limine menu with timeout 0 and no output |

## The block driver and the `BlockDevice` contract

`VirtioBlk` drives QEMU's transitional `virtio-blk-pci` (`1af4:1001`) through its legacy
I/O ports: one virtqueue, one request at a time, completion by polling the used ring. It
negotiates `VIRTIO_BLK_F_FLUSH` only. Leaving `VIRTIO_BLK_F_CONFIG_WCE` alone makes QEMU
run the device with its write cache on, so a write is a `pwrite` on the host file and a
flush is an `fdatasync` (ADR 0001, decision 3).

- `geometry`: the compiled-in slot size, and every sector after the two slots as the
  arena (`geometry_of`). A device shorter than two slots is refused at boot.
- `read_sector`: the current contents, unflushed writes included; changes nothing.
- `write_sector`: `Ok` only when the device reported success; the write is then visible
  and pending until a flush.
- `flush`: `Ok` only when the device reported success for `VIRTIO_BLK_T_FLUSH`.
- Errors: a sector outside the device is `DevError::OutOfRange` (checked by the driver,
  not left to the device); a request the device fails is `DevError::Io`. A request that
  gets no answer within `POLL_LIMIT` polls is `DevError::Io` too, and the device is then
  reset and fails every later request, because the driver no longer knows what the
  device will do with its buffers.

Checked with `strace` on QEMU in Milestone 0, during one boot from a blank disk through
one commit: the payload `pwrite`s, `fdatasync`, the header `pwrite` (sector 0),
`fdatasync`, and nothing else on the image. No `fdatasync` was seen for the commit's
first flush request; the device had no unsynced write at that point, and QEMU answers
such a flush without passing it on. A Milestone 1 commit adds the arena block writes
and their flush in front, so three flushes of a commit reach the image (the
`blkdebug` scenarios count them: 1 after the blocks, 2 after the root's payload, 3 the
final one); `writes::only_commits_write_the_image` checks with a write log that a
commit writes only its target slot and arena blocks the root it falls back to does not
use.

## Features

**`timer-probe`**, off by default, runs the measurement below before the task starts.
It does not change checkpoint bytes.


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
`N - 1 + p` to the initial-count register, where `p` is the fixed number of instructions
between the arming store and the task's first instruction (16 in `task::enter`). See
[The trigger and the commit](#the-trigger-and-the-commit) for the check of that
arithmetic.

## Surprises

- **Limine writes sector 0 of every BIOS disk, so the checkpoint disk must not be one.**
  The BIOS stage of Limine reads LBA 0 of each disk the firmware offers through int 13h
  and writes the same bytes back, to tell optical drives (where the write fails) from
  others (`disk_create_index` in `common/drivers/disk.s2.c`; no configuration option
  turns it off). Sector 0 of the checkpoint disk is slot A's header: a write to a slot
  outside any commit, which the crash model does not contain. The QEMU command line
  therefore keeps the disk away from the firmware: with `-boot strict=on` SeaBIOS sets
  up only devices that have a boot index, which is the CD-ROM alone, and the kernel's
  driver is the first code to touch the virtio-blk device. `strace` shows no write to
  the image before the first commit, and the harness pins it
  (`writes::only_commits_write_the_image`). Running the ISO with the checkpoint disk
  as a BIOS disk (plain `-boot d`, or a boot index on the disk) brings the write back.
- **`TICK` lines come in groups**, one per checkpoint interval, because the kernel
  prints them at each stop. With a very long interval (N near its maximum is about
  eight seconds of host time) the serial line is silent in between, and the table keeps
  only the last 16,384 lines; the kernel then says `# TICK lines lost` and prints those.
- A `xorriso` image made with `--protective-msdos-label` is refused by
  `limine bios-install` ("A partition's start sector is less than 63"). The script
  leaves that option out.
- Block requests take a varying number of guest instructions (224 to 38,962 ns of
  virtual time for a read plus a flush here), as the ADR says. The time-stamp counter is
  a measuring tool only; nothing derived from it may enter a checkpoint.
- QEMU 8.2.2's TCG has no x2APIC (`-cpu qemu64,+x2apic` answers "TCG doesn't support
  requested feature"), so the local APIC is driven through its memory-mapped registers.

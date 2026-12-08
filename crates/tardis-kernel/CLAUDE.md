# tardis-kernel: notes for agents

Read `README.md` in this directory first: build, run, serial contract, layout, the timer
measurement and the surprises.

## Rules specific to this crate

- The serial line is the test oracle and its format is fixed (README, "Serial
  contract"). Every line that is not `TICK`, `COMMIT`, `RESUME`, `NO VALID CHECKPOINT`
  or `HALT` must start with `# `. Use `serial_println!`; it writes whole lines.
- `COMMIT <epoch> <counter>` may be printed only after `commit_exec` returned `Ok`, which
  is after its last flush. Never before, never on `Err`.
- The epoch last acknowledged and the epoch to ask for are two things. After a failed
  commit the device may hold an epoch that was never acknowledged; `Machine::checkpoint`
  reads the device (`recover_exec`) before the next commit and asks for the epoch after
  it. Do not "simplify" this to `acknowledged + 1`: `commit_exec` refuses that forever
  after a failed final flush. A `# COMMIT FAILED` line must start with exactly those
  words; the harness allows a skipped epoch only after it.
- After `NO VALID CHECKPOINT` the `# DISK` line says `BLANK` or `DAMAGED`, one of them
  and never both. Blank means every sector is zero. `storage::DeviceLook` is the one
  place that words it.
- Never start from epoch 0 unless `recover_and_report` returned `Ok(None)`. A device
  error at boot is a panic, not a fresh start.
- Nothing derived from the virtual clock (`rdtsc`, the timer count, poll counts of the
  block driver) may enter a checkpoint, and neither may any kernel state: heap pointers,
  virtio ring indices, anything read from `fw_cfg`. The `halt_after_epoch` knob may only
  decide whether to stop after a commit (`machine::halt_is_due`: the acknowledged epoch
  is the knob's or later, not equal to it, because `COMMIT` can skip an epoch).
- The trigger is the local APIC timer in one-shot mode, behind `trigger::StepTrigger`.
  It is armed in `task::enter` and nowhere else. Every way into the task goes through
  `task::enter`: first start, after a commit, after recovery. If you add or remove an
  instruction between the arming store and `iretq` there, change `task::RESUME_PATH`
  and write the golden digests again.
- While the task runs, only the task runs. Do not add a kernel service the task calls,
  an interrupt source, or serial or screen output outside the trigger handler: anything
  whose instruction count depends on the host would move the next checkpoint.
- The task's pages are written by the task and by `task::load_fresh`/`task::restore`,
  nothing else. The trigger's interrupt has its own stack for that reason.
- The task is assembly and position-independent: relative jumps and calls, absolute
  data addresses. Changing it, the region layout, `WORK_ROUNDS` or the default N changes
  every checkpoint byte; write the golden digests again
  (`TARDIS_BLESS_GOLDEN=1 cargo test -p tardis-harness --test qemu determinism::golden`).
- The store to the counter cell is what publishes a line. Keep it one instruction, after
  the ring store.
- No `unwrap()`/`expect()`. A panic is for a boot that cannot go on; list each new site
  in the `# Panics` section of `src/main.rs` or `src/machine.rs`.
- Every `unsafe` block has a `// SAFETY:` comment that says why it holds here.
- Newtypes across function boundaries: `Port`, `Vector`, `IstIndex`, `PhysAddr`, `VirtAddr`,
  `TimerCount`, `MachineSteps`, `SectorCount`, `ExitCode`, and `tardis_slot`'s `Epoch`,
  `Lba`, `CellId`, `SlotId`.
- Do not change `crates/tardis-slot/src`. If the kernel seems to need a change there,
  report it.
- The slot size comes from `crates/tardis-harness/slot-sectors.txt`. Do not add a second
  copy of the number.

## Things that bite

- Lint with the target, with and without `--all-features`, or the cfg-gated module goes unchecked:
  `cargo clippy -p tardis-kernel --target x86_64-unknown-none -- -D warnings` and again
  with `--all-features`.
- The crate is a library plus a binary so that drivers the current boot flow does not
  call yet are public API, not dead code. Keep the Limine request statics in the binary
  (`src/boot.rs`): statics in a library that nothing references can be dropped at link
  time, and then Limine would find no requests.
- Stable Rust has no `extern "x86-interrupt"`. Interrupt entry is the generated stubs
  plus `isr_common` in `src/arch/idt.rs`; handlers are plain `fn(&mut TrapFrame)`
  registered with `idt::set_handler`. The trigger handler never returns to the stub; it
  leaves through `task::enter`, so drop heap values before that call.
- Interrupt gates enter with interrupts off. A handler for the timer must call
  `Lapic::end_of_interrupt` once.
- The target has no SSE and no red zone. Do not enable SSE; `blake3` is built portable
  for that reason.
- Limine base revision 3 maps RAM and the framebuffer in the direct map, not device
  memory. Map device pages with `arch::paging::map_device_page`. Physical addresses of
  kernel memory (heap included) come from `mem::kernel_virt_to_phys`.
- In `asm!`, a `lateout` register may be the same register as an input. If the template
  writes a scratch register before the last use of every input, declare it `out`; see
  `gdt::init`.
- `scripts/build-kernel.sh` writes one fixed ISO path. When you build a feature variant
  while tests may be running, give it its own `CARGO_TARGET_DIR` and point `TARDIS_ISO`
  at the result.
- Without the `halt_after_epoch` knob the machine runs until it is killed. QMP stays
  responsive, so a screendump works at any time.
- The harness reads the screen back (`crates/tardis-harness/src/screen.rs`). It compiles
  `src/font.rs` by path, so that file must stay free of imports from this crate, and it
  repeats the layout constants of `src/framebuffer.rs` and the rows of the title, the
  epoch and the counter. Change them there too, or
  `display::the_screen_follows_the_counter_across_a_kill` fails.
- QEMU's `blkdebug` makes device requests fail:
  `-drive file=blkdebug:<conf>:<img>,format=raw,if=none,id=disk0,cache=writethrough`
  with an `[inject-error]` section. The harness has `DiskFault::FlushFails`. The same
  options given inline (`file.inject-error.0.event=...`) hung the boot here.
  `DiskFault::FlushFailsOnce(n)` fails only the n-th flush that reaches the image in a
  boot, counted with `blkdebug` states. A commit asks for three flushes, but QEMU
  answers the first itself when nothing was written since the last flush, so on a
  healthy device 1 is the flush after the payload of the first commit and 2 is its
  final flush.
- The checkpoint disk is not a BIOS disk (`-boot strict=on`, a boot index on the CD-ROM
  only). Limine writes sector 0 of every BIOS disk at boot. Do not give the disk a boot
  index, and expect that write back when you run the ISO with another command line.
- Checking that the interval is exact: the counting store is the task's instruction
  `i * 1050020 - 1`. Build with `TARDIS_N=1050019` and `1050018` into a separate
  `CARGO_TARGET_DIR` and compare the first `COMMIT` (counter 1 and 0).
- Faults were checked by hand with temporary code (`ud2`, `int 0x50`, a write to an
  unmapped address, a push with `RSP` on an unmapped page): each printed its `#` report
  and left QEMU with status 35, the last one as a double fault on the separate stack.

## Testing

The kernel is exercised by booting: `scripts/build-kernel.sh` then
`cargo test -p tardis-harness --test qemu`, and by hand with the command line in the
README. Pure code has unit tests that run on the host: `cargo test -p tardis-kernel --lib`
(lint them with `cargo clippy -p tardis-kernel --lib --tests -- -D warnings`). A host
test must not reach port I/O, a control register or the task's region: `serial_println!`
included. Keep the pure part of a module in functions and types of its own (as
`storage::DeviceLook`) so that it can be tested. When you find
a bug, add a regression test (in the harness for behaviour on the serial line) and a row
in the RED table of `docs/milestone-0.md` before fixing it.

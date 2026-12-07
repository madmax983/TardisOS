# tardis-kernel: notes for agents

Read `README.md` in this directory first: build, run, serial contract, layout, the timer
measurement and the surprises.

## Rules specific to this crate

- The serial line is the test oracle and its format is fixed (README, "Serial
  contract"). Every line that is not `TICK`, `COMMIT`, `RESUME`, `NO VALID CHECKPOINT`
  or `HALT` must start with `# `. Use `serial_println!`; it writes whole lines.
- `COMMIT <epoch> <counter>` may be printed only after `commit_exec` returned `Ok`, which
  is after its last flush. Never before, never on `Err`.
- Never start from epoch 0 unless `recover_and_report` returned `Ok(None)`. A device
  error at boot is a panic, not a fresh start.
- Nothing derived from the virtual clock (`rdtsc`, the timer count, poll counts of the
  block driver) may enter a checkpoint, and neither may any kernel state: heap pointers,
  virtio ring indices, anything read from `fw_cfg`. The `halt_after_epoch` knob may only
  decide whether to stop after a commit.
- The trigger is the local APIC timer in one-shot mode. Arm it when the task is resumed;
  it has expired when the task is stopped. The number of instructions between the arming
  store (`Lapic::initial_count_register`, one 32-bit store) and the task's first
  instruction must be the same on every path: first start, after a commit, after
  recovery. The interrupt arrives exactly `count + 1` instructions after the store.
- No `unwrap()`/`expect()`. A panic is for a boot that cannot go on; list each new site
  in the `# Panics` section of `src/main.rs`.
- Every `unsafe` block has a `// SAFETY:` comment that says why it holds here.
- Newtypes across function boundaries: `Port`, `Vector`, `PhysAddr`, `VirtAddr`,
  `TimerCount`, `MachineSteps`, `SectorCount`, `ExitCode`, and `tardis_slot`'s `Epoch`,
  `Lba`, `CellId`, `SlotId`.
- Do not change `crates/tardis-slot/src`. If the kernel seems to need a change there,
  report it.
- The slot size comes from `crates/tardis-harness/slot-sectors.txt`. Do not add a second
  copy of the number.

## Things that bite

- Lint with the target and for both feature sets, or the cfg-gated modules go unchecked:
  `cargo clippy -p tardis-kernel --target x86_64-unknown-none -- -D warnings` and again
  with `--all-features`.
- The crate is a library plus a binary so that drivers the current boot flow does not
  call yet are public API, not dead code. Keep the Limine request statics in the binary
  (`src/boot.rs`): statics in a library that nothing references can be dropped at link
  time, and then Limine would find no requests.
- Stable Rust has no `extern "x86-interrupt"`. Interrupt entry is the generated stubs
  plus `isr_common` in `src/arch/idt.rs`; handlers are plain `fn(&mut TrapFrame)`
  registered with `idt::set_handler`. The frame is restored on return, so a handler can
  switch contexts by rewriting it.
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
- The default build idles with `hlt` and interrupts off. QEMU keeps running until it is
  killed; QMP stays responsive, so a screendump works then.
- Faults were checked by hand with temporary code (`ud2`, `int 0x50`, a write to an
  unmapped address, a push with `RSP` on an unmapped page): each printed its `#` report
  and left QEMU with status 35, the last one as a double fault on the separate stack.

## Testing

There are no host tests in this crate. It is exercised by booting: the harness tests in
`crates/tardis-harness`, and by hand with the command line in the README. When you find
a bug, add a regression test (in the harness for behaviour on the serial line) and a row
in the RED table of `docs/milestone-0.md` before fixing it.

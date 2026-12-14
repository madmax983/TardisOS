# TardisOS: notes for agents

Read `README.md` first (overview, crate map, commands), then the design in
`docs/milestone-0.md` and the decisions in `docs/adr/0001-milestone-0-decisions.md`.
Milestone 1 is designed in `docs/milestone-1.md`, decided in
`docs/adr/0002-milestone-1-decisions.md`, and under way in `crates/tardis-epoch`.
Each crate has its own `CLAUDE.md` with the rules and the things that bite there:
`crates/tardis-slot/CLAUDE.md`, `crates/tardis-epoch/CLAUDE.md`,
`crates/tardis-kernel/CLAUDE.md`, `crates/tardis-harness/CLAUDE.md`.

## Fixed decisions

The table "Commandments and settled decisions" in the design doc is not reopened: no
disk format, two ping-pong slots, cells not sectors, the checkpoint trigger is an
instruction count (build-time N), determinism is a hard requirement, one address space
in ring 0.

## The contract between kernel and harness

- Serial (COM1) is the test oracle. Lines: `TICK <counter>`, `COMMIT <epoch> <counter>`
  (only after the last flush of the commit returned), at boot exactly one of
  `RESUME <epoch> <counter>` or `NO VALID CHECKPOINT`, and `HALT <epoch>`. Everything
  else starts with `# `.
- Three kinds of `# ` lines are read by the harness: after `NO VALID CHECKPOINT` a line
  says `blank` (every sector zero) or `damaged`, never both; a commit that was not
  acknowledged is reported with `# COMMIT FAILED ...`, after which the next `COMMIT` may
  skip an epoch (one for each such line, no more), and which fails any test whose device
  was given no fault; `# PANIC ...` fails any test.
- `scripts/build-kernel.sh` writes `${CARGO_TARGET_DIR:-target}/tardis/tardis.iso`; the
  harness finds it there or through `TARDIS_ISO`.
- The slot size is in `crates/tardis-harness/slot-sectors.txt`, read by the harness, the
  kernel's `build.rs` and `scripts/make-disk.sh`. A blank image is all zeros.
- The QEMU command line is in `crates/tardis-harness/src/qemu.rs` and pinned by a unit
  test there. The determinism flags come from the ADR; do not change them casually.
- Only a commit writes the checkpoint disk. `-boot strict=on` with a boot index on the
  CD-ROM alone keeps the disk away from SeaBIOS and Limine (Limine writes sector 0 of
  every BIOS disk). `writes::only_commits_write_the_image` pins it with a write log.
- Test knob: `fw_cfg` item `opt/tardis/halt_after_epoch`. The kernel halts after the
  first acknowledged commit whose epoch is the knob's or later (a failed commit can
  make `COMMIT` skip the knob's epoch). It must never influence checkpoint bytes.

## Commands

```sh
cargo fmt --all --check
cargo clippy --all-targets -- -D warnings                                  # host crates
cargo clippy -p tardis-kernel --target x86_64-unknown-none -- -D warnings  # kernel; again with --all-features
cargo clippy -p tardis-kernel --lib --tests -- -D warnings                 # the kernel's host unit tests
cargo test -p tardis-kernel --lib                                          # pure kernel code, on the host
scripts/verify.sh --fast                                                   # Verus, tardis-slot and tardis-epoch
cargo test -p tardis-slot
cargo test -p tardis-epoch
cargo build -p tardis-epoch --target x86_64-unknown-none                   # stays no_std
cargo test -p tardis-harness --lib --test model                            # no QEMU needed
scripts/build-kernel.sh && cargo test -p tardis-harness --test qemu        # the kernel under QEMU
```

- Never pass `--workspace` to a host command: the kernel binary does not build for the
  host. Only its library does, for `cargo test -p tardis-kernel --lib`.
- A bare `cargo test` includes `tests/qemu`, which fails with an instruction when the ISO
  is missing.
- Build kernel variants into their own `CARGO_TARGET_DIR` and point `TARDIS_ISO` at the
  result, so the default ISO stays what the tests expect.

## House rules

- `cargo fmt`; clippy pedantic and nursery with `-D warnings`.
- No `unwrap()`/`expect()` outside tests. `thiserror` in libraries, `anyhow` in the
  harness, Tokio for async in the harness.
- Newtypes, not raw integers, across function boundaries. Doc comments on public items.
- No TODO, FIXME or stubs.
- A bug gets a regression test and a row in the RED table of `docs/milestone-0.md`
  before it is fixed.
- Do not edit `crates/tardis-slot/src` or `crates/tardis-epoch/src` without running
  `scripts/verify.sh`.

## When checkpoint bytes change on purpose

A change to the task's code or region layout, to the resume path in `task::enter`, to
the default N or to the slot geometry changes the bytes of every checkpoint. Write the
golden digests again and commit them:

```sh
scripts/build-kernel.sh
TARDIS_BLESS_GOLDEN=1 cargo test -p tardis-harness --test qemu determinism::golden
```

If the digests change and you did not intend it, find out why before blessing. Compare
the two images byte by byte; the first differing cell says whether it is the registers,
the stack or the state page.

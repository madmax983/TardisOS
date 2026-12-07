# TardisOS Milestone 0: The Counter That Survives the Plug

Nov 16, 2026 · Mark Masterson

## Summary

Milestone 0 proves the persistence core end to end: a kernel boots under QEMU, increments a counter, and resumes from a committed value after power is cut at any instant.

The demo is three steps. Boot and watch the counter climb. Kill the VM at a random moment. Boot again and watch the counter continue instead of restarting.

Everything else waits. Out of scope for this milestone:

- HolyRust, the std port and anything to do with rustc
- The path-to-cell namespace
- More than one task
- Retaining epochs older than the two slots
- Real hardware

## Commandments and settled decisions

These are fixed. Agents do not reopen them.

| Decision | What it means for Milestone 0 |
|---|---|
| No disk format | The block device holds two checkpoint slots and nothing else. No superblock, no journal, no fsck. |
| Names over cells | A filesystem is later a thin path-to-cell map in the persistent heap. Milestone 0 has no names at all. |
| Ping-pong slots, not an append-only log | Commits alternate between slot A and slot B. Compaction never exists. |
| Abstract cell and delta model | State is cells, not sectors. Deltas sequence by override. Disjoint writes within an epoch combine as a partial commutative monoid. |
| Checkpoint trigger is an instruction count | The interval N is a build-time setting. Wall-clock time never triggers a checkpoint. |
| Determinism is a hard requirement | Same starting state and same N give byte-identical checkpoints. |
| One address space, ring 0 | No process boundary and no syscall layer to design. |
| HolyRust is real Rust | Not a Milestone 0 concern, but nothing here may block a later std port. |

## Boundary

The slot logic is proved. The boot path, drivers and display are tested.

**Must be formally true (Verus, over the slot model):**

- At every instant during a commit, at least one slot holds a complete, valid checkpoint.
- Recovery is a pure function of the two slots and picks the valid one with the highest epoch.
- Recovered state equals the state at a committed epoch boundary, exactly. No blend of two epochs.
- Epochs never go backward across any sequence of commits and crashes.
- Checkpoint encoding is a function of the abstract state, so equal states give equal bytes.

**Must be observably true (tests, under QEMU):**

- The counter resumes at or after the last commit the kernel acknowledged.
- The counter resets to zero only when no commit was ever acknowledged.
- Damage to one slot never prevents boot.
- Damage to both slots is reported loudly, never as a silent fresh start.
- Two runs from the same image produce identical slot bytes at the same epoch.

**Trusted, not proved (stated as assumptions in the spec):**

- A crash only damages sectors that were being written. Other sectors keep their contents.
- A write is durable once a flush after it returns.
- The checksum never accepts damaged bytes. This is an idealization, and the hash choice below keeps it honest.

## Storage model

The machine's durable state is a store of cells, and a checkpoint is that store stamped with an epoch.

**Algebra.** A `Store` maps cell ids to values. A `Delta` is a partial map holding the cells an epoch wrote. Applying a delta overrides the store, and deltas compose the same way, which gives a monoid with the empty delta as identity. Writes inside one epoch from disjoint footprints combine by disjoint union, defined only when the footprints do not overlap. Milestone 0 has one writer, so the disjoint-union law is specified but only exercised trivially.

**Epochs.** An epoch is a `u64` that increases by one per commit. Epoch 0 is the initial state and is never written to disk.

**Device layout.** Two fixed-size slots, A then B, sized at image build time. Each slot is one header sector followed by payload sectors.

| Header field | Size | Purpose |
|---|---|---|
| Magic and format version | 8 bytes | Rejects a blank or foreign device |
| Epoch | 8 bytes | Orders the two slots |
| Payload length | 8 bytes | Bytes of encoded store that follow |
| Payload hash | 32 bytes | Detects a torn payload |
| Header hash | 32 bytes | Detects a torn header; covers every field above |

**Commit protocol.** The kernel stops the task, then:

1. Picks the target: the slot that recovery would not choose.
2. Writes the payload sectors of the target.
3. Flushes.
4. Writes the target's header sector. This is the commit point.
5. Flushes, then acknowledges the commit and resumes the task.

The good slot is never written during a commit. A crash before step 4 completes leaves the target with a header that fails its hash or no longer matches its payload, so it reads as invalid.

**Recovery.** Decode both slots. Choose the valid one with the higher epoch. If neither is valid, report it and start from epoch 0.

**Encoding.** Cells are serialized in ascending cell id order with no padding, no uninitialized bytes and no timestamps. That makes the encoding a function of the store, which determinism depends on.

## SPEC: Verus slot model

The model has two layers: an abstract disk of two slots where the invariants live, and a byte layer that must refine it.

This stub has not been run through Verus. Treat it as the intended shape, and expect syntax fixes on first verify.

```rust
use vstd::prelude::*;

verus! {

pub type CellId = nat;
pub type Value = Seq<u8>;
pub type Store = Map<CellId, Value>;
pub type Delta = Map<CellId, Value>;

/// Sequencing: a later write overrides an earlier one.
pub open spec fn apply(s: Store, d: Delta) -> Store {
    s.union_prefer_right(d)
}

/// Within-epoch landing is defined only for disjoint footprints.
pub open spec fn disjoint(a: Delta, b: Delta) -> bool {
    a.dom().disjoint(b.dom())
}

pub struct Checkpoint {
    pub epoch: nat,
    pub store: Store,
}

pub enum Slot {
    Valid(Checkpoint),
    Invalid,
}

pub enum Which { A, B }

pub struct Disk {
    pub a: Slot,
    pub b: Slot,
}

pub open spec fn get(d: Disk, w: Which) -> Slot {
    match w { Which::A => d.a, Which::B => d.b }
}

pub open spec fn other(w: Which) -> Which {
    match w { Which::A => Which::B, Which::B => Which::A }
}

/// The slot recovery chooses, if any.
pub open spec fn latest(d: Disk) -> Option<Which> {
    match (d.a, d.b) {
        (Slot::Valid(x), Slot::Valid(y)) =>
            Some(if x.epoch >= y.epoch { Which::A } else { Which::B }),
        (Slot::Valid(_), Slot::Invalid) => Some(Which::A),
        (Slot::Invalid, Slot::Valid(_)) => Some(Which::B),
        (Slot::Invalid, Slot::Invalid) => None,
    }
}

pub open spec fn recover(d: Disk) -> Option<Checkpoint> {
    match latest(d) {
        Some(w) => match get(d, w) {
            Slot::Valid(c) => Some(c),
            Slot::Invalid => None,
        },
        None => None,
    }
}

/// One device-visible step while committing `next` into target `t`.
/// A crash may stop the machine after any step.
pub open spec fn commit_step(
    pre: Disk, post: Disk, t: Which, next: Checkpoint,
) -> bool {
    // The good slot is never touched.
    &&& get(post, other(t)) == get(pre, other(t))
    // The target is either torn or fully committed.
    &&& (get(post, t) == Slot::Invalid || get(post, t) == Slot::Valid(next))
}

/// Spine lemma: covers invariants 1, 3 and epoch monotonicity.
proof fn commit_step_safe(
    pre: Disk, post: Disk, t: Which, next: Checkpoint, good: Checkpoint,
)
    requires
        get(pre, other(t)) == Slot::Valid(good),
        next.epoch > good.epoch,
        commit_step(pre, post, t, next),
    ensures
        get(post, other(t)) == Slot::Valid(good),
        recover(post) == Some(good) || recover(post) == Some(next),
        recover(post).unwrap().epoch >= good.epoch,
{
    // PROOF OBLIGATION: case split on t and on get(post, t).
}

// ---- Byte layer ----

/// Decoding of raw device bytes into the abstract disk.
/// Defined by the header layout; a slot is Valid only if both hashes check.
pub uninterp spec fn decode(bytes: Seq<u8>) -> Disk;

/// Canonical encoding. Being a spec function is what gives determinism.
pub uninterp spec fn encode(c: Checkpoint) -> Seq<u8>;

pub trait BlockDevice {
    spec fn view(&self) -> Seq<u8>;
    fn write_sector(&mut self, lba: Lba, data: &[u8; 512]) -> Result<(), DevError>;
    fn flush(&mut self) -> Result<(), DevError>;
}

/// Exec recovery refines the spec.
/// ensures: result's view == recover(decode(dev.view()))
pub fn recover_exec<D: BlockDevice>(dev: &D) -> Option<CheckpointImage>;

/// Exec commit: every intermediate device state satisfies commit_step,
/// and on Ok the final state has get(_, t) == Slot::Valid(next).
pub fn commit_exec<D: BlockDevice>(
    dev: &mut D, next: &CheckpointImage,
) -> Result<(), DevError>;

} // verus!
```

The `write_sector` contract carries the crash model: after a crash, the written sector holds old bytes, new bytes or garbage, and every other sector is unchanged.

## PROOF: invariants and lemma order

Five invariants, proved spine first. The abstract lemmas should be near-automatic; the byte-layer refinement is where the real work is.

| # | Invariant | Statement |
|---|---|---|
| I1 | Always one good slot | Every state reachable during a commit has a valid slot holding the pre-commit checkpoint or the new one. |
| I2 | Recovery is pure and maximal | `recover` is a function of the two slots and returns the valid checkpoint with the highest epoch. |
| I3 | No torn state | After any crash, `recover` returns exactly the pre-commit checkpoint or exactly the new one. |
| I4 | Bounded loss | The recovered epoch is at least the last acknowledged epoch, so at most N instructions of work are lost. |
| I5 | Determinism | Equal stores at equal epochs encode to equal bytes. |

Proof order:

1. `commit_step_safe`. The spine lemma in the stub. Gives I1 and I3 for a single step.
2. `recover_is_max`. For any disk, no valid slot has a higher epoch than the one `recover` returns. Gives I2.
3. `commit_trace_safe`. Induction over a sequence of steps, using lemma 1. Extends I1 and I3 to a whole commit with a crash anywhere.
4. `epochs_monotone`. Induction over a sequence of commits and crashes. The recovered epoch never decreases.
5. `ack_implies_durable`. Once `commit_exec` returns Ok, every later crash recovers an epoch at least that high. Gives I4, given that commits stop the task.
6. `encode_canonical`. `encode` depends only on the checkpoint value, and `decode` inverts it. Gives I5 at the storage layer.
7. `bytes_refine_slots`. A torn write at the byte layer, under the crash model, maps to a `commit_step` at the slot layer. This is the hard one and it leans on the hash assumption.

I5 at the whole-machine level also needs the kernel to be a deterministic function of state and instruction count. That part is tested in Milestone 0, not proved.

If lemma 7 fights back, treat it as a design smell and simplify the header layout before adding proof machinery.

## RED: failing tests first

Every test below is written and failing before any kernel code exists.

The harness reads the kernel's serial output. The kernel prints `TICK <counter>` as it counts, `COMMIT <epoch> <counter>` only after the final flush returns, and `RESUME <epoch> <counter>` or `NO VALID CHECKPOINT` at boot.

`COMMIT` epochs count up by one. The one exception follows a `# COMMIT FAILED` line: a commit that failed in its final flush may have left its checkpoint on the device, and the next `COMMIT` is then for the epoch after it. Each such line excuses one epoch and no more. On a device that was given no fault, a `# COMMIT FAILED` line is itself a failure of the test.

| Test | Kind | Asserts |
|---|---|---|
| Clean reboot | Happy path | After k commits and a clean stop, the next boot prints `RESUME` with the last `COMMIT` values and keeps counting. |
| Kill before first commit | Boundary | Boot prints `NO VALID CHECKPOINT` and starts at 0. This is the only legitimate zero. |
| Kill anywhere | Property (proptest) | Over a random schedule of kill times across many boots: each `RESUME` counter is at least the last `COMMIT` seen and at most the last `TICK` seen. |
| Epochs never regress | Property (proptest) | Across the same schedules, `RESUME` epochs are non-decreasing from boot to boot. |
| Torn target slot | Fault injection | Corrupt random sector ranges of the older slot in the image. Boot resumes from the newer slot, unchanged. |
| Damaged latest slot | Fault injection | Corrupt the newer slot's header or payload. Boot resumes from the older slot's epoch. |
| Both slots damaged | Fault injection | Boot prints `NO VALID CHECKPOINT`. It never resumes with invented values. |
| Slot codec model test | Property (proptest, host) | Drive the verified slot crate against a simulated device that tears writes at arbitrary byte offsets. Results match a plain-Rust oracle of `recover`. |
| Decoder fuzz | Fuzz (cargo-fuzz, host) | Arbitrary bytes never panic the decoder and never decode as valid with a failing hash. |
| Determinism | Property | Two runs from the same image with the same N produce byte-identical slots at epoch k. |
| Abandoned header reassembled | Regression (host) | Two commits in a row are cut in their header write, with every pair of tears. Recovery never returns the checkpoint of the first, abandoned commit. Found in review: a second header torn over the remnant of the first could complete it. |
| Multi-crash enumeration | Regression (host) | Every crash of a commit, started from every device image that an earlier crashed commit leaves, three levels deep, recovers the pre-commit checkpoint or the new one. |
| Retry without a reboot | Regression (host) | After a commit fails with a device error, a second commit without a reboot, cut anywhere, never loses the acknowledged checkpoint. Found in review: the retry planned on unflushed writes. |
| Failed commit | Fault injection | Every flush of the device fails for one boot (QEMU `blkdebug`). The kernel keeps counting, prints `# COMMIT FAILED` and no `COMMIT`, and leaves the checkpoint on the image unchanged. The next boot resumes from it. |
| Determinism across a reboot | Property | A run that stops cleanly at epoch 2 and is booted again to epoch 4 leaves the same image bytes as a run straight to epoch 4. |
| Determinism of a re-commit | Property | After damage to the newer slot, the kernel resumes from the older epoch and commits the lost epoch again with the very same bytes. |
| Golden digests | Property | The slots at epoch 4 match the digests committed in `crates/tardis-harness/tests/golden`, so two hosts can be compared without talking to each other. |
| One failed flush | Regression (fault injection) | Exactly one flush of a boot fails (QEMU `blkdebug`, counted with its states): the flush after the payload or the final flush of a commit. (The flush before a commit's first write has nothing to flush on a healthy device and QEMU does not pass it on; a failure of it is covered by the row "Failed commit", where every flush fails.) That commit is reported with `# COMMIT FAILED` and gets no `COMMIT`, least of all when the final flush is the one that failed; the commits after it are acknowledged in the same boot. Found in review: after a failed final flush the header was on the device, the kernel asked for the same epoch again, the slot protocol refused it (`EpochNotNewer`) at every later stop, and nothing was committed until a reboot. The same test is the only one that fails for a kernel that prints `COMMIT` before the final flush returned. |
| Headers wiped, first commit cut | Regression (fault injection, kill) | Both header sectors zeroed over the payloads of two acknowledged checkpoints, and a kill inside the very first commit before its commit point: the boot prints `NO VALID CHECKPOINT` and a `# ` line that says damaged and does not say blank. Found in review: such a device was reported as `# DISK UNCOMMITTED`, neither of the two words the contract asks for. |
| A boot that dies | Regression (harness, model machine) | A machine that leaves by itself without `HALT`, or prints `# PANIC`, fails the kill schedules, also when it printed no boot report. Found in review: the checkers skipped a boot without a report, so a kernel that died at boot after an acknowledged commit passed. |
| Unexplained fresh start | Property | In every boot of every schedule, `NO VALID CHECKPOINT` is followed, before the first `TICK`, by a `# ` line that says blank or damaged, and not both. |
| Kills meet commits | Property (harness) | Three kills in ten wait for the disk image to change before they fire, so they land inside a commit. Every schedule records where each kill found the image (between commits, before the commit point, after it and unacknowledged), and a run of 50 schedules or more fails if no kill landed inside a commit. Found in review: kills timed from serial lines missed the commits 92 times in 100, and a run could not tell. |
| Geometry that does not fit | Regression (host) | A device reporting 0 sectors per slot, or so many that byte offsets overflow, is refused by recovery and commit with an error, without arithmetic overflow. |
| Writes outside a commit | Regression (harness, write log) | Every write request to the image is recorded below the guest (QEMU `blklogwrites`). A boot killed before its first commit, whose image is byte-identical afterwards, has logged no write; a boot through one commit has logged writes, all inside the target slot. Found by `strace`: Limine's BIOS stage wrote sector 0 of the checkpoint disk, slot A's header, back with the bytes it read at every boot, a write the crash model does not contain and a comparison of image bytes cannot see. |
| Halt epoch skipped | Regression (fault injection) | The final flush of a commit fails (QEMU `blkdebug`) and the halt knob names the epoch of that commit, which is never acknowledged: the next `COMMIT` is for the epoch after it. The machine prints `HALT` at that commit, the first acknowledged one whose epoch is the knob's or later; so does a boot whose knob is below the epoch it resumed from. Found in review: the kernel compared the knob for equality, so after a skipped epoch it never halted and the boot ran into the harness timeout. |
| Spurious failed commit | Regression (harness, model machine) | A machine that prints `# COMMIT FAILED` on a device that was given no fault, and then commits two epochs further, fails the kill schedules; every boot of a scenario whose device has no fault fails on such a line. After failed commits the next `COMMIT` is at most one epoch further for each `# COMMIT FAILED` line since the last `COMMIT` or the boot report. Found in review: any such line allowed a forward jump of any size and no run on a healthy device forbade the line, so a kernel with invented failures and jumping epochs passed every QEMU test and the kill schedules. |

The kill-anywhere tests run QEMU with a write-through disk cache, so a completed flush in the guest is on the host image when the process dies.

Any bug found during the milestone gets its own regression test in this table before it is fixed.

## GREEN: minimal implementation

Three crates, with the verified core kept small and the kernel treated as glue around it.

| Crate | Role | Verified | Runs on |
|---|---|---|---|
| `tardis-slot` | Slot codec, `recover_exec`, `commit_exec`, the `BlockDevice` trait | Yes, Verus | `no_std`; host and kernel |
| `tardis-kernel` | Boot, serial, text output, block driver, checkpoint trigger, the counter task | No | `no_std`; QEMU |
| `tardis-harness` | QEMU launcher, kill scheduler, serial parser, image corrupter | No | `std`, Tokio |

Build order:

1. `tardis-slot` spec and proofs, lemmas 1 to 6.
2. Host tests for `tardis-slot` against the simulated tearing device, plus the decoder fuzz target.
3. `tardis-slot` exec code until proofs verify and host tests pass. Then lemma 7.
4. `tardis-harness` with the QEMU tests written and failing.
5. Kernel boot to a serial line, then the block driver behind `BlockDevice`.
6. The counter task, the checkpoint trigger and the stop-the-task commit.
7. Recovery at boot: restore the task's pages and saved context, then resume it.
8. Counter on the framebuffer. Serial stays the test oracle.

House rules apply:

- Newtypes for `Epoch`, `Lba`, `SlotId` and `CellId` in exec code. No raw integers across function boundaries.
- `thiserror` for `tardis-slot` errors, `anyhow` in the harness. No `unwrap()` outside tests.
- CI runs fmt, clippy with pedantic and nursery, Verus, tests, then coverage. Host crates hold 85% or better.
- An iai-callgrind benchmark on checkpoint encode, so the commit cost has a deterministic baseline from day one.

One harness caveat: the upper bound in the kill-anywhere test assumes serial output is not lost when QEMU is killed. If it proves flaky, keep the lower bound and the epoch property, and drop the upper bound.

## Open decisions

Seven choices, each with a recommendation. The chosen options are recorded in `docs/adr/`.

| Decision | Options | Recommendation |
|---|---|---|
| Architecture | x86_64 or riscv64 | x86_64. Any spare PC becomes a test machine, a framebuffer comes from the bootloader, and it suits a later Cranelift JIT. riscv64 has the cleaner boot if you would rather skip PC legacy. |
| Bootloader | Limine, the bootloader crate, or hand-rolled UEFI | Limine. It hands over a framebuffer and memory map and stays out of the way. |
| Block device | virtio-blk, NVMe, AHCI | virtio-blk. Smallest driver, and it has an explicit flush request. |
| Instruction-count source | QEMU's deterministic instruction counting with a timer, a hardware performance counter interrupt, or counted safe points in the task | Specify the trigger abstractly as N machine steps. Under QEMU, use its instruction-counting mode. Defer real hardware, where counter interrupts are known to be imprecise. |
| What a checkpoint captures | The counter cell only, or the task's pages plus its saved register context | Pages plus saved context. Otherwise the demo re-initializes a task instead of resuming one, which misses the point. |
| Full image or delta per commit | Write the whole store each time, or only changed cells | Full image. The store is a few pages, and it is the delta applied to the empty store. Incremental deltas arrive with retention. |
| Hash | CRC32C or a 256-bit hash such as BLAKE3 | A 256-bit hash. The proof assumes damaged bytes never validate, and a 32-bit checksum makes that assumption weak. |

The tool behavior in this table is from memory and was not checked against current documentation. Have an agent confirm QEMU's instruction-counting and disk-cache flags, and `no_std` support in the chosen hash crate, before work starts.

## Definition of done

Milestone 0 is done when every box below is ticked, with no TODO, FIXME or stub left in the three crates.

- [x] The seven open decisions are recorded in an ADR under `docs/adr/` (`docs/adr/0001-milestone-0-decisions.md`, sections 1 to 7 and the table "Decisions at a glance")
- [x] The Verus slot model verifies, with lemmas 1 to 7 proved and no `assume` (`scripts/verify.sh`, the full run: 168 items, 0 errors, and vstd 2,104; its guard finds no `assume` or `admit` in `crates/tardis-slot/src`. Lemmas 1 to 5 are in `proofs.rs`, 6 in `codec.rs`, 7 in `refine.rs`)
- [x] The three trusted assumptions are written as explicit axioms in one file (`crates/tardis-slot/src/axioms.rs`: two `axiom fn`, and the flush assumption as the contract `after_flush`; the guard of `scripts/verify.sh` refuses a trusted item in any other file. The same file holds the one `external_body` function, `hash_exec`, and its module documentation lists what else is trusted: the `BlockDevice` contract in `device.rs`, which the unverified virtio driver and the simulated device must keep)
- [x] Every test in the RED table exists and passes (`cargo test` and `cargo test -p tardis-kernel --lib` with the kernel under QEMU: 295 tests, 0 failed; the map from rows to tests is in `crates/tardis-harness/README.md`, section "The RED table rows", and for the host rows of the slot crate in `crates/tardis-slot/README.md`, section "Tests". The row "Decoder fuzz" is the box on the fuzz targets below)
- [x] The kill-anywhere property has run at least 1,000 kill schedules without a failure (`docs/evidence/kill-schedules-1000.log`: 1,000 schedules with distinct seeds, no failure; 1,986 kills, 337 inside a commit before its commit point, 56 after it and before the acknowledgement. Run with the sources of commit `1dc4d26`, whose checkers also refuse a `# COMMIT FAILED` line on a healthy device; the head of the log names the commit, the QEMU version and the command)
- [ ] The determinism test passes on two separate hosts (open for the branch head. `docs/evidence/determinism-two-hosts.md` records it for commit `3a35d7c`: the development container and GitHub's `ubuntu-24.04` runner, CI run 47740724469; both run QEMU 8.2.2. The commits after `3a35d7c` change the QEMU command line and are not on GitHub, so the second host has not run them. The golden digests did not change and the test passes on the first host at the head. Tick when a CI run on the pushed head shows `determinism::golden ... ok`, and name that run here)
- [x] The decoder fuzz target has run for an hour with no findings (`docs/evidence/fuzz-one-hour.md`, with the complete libFuzzer logs next to it: `decode_slot` 423,868,821 runs and `decode_slot_rehashed` 123,581,033 runs in 3,701 s each, no artifact; an earlier hour, whose logs were not kept, gave 416,223,780 and 116,914,984 runs)
- [ ] Host crates meet the coverage floor, and CI is green end to end (the floor is met: `docs/evidence/coverage.md`, `tardis-slot` 98.96% and `tardis-harness` 99.18% of lines. CI is open for the branch head: the last run on GitHub, 47740724469 at commit `3a35d7c`, was green, and the commits after it are not on GitHub. They change the QEMU command line, add QEMU tests and add a step to the workflow, so that run says nothing about them. Every command of the workflow's host job and `scripts/verify.sh` pass in the development container at the head. Tick when the run on the pushed head is green, and name that run here)
- [x] The iai-callgrind baseline for checkpoint encode is committed (`crates/tardis-slot/benches/encode.baseline.txt`; `cargo bench -p tardis-slot --bench encode` gives the same instruction counts, `docs/evidence/coverage.md`)
- [x] The counter is visible on the framebuffer and survives a pulled plug in a recorded demo (`docs/demo/`: `demo.gif`, four frames, both serial transcripts; killed after `COMMIT 42 399`, the next boot prints `RESUME 42 399` and shows `COUNTER: 399`. As a test: `display::the_screen_follows_the_counter_across_a_kill`)
- [x] `CLAUDE.md` and public API doc comments are written for all three crates (`CLAUDE.md` at the root and in each crate; `missing_docs` is a workspace lint and clippy runs with `-D warnings`; `RUSTDOCFLAGS="-D warnings" cargo doc --no-deps` passes for the host crates and for the kernel's target, and is a step of the CI workflow, which has not yet run with it)

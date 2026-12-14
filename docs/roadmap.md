# TardisOS roadmap

Status: **proposed.** Milestones 0 and 1 are done. This is the order proposed for the
rest. Each milestone gets its own design doc (`docs/milestone-N.md`) and ADR before it is
built, as Milestones 0 and 1 did; scope and order can change until that design doc is
approved. Each milestone and each hardening item has a tracking issue on GitHub, linked
below.

## Where the project stands

| Done | What it proved |
|---|---|
| Milestone 0 | A counter survives a power cut at any instant. Two ping-pong slots, verified (`tardis-slot`). |
| Milestone 1 | The last K epochs are retained, commits write only changed cells, a boot can resume any retained epoch (`tardis-epoch`). |

What the two design docs put out of scope, and so what is left: the path-to-cell
namespace, more than one task, retention policies other than "the last K", dirty tracking
by page-table bits, the std port and HolyRust, and real hardware.

The commandments of `docs/milestone-0.md` stand for every milestone below: no disk
format, ping-pong slots, cells not sectors, an instruction-count trigger, determinism as
a hard requirement, one address space in ring 0, HolyRust is real Rust. Where a milestone
would widen one of them, its section says so under "Open decisions".

## The order, and why

```mermaid
flowchart TD
    M0[M0: the counter survives the plug]:::done --> M1[M1: epochs and deltas]:::done
    M1 --> M2[M2: tasks in Rust, kernel calls]
    M2 --> M3[M3: the growing store]
    M3 --> M4[M4: the persistent heap]
    M4 --> M5[M5: names over cells]
    M4 --> M6[M6: more than one task]
    M5 --> M7[M7: input, and a shell]
    M6 --> M7
    M7 --> M8[M8: the std port]
    M8 --> M9[M9: code generation on the machine]
    M9 --> M10[M10: HolyRust on the machine]
    M3 --> M11[M11: real hardware]
    H[Hardening: open at any time]
    classDef done fill:#dfd,stroke:#494
```

- **Rust tasks and kernel calls come first** because today's task is hand-written
  assembly that may call nothing. Every later milestone needs a task that is compiled
  Rust and can ask the kernel for a service.
- **The store, then the heap.** Everything after them allocates: a namespace is a map
  in the heap, tasks need stacks, std needs an allocator. The store milestone also
  retires the largest risk Milestone 1 left, a root that grows as K x S.
- **Names and tasks are independent** of each other. Names are proposed first because
  they are the smaller step.
- **Input** is the first nondeterminism from outside the machine. It follows tasks
  because a shell is a second task, and comes before std because `stdin` needs it.
- **Real hardware** depends only on the geometry, which Milestone 3 settles (including
  whether the slots move off sector 0). It is listed last because it needs equipment
  and nothing else depends on it.

## Milestone 2: tasks written in Rust, and kernel calls

Tracking issue: [madmax983/TardisOS#5](https://github.com/madmax983/TardisOS/issues/5)

**Goal.** The task is compiled Rust, not hand-written assembly, and it can call the kernel through one deterministic interface. Every later milestone needs both: a heap is an allocator the task calls, a namespace is a service, a scheduler interrupts tasks.

**Demo.** The Milestone 1 table task, rewritten in Rust and built as its own program, is loaded into cells and runs. It asks the kernel for something small through the call interface (for example the current epoch). Kill and resume work as before, and two runs give byte-identical checkpoints.

**Spec, proof and scope.**
- Today's kernel rules say the task is position-independent assembly and that, while the task runs, no kernel service and no interrupt source exists (`crates/tardis-kernel/CLAUDE.md`). This milestone reopens those two rules on purpose and replaces them with stated ones.
- A loader that places a task's code and data in cells, so that the code is checkpointed like any other state.
- The call interface as a specification: what a call may read and write, that it is a function of the machine state alone, and how the instruction-count trigger accounts for instructions run in the kernel on the task's behalf (`task::RESUME_PATH` arithmetic).
- A checkpoint taken while no call is in progress, or a stated rule for one that is.

**Tests.**
- Golden digests re-blessed on purpose, with two-host determinism.
- The kill campaign of Milestone 1 against the Rust task.
- A model fault where a kernel call leaks boot-dependent state into the task must be caught.

**Open decisions.**
- How a task is built and linked (its own target or the kernel's, position-independent or loaded at a fixed address).
- The call mechanism: a plain function-pointer table (one address space, ring 0) or a trap.
- Whether kernel-side instructions count toward N.

**Depends on.** Milestone 1.

## Milestone 3: the growing store

Tracking issue: [madmax983/TardisOS#6](https://github.com/madmax983/TardisOS/issues/6)

**Goal.** The set of cells varies from epoch to epoch, and the root shares structure between epochs. Milestone 1 fixed the cell set and kept K flat maps, so the root grows as K x S (the first risk listed in `docs/milestone-1.md`).

**Demo.** A task creates and frees thousands of cells over many epochs. The plug is pulled; it resumes. A boot into the past shows the cell set as it was then. The serial log shows the root's size staying small while the store grows.

**Spec, proof and scope.**
- `delta_of`, `apply` and the retention lemmas of `tardis-epoch` restated for cells that are created and freed.
- A root that shares map structure between epochs, with the invariant that a retained epoch's map reads back whatever later epochs do. Changed cells are still found by comparing bytes.
- The space bound restated for live cells instead of a fixed S. Running out of arena becomes possible: it must be a refusal before the device is touched, never a half-written commit. The proved retention guarantee (the root holds the last K epochs that reached their commit point) is kept.
- Each map node is checked through a hash held by its parent, with no assumption that a hash identifies its block, as in Milestone 1.

**Tests.**
- Property tests of the map against the flat model; fuzz of the new root and node decoders.
- Kill campaign over a store that grows and shrinks; arena-full refusal; determinism of the live image.
- Benchmark: root bytes written per commit against store size.

**Open decisions.**
- **Map nodes as arena blocks widen "no disk format" a second time.** Milestone 1 already called its own widening "the decision to look at hardest". The owner must approve this one explicitly, or choose a design that keeps the whole map in the slot.
- The shape of the shared map (radix tree, B-tree, HAMT).
- **Decide the sector-0 question here, not in the hardware milestone.** Limine writes sector 0 of every disk the firmware lists, which is slot A's header. Moving the slots off sector 0 is a geometry change that alters every checkpoint; if it is to happen, it should happen with this milestone's geometry change so that the geometry changes once.
- Not open: cells stay one block each (ADR 0002 decision 4 rejected variable extents because they bring compaction), and an epoch is never dropped early to make room.

**Depends on.** Milestone 2.

## Milestone 4: the persistent heap

Tracking issue: [madmax983/TardisOS#7](https://github.com/madmax983/TardisOS/issues/7)

**Goal.** An allocator whose own state lives in cells, so that the heap is checkpointed like anything else, and a commit whose cost follows what changed.

**Demo.** A Rust task builds a linked structure of thousands of nodes with `alloc`. The plug is pulled; the structure is intact after resume, and as it was in the past after a boot into the past. A commit after a small change writes a handful of blocks out of thousands and takes time in proportion.

**Spec, proof and scope.**
- Part A, the allocator: its state is in cells; no two live objects overlap; free and allocate are functions of the heap state alone (determinism).
- Part B, dirty tracking, as an optimisation checked against Part A's byte comparison. The invariant is that the dirty set is a **superset** of `delta_of(parent, next)` (a store of the same value sets the dirty bit, and so do the kernel's own writes in restore), and the delta is found by comparing only the dirty pages. ADR 0002 decision 3 requires that the delta itself is unchanged.
- Clearing a dirty bit needs a TLB invalidation, or a later write may not set it again.

**Tests.**
- A model fault that drops a dirty page must be caught by comparison with the full byte delta.
- Kill campaign over the heap workload; golden digests; commit-cost benchmark, flat in the store size.
- Dirty-bit determinism is a property of QEMU's software page walker. Say so, and do not claim it for hardware.

**Open decisions.**
- Page-table dirty bits or write-protect faults.
- The allocator's design (size classes, free lists in cells).
- Whether a debug build keeps checking dirty tracking against the byte comparison on every commit.

**Depends on.** Milestone 3.

## Milestone 5: names over cells

Tracking issue: [madmax983/TardisOS#8](https://github.com/madmax983/TardisOS/issues/8)

**Goal.** The commandment "names over cells": a path-to-cell map that lives in the persistent heap. No disk format is added; the namespace is ordinary heap data.

**Demo.** The task writes values under names, the plug is pulled, the names are still there. A boot into the past shows a name with its old value. A name bound in a commit that was cut is absent, never half-bound.

**Spec, proof and scope.**
- The namespace as a map from paths to cell ids with `bind`, `lookup`, `unbind` and `list`.
- Invariants: every bound name refers to a live cell; the cell of a bound name is never freed; a lookup in epoch E answers from epoch E's map.
- The executable map refines the model.

**Tests.**
- Property tests against a model; fuzz of any byte encoding the map has.
- Kill campaign over a sequence of binds and unbinds (one task; concurrency arrives with the next milestone).
- A serial line through which the harness reads a name's value in any retained epoch.

**Open decisions.**
- Flat names or a hierarchy. The std port maps `std::fs` onto this namespace, and `create_dir` and `read_dir` need a hierarchy or an encoding of one: decide with that in mind.
- Whether a directory is a cell holding a map or the whole namespace is one structure.
- Garbage collection of unnamed cells, or explicit free.

**Depends on.** Milestone 4.

## Milestone 6: more than one task

Tracking issue: [madmax983/TardisOS#9](https://github.com/madmax983/TardisOS/issues/9)

**Goal.** Several tasks in one address space, scheduled deterministically, checkpointed as one consistent cut.

**Demo.** A producer and a consumer share a queue in the heap. Pull the plug anywhere; after resume the two agree on the queue (nothing lost, nothing consumed twice). Two runs from the same state give byte-identical checkpoints.

**Spec, proof and scope.**
- The scheduler as a state machine whose only clock is instruction counts: the interleaving is a function of the starting state and the time slice.
- A checkpoint is taken where every task's context is saved; resume restores all of them or none. A checkpoint never holds one task's state from before a shared write and another's from after it.
- No per-task containment is claimed: with one address space in ring 0 a faulting task may already have written another's cells. The checkable property is that a fault stops the commit, and the machine resumes from the last acknowledged epoch.

**Tests.**
- Determinism with several tasks (golden digests).
- Kill campaign with the producer and consumer checker.
- A model fault that checkpoints tasks at different instants must be caught; a task fault must lead to no commit.

**Open decisions.**
- Pre-emption by the instruction-count trigger, or cooperative yields only.
- One time slice or one per task.
- Spawning and exiting tasks, and where stacks come from.

**Depends on.** Milestone 4. Independent of Milestone 5; the two can be built in either order.

## Milestone 7: input, and a shell

Tracking issue: [madmax983/TardisOS#10](https://github.com/madmax983/TardisOS/issues/10)

**Goal.** Bytes from outside reach tasks without breaking determinism or durability, and a small shell uses them to drive the namespace.

**Demo.** Type at a prompt: bind a name, list names, read a name as of an earlier epoch. Pull the plug mid-session; after resume every input the machine acknowledged is there, once. Feed the recorded input log to a fresh boot of the same starting image and get byte-identical checkpoints.

**Spec, proof and scope.**
- Input is the first nondeterminism from outside. It is taken only at the trigger (polled at a checkpoint or time-slice boundary), never by an asynchronous interrupt, and recorded in checkpointed state with its instruction-count stamp before a task sees it.
- Determinism restated: the same starting state, the same N **and the same input log** give identical checkpoints.
- An acknowledgement line (in the style of `INPUT <seq>` after the commit that contains it), so that the harness can judge "never lost after the acknowledgement, never applied twice". Input received but not yet committed is lost by a crash, and the sender must be able to tell.
- A kernel replay mode that reads an input log (through `fw_cfg`) and injects each entry at its stamp. This is the determinism test. QEMU's own record/replay is not used: it needs `blkreplay` on the disk, which conflicts with the pinned drive line and the kill harness, and under `-icount` the arrival time of live chardev input depends on the host.

**Tests.**
- Record on one run, replay on another, compare byte for byte.
- Kills between an input's arrival and the next commit.
- COM1 stays the test oracle with its line contract; the shell talks on a second UART (COM2) or the contract is extended explicitly.

**Open decisions.**
- Whether output is journaled too, so that a resumed machine does not print twice.
- COM2 or an extended COM1 contract.
- The shell's command set; keyboard and framebuffer console now or later.

**Depends on.** Milestones 5 and 6.

## Milestone 8: the std port

Tracking issue: [madmax983/TardisOS#11](https://github.com/madmax983/TardisOS/issues/11)

**Goal.** "HolyRust is real Rust": ordinary Rust programs that use `std` build for a TardisOS target and run as tasks.

**Demo.** An unmodified small program using `Vec`, `String`, `std::fs` and `println!` is built on the host for the TardisOS target, loaded, and run. Its files are names in the namespace. Pull the plug while it runs; it continues.

**Spec, proof and scope.**
- Part A: the target, the loader, `alloc` on the persistent heap and `io` over the input layer. Gate: `println!` and `Vec` programs from a fixed list.
- Part B: `fs` over the namespace. Gate: a fixed list of file programs, run under the kill campaign with the namespace checker.
- Part C: `thread` over tasks, and `time`. Gate: a fixed list again.
- A stated answer for what is absent (`net`, `process`).
- A std backend for a new OS lives inside std (`library/std/src/sys`), so this needs a patched std: a fork, or a tier-3 target sent upstream, built with nightly `-Zbuild-std` and a target JSON. The nightly dependency is part of the decision.

**Tests.**
- Each part's gate is a named list of programs or std tests, written into the design doc before the part is built.
- Determinism of a std program; kill campaign over file writes.

**Open decisions.**
- Fork of std or an upstream tier-3 target.
- Panics: abort, or unwinding inside ring 0.
- What `Instant` and `SystemTime` mean when time is an instruction count and a boot can go into the past.
- Whether loaded code is checkpointed in cells (Milestone 2 says yes for tasks; confirm for std programs).

**Depends on.** Milestones 5, 6 and 7.

## Milestone 9: code generation on the machine

Tracking issue: [madmax983/TardisOS#12](https://github.com/madmax983/TardisOS/issues/12)

**Goal.** Machine code is generated inside TardisOS and lives in named cells.

**Demo.** At the shell, define a function from a small hand-built intermediate form, run it, redefine it, run it again. Pull the plug; the definition is still there. Boot into the past; the old definition is back. Generating the same function twice gives the same bytes.

**Spec, proof and scope.**
- `cranelift-codegen` running inside TardisOS, emitting into cells, with an in-system loader. `cranelift-jit` and `cranelift-module` are not usable as they are: they rely on OS memory mapping.
- Check first what `cranelift-codegen` needs from its platform (its `no_std` state, or std from Milestone 8). This is a spike to do before the design doc is written.
- Code generation must be deterministic, or generated code must be treated as recorded input. The determinism commandment decides which.

**Tests.**
- Golden bytes for generated functions on two hosts.
- Kill campaign across define, run and redefine.

**Open decisions.**
- Cranelift or a simpler code generator first.
- How generated code is named, versioned and freed.

**Depends on.** Milestone 8 (or Milestone 7 if the code generator can run without std).

## Milestone 10: HolyRust on the machine

Tracking issue: [madmax983/TardisOS#13](https://github.com/madmax983/TardisOS/issues/13)

**Goal.** Rust source is compiled and run inside TardisOS, with no host in the loop.

**Demo.** At the shell, type a Rust function, run it, change it, run it again. Pull the plug; it is still there.

**Spec, proof and scope.**
- The front end is the hard part and gets its own design doc: port rustc itself, start with an interpreter or a subset, or keep the front end on the host for a while and generate only the last stage on the machine.
- Whatever is chosen must keep "HolyRust is real Rust": no dialect that real Rust tools reject.

**Tests.**
- Defined by the design doc; at least a fixed list of programs that must compile and run in the system, and the kill campaign across an edit and run session.

**Open decisions.**
- Which front end.
- Whether compilation is deterministic enough to fall under the determinism commandment, or its output is recorded input.

**Depends on.** Milestone 9.

## Milestone 11: real hardware

Tracking issue: [madmax983/TardisOS#14](https://github.com/madmax983/TardisOS/issues/14)

**Goal.** The Milestone 0 demo on a physical PC: pull the actual plug.

**Demo.** A recorded run on a spare PC with its power on a timed switch: N real power cuts, and no acknowledged epoch is ever lost.

**Spec, proof and scope.**
- Part A, boot and a disk driver. A bootloader that does not write the checkpoint disk, or slots off sector 0 (decided in Milestone 3). A driver for a real disk class (AHCI or NVMe).
- Part B, the rig and the campaign. A power switch the harness drives, and a harness mode for it. The pass criterion is a number: N power cuts with no acknowledged epoch lost.
- This closes what ADR 0001 lists as trusted or not verified for hardware: the first two device assumptions in `tardis-slot/src/axioms.rs` (a crash spares sectors that were not being written; a flush makes writes durable) are facts about QEMU's device today, and the read-after-a-failed-request contract that recovery relies on was tried only with `blkdebug`. The third assumption is about the hash and does not depend on the device.
- Hardware is held to durability only. Performance-counter overflow interrupts skid, so the instant of a checkpoint, and with it the register bytes, is not reproducible. Byte-for-byte determinism stays a claim about the reference machine unless counted safe points are adopted (ADR 0001 rejected both "for now").

**Tests.**
- The campaign itself, and fault evidence for the driver's flush and failed-request behaviour.

**Open decisions.**
- UEFI or BIOS.
- Which disk class and which machine.
- The checkpoint trigger on hardware: a performance counter with skid, or counted safe points.

**Depends on.** Milestone 3 for the geometry. Part A can start any time after that; the milestone is listed last because it needs equipment and nothing else depends on it.

## Hardening, open at any time

Small items that do not wait for a milestone:

- Run the kill-campaign CI job on GitHub: [madmax983/TardisOS#15](https://github.com/madmax983/TardisOS/issues/15)
- Check determinism on a second QEMU version and CPU vendor: [madmax983/TardisOS#16](https://github.com/madmax983/TardisOS/issues/16)
- Check that the firmware leaves the checkpoint disk alone on other firmware: [madmax983/TardisOS#17](https://github.com/madmax983/TardisOS/issues/17)
- Test durability across a host crash: [madmax983/TardisOS#18](https://github.com/madmax983/TardisOS/issues/18)
- Retention policies other than the last K: [madmax983/TardisOS#19](https://github.com/madmax983/TardisOS/issues/19)
- Decide whether to survive bit rot in a block every epoch shares: [madmax983/TardisOS#20](https://github.com/madmax983/TardisOS/issues/20)
- Find out why tardis-slot coverage sometimes prints a low total: [madmax983/TardisOS#21](https://github.com/madmax983/TardisOS/issues/21)
- Cover the result parser of verify.sh in the guard test: [madmax983/TardisOS#22](https://github.com/madmax983/TardisOS/issues/22)
- Give the tardis-epoch decoder fuzzers a better corpus: [madmax983/TardisOS#23](https://github.com/madmax983/TardisOS/issues/23)

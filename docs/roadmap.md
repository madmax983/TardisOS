# TardisOS roadmap

Status: **proposed.** Milestones 0 and 1 are done. This is the order proposed for the
rest; each milestone gets its own design doc (`docs/milestone-N.md`) and ADR before it is
built, as Milestones 0 and 1 did. The order and the scope of each milestone can change
until its design doc is approved. The tracking issues on GitHub carry the same content.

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
a hard requirement, one address space in ring 0, HolyRust is real Rust.

## The order, and why

```mermaid
flowchart TD
    M0[M0: the counter survives the plug]:::done --> M1[M1: epochs and deltas]:::done
    M1 --> M2[M2: the persistent heap]
    M2 --> M3[M3: names over cells]
    M2 --> M4[M4: more than one task]
    M3 --> M5[M5: input, and a shell]
    M4 --> M5
    M5 --> M6[M6: the std port]
    M6 --> M7[M7: HolyRust on the machine]
    M2 --> M8[M8: real hardware]
    H[Hardening: open at any time]
    classDef done fill:#dfd,stroke:#494
```

- **The heap comes first** because everything after it allocates: a namespace is a map
  in the heap, tasks need stacks and state of varying size, std needs an allocator.
  It also retires the largest risk Milestone 1 left: the root grows as K × S, and
  finding changed cells by comparing every byte is linear in the store.
- **Names and tasks are independent** of each other and can be built in either order.
  Names are proposed first because they are the smaller step and give later milestones
  something to show.
- **Input** is the first source of nondeterminism from outside the machine. It comes
  after tasks because a shell is a second task, and before std because std's `stdin`
  needs it.
- **Real hardware** depends only on the heap milestone's geometry settling down. It is
  placed last because it needs equipment and none of the other milestones need it, but
  it can be started any time after Milestone 2.

## Milestone 2: the persistent heap

**Goal.** The task's state is a heap of many cells that grows and shrinks, not a fixed
table. A commit costs time and space in proportion to what changed.

**Demo.** A task builds a linked structure of thousands of nodes, the plug is pulled,
and it resumes with the structure intact; a boot into the past shows the structure as it
was then. The serial log shows a commit after a small change writing a handful of blocks
out of thousands.

**Spec and proof.**
- The cell-id set varies between epochs: cells are created and freed. Milestone 1 fixed
  the set; `delta_of`, `apply` and the retention lemmas are restated for it.
- The root shares structure between epochs (a tree of map nodes in the arena, not K flat
  maps), with the invariant that a retained epoch's map reads back whatever later
  epochs do. The space bound is restated for live cells, not a fixed S.
- An allocator whose state is itself in cells, so that it is checkpointed like anything
  else, with the invariant that no two live objects overlap.
- Running out of arena is now possible. It must be a refusal before the device is
  touched, never a half-written commit.

**Tests.** Dirty tracking by page-table dirty bits checked against the byte comparison
(the two must agree on every commit; a model fault that under-reports must be caught).
Kill campaign over a growing and shrinking heap. Determinism of the live image.
Benchmark: commit cost against the number of changed cells, flat in the store size.

**Open decisions.** Page-table dirty bits or write-protect faults; the shape of the
shared map (radix tree, B-tree, HAMT); block size and whether cells may span blocks;
what the kernel does when the arena is full (refuse the commit and halt, or drop the
oldest epoch early).

## Milestone 3: names over cells

**Goal.** The commandment "names over cells": a path-to-cell map that lives in the
persistent heap. No disk format is added; the namespace is ordinary heap data.

**Demo.** The task writes values under names, the plug is pulled, the names are still
there. A boot into the past shows a name with its old value. A name bound in a commit
that was cut is absent, never half-bound.

**Spec and proof.** The namespace as a map from paths to cell ids with `bind`, `lookup`,
`unbind`, `list`. Invariants: every bound name refers to a live cell; the cell of a
bound name is never freed; a lookup in epoch E answers from epoch E's map. The executable
map refines the model.

**Tests.** Property tests of the map against a model; kill campaign with concurrent
binds; `RETAIN` extended or a new serial line so the harness can read a name's value in
any retained epoch; fuzz of whatever byte encoding the map has.

**Open decisions.** Flat names or a hierarchy; whether a directory is a cell holding a
map or the map is one structure; per-name history queries ("this name in epoch E") as a
kernel service or left to booting into the past; garbage collection of unnamed cells
or explicit free.

## Milestone 4: more than one task

**Goal.** Several tasks in one address space, scheduled deterministically, checkpointed
as one consistent cut.

**Demo.** Two tasks, a producer and a consumer sharing a queue in the heap. Pull the
plug anywhere; after resume the two agree on the queue (nothing lost, nothing consumed
twice). Two runs from the same state give byte-identical checkpoints.

**Spec and proof.** The scheduler as a state machine whose only clock is instruction
counts: the interleaving is a function of the starting state and the time slice. A
checkpoint is taken at a point where every task's context is saved, and resume restores
all of them or none. Invariant: a checkpoint never holds one task's state from before a
shared write and another's from after it.

**Tests.** Determinism with several tasks (golden digests); kill campaign with the
producer and consumer checker; a model fault that checkpoints tasks at different instants
must be caught; a task that faults does not take the others' state with it past a
commit.

**Open decisions.** Pre-emption by the instruction-count trigger or cooperative yields
only; one time slice or per-task; what happens to a task that faults (ring 0, one
address space: there is no isolation to fall back on); spawning and exiting tasks, and
where their stacks come from.

## Milestone 5: input, and a shell

**Goal.** Bytes from outside (serial, then the keyboard) reach tasks without breaking
determinism or durability, and a small shell uses them to drive the namespace.

**Demo.** Type at a prompt: bind a name, list names, read a name as of an earlier epoch.
Pull the plug mid-line; after resume the committed part of the session is there. Replay
the recorded input against the same starting image and get byte-identical checkpoints.

**Spec and proof.** Input enters at instruction-count stamps and is recorded in the
checkpointed state before a task sees it. Determinism is restated: same starting state,
same N **and the same input log** give identical checkpoints. An input acknowledged to
a task is in the checkpoint that contains its effect.

**Tests.** Record and replay, compared byte for byte; kills between an input's arrival
and the next commit (the input is either wholly in the past of the resumed state or
not there, and never applied twice); the harness scripts the serial side.

**Open decisions.** Where the stamp comes from under QEMU (`icount` makes arrival times
reproducible only with record/replay); whether output is also journaled (so that a
resumed machine does not print twice); the shell's command set.

## Milestone 6: the std port

**Goal.** "HolyRust is real Rust": ordinary Rust programs that use `std` build for a
TardisOS target and run as tasks.

**Demo.** An unmodified small program using `Vec`, `String`, `std::fs` and `println!`
is built on the host for the TardisOS target, loaded, and run. Its files are names in
the namespace. Pull the plug while it runs; it continues.

**Scope.** A target specification; the std platform layer: allocation on the persistent
heap, `fs` over the namespace, `io` over the serial and input layer, `time` from the
instruction count, `thread` over tasks, and a stated answer for what is absent (`net`,
`process`). A loader that places a program's code and data in cells.

**Tests.** The parts of the std test suite that apply; determinism of a std program;
kill campaign over a program doing file writes, with the namespace checker of
Milestone 3.

**Open decisions.** Maintain a fork of std or a platform layer out of tree with
`build-std`; panics (abort, or unwind inside ring 0); whether loaded code is itself
checkpointed in cells (then a program survives the plug without being loaded again)
or loaded fresh; what `Instant` and `SystemTime` mean when time is an instruction count
and a boot can go into the past.

## Milestone 7: HolyRust on the machine

**Goal.** Rust is compiled and run inside TardisOS: source in, running code out, with
no host in the loop.

**Demo.** At the shell, type a Rust function, run it, change it, run it again. Pull the
plug; the definitions are still there. Boot into the past; the old definition is back.

**Scope.** A code generator in the system (ADR 0001 chose x86_64 partly because "it
suits a later Cranelift JIT"); compiled code lives in cells and is named; a front end.
This milestone is large and its design doc should split it: first Cranelift running in
the kernel on IR built by hand, then a front end.

**Open decisions.** The front end is the hard one: port rustc itself, use an
interpreter for a subset first, or compile on the host and JIT only the last stage.
Whether compilation is deterministic enough to keep the determinism commandment for
compiled code, or whether compiled code is treated as input.

## Milestone 8: real hardware

**Goal.** The Milestone 0 demo on a physical PC: pull the actual plug.

**Demo.** A recorded run on a spare PC with a power switch on a timer: hundreds of
real power cuts, every boot resumes a committed epoch.

**Scope.** This closes the items ADR 0001 lists as trusted or not verified:
- The bootloader writes sector 0 of every disk the firmware lists, which is slot A's
  header. Use a bootloader that does not write, or move the slots off sector 0.
- A driver for a real disk (AHCI or NVMe), and evidence about what its flush guarantees.
  The three device assumptions in `tardis-slot/src/axioms.rs` are claims about QEMU
  today.
- The checkpoint trigger: the instruction count comes from a performance counter on
  hardware, and its determinism there is an open question (ADR 0001 rejected
  performance-counter interrupts "for now").
- A rig that cuts power at scheduled instants and a harness mode that drives it.

**Open decisions.** UEFI or BIOS; which disk class; whether byte-for-byte determinism is
claimed on hardware or only on the reference machine, with hardware held to durability
alone.

## Hardening, open at any time

Small items that do not wait for a milestone:

- Run the hand-started `kill-campaign` CI job on GitHub. It has been skipped in every
  run so far.
- Determinism on a second QEMU version and a second CPU vendor. Both hosts so far run
  QEMU 8.2.2 from the same Ubuntu package.
- Durability across a host crash or host power loss, not only a QEMU process kill.
- Retention policies other than "the last K": pinned epochs, and a thinning policy that
  keeps a sparse deep history. Milestone 1 made the policy one pure function so that it
  can be swapped.
- Bit rot in a block every epoch shares is reported but not survived (ADR 0002,
  decision 9). Decide whether to mirror such blocks.
- `cargo llvm-cov` for `tardis-slot` has twice printed a low total when run next to
  other jobs and the right one when run alone. Find out why.
- `scripts/test-verify-guard.sh` does not cover the result parser of `verify.sh`, which
  is how coloured Cargo output broke CI once.
- Fuzzing found no new coverage in its hour on the `tardis-epoch` decoders. Seed the
  corpus with valid roots, or write a structure-aware fuzzer.

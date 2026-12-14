# ADR 0002: Milestone 1 decisions

- **Status:** Accepted
- **Date:** 2026-12-14
- **Scope:** Milestone 1, "The Counter That Remembers" ([design doc](../milestone-1.md))

## Context

The Milestone 1 design keeps the last K committed states across a pulled plug, and a
commit writes only the cells that changed. It left nine choices open, each with a
recommendation. The owner chose the recommended option for all nine. This ADR records
each choice, the options that were rejected and why, and the commit protocol that follows
from them.

The commandments of Milestone 0 and the decisions of
[ADR 0001](0001-milestone-0-decisions.md) are not reopened, with one exception that is
made on purpose: the device model of `tardis-slot` learns that the device is longer than
two slots (decision 8). The slot header, the slot commit protocol and the three trusted
assumptions stay as they are.

Nothing in this record was measured. Unlike ADR 0001, no tool fact is new here: the
toolchain, QEMU flags and device of Milestone 0 carry over unchanged.

## Decisions at a glance

| # | Decision | Chosen |
|---|---|---|
| 1 | Where older epochs live | Roots in the two slots, plus an arena of shared cell blocks with no metadata |
| 2 | Retention policy | The last K committed epochs, K = 8 by default, fixed at build time |
| 3 | How a changed cell is found | Compare bytes with a copy of the parent store in kernel memory |
| 4 | Block size | One cell is one 4 KiB page in one block |
| 5 | A commit after a boot into the past | A new epoch above all others, with the old one as its parent |
| 6 | A block of the wanted epoch fails its hash | Resume the newest whole epoch, loudly; a boot that named its epoch reports and halts |
| 7 | Workload | The counter with a table of past values |
| 8 | Where the verified code lives | A new crate `tardis-epoch` over `tardis-slot`, whose device model covers the whole device |
| 9 | Damage to a block that every epoch shares | Accept it and report it; no mirroring in this milestone |

## Device layout

Slot A, slot B, then the arena: fixed-size blocks to the end of the device. A block holds
one cell value and nothing else. Which blocks are in use is a pure function of the root in
a slot; nothing about the arena is stored anywhere else.

```mermaid
flowchart LR
    subgraph Device
        direction LR
        A["Slot A<br/>header + root<br/>(LBA 0)"]
        B["Slot B<br/>header + root<br/>(LBA slot_sectors)"]
        subgraph Arena["Arena (LBA 2 x slot_sectors to the end)"]
            direction LR
            b0[block 0]
            b1[block 1]
            b2[block 2]
            bn[block ...]
        end
    end
    B -- "epoch e: cell 3" --> b2
    B -- "epoch e-1: cell 3" --> b0
    A -- "epoch e-1: cell 3" --> b0
    B -- "epochs e, e-1: cell 7" --> b1
    A -- "epoch e-1: cell 7" --> b1
```

A root is a `tardis-slot` checkpoint, encoded and committed exactly as in Milestone 0: its
epoch is the newest epoch, and it has one cell per retained epoch, with the epoch as cell
id and the serialized entry (epoch, parent epoch, and for each cell id its block number,
value length and value hash) as the value. Two epochs that hold the same value for a cell
refer to the same block; that sharing is all of "incremental".

## The commit protocol

The slot commit of Milestone 0 is the only commit point and is used unchanged as the last
step. Before it, the delta's blocks are written into blocks that are free in the durable
good root, and flushed.

1. Read the good root from the device: the one recovery would return now.
2. Flush. After this the good root is durable, whatever an earlier failed commit left
   pending.
3. Compute the delta against the parent epoch, by comparing bytes.
4. Build the new root: the retained epochs of the good root, minus those the retention
   policy drops, plus the new epoch.
5. Allocate blocks for the delta from the blocks that are free in the good root: the
   lowest-numbered free blocks, in ascending cell id order.
6. Write those blocks.
7. Flush.
8. Commit the new root with `tardis-slot`'s slot protocol (`commit_exec`). Its header
   write is the commit point; its last flush is what the acknowledgement waits for.

```mermaid
sequenceDiagram
    participant T as Task
    participant K as Kernel
    participant E as tardis-epoch
    participant S as tardis-slot
    participant D as Block device
    Note over T,K: N machine steps have elapsed
    K->>T: stop, save register context
    K->>E: commit(store, resumed epoch)
    E->>S: recover_exec
    S->>D: read both slots
    S-->>E: good root
    E->>D: flush
    D-->>E: done
    Note right of D: the good root is durable,<br/>also after an earlier failed commit
    E->>E: delta = cells whose bytes differ from the parent
    E->>E: new root = retained epochs - dropped + new epoch
    E->>E: allocate from blocks free in the good root
    E->>D: write delta blocks
    Note right of D: crash here: the good root and<br/>every block it refers to are untouched
    E->>D: flush
    D-->>E: done
    E->>S: commit_exec(new root)
    S->>D: flush, zero header, payload, flush, header, flush
    Note right of D: header write is the commit point;<br/>the slot commit writes no arena sector
    S-->>E: Ok
    E-->>K: Ok
    K->>K: acknowledge, print COMMIT epoch counter
    K->>T: re-arm the trigger, resume
```

Step 5 keeps the fallback whole: every block a commit writes is free in the durable root
before it, so the root in the other slot never loses a block, however old it is. The slot
commit in step 8 writes only its target slot, so it cannot touch a block either; that is
the frame `tardis-slot` exports for this milestone (decision 8).

Steps 1 and 2 are the Milestone 0 lesson "retry without a reboot", again. Without them a
commit after a failed final flush would plan on a root that exists only in pending writes,
free the blocks of that root's dropped epoch, write over them, and a crash would then bring
back the older root with its oldest epoch destroyed.

Recovery runs `recover_exec` unchanged, picks the newest epoch or the one the boot asked
for, and reads that epoch's blocks, checking each against its hash.

## 1. Where older epochs live: roots in the slots, an arena of shared blocks

**Chosen:** (a) the two slots hold roots, and an arena after them holds cell blocks shared
between epochs. **Rejected:** (b) a ring of K full-image slots with no deltas; (c) a chain
of delta records.

**Rationale.** (a) is the only option that gives both retention and incremental writes
without a log. (b) needs almost no new proof, but every commit still writes the whole store
and the device holds K full copies. (c) is an append-only log, which needs compaction, which
the commandments forbid.

**Consequences.**

- "Two slots and nothing else" becomes "two slots and an arena with no metadata". There is
  still no superblock, no journal, no free list on disk and no fsck: the free set is
  computed in memory from the root.
- The arena is not a log. A block is rewritten in place once no retained epoch refers to
  it. Compaction never exists.
- Determinism is a claim about the live image: the root and the bytes of every block it
  refers to. Free blocks may hold stale bytes of abandoned commits and are not part of it.

## 2. Retention: the last K

**Chosen:** the last K committed epochs, K = 8 by default, set at build time with
`TARDIS_K`. **Rejected:** thinning that keeps older epochs at growing distances.

**Rationale.** The policy is one pure function from the old retained set and the new epoch
to the new retained set. Thinning is a swap of that function later, with no format change.

**Consequences.** An epoch that reached its commit point and was never acknowledged takes a
place in the K (invariant J4 of the design doc). Space is bounded: with S cells, a geometry
is accepted only if the arena has at least (K + 1) x S blocks and a slot holds a root of K
maps of S cells, so a commit never fails for space. Both halves are proved: the arena half
by lemma 2 (`alloc_is_free_and_total`), the slot half by `planner::lemma_checkpoint_fits_slot`,
which gives `commit_epoch` the postcondition that it never returns `SlotError::TooLarge`.

## 3. How a changed cell is found: compare bytes

**Chosen:** compare each cell with a copy of the parent store kept in kernel memory.
**Rejected:** comparing hashes; page-table dirty bits; write-protect faults.

**Rationale.** The delta is then exactly `delta_of(parent, next)`, a function of the two
stores and not of how the task happened to write. Comparing hashes would need the
assumption that a hash identifies its block, which Milestone 0 refused to make and this
milestone refuses too. Dirty bits and write protection are later optimisations that must
produce the same delta.

**Consequences.** One copy of the store in RAM. No new trusted assumption: the proofs get
"a retained block holds its value" from framing (nothing wrote it), never from its hash.

## 4. Block size: one page, one block

**Chosen:** one cell is one 4 KiB page in one arena block. **Rejected:** variable extents.

**Rationale.** Variable extents bring fragmentation, and with it the compaction the
commandments forbid. Fixed blocks make allocation a pure choice of the lowest free numbers.

## 5. A commit after a boot into the past: a new epoch with a parent

**Chosen:** the next commit after a boot into retained epoch E gets an epoch one past the
newest in the root, with parent E. **Rejected:** refusing to commit (a read-only past);
dropping the epochs after E.

**Rationale.** Epoch numbers then never go backwards and never repeat, which Milestone 0
proved and tests, and nothing is destroyed by looking at the past. History is a line in its
numbering and a tree in its parents. The epochs after E age out like any other.

**Consequences.** Three serial properties of Milestone 0 are restated in the design doc
("Contract between kernel and harness"): the newest epoch on the device never regresses;
the resumed counter is the one the resumed epoch's `COMMIT` announced; the first `COMMIT`
after a boot into E may jump from E to one past the newest.

## 6. A damaged block in the wanted epoch: the newest whole epoch, loudly

**Chosen:** resume the newest epoch whose blocks all verify, and report every epoch
skipped. A boot that named its epoch gets no substitute: it reports and halts. No epoch
whole: `NO VALID CHECKPOINT` and `damaged`. **Rejected:** refusing to boot whenever a block
fails.

**Rationale.** A damaged block affects exactly the epochs that refer to it. Falling back to
an older whole epoch is what Milestone 0 did with a damaged slot, and a boot that asked for
a specific epoch must not be handed a different one in silence.

**Consequences.** A new comment line, `# DAMAGED BLOCK ...`, for a block that fails its
hash.

## 7. Workload: the counter with a table of past values

**Chosen:** the task keeps a table of past counter values, a few dozen pages of which each
epoch touches one or two. **Rejected:** the bare counter.

**Rationale.** The counter alone dirties every page it owns at every tick, so every delta
would be the whole store and "incremental" would never be exercised under QEMU.

**Consequences.** The task's code and region layout change, so every checkpoint byte
changes and the golden digests are written again, on purpose, in build step 6.

## 8. Where the verified code lives: a new crate over a widened `tardis-slot`

**Chosen:** a new crate `tardis-epoch` (root, delta, allocator, commit and recovery),
verified and `no_std`, over `tardis-slot` and its `BlockDevice`. `tardis-slot`'s device
model is widened to the whole device. **Rejected:** everything inside `tardis-slot`.

**Rationale.** `tardis-slot` cannot stay untouched: its model has no sector past slot B.
The change is confined to the geometry and the device axioms, its proofs are run again, and
then they are used as lemmas by `tardis-epoch`.

**Consequences, for `tardis-slot`.**

- `Geometry` and the ghost device state gain an arena length in sectors. An arena of
  length 0 is valid and behaves exactly as Milestone 0.
- `DevState::sectors()` covers both slots and the arena. The crash axioms (a crash damages
  only sectors being written; a flush makes writes durable; the device contract after a
  failed write) range over the whole device. `BlockDevice` reads and writes accept arena
  LBAs.
- The exported frame: the slot commit and recovery write no arena sector, and their results
  do not depend on arena contents.
- The slot protocol, the header format and the three trusted assumptions do not change, and
  neither do checkpoint bytes.

## 9. Damage to a block that every epoch shares: accept and report

**Chosen:** accept it and report it, for this milestone. **Rejected:** writing every block
twice (a mirrored arena).

**This is a real step down from Milestone 0, stated openly.** Milestone 0 survived any
damage to one slot, because each slot held a full image. Here a cell that never changes
lives in one block that every epoch of both roots shares. Damage to that one block (bit
rot, a misdirected write, anything outside the crash model) leaves no whole epoch, and the
boot says `NO VALID CHECKPOINT` and `damaged`.

**Rationale.** Such damage is outside the crash model of both milestones; Milestone 0's
tolerance of it was a side effect of full images, not a designed property. Mirroring
doubles the arena and the block writes. It can come later without a format change to the
root beyond a second block number per cell.

**Consequences.** The crash guarantees are unchanged: a pulled plug at any instant still
recovers an acknowledged state with every retained epoch whole. Only damage from outside is
tolerated less. The RED table has a row for it ("No epoch is whole"): damage to a shared
block must be reported, never answered with a fresh start in silence.

## Notes from the implementation (build step 4)

Choices the decisions above left open, made while writing and verifying `tardis-epoch`:

- **Planning happens before the flush of step 2, and is used after it.** `commit_epoch`
  reads the root (step 1), computes the plan (steps 3 to 5), then flushes (step 2), so a
  store with the wrong cells or a page of the wrong length is refused before the device
  is touched. This is the same commit: a flush does not change what reads return, and
  the plan is a function of the root read and the two stores. The proof states it that
  way: the model's `Start` step flushes and then plans, and the executable commit is
  verified to refine it.
- **A base the root no longer retains.** The commit compares the new store with the
  store of the epoch the boot resumed from (or the last commit). When the good root no
  longer retains that epoch, which happens when a commit after a boot into the oldest
  epoch reached its commit point unacknowledged and is retried, there is no block to
  share with. The plan then uses the empty base and writes every cell; the parent is
  still the resumed epoch. A base at least as new as the epoch the commit would create
  is refused (`BaseTooNew`), on a blank device too.
- **Errors without `thiserror`.** `tardis-epoch` admits no Verus attribute at all, and
  the derive needs one to be used from verified code. `EpochError` and `Damage`
  implement `Display` and `core::error::Error` by hand.
- **Page-sized cells only.** A commit refuses (`EpochError::BadCellLength`, before the
  device is touched) any cell value that is not exactly `BLOCK_BYTES` (4096) long; block
  `b` is the 8 sectors from LBA `2 * slot_sectors + 8 b`.

- **`tardis-slot` says when it refuses for size.** `commit_exec` and `commit_traced`
  gained one postcondition: `SlotError::TooLarge` only when the encoding of the checkpoint
  is longer than a slot. The protocol and the three assumptions are unchanged. It is what
  turns the slot half of the space bound into a statement about `commit_epoch`.
- **Where a chain of commits starts.** The refinement half of `commit_epoch_traced` holds
  under `commit_hyp`, and a commit re-establishes it. `start::lemma_blank_hyp` discharges
  it on a quiescent device with no valid checkpoint, `start::lemma_boot_hyp` after a crash
  anywhere in a commit, with the parent `recover_epoch` resumed; `start::witness_blank_device`
  shows a concrete all-zero device meets the first.

## Notes from the kernel, the harness and the close-out (build steps 5 to 8)

Choices made after build step 4, none of which reopens a decision above:

- **The kernel's base is the store last acknowledged or resumed.** The kernel keeps it in
  RAM (`Machine::base`) and passes it to `commit_epoch`, which replaces it only on `Ok`.
  After a failed commit the base stays the acknowledged store, and `commit_epoch` reads
  the root again and commits one past its newest epoch, so an epoch that reached its
  commit point unacknowledged is skipped, never reused (decision 5's "epochs never
  regress" in the presence of failures).
- **Device size.** The slot stays at 256 sectors. The arena is sized at build time from
  K and the task's 37 one-page cells by `Layout::required_arena_sectors`: 2,664 sectors
  for K = 8 (`crates/tardis-harness/arena-sectors.txt`). The kernel's `build.rs` refuses
  a file that is not exactly what the default K needs, so a larger `TARDIS_K` needs a new
  file and new golden digests.
- **Listing.** Every boot that found a root prints one `RETAIN` line per epoch of the
  root, oldest first, with its parent and the counter its `COMMIT` announced; an epoch
  that does not read back whole gets a `# DAMAGED BLOCK ...` line instead. That holds
  after `NO VALID CHECKPOINT` over a damaged root too: the first review found that the
  harness did not check the listing there, and the RED table has the row "RETAIN lines
  over a damaged root".
- **A boot killed while it lists.** It has printed only the oldest epochs. The harness
  judges the newest epoch, the window and "the resumed epoch is listed" only for a boot
  that printed a `TICK`, `COMMIT` or `HALT` after its report.
- **Where kills land.** `kill::anywhere` classifies each kill by comparing the image with
  the one before the boot, and fails a run of 50 schedules or more in which no kill
  landed in the block writes of a commit. In the 1,000-schedule run of the definition of
  done these landings were counted (`docs/evidence/milestone-1-kill-schedules-1000.log`: 400 of 1,986 kills).
- **The model machine** commits and recovers through `tardis-epoch` itself, with nine
  cells. It commits half as often as the kernel, so scenarios take epoch numbers from
  the image or the transcript and compare cells by hash, never by count.
- **Flush numbers under fault injection.** A commit asks for five flushes, but QEMU
  answers a flush itself when nothing was written since the last one, so on a healthy
  device three reach the image: after the arena blocks, after the root's payload, and
  the final flush. `DiskFault::FlushFailsOnce(1..=3)` names those three.
- **The demo** picks the oldest epoch the image retains after two boots and kills the
  boot into the past within 20 ms of its fourth commit, so that fewer than K epochs are
  made and the next boot still lists the new epoch with the old one as parent
  (`docs/demo/milestone-1/`).

## Trusted, and not covered by a proof

Nothing beyond Milestone 0 (ADR 0001 and `crates/tardis-slot/src/axioms.rs`). The first two
device assumptions now range over the arena too; the third is still a statement about
header sectors only. No assumption about the hash is added: in particular nothing assumes
that a hash identifies its block.

# TardisOS Milestone 1: The Counter That Remembers

Status: **draft for approval.** No code exists for this milestone. The eight open decisions
at the end each carry a recommendation; nothing is built until they are chosen.

## Summary

Milestone 0 kept one thing across a pulled plug: the newest committed state. Milestone 1
keeps the last K committed states, and a commit writes only the cells that changed.

The demo is four steps. Boot and watch the counter climb past a few dozen epochs. Kill the
VM at a random moment. Boot again and watch it continue, as before. Then boot a third time
and ask for an epoch from the past: the counter comes back at the value it had then, and
counts on from there, and the plug can still be pulled at any instant.

Both halves come from the Milestone 0 ADR, decision 6: "Incremental deltas arrive with
epoch retention in Milestone 1."

Out of scope for this milestone:

- HolyRust, the std port and anything to do with rustc
- The path-to-cell namespace
- More than one task
- Real hardware
- Retention policies other than "the last K"
- Dirty tracking by page-table bits or write protection (see open decision 3)

## Commandments and settled decisions

The table of Milestone 0 stands. This is what each row means now.

| Decision | What it means for Milestone 1 |
|---|---|
| No disk format | Still no superblock, no journal, no free list on disk and no fsck. The device holds the two slots and, after them, an arena of cell blocks with no metadata of its own. Which blocks are in use is a pure function of the root in a slot. **This widens "two slots and nothing else"; see open decision 1.** |
| Names over cells | Still no names. |
| Ping-pong slots, not an append-only log | The two slots and their commit protocol are unchanged and stay the only commit point. The arena is not a log: a block is rewritten in place once no retained epoch refers to it. Compaction never exists. |
| Abstract cell and delta model | Exercised for real: the store of an epoch is its parent's store with that epoch's delta applied. |
| Checkpoint trigger is an instruction count | Unchanged. |
| Determinism is a hard requirement | Same starting image, same N and same K give byte-identical devices, arena included. Block allocation is therefore a pure function, with no choice in it. |
| One address space, ring 0 | Unchanged. |
| HolyRust is real Rust | Not a Milestone 1 concern. |

Also settled, from Milestone 0 and not reopened: x86_64, Limine, virtio-blk, QEMU
`-icount`, BLAKE3, the slot header, and `tardis-slot`'s proofs and trusted assumptions.

## Boundary

**Must be formally true (Verus, over the epoch model):**

- At every instant, every epoch that the recovered root lists reads back as exactly the
  store that was committed under that epoch.
- A commit never writes a block that the root it would fall back to refers to.
- The store of an epoch equals its parent's store with its delta applied, and a commit
  writes exactly the blocks of its delta.
- After any crash, the recovered root retains the K − 1 most recently acknowledged
  epochs, as well as the epoch it recovers.
- With a geometry that passes the build-time check, a commit never runs out of blocks.
- Root bytes and block placement are a function of the previous root and the new store.

**Must be observably true (tests, under QEMU):**

- Everything Milestone 0 demanded still holds: every row of its RED table stays green.
- At boot the kernel lists its retained epochs, and each one carries the counter that the
  `COMMIT` line of that epoch announced.
- A boot that asks for a retained epoch resumes with that epoch's counter. A boot that asks
  for an epoch that is not retained says so and does not resume anything.
- After a boot into the past, a kill at any instant still recovers an acknowledged state,
  and epochs still never go backwards.
- A commit writes far fewer sectors than the store holds when little changed.
- A damaged block never goes unnoticed, and never takes a healthy epoch with it.

**Trusted, not proved:**

- The three assumptions of Milestone 0, now over the arena as well: a crash damages only
  sectors being written, a write is durable once a flush after it returns, and the hash
  never accepts damaged bytes.
- No new assumption is wanted. If the proof asks for one, that is a design smell to raise
  before adding it.

## Storage model

**Device layout.** Slot A, slot B, then the arena: a run of fixed-size blocks to the end of
the device. A block holds one cell value and nothing else, with no header and no
checksum of its own. Its integrity comes from the hash in the root that refers to it.

```mermaid
flowchart LR
    subgraph Device
        A[Slot A<br/>root, epoch e-1]
        B[Slot B<br/>root, epoch e]
        subgraph Arena
            b0[block 0]
            b1[block 1]
            b2[block 2]
            b3[block ...]
        end
    end
    B -- "epoch e: cell 3" --> b2
    B -- "epoch e-1: cell 3" --> b0
    A -- "epoch e-1: cell 3" --> b0
    B -- "epochs e, e-1: cell 7" --> b1
    A -- "epoch e-1: cell 7" --> b1
```

**Root.** What a slot holds is no longer the store but a root. In `tardis-slot`'s terms the
root is still a checkpoint: an epoch and a store of cells, encoded and committed exactly
as before. Milestone 1 defines what those cells mean. A root holds, for each retained
epoch:

| Field | Purpose |
|---|---|
| Epoch | Which commit this is |
| Parent epoch | The epoch this store was derived from; 0 for the first |
| Cell map | For each cell id: block number, value length, value hash |

Two epochs that hold the same value for a cell refer to the same block. That sharing is
the whole of "incremental": the root repeats the small map, the arena never repeats a
value.

**Delta.** The delta of a commit is the set of cells whose value differs from the parent
epoch's value. Whether a value differs is decided by content (open decision 3), so the
delta is a function of the two stores and not of how the task happened to write.

**Allocation.** A block is free if no epoch in a root refers to it. The free set is
computed in memory from the root and never stored. A commit takes the lowest-numbered free
blocks, in ascending cell id order.

**Commit protocol.** The kernel stops the task, then:

1. Computes the delta against the parent epoch.
2. Builds the new root: the retained epochs of the good root, minus those the retention
   policy drops, plus the new epoch.
3. Allocates blocks for the delta from the blocks that are free in the **good** root, the
   one recovery would return now.
4. Writes those blocks.
5. Flushes.
6. Commits the new root with `tardis-slot`'s `commit_exec`, unchanged. Its header write is
   the commit point, and its last flush is what the acknowledgement waits for.

Step 3 is what keeps the fallback whole. Each commit writes only blocks that are free in
the root before it, so the root in the other slot never loses a block, however old it is.
"Damage to one slot never prevents boot" carries over without a new mechanism.

**Recovery.** Recover the root with `recover_exec`, unchanged. Pick the epoch: the newest,
or the one the boot asked for. Read its cells from the arena and check each against its
hash. What happens when a hash fails is open decision 6.

**Booting into the past.** A boot may name a retained epoch E. The task resumes with E's
store. The next commit gets a new epoch number, one past the newest in the root, with
parent E. Epoch numbers therefore never go backwards and never repeat; history is a line
in its numbering and a tree in its parents. The epochs after E stay retained until they
age out like any other.

**Retention.** The last K committed epochs, K fixed at build time. The policy is one pure
function from the old retained set and the new epoch to the new retained set, so that a
later milestone can swap it.

**Space.** With S cells in the store, a geometry is accepted only if the arena has at
least (K + 1) × S blocks and a slot can hold a root of K maps of S cells. Then K retained
stores and one delta in flight always fit, and a commit cannot fail for space.

**Workload.** The counter alone dirties every page it owns at every tick, which would make
every delta the whole store. The task gains a table of past counter values, a few dozen
pages of which each epoch touches one or two (open decision 7).

## SPEC: Verus epoch model

This stub has not been run through Verus. Treat it as the intended shape.

```rust
use vstd::prelude::*;

verus! {

pub type BlockNo = nat;

pub struct CellRef {
    pub block: BlockNo,
    pub len: nat,
    pub hash: Seq<u8>,
}

pub struct EpochEntry {
    pub epoch: nat,
    pub parent: nat,
    pub cells: Map<CellId, CellRef>,
}

/// What a slot holds. `entries` is ordered by epoch, newest last.
pub struct Root {
    pub entries: Seq<EpochEntry>,
}

pub type Arena = Map<BlockNo, Value>;

pub open spec fn referenced(r: Root) -> Set<BlockNo> {
    Set::new(|b: BlockNo| exists|i: int, c: CellId|
        0 <= i < r.entries.len() && r.entries[i].cells.dom().contains(c)
            && r.entries[i].cells[c].block == b)
}

/// The store an entry denotes, when every one of its blocks holds its value.
pub open spec fn read(a: Arena, e: EpochEntry) -> Option<Store> {
    if forall|c: CellId| e.cells.dom().contains(c) ==> holds(a, e.cells[c]) {
        Some(Map::new(|c: CellId| e.cells.dom().contains(c), |c: CellId| a[e.cells[c].block]))
    } else {
        None
    }
}

/// The cells that differ from the parent: a function of two stores.
pub open spec fn delta_of(parent: Store, next: Store) -> Delta {
    next.restrict(Set::new(|c: CellId| !parent.dom().contains(c) || parent[c] != next[c]))
}

/// One atomic step: either a block write outside `referenced(good)`, or a slot step.
pub open spec fn epoch_step(pre: Machine, post: Machine) -> bool;

/// The spine: no step changes what any retained epoch of the recoverable root reads as.
pub proof fn retained_epochs_stable(pre: Machine, post: Machine)
    requires
        wf(pre),
        epoch_step(pre, post),
    ensures
        wf(post),
        forall|e: EpochEntry| recover_root(pre).entries.contains(e)
            && recover_root(post).entries.contains(e)
            ==> read(post.arena, e) == read(pre.arena, e),
{
}

} // verus!
```

`Store`, `Delta`, `apply`, `CellId` and `Value` are `tardis-slot`'s. `Machine` is its
`Disk` of two slots, whose checkpoints decode to roots, together with an `Arena`.

**Invariants**

| # | Name | Statement |
|---|---|---|
| J1 | Retained epochs are readable | For the root `recover` returns, every entry reads as the store committed under its epoch. |
| J2 | Deltas are sound | `store(e) == apply(store(parent(e)), delta(e))`, and commit `e` writes exactly the blocks of `delta(e)`. |
| J3 | The fallback is never written | A commit writes only blocks outside `referenced(good root)`. |
| J4 | Retention | After any crash the recovered root retains the K − 1 most recently acknowledged epochs and the epoch it recovers. |
| J5 | Space | With an accepted geometry, allocation always succeeds. |
| J6 | Determinism | The new root and the placement of every block are a function of the previous root and the new store. |
| J7 | History only grows | A commit after a boot into epoch E has an epoch above every epoch in the root and parent E, and changes what no retained epoch reads as. |

**Proof order**

1. `delta_apply`. `apply(parent, delta_of(parent, next)) == next`, and `delta_of` is empty
   exactly when the stores are equal. The monoid laws of Milestone 0 do the work.
2. `alloc_is_free_and_total`. The allocator returns distinct blocks outside
   `referenced(good)`, and succeeds under the geometry bound. Gives J3 and J5.
3. `block_write_frames_root`. A block write outside `referenced(r)`, torn or whole,
   changes `read(_, e)` for no entry of `r`. Rests on the crash model.
4. `retained_epochs_stable`. The spine lemma: from 3, and from Milestone 0's
   `commit_step_safe` for the slot steps.
5. `commit_reads_back`. After the commit point, the new entry reads as the new store, and
   every kept entry reads as it did. With 4, gives J1 and J2 for a commit with a crash
   anywhere.
6. `retention_window`. Induction over commits and crashes, on Milestone 0's
   `ack_implies_durable`. Gives J4.
7. `past_boot_extends`. A commit from a boot into E. Gives J7, and with Milestone 0's
   `epochs_monotone` that epochs never regress.
8. `root_canonical`. Root encoding and allocation are functions of their inputs, and
   decoding inverts encoding. Gives J6 at the storage layer.
9. `bytes_refine_epochs`. The exec commit and recovery refine the model. As with lemma 7
   of Milestone 0, this is the hard one.

If lemma 9 fights back, simplify the root layout before adding proof machinery.

## RED: executable tests

| Test | Kind | Asserts |
|---|---|---|
| Milestone 0 rows | Regression | Every row of the Milestone 0 RED table passes unchanged in meaning. |
| Retained epochs listed | Happy path | After a clean run to epoch e, a boot lists the last K epochs, each with the counter its `COMMIT` announced. |
| Boot into the past | Happy path | A boot that asks for retained epoch E resumes with E's counter; the next `COMMIT` has an epoch above every earlier one. |
| Epoch not retained | Edge | A boot that asks for an epoch that aged out, or never existed, reports it and resumes nothing. It does not fall back to the newest in silence. |
| Fewer than K commits | Edge | With fewer than K commits made, exactly those are listed. |
| Delta is small | Property | Over random workloads on the host, the blocks a commit writes are exactly the cells that changed; an unchanged store writes no block. |
| Read back every epoch | Property | Over random commit sequences on the simulated device, with crashes and torn writes anywhere, every retained epoch of the recovered root reads as its committed store. |
| Kill anywhere, with history | Property (QEMU) | The kill schedules of Milestone 0, with boots into random retained epochs mixed in: every boot resumes an acknowledged state, epochs never regress, every listed epoch matches its `COMMIT`. |
| Kill inside a delta write | Regression shape | Kills aimed at the block writes before the slot commit recover the previous root with all K epochs intact. |
| Damaged block | Fault injection | Damage to one arena block is reported, and exactly the epochs that refer to it are affected. |
| Damaged slot, with history | Fault injection | Damage to the newer slot recovers the older root, and every one of its epochs still reads back. |
| Arena never fills | Property | Over long random runs at the smallest accepted geometry, no commit fails for space. |
| Root decoder fuzz | Fuzz | Arbitrary bytes never decode to a root that refers outside the arena, repeats an epoch, or breaks ordering. |
| Determinism, with history | Determinism | Two runs from the same image, with the same boots into the past, give byte-identical devices; a golden digest pins it across hosts. |

Any bug found during the milestone gets its own row before it is fixed.

## Contract between kernel and harness

Additions to the serial contract. Everything in Milestone 0's contract stays.

- After the boot report, one line per retained epoch, oldest first:
  `RETAIN <epoch> <parent> <counter>`.
- `fw_cfg` item `opt/tardis/resume_epoch`. Absent: resume the newest. Present and
  retained: `RESUME <epoch> <counter>` for that epoch. Present and not retained:
  `NO SUCH EPOCH <epoch>`, then `HALT`. Like the halt knob, it must never influence
  checkpoint bytes other than through the state it selects.
- `# DAMAGED BLOCK ...` for a block that fails its hash.
- K is a build-time setting, `TARDIS_K`, next to `TARDIS_N`.

## Crates and build order

| Crate | Change |
|---|---|
| `tardis-slot` | None intended. Its sources are touched only if a proof needs a stronger postcondition. |
| `tardis-epoch` (new) | Root, delta, allocator, commit and recovery over `tardis-slot` and `BlockDevice`. Verified, `no_std`. |
| `tardis-kernel` | The table task, delta commits through `tardis-epoch`, the retained list, the resume knob. |
| `tardis-harness` | `RETAIN` parsing, the resume knob, arena damage, history-aware checkers, the model machine kept in step. |

Build order:

1. ADR 0002 with the chosen options.
2. `tardis-epoch` spec and proofs, lemmas 1 to 8.
3. Host tests against the simulated tearing device, and the root decoder fuzz target.
4. `tardis-epoch` exec code until proofs verify and host tests pass. Then lemma 9.
5. Harness: new scenarios written against the model machine and failing under QEMU.
6. Kernel: the table task and delta commits. Golden digests are written again, on purpose.
7. Kernel: the retained list and the boot into the past.
8. The recorded demo.

The house rules of Milestone 0 apply, with new newtypes `BlockNo` and `Retention`.

## Open decisions

| # | Decision | Options | Recommendation |
|---|---|---|---|
| 1 | Where older epochs live | (a) Roots in the two slots plus an arena of shared blocks. (b) A ring of K full-image slots, no deltas. (c) A chain of delta records. | (a). It is the only option that gives both retention and incremental writes without a log. (b) is far simpler and needs almost no new proof, but every commit still writes the whole store and space is K full copies. (c) is an append-only log that needs compaction, which the commandments forbid. **(a) widens "two slots and nothing else" to "two slots and an arena with no metadata"; this is the decision to look at hardest.** |
| 2 | Retention policy | The last K, or thinning that keeps older epochs at growing distances | The last K, with K = 8 by default. Thinning is a swap of one pure function later. |
| 3 | How a changed cell is found | Compare content hashes; page-table dirty bits; write-protect faults | Compare hashes. The delta is then a function of the two stores, which the determinism proof wants, and the hash is needed for the root anyway. Dirty bits are a later optimisation that must give the same delta. |
| 4 | Block size | One cell is one 4 KiB page in one block; or variable extents | One page, one block. Variable extents bring fragmentation, and with it the compaction the commandments forbid. |
| 5 | What a commit after a boot into the past does | New epoch above all others with the old one as parent; refuse to commit (read-only past); drop the epochs after it | New epoch with a parent. Epochs then never regress, which Milestone 0 proved and tests, and nothing is destroyed by looking at the past. |
| 6 | A block of the wanted epoch fails its hash | Resume the newest epoch that verifies whole and report every epoch skipped; or refuse to boot | Resume the newest whole epoch, loudly. A boot that named its epoch gets no substitute: it reports and halts. |
| 7 | Workload | The counter with a table of past values; or the bare counter | The table. With the bare counter every delta is the whole store and "incremental" is never exercised under QEMU. |
| 8 | Where the verified code lives | A new crate over an untouched `tardis-slot`; or inside `tardis-slot` | A new crate. The Milestone 0 proofs stay closed and are used as lemmas. |

## Risks

- **Root size.** K maps of S cells is small at this scale (dozens of cells) and grows as
  K × S. A namespace or a large heap will need the maps themselves to share structure.
  That is a later milestone; this one states the bound and checks it at build time.
- **Lemma 9.** The refinement proof now spans two layers. The mitigation is the one in
  the build order: the block layer adds only writes that the frame lemma (3) covers.
- **Commit time.** Hashing every page at every commit is linear in the store. It does not
  disturb determinism, because the trigger is armed when the task resumes.

## Definition of done

- [ ] The eight open decisions are recorded in ADR 0002
- [ ] The Verus epoch model verifies, lemmas 1 to 9 proved, no `assume`, and no trusted assumption beyond Milestone 0's
- [ ] Every Milestone 0 gate is still green, `tardis-slot`'s proofs included
- [ ] Every test in the RED table exists and passes
- [ ] Kill-anywhere with history has run at least 1,000 schedules without a failure
- [ ] The determinism test with history passes on two separate hosts
- [ ] The root decoder fuzz target has run for an hour with no findings
- [ ] Host crates meet the coverage floor, and CI is green end to end
- [ ] The iai-callgrind baseline covers a delta commit next to the full encode
- [ ] A recorded demo shows the counter resuming from the newest epoch after a kill, and from an older epoch on request
- [ ] `CLAUDE.md`, README and public API doc comments cover the new crate and the changed contract

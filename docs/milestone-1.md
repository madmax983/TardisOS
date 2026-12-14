# TardisOS Milestone 1: The Counter That Remembers

Status: **approved.** The owner chose the recommended option for all nine open decisions at
the end; they are recorded in [ADR 0002](adr/0002-milestone-1-decisions.md). The draft
has been through one adversarial review; what it changed is listed under
"Review of the first draft".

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
| Determinism is a hard requirement | Same starting image, same N and same K give a byte-identical live image: the root, and the bytes of every block it refers to. Block allocation is therefore a pure function, with no choice in it. Free blocks may hold stale bytes of abandoned commits and are not part of the claim. |
| One address space, ring 0 | Unchanged. |
| HolyRust is real Rust | Not a Milestone 1 concern. |

Also settled, from Milestone 0 and not reopened: x86_64, Limine, virtio-blk, QEMU
`-icount`, BLAKE3, the slot header, the slot commit protocol and the three trusted
assumptions. `tardis-slot`'s device model is reopened on purpose in one respect: it must
learn that the device is longer than two slots (open decision 8).

## Boundary

**Must be formally true (Verus, over the epoch model):**

- At every instant, every epoch that the recovered root lists reads back as exactly the
  store that was committed under that epoch.
- A commit never writes a block that the root it would fall back to refers to.
- The store of an epoch equals its parent's store with its delta applied, and a commit
  writes exactly the blocks of its delta.
- After any crash, the recovered root holds the last K epochs that reached their commit
  point (whose root became durable). Every acknowledged epoch at least as new as the
  oldest of them is among them.
- With a geometry that passes the build-time check, a commit never runs out of blocks.
- Root bytes and block placement are a function of the previous root, the epoch resumed
  from, its store as the live image reads it, and the new store.

**Must be observably true (tests, under QEMU):**

- Everything Milestone 0 demanded still holds: every row of its RED table stays green.
- At boot the kernel lists its retained epochs, and each one carries the counter that the
  `COMMIT` line of that epoch announced.
- A boot that asks for a retained epoch resumes with that epoch's counter. A boot that asks
  for an epoch that is not retained says so and does not resume anything.
- After a boot into the past, a kill at any instant still recovers an acknowledged state,
  and epochs still never go backwards.
- A commit writes far fewer sectors than the store holds when little changed.
- A damaged block never goes unnoticed, and affects exactly the epochs that refer to it.
  When no epoch is whole, the boot says `NO VALID CHECKPOINT` and `damaged`.

**Trusted, not proved:**

- The three assumptions of Milestone 0, the first two now over the arena as well: a crash
  damages only sectors being written, and a write is durable once a flush after it
  returns. The third stays what it was, a statement about header sectors.
- No new assumption is wanted. In particular nothing may assume that a hash identifies
  its block: Milestone 0 keeps the hash uninterpreted, and so does this milestone. The
  proofs get "a retained block holds its value" from framing (nothing ever wrote it), not
  from its hash. The hash only detects damage that the crash model does not contain.

**Weaker than Milestone 0, and stated openly:** Milestone 0 survived any damage to one
slot. Here a cell that never changes lives in one block shared by every epoch of both
roots, so damage to that one block (bit rot, not a crash) leaves no whole epoch. Open
decision 9 is whether to accept that or to mirror.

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
root is still a checkpoint, encoded and committed exactly as before: its epoch is the
newest epoch, and it has one cell per retained epoch, with the epoch as cell id and the
serialized entry as value. Ascending cell ids are then epoch order. The entry encoding is
new, and needs its own canonical-encoding proof and fuzz target. An entry holds:

| Field | Purpose |
|---|---|
| Epoch | Which commit this is |
| Parent epoch | The epoch this store was derived from; 0 for the first |
| Cell map | For each cell id: block number, value length, value hash |

At today's geometry (255 payload sectors per slot, about 64 bytes per map entry) a root of
K = 8 epochs has room for about 250 cells per epoch.

Two epochs that hold the same value for a cell refer to the same block. That sharing is
the whole of "incremental": the root repeats the small map, the arena never repeats a
value.

**Delta.** The delta of a commit is the set of cells whose value differs from the parent
epoch's value. Whether a value differs is decided by comparing bytes (open decision 3), so
the delta is a function of the two stores and not of how the task happened to write. The
set of cell ids is fixed for the life of an image; a store never loses a cell.

**Allocation.** A block is free if no epoch in a root refers to it. The free set is
computed in memory from the root and never stored. A commit takes the lowest-numbered free
blocks, in ascending cell id order.

**Commit protocol.** The kernel stops the task, then:

1. Reads the good root from the device: the one recovery would return now.
2. Flushes. After this the good root is durable, whatever an earlier failed commit left
   pending.
3. Computes the delta against the parent epoch.
4. Builds the new root: the retained epochs of the good root, minus those the retention
   policy drops, plus the new epoch.
5. Allocates blocks for the delta from the blocks that are free in the good root.
6. Writes those blocks.
7. Flushes.
8. Commits the new root with `tardis-slot`'s slot protocol. Its header write is the commit
   point, and its last flush is what the acknowledgement waits for.

Step 5 is what keeps the fallback whole. Each commit writes only blocks that are free in
the durable root before it, so the root in the other slot never loses a block, however
old it is.

Steps 1 and 2 are the Milestone 0 lesson "retry without a reboot", again. Without them a
commit after a failed final flush would plan on a root that exists only in pending
writes, free the blocks of that root's dropped epoch, write over them, and a crash would
then bring back the older root with its oldest epoch destroyed.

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
stores and one delta in flight always fit, and a commit cannot fail for space. The bound
is tight: the blocks of the epoch a commit drops cannot be reused by that same commit.

**Workload.** The counter alone dirties every page it owns at every tick, which would make
every delta the whole store. The task gains a table of past counter values, a few dozen
pages of which each epoch touches one or two (open decision 7).

## SPEC: Verus epoch model

**Status: written and verified** in `crates/tardis-epoch` (lemmas 1 to 8; see its README
for the invariant table and lemma names). The sketch below is kept as it was reviewed.
What the real model does differently, and why:

- A root is a map from epoch to entry, not a sequence. The checkpoint it is stored in is
  a map from cell id to value already, so ordering and unique epochs hold by
  construction and the newest epoch is the largest key.
- `holds` is gone. `read` checks each block against the length and hash in its entry, as
  recovery does, and returns the bytes it found. The proofs show those bytes are the
  committed ones by framing: no step writes a block that a root a crash or a read can
  find refers to. The hash check then passes because equal values have equal hashes;
  nothing infers a value from its hash.
- The entry codec is a parameter (`Codec`, a pair of specification functions). The
  proofs need only that decoding inverts encoding on the roots committed; the byte-level
  codec of the next build step provides that.
- `epoch_step` is `machine::step`, over a machine whose arena has a durable copy, a copy
  that reads return and a set of blocks with a write pending, and whose slots are
  either quiet or in the state a failed `commit_exec` leaves, described only by
  `tardis-slot`'s contract (`commit_outcome`). Step 1 and 2 of the protocol are one step,
  `Start`, which plans only after its flush succeeded; `witness_flush_is_needed` shows a
  concrete crash that destroys a retained epoch when a plan is made without that flush.
- The delta is `next.restrict(changed(parent, next))` with a `filter`: sets in this
  `vstd` are finite, and `Set::new` returns an `Option`.
- The spine lemma also states that an epoch retained before and after a step has the
  same entry; what the new entry reads as is in `commit_reads_back` (at the
  acknowledgement) and `lemma_resolve` (when a crash or a flush finds the root of a
  failed slot commit).
- J4 and J6, and the two boundary items they come from, are made precise: an epoch
  reaches its commit point when its root becomes durable (a header write that a crash
  tears does not count, and with the old wording J4 was false for it), and the plan
  depends on the resumed epoch's store as well, which the live image determines.

The original sketch: it has not been run through Verus, and it is a sketch of the
abstract layer only.
Known gaps, to be closed when the spec is written for real: `holds(a, r)` means "block
`r.block` of the arena has the value committed under `r`" and is defined by the history,
not by a hash; `epoch_step` is left without a body; `recover_root` decodes the recovered
checkpoint into a root; the spine lemma must also say what the new entry reads as; and an
arena with pending and torn sectors lives one layer down, in `tardis-slot`'s device
model.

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

/// The cells that differ from the parent: a function of two stores with the same cells.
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
| J4 | Retention | After any crash the recovered root holds the last K epochs that reached their commit point, where an epoch reaches it when its root becomes durable: a flush returns after its header write, or a crash keeps that write. Every acknowledged epoch at least as new as the oldest of them is among them. An epoch that reached its commit point and was never acknowledged takes a place in the K. |
| J5 | Space | With an accepted geometry, allocation always succeeds. |
| J6 | Determinism | The new root and the placement of every block are a function of the previous root, the epoch resumed from, that epoch's store (what the live image reads for it) and the new store. |
| J7 | History only grows | A commit after a boot into epoch E has an epoch above every epoch in the root and parent E, and changes what no retained epoch reads as. |

**Proof order**

1. `delta_apply`. For stores with the same cell ids, `apply(parent, delta_of(parent, next))
   == next`, and `delta_of` is empty exactly when the stores are equal. The monoid laws of
   Milestone 0 do the work.
2. `alloc_is_free_and_total`. The allocator returns distinct blocks outside
   `referenced(good)`, and succeeds under the geometry bound. Gives J3 and J5.
3. `block_write_frames_root`. A block write outside `referenced(r)`, torn or whole,
   changes `read(_, e)` for no entry of `r`. Rests on the crash model.
4. `retained_epochs_stable`. The spine lemma: from 3, and from Milestone 0's
   `commit_step_safe` for the slot steps.
5. `commit_reads_back`. After the commit point, the new entry reads as the new store, and
   every kept entry reads as it did. With 4, gives J1 and J2 for a commit with a crash
   anywhere, a commit that follows a failed one in the same boot included.
6. `retention_window`. Induction over commits and crashes, on Milestone 0's
   `ack_implies_durable`. Gives J4.
7. `past_boot_extends`. A commit from a boot into E. Gives J7, and with Milestone 0's
   `epochs_monotone` that epochs never regress.
8. `root_canonical`. Entry encoding and allocation are functions of their inputs, and
   decoding inverts encoding. Gives J6 at the storage layer.
9. `bytes_refine_epochs`. The exec commit and recovery refine the model. As with lemma 7
   of Milestone 0, this is the hard one.

If lemma 9 fights back, simplify the root layout before adding proof machinery.

## RED: executable tests

| Test | Kind | Asserts |
|---|---|---|
| Milestone 0 rows | Regression | Every row of the Milestone 0 RED table passes for boots that name no epoch. Three rows are restated, see "Contract": epochs never regress, kill anywhere, and only commits write the image (now: the target slot and blocks free in the good root). The flush numbers of the failed-flush rows move, because a commit has two more flushes. |
| Retry without a reboot, with an arena | Regression shape | The final flush of a commit fails, the next commit starts in the same boot and is killed before its first flush returns: the recovered root still reads back every one of its epochs. On the simulated device, enumerated over every crash point, three crashes deep. |
| Retained epochs listed | Happy path | After a clean run to epoch e, a boot lists the last K epochs, each with the counter its `COMMIT` announced. |
| Boot into the past | Happy path | A boot that asks for retained epoch E resumes with E's counter; the next `COMMIT` has an epoch above every earlier one. |
| Epoch not retained | Edge | A boot that asks for an epoch that aged out, or never existed, reports it and resumes nothing. It does not fall back to the newest in silence. |
| Fewer than K commits | Edge | With fewer than K commits made, exactly those are listed. |
| Delta is small | Property | Over random workloads on the host, the blocks a commit writes are exactly the cells that changed; an unchanged store writes no block. |
| Read back every epoch | Property | Over random commit sequences on the simulated device, with crashes and torn writes anywhere, every retained epoch of the recovered root reads as its committed store. |
| Kill anywhere, with history | Property (QEMU) | The kill schedules of Milestone 0, with boots into random retained epochs mixed in: every boot resumes an acknowledged state, epochs never regress, every listed epoch matches its `COMMIT`. |
| Kill inside a delta write | Regression shape | Kills aimed at the block writes before the slot commit recover the previous root with all K epochs intact. The campaign counts these landings and fails if none occurred. |
| Failed commit, then the past | Fault injection | A commit fails, and the next boot names a retained epoch: it resumes, and the next `COMMIT` is above every epoch on the device. |
| Halt knob after a boot into the past | Edge | The machine halts at the first acknowledged commit at or after the knob's epoch. |
| Naming the newest epoch | Determinism | A boot that names the newest epoch gives the same bytes as a boot that names none. |
| Abandoned commit | Determinism | A commit killed before its commit point leaves the live image, and the live image of every later epoch, identical to a run without it. |
| No epoch is whole | Fault injection | Damage to a block every epoch shares: `NO VALID CHECKPOINT` and a `damaged` line, never a fresh start in silence. |
| Damaged block | Fault injection | Damage to one arena block is reported, and exactly the epochs that refer to it are affected. |
| Damaged slot, with history | Fault injection | Damage to the newer slot recovers the older root, and every one of its epochs still reads back. |
| Arena never fills | Property | Over long random runs at the smallest accepted geometry, no commit fails for space. |
| Root decoder fuzz | Fuzz | Arbitrary bytes never decode to a root that refers outside the arena, repeats an epoch, or breaks ordering. |
| Determinism, with history | Determinism | Two runs from the same image, with the same boots into the past, give byte-identical live images, and byte-identical whole devices when no boot was killed or faulted; a golden digest pins it across hosts. |
| Root fits the smallest slot | Regression shape | For K in {1, 2, 3, 4, 5, 7, 8, 9, 16} and 1 to 48 cells, a slot one sector smaller than a root of K entries needs (worked out in the test from the encodings) is refused, and at exactly that size K + 1 commits of every cell succeed. Found in review: the slot half of the space bound was outside every proof, and dropping `tardis-slot`'s 16 bytes per cell from `Layout::required_slot_sectors` still verified. Now proved too (`lemma_checkpoint_fits_slot`; `commit_epoch` never returns `SlotError::TooLarge`). |
| Retry after the resumed epoch aged out | Regression shape | After a boot into the oldest retained epoch, a commit reaches its commit point unacknowledged (its last flush fails) and is retried in the same boot. The retry plans on a root that no longer retains the resumed epoch: it writes every cell, takes the resumed epoch as parent, and every retained epoch reads back. Found while proving step 4, where the model first assumed the resumed epoch was always in the good root. |
| RETAIN lines over a damaged root | Regression shape | Every boot over a damaged image lists each epoch of the root with a `RETAIN` line (its parent and its `COMMIT` counter), or with a `# DAMAGED BLOCK` line that says it has none, also after `NO VALID CHECKPOINT`; the first commit of a fresh start over a damaged root is one past the newest listed epoch. Found in review: `check_retained` judges the listing only after `RESUME` or `NO SUCH EPOCH`, and the damage scenario did not check it, so a kernel that skipped the listing after a fresh start over a damaged root passed every QEMU test. |

Any bug found during the milestone gets its own row before it is fixed.

### Rows and the host tests that check them

Host tests are in `crates/tardis-epoch/tests/epoch`, on `tardis-slot`'s simulated
tearing device. The QEMU tests are in `crates/tardis-harness/tests/qemu` and are
listed in the second table; each runs first against the model machine in
`crates/tardis-harness/tests/model`, where a model with the defect shows that it fails.

| Row | Host test |
|---|---|
| Retry without a reboot, with an arena | `retry::the_scenario_is_the_dangerous_one`, `retry::a_retry_killed_anywhere_three_crashes_deep_reads_back` |
| Boot into the past | `edge::a_boot_into_the_past_commits_above_every_epoch_with_the_old_one_as_parent` |
| Epoch not retained | `edge::an_epoch_that_aged_out_or_never_existed_is_reported_and_nothing_resumes`, `edge::a_blank_device_has_no_checkpoint_whatever_is_named` |
| Fewer than K commits | `edge::with_fewer_than_k_commits_exactly_those_are_retained` |
| Delta is small | `delta::an_unchanged_store_writes_no_block`, `delta::the_first_commit_writes_every_cell_into_the_lowest_blocks`, `delta::changed_cells_share_nothing_and_unchanged_cells_share_their_block`, `delta::blocks_written_are_exactly_the_cells_changed` |
| Read back every epoch | `readback::every_retained_epoch_reads_back_as_committed`, `readback::a_long_fixed_schedule_reads_back` |
| Naming the newest epoch | `edge::naming_the_newest_epoch_gives_the_same_bytes_as_naming_none` |
| Abandoned commit | `edge::an_abandoned_commit_leaves_the_live_image_of_every_later_epoch_unchanged` |
| No epoch is whole | `damage::damage_to_a_block_every_epoch_shares_leaves_no_epoch_whole` |
| Damaged block | `damage::a_damaged_block_affects_exactly_the_epochs_that_refer_to_it`, `damage::a_named_epoch_that_is_damaged_gets_no_substitute`, `errors::a_block_whose_hash_does_not_match_is_reported_with_its_cell` |
| Damaged slot, with history | `damage::damage_to_the_newer_slot_recovers_the_older_root_with_every_epoch` |
| Arena never fills | `edge::the_arena_never_fills_at_the_smallest_geometry` |
| Root decoder fuzz | `crates/tardis-epoch/fuzz` targets `decode_entry` and `decode_root`; on the host `codec::*` |
| Root fits the smallest slot | `edge::the_smallest_accepted_slot_holds_a_root_of_k_entries` |
| Retry after the resumed epoch aged out | `edge::a_retry_whose_resumed_epoch_aged_out_writes_every_cell` |

`errors::*` covers every typed error (layouts, commits and recoveries refused, the device
untouched where promised).

| Row | QEMU test (`crates/tardis-harness/tests/qemu`) |
|---|---|
| Milestone 0 rows | The Milestone 0 tests, judged by the restated checkers (`check_retained`, and `check_resume_bounds` and `check_epochs_monotone` over history) |
| Retry without a reboot, with an arena | `fault::commits_resume_after_one_failed_flush` reads every retained epoch back after the retry |
| Retained epochs listed | `history::retained_epochs_are_listed` |
| Boot into the past | `history::boot_into_the_past` |
| Epoch not retained | `history::an_epoch_not_retained_is_refused` |
| Fewer than K commits | `history::fewer_than_k_commits` |
| Delta is small | `history::a_commit_writes_only_the_cells_that_changed`: the write log shows that a commit writes exactly the blocks of the cells whose hash changed, none the root before it refers to |
| Read back every epoch | `history::every_retained_epoch_reads_back`: a boot into each retained epoch, then the commit the straight run made after it |
| Kill anywhere, with history | `kill::anywhere`, `kill::epochs_never_regress`: about one boot in four names a retained epoch or one just past the window |
| Kill inside a delta write | `history::kills_inside_a_commit_keep_the_history`; `kill::anywhere` counts the landings in block writes and fails from 50 schedules on without one |
| Failed commit, then the past | `history::a_failed_commit_then_the_past` |
| Halt knob after a boot into the past | `history::the_halt_knob_after_a_boot_into_the_past` |
| Naming the newest epoch | `history::naming_the_newest_changes_no_bytes` |
| Abandoned commit | `history::an_abandoned_commit_changes_no_live_bytes` |
| No epoch is whole | `history::a_damaged_block_is_reported`, its third case |
| Damaged block | `history::a_damaged_block_is_reported` |
| RETAIN lines over a damaged root | `history::a_damaged_block_is_reported`: the listing in all three cases, and `check_boot_shape` on the third; on the model machine, `a_machine_that_lists_nothing_after_a_damaged_root_is_caught` (`no-retain-after-damage`) |
| Damaged slot, with history | `history::a_damaged_slot_keeps_the_history` |
| Determinism, with history | `determinism::golden_history`: two runs with a boot into the past, and the digest of the live image in `tests/golden/live-with-history.txt` |

## Contract between kernel and harness

Additions to the serial contract. Everything in Milestone 0's contract stays.

- After the boot report, one line per retained epoch, oldest first:
  `RETAIN <epoch> <parent> <counter>`. The last one is the newest epoch on the device.
- `fw_cfg` item `opt/tardis/resume_epoch`. Absent: resume the newest. Present and
  retained: `RESUME <epoch> <counter>` for that epoch. Present and not retained: the boot
  report is `NO SUCH EPOCH <epoch>`, a third kind next to `RESUME` and
  `NO VALID CHECKPOINT`; the `RETAIN` lines follow, then `HALT <newest>`. Like the halt
  knob, it must never influence checkpoint bytes other than through the state it selects.
- Three Milestone 0 properties are restated, because a boot into the past resumes below
  the last `COMMIT` on purpose:
  - *Epochs never regress* becomes: the newest epoch on the device (the last `RETAIN`)
    never regresses, and no `COMMIT` epoch is ever repeated or below it.
  - *Kill anywhere* becomes: the resumed counter is the counter that the `COMMIT` of the
    resumed epoch announced, and the resumed epoch is the newest unless the boot named
    another.
  - The first `COMMIT` after a boot into epoch E may jump from E to one past the newest.
    That is the only jump besides the one a `# COMMIT FAILED` line allows.
- `# DAMAGED BLOCK ...` for a block that fails its hash.
- K is a build-time setting, `TARDIS_K`, next to `TARDIS_N`.

## Crates and build order

| Crate | Change |
|---|---|
| `tardis-slot` | Its device model stops at the end of slot B: `sectors()` is twice the slot size, and the crash axioms range over that. `Geometry` and the device state gain an arena length, the axioms range over the whole device, and the slot proofs are verified again with the frame "a slot commit writes no arena sector". The slot protocol and the three assumptions do not change. |
| `tardis-epoch` (new) | Root, delta, allocator, commit and recovery over `tardis-slot` and `BlockDevice`. Verified, `no_std`. |
| `tardis-kernel` | The table task, delta commits through `tardis-epoch`, the retained list, the resume knob. |
| `tardis-harness` | `RETAIN` parsing, the resume knob, arena damage, history-aware checkers, the model machine kept in step. |

Build order:

1. ADR 0002 with the chosen options. Then the device model of `tardis-slot` over the
   whole device, with every Milestone 0 gate green again before anything else.
2. `tardis-epoch` spec and proofs, lemmas 1 to 8.
3. Host tests against the simulated tearing device, and the root decoder fuzz target.
4. `tardis-epoch` exec code until proofs verify and host tests pass. Then lemma 9.
5. Harness: new scenarios written against the model machine and failing under QEMU.
6. Kernel: the table task and delta commits. Golden digests are written again, on purpose.
7. Kernel: the retained list and the boot into the past.
8. The recorded demo.

The house rules of Milestone 0 apply, with new newtypes `BlockNo` and `Retention`.

Status: steps 1 to 4 are done. `tardis-epoch` verifies (lemmas 1 to 9, no assumption
and no trusted item), its host tests pass, both fuzz targets exist, and the delta commit
has an iai-callgrind baseline. The fuzz targets ran for ten minutes each without a
finding then, and for the hour of the definition of done at the close-out.

Steps 6 and 7 are done on the kernel side: the table task (32 table pages, 37 one-page
cells), commits through `commit_epoch` with a RAM copy of the parent, the `RETAIN`
lines, the `resume_epoch` knob, `NO SUCH EPOCH`, `# DAMAGED BLOCK`, the arena sized from
`TARDIS_K` and the task's cells (`crates/tardis-harness/arena-sectors.txt`), and the
golden digests written again on purpose. The harness parses the new lines, accepts
arena images and the new first-commit rule, and the Milestone 0 rows pass against the
new kernel with the flush numbers moved (1 after the blocks, 2 after the root's
payload, 3 final).

Step 5 is done, after the kernel rather than before it: the model machine commits and
recovers through `tardis-epoch`, the checkers are restated over history, every QEMU
row above has a scenario that passes against the model and the kernel, and each new
checker and scenario is shown to fail for a model with the defect. The kill schedules
mix in boots into the past.

Step 8 is done, and with it the close-out: the recorded demo is in
`docs/demo/milestone-1/` (`scripts/record-history-demo.sh`), and the evidence for the
definition of done is in `docs/evidence/` under names that start with `milestone-1-`:
1,000 kill schedules with history without a failure, an hour of each decoder fuzz target
without a finding, coverage of every crate with the benchmarks run again, and three
local runs of the determinism tests. Two boxes below wait for a CI run on GitHub of the
Milestone 1 head: the second host of the determinism test, and "CI is green end to end".

## Open decisions

| # | Decision | Options | Recommendation |
|---|---|---|---|
| 1 | Where older epochs live | (a) Roots in the two slots plus an arena of shared blocks. (b) A ring of K full-image slots, no deltas. (c) A chain of delta records. | (a). It is the only option that gives both retention and incremental writes without a log. (b) is far simpler and needs almost no new proof, but every commit still writes the whole store and space is K full copies. (c) is an append-only log that needs compaction, which the commandments forbid. **(a) widens "two slots and nothing else" to "two slots and an arena with no metadata"; this is the decision to look at hardest.** |
| 2 | Retention policy | The last K, or thinning that keeps older epochs at growing distances | The last K, with K = 8 by default. Thinning is a swap of one pure function later. |
| 3 | How a changed cell is found | Compare bytes with a copy of the parent store kept in kernel memory; compare hashes; page-table dirty bits; write-protect faults | Compare bytes. The delta is then exactly `delta_of`, a function of the two stores. Comparing hashes would need the assumption that a hash identifies its block, which Milestone 0 refused to make. The cost is one copy of the store in RAM. Dirty bits are a later optimisation that must give the same delta. |
| 4 | Block size | One cell is one 4 KiB page in one block; or variable extents | One page, one block. Variable extents bring fragmentation, and with it the compaction the commandments forbid. |
| 5 | What a commit after a boot into the past does | New epoch above all others with the old one as parent; refuse to commit (read-only past); drop the epochs after it | New epoch with a parent. Epochs then never regress, which Milestone 0 proved and tests, and nothing is destroyed by looking at the past. |
| 6 | A block of the wanted epoch fails its hash | Resume the newest epoch that verifies whole and report every epoch skipped; or refuse to boot | Resume the newest whole epoch, loudly. A boot that named its epoch gets no substitute: it reports and halts. No epoch whole: `NO VALID CHECKPOINT` and `damaged`. |
| 7 | Workload | The counter with a table of past values; or the bare counter | The table. With the bare counter every delta is the whole store and "incremental" is never exercised under QEMU. |
| 8 | Where the verified code lives | A new crate `tardis-epoch` over `tardis-slot`, whose device model is widened to the whole device; or everything inside `tardis-slot` | A new crate. `tardis-slot` cannot stay untouched: its model has no sector past slot B. The change is confined to geometry and the device axioms, and its proofs are run again and then used as lemmas. |
| 9 | Damage to a block that every epoch shares | Accept it and report it; or write every block twice (a mirrored arena) | Accept and report, for this milestone. It is bit rot, outside the crash model, and Milestone 0's tolerance of it was a side effect of full images. Mirroring doubles the arena and the block writes and can come later without a format change to the root beyond a second block number. **This is a real step down from Milestone 0 and yours to weigh.** |

## Review of the first draft

One adversarial review found ten problems in the first draft; the text above has them
fixed. The three that would have been bugs:

- The first draft wrote blocks before any flush. After a failed commit the next one would
  have planned on a root that was not durable, and a crash could then return an older
  root with an epoch destroyed. Fixed by steps 1 and 2 of the commit protocol.
- It said `tardis-slot` would not change. That crate's device model ends at slot B.
- Its retention claim counted acknowledged epochs. An epoch that reaches its commit
  point without an acknowledgement takes a place in the K, so the claim was false after a
  failed commit. J4 is restated.

The others: no hash-identifies-block assumption (decision 3 changed from hashes to
bytes), the serial properties that a boot into the past contradicts, determinism of the
live image and not of free blocks, the weaker tolerance of bit rot (decision 9), a false
lemma 1, the root encoding, and the missing RED rows.

What held up under the same review: writing only blocks free in the good root, in every
interleaving tried once the first fix is in; the space bound, which is sufficient and
tight; and J7.

## Risks

- **Root size.** K maps of S cells is small at this scale (dozens of cells) and grows as
  K × S. A namespace or a large heap will need the maps themselves to share structure.
  That is a later milestone; this one states the bound and checks it at build time.
- **Lemma 9.** The refinement proof now spans two layers. The mitigation is the one in
  the build order: the block layer adds only writes that the frame lemma (3) covers.
- **Commit time.** Hashing every page at every commit is linear in the store. It does not
  disturb determinism, because the trigger is armed when the task resumes.

## Definition of done

Milestone 1 is done when every box below is ticked, with no TODO, FIXME or stub left in the crates.

- [x] The nine open decisions are recorded in ADR 0002 (`docs/adr/0002-milestone-1-decisions.md`, sections 1 to 9 and the table "Decisions at a glance"; the choices made while building are in its two "Notes" sections)
- [x] The Verus epoch model verifies, lemmas 1 to 9 proved, no `assume`, and no trusted assumption beyond Milestone 0's (`scripts/verify.sh`, the full run of 2026-12-14: `tardis-slot` 171 items and `tardis-epoch` 298 items, 0 errors; its strict guard finds no `assume`, `admit`, trusted item or `verifier::` attribute in `crates/tardis-epoch/src`)
- [x] Every Milestone 0 gate is still green, `tardis-slot`'s proofs over the widened device model included (on the development container at the Milestone 1 head: `cargo fmt --all --check`, the four clippy commands of `CLAUDE.md`, `scripts/verify.sh`, the host tests, the QEMU tests, the coverage floors and `RUSTDOCFLAGS="-D warnings" cargo doc --no-deps`; the Milestone 0 rows pass against the Milestone 1 kernel, judged by the restated checkers. That the same gates are green on GitHub is the CI box below)
- [x] Every test in the RED table exists and passes (the maps "Rows and the host tests that check them" above; `cargo test -p tardis-slot` 109, `-p tardis-epoch` 40, `-p tardis-harness --lib --test model` 195, `-p tardis-kernel --lib` 29 and `-p tardis-harness --test qemu` 32 tests, 0 failed. The row "Root decoder fuzz" is the fuzz box below, "Kill anywhere, with history" the kill box)
- [x] Kill-anywhere with history has run at least 1,000 schedules without a failure (`docs/evidence/milestone-1-kill-schedules-1000.log`: 1,000 schedules with distinct seeds, 0 failures, every boot judged by every checker; 1,986 kills, 400 of them in the block writes of a commit, 113 inside the slot commit before its commit point, 47 after it and before the acknowledgement; 510 of the killed boots, in 427 schedules, named an epoch. Sources of commit `cd4b5a7`; the head of the log names the QEMU version and the command)
- [x] The determinism test with history passes on two separate hosts (`docs/evidence/milestone-1-determinism.md`: three runs on the development container, and CI run 49255512654 on a GitHub-hosted `ubuntu-24.04` runner at commit `57c6565`, where `determinism::golden` and `determinism::golden_history` pass against digests written on the container)
- [x] The root decoder fuzz target has run for an hour with no findings (`docs/evidence/milestone-1-fuzz-one-hour.md`, with both libFuzzer logs in full: `decode_root` 116,347,737 runs and `decode_entry` 533,571,903 runs in 3,701 s each, no artifact)
- [x] Host crates meet the coverage floor, and CI is green end to end (`docs/evidence/milestone-1-coverage.md`, `tardis-slot` 98.96%, `tardis-epoch` 98.58%, `tardis-harness` 98.65% of lines; CI run 49255512654 at commit `57c6565` is green in all three jobs: Verus, the host job with the QEMU tests and coverage floors, and the fuzz crates. The hand-started kill-schedule job is skipped by design)
- [x] The iai-callgrind baseline covers a delta commit next to the full encode (`crates/tardis-epoch/benches/commit.baseline.txt` next to `crates/tardis-slot/benches/encode.baseline.txt`; run again on 2026-12-14 with no change in any instruction count, `docs/evidence/milestone-1-coverage.md`: one changed cell of 64 costs 2,309,123 instructions, all 64 cost 7,174,110)
- [x] A recorded demo shows the counter resuming from the newest epoch after a kill, and from an older epoch on request (`docs/demo/milestone-1/`: `demo.gif`, eight frames, four serial transcripts. Killed after `COMMIT 16 152`, the next boot prints `RESUME 16 152`; a later boot asks for epoch 15, prints `RESUME 15 142`, shows `EPOCH: 15`, `COUNTER: 142` and commits epoch 23 with parent 15. As tests: `history::boot_into_the_past`, `history::retained_epochs_are_listed`)
- [x] `CLAUDE.md`, README and public API doc comments cover the new crate and the changed contract (`crates/tardis-epoch/CLAUDE.md` and `README.md`; the root `CLAUDE.md` and `README.md` and the kernel and harness ones describe `RETAIN`, `NO SUCH EPOCH`, `# DAMAGED BLOCK`, `resume_epoch` and the arena; `missing_docs` is a workspace lint, clippy runs with `-D warnings`, and `RUSTDOCFLAGS="-D warnings" cargo doc --no-deps` passes)

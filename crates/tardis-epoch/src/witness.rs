//! Checks that the lemmas are not vacuous.
//!
//! A lemma whose preconditions nothing satisfies proves nothing. This module builds a
//! concrete image (K = 1, one cell, two blocks, a codec that inverts on the entries it
//! meets) and a concrete trace of the machine from a blank device: a first commit that
//! is acknowledged, a second whose slot commit fails, and its retry in the same boot.
//! The trace satisfies the invariant at its start, and its states meet the
//! preconditions of `commit_reads_back`, `retry_plans_on_durable` and
//! `past_boot_extends`; every other lemma of `proofs` takes a trace and a state of it.
//! A crash with a pending block write is a step too.
use vstd::prelude::*;

#[cfg(verus_only)]
use crate::alloc::{
    alloc_is_free_and_total, free_below, index_of, lemma_cells_of_index, lemma_index_of,
};
#[cfg(verus_only)]
use crate::delta::{delta_of, lemma_delta_from_empty};
#[cfg(verus_only)]
use crate::machine::*;
#[cfg(verus_only)]
use crate::plan::{Config, Plan};
#[cfg(verus_only)]
use crate::proofs::{
    commit_reads_back, lemma_init_inv, lemma_trace_inv, past_boot_extends, retry_plans_on_durable,
};
#[cfg(verus_only)]
use crate::retain::{is_max, last_k, lemma_last_k_insert_top, lemma_max_is, retain};
#[cfg(verus_only)]
use crate::root::*;
#[cfg(verus_only)]
use tardis_slot::algebra::{Store, Value};
#[cfg(verus_only)]
use tardis_slot::codec::{cells_of, lemma_cells_of_store};
#[cfg(verus_only)]
use tardis_slot::model::{commit_pre, commit_step, recover, Checkpoint, Disk, Slot, Which};
#[cfg(verus_only)]
use tardis_slot::refine::commit_outcome;

verus! {

/// The value of the cell in the first commit.
pub open spec fn v1() -> Value {
    seq![7u8]
}

/// The value of the cell in the second commit.
pub open spec fn v2() -> Value {
    seq![8u8]
}

/// The store of the first commit.
pub open spec fn store1() -> Store {
    map![0nat => v1()]
}

/// The store of the second commit.
pub open spec fn store2() -> Store {
    map![0nat => v2()]
}

/// The image without its codec: K = 1, one cell, two blocks.
pub open spec fn cfg0() -> Config {
    Config {
        k: 1,
        cells: set![0nat],
        blocks: 2,
        codec: Codec { enc: |e: Entry| Seq::<u8>::empty(), dec: |v: Value| None::<Entry> },
    }
}

/// The first commit, on a blank device.
pub open spec fn p1() -> Plan {
    Plan { good: None, resumed: 0, base: Map::empty(), store: store1() }
}

/// The root of the first commit.
pub open spec fn r1() -> Root {
    p1().root(cfg0())
}

/// The second commit, resuming epoch 1.
pub open spec fn p2() -> Plan {
    Plan { good: Some(r1()), resumed: 1, base: store1(), store: store2() }
}

/// A codec that encodes an entry as its epoch and decodes the two entries of the
/// trace.
pub open spec fn codec() -> Codec {
    Codec {
        enc: |e: Entry| seq![e.epoch as u8],
        dec: |v: Value|
            if v == seq![1u8] {
                Some(p1().entry(cfg0()))
            } else if v == seq![2u8] {
                Some(p2().entry(cfg0()))
            } else {
                None
            },
    }
}

/// The image.
pub open spec fn cfg() -> Config {
    Config { codec: codec(), ..cfg0() }
}

/// A device with no valid checkpoint.
pub open spec fn blank() -> Disk {
    Disk { a: Slot::Invalid, b: Slot::Invalid }
}

/// The disk after the first commit.
pub open spec fn d1() -> Disk {
    Disk { a: Slot::Valid(p1().checkpoint(cfg())), b: Slot::Invalid }
}

/// The machine of a blank device whose arena holds empty values.
pub open spec fn m0() -> Machine {
    Machine {
        slots: Slots::Quiet { disk: blank() },
        arena: seq![Seq::<u8>::empty(), Seq::<u8>::empty()],
        cur: seq![Seq::<u8>::empty(), Seq::<u8>::empty()],
        dirty: Set::empty(),
        phase: Phase::Idle,
        stores: Map::empty(),
        reached: Set::empty(),
        acks: Set::empty(),
        acked: 0,
    }
}

/// The machine after `Step::Start(p)`.
pub open spec fn after_start(m: Machine, p: Plan) -> Machine {
    Machine {
        slots: Slots::Quiet { disk: view(m.slots) },
        arena: m.cur,
        dirty: Set::empty(),
        phase: Phase::Writing { plan: p, done: 0 },
        stores: m.stores.insert(p.epoch(), p.store),
        reached: reach(cfg(), m.reached, view(m.slots)),
        ..m
    }
}

/// The machine after the first block write of plan `p` returned.
pub open spec fn after_write(m: Machine, p: Plan) -> Machine {
    Machine {
        cur: m.cur.update(p.writes(cfg())[0].0 as int, p.writes(cfg())[0].1),
        dirty: m.dirty.insert(p.writes(cfg())[0].0),
        phase: Phase::Writing { plan: p, done: 1 },
        ..m
    }
}

/// The machine after the flush of the block writes of plan `p`.
pub open spec fn after_flush(m: Machine, p: Plan) -> Machine {
    Machine { arena: m.cur, dirty: Set::empty(), phase: Phase::Written { plan: p }, ..m }
}

/// The trace: commit 1 acknowledged, commit 2 failed at its slot commit, commit 2
/// started again.
pub open spec fn states() -> Seq<Machine> {
    let m1 = after_start(m0(), p1());
    let m2 = after_write(m1, p1());
    let m3 = after_flush(m2, p1());
    let m4 = Machine {
        slots: Slots::Quiet { disk: d1() },
        phase: Phase::Idle,
        reached: m3.reached.insert(1),
        acks: m3.acks.insert(1),
        acked: 1,
        ..m3
    };
    let m5 = after_start(m4, p2());
    let m6 = after_write(m5, p2());
    let m7 = after_flush(m6, p2());
    let m8 = Machine {
        slots: Slots::Pending { from: d1(), next: p2().checkpoint(cfg()), view: d1() },
        phase: Phase::Idle,
        ..m7
    };
    let m9 = after_start(m8, p2());
    seq![m0(), m1, m2, m3, m4, m5, m6, m7, m8, m9]
}

/// The steps of the trace.
pub open spec fn steps() -> Seq<Step> {
    seq![
        Step::Start(p1()),
        Step::WriteOk,
        Step::FlushBlocks,
        Step::SlotOk(d1()),
        Step::Start(p2()),
        Step::WriteOk,
        Step::FlushBlocks,
        Step::SlotFailed(d1()),
        Step::Start(p2()),
    ]
}

/// The last `k` of small sets, by hand.
pub proof fn lemma_small_windows()
    ensures
        retain(1, Set::<nat>::empty(), 1) == set![1nat],
        retain(1, set![1nat], 2) == set![2nat],
        set![1nat].len() == 1,
{
    let e = Set::<nat>::empty();
    lemma_last_k_insert_top(e, 1, 1);
    assert(last_k(e, 0) == e);
    assert(e.insert(1) =~= set![1nat]);
    lemma_last_k_insert_top(set![1nat], 2, 1);
    assert(last_k(set![1nat], 0) == e);
    assert(e.insert(2) =~= set![2nat]);
    assert(set![1nat].len() == 1) by {
        assert(set![1nat] =~= e.insert(1));
    }
}

/// The plans: their epochs, deltas, writes, entries and roots.
pub proof fn lemma_plans()
    ensures
        cfg().wf(),
        p1().entry(cfg()) == p1().entry(cfg0()),
        p2().entry(cfg()) == p2().entry(cfg0()),
        p1().epoch() == 1,
        p1().root(cfg()).entries.dom() == set![1nat],
        p1().root(cfg()) == r1(),
        p1().writes(cfg()).len() == 1,
        p1().writes(cfg())[0] == (0nat, v1()),
        p1().entry(cfg()).cells.dom() == set![0nat],
        p1().entry(cfg()).cells[0] == cell_ref(v1(), 0),
        p1().entry(cfg()).epoch == 1,
        codec_inverts(cfg().codec, p1().root(cfg())),
        keyed(r1()),
        p1().checkpoint(cfg()).epoch == 1,
        root_of(cfg().codec, p1().checkpoint(cfg())) == Some(r1()),
        p2().epoch() == 2,
        p2().root(cfg()).entries.dom() == set![2nat],
        p2().writes(cfg()).len() == 1,
        p2().writes(cfg())[0] == (1nat, v2()),
        codec_inverts(cfg().codec, p2().root(cfg())),
        p2().entry(cfg()).cells.dom() == set![0nat],
        p2().entry(cfg()).cells[0].block == 1,
{
    lemma_small_windows();
    let c = cfg();
    // The geometry.
    assert(set![0nat].len() == 1) by {
        assert(set![0nat] =~= Set::<nat>::empty().insert(0));
    }
    // Plan 1: the delta is the whole store, written to block 0.
    let p = p1();
    lemma_delta_from_empty(store1());
    assert(p.delta() == store1());
    let empty_root = Root { entries: Map::empty() };
    assert(p.good_root() == empty_root);
    assert forall|b: nat| !referenced(empty_root).contains(b) by {
        if referenced(empty_root).contains(b) {
            let w = lemma_referenced_has_ref(empty_root, b);
        }
    }
    reveal_with_fuel(free_below, 3);
    assert(free_below(empty_root, 2) =~= seq![0nat, 1nat]);
    lemma_cells_of_store(store1());
    assert(store1().dom() =~= set![0nat]);
    lemma_index_of(store1(), 0);
    assert(cells_of(store1()).len() == 1);
    assert(index_of(store1(), 0) == 0);
    lemma_cells_of_index(store1(), 0);
    assert(p.writes(c) =~= seq![(0nat, v1())]);
    assert(p.epoch() == 1);
    assert(p.kept(c) == set![1nat]);
    let e1 = p.entry(c);
    assert(e1.cells[0] == cell_ref(v1(), 0));
    assert(p.root(c).entries.dom() == set![1nat]);
    assert(p.root(c).entries[1] == e1);
    assert((codec().enc)(e1) == seq![1u8]);
    assert(codec_inverts(c.codec, p.root(c)));
    assert(keyed(r1()));
    lemma_root_decodes(c.codec, r1());
    assert(is_max(r1().entries.dom(), 1));
    lemma_max_is(r1().entries.dom(), 1);
    // Plan 2: the cell changed, so it goes to the one free block, 1.
    let q = p2();
    assert(r1().entries.dom().len() > 0);
    assert(q.epoch() == 2);
    assert(v1() != v2()) by {
        assert(v1()[0] != v2()[0]);
    }
    assert(q.delta() =~= store2()) by {
        assert(store1().dom() =~= store2().dom());
    }
    assert(referenced(r1()).contains(0)) by {
        lemma_in_referenced(r1(), 1, 0);
    }
    assert(!referenced(r1()).contains(1)) by {
        if referenced(r1()).contains(1) {
            let w = lemma_referenced_has_ref(r1(), 1);
        }
    }
    assert(free_below(r1(), 2) =~= seq![1nat]);
    lemma_cells_of_store(store2());
    assert(store2().dom() =~= set![0nat]);
    lemma_index_of(store2(), 0);
    lemma_cells_of_index(store2(), 0);
    assert(index_of(store2(), 0) == 0);
    assert(q.writes(c) =~= seq![(1nat, v2())]);
    assert(q.kept(c) == set![2nat]);
    let e2 = q.entry(c);
    assert(e2.cells.dom() == store2().dom());
    assert(e2.cells[0].block == crate::alloc::placement(r1(), q.delta(), 2, 0));
    assert(q.root(c).entries[2] == e2);
    assert((codec().enc)(e2) == seq![2u8]);
    assert(seq![2u8] != seq![1u8]) by {
        assert(seq![2u8][0] != seq![1u8][0]);
    }
}

/// The trace is a trace of the machine, and it starts in the invariant.
pub proof fn witness_trace()
    ensures
        trace(cfg(), states(), steps()),
        inv(cfg(), states()[0]),
        states()[3].phase is Written,
        states()[8].slots is Pending,
        p2().good is Some,
{
    lemma_plans();
    let c = cfg();
    let tr = states();
    let st = steps();
    assert(init(c, m0()));
    lemma_init_inv(c, m0());
    let ck1 = p1().checkpoint(c);
    // Start 1: on the blank device.
    assert(rec_root(c.codec, blank()) is None);
    assert(start_ok(c, tr[0], p1()));
    assert(step(c, tr[0], tr[1], st[0]));
    assert(step(c, tr[1], tr[2], st[1]));
    assert(step(c, tr[2], tr[3], st[2]));
    // The slot commit of root 1 into slot A.
    assert(commit_pre(blank(), Which::A, ck1) && commit_step(blank(), d1(), Which::A, ck1));
    assert(commit_outcome(blank(), d1(), ck1));
    assert(recover(d1()) == Some(ck1));
    assert(step(c, tr[3], tr[4], st[3]));
    // Start 2: on root 1, resuming epoch 1.
    assert(rec_root(c.codec, d1()) == Some(r1()));
    assert(tr[4].stores[1] == store1());
    assert(start_ok(c, tr[4], p2()));
    assert(step(c, tr[4], tr[5], st[4]));
    assert(step(c, tr[5], tr[6], st[5]));
    assert(step(c, tr[6], tr[7], st[6]));
    // The slot commit of root 2 fails and leaves the disk as it was.
    assert(commit_outcome(d1(), d1(), p2().checkpoint(c)));
    assert(step(c, tr[7], tr[8], st[7]));
    // The retry plans on the same root after its flush.
    assert(tr[8].stores[1] == store1());
    assert(start_ok(c, tr[8], p2()));
    assert(step(c, tr[8], tr[9], st[8]));
    assert forall|i: int| 0 <= i < st.len() implies step(c, #[trigger] tr[i], tr[i + 1], st[i]) by {
        if i == 0 {
        } else if i == 1 {
        } else if i == 2 {
        } else if i == 3 {
        } else if i == 4 {
        } else if i == 5 {
        } else if i == 6 {
        } else if i == 7 {
        } else {
            assert(i == 8);
        }
    }
}

/// The main lemmas apply to states of the trace, so their preconditions are
/// satisfiable.
pub proof fn witness_lemmas_apply()
    ensures
        inv(cfg(), states()[4]),
        good(cfg(), states()[4]) == Some(r1()),
        inv(cfg(), states()[9]),
{
    witness_trace();
    let c = cfg();
    let tr = states();
    let st = steps();
    lemma_trace_inv(c, tr, st, 3);
    assert(step(c, tr[3], tr[4], st[3]));
    commit_reads_back(c, tr[3], tr[4], d1());
    lemma_plans();
    lemma_trace_inv(c, tr, st, 4);
    assert(step(c, tr[4], tr[5], st[4]));
    past_boot_extends(c, tr[4], tr[5], p2());
    lemma_trace_inv(c, tr, st, 8);
    assert(step(c, tr[8], tr[9], st[8]));
    retry_plans_on_durable(c, tr[8], tr[9], p2(), d1());
    lemma_trace_inv(c, tr, st, 9);
}

/// A crash with a block write pending is a step: the dirty block may hold anything
/// afterwards, and the blank device still recovers nothing.
pub proof fn witness_crash()
    ensures
        step(
            cfg(),
            states()[2],
            Machine {
                slots: Slots::Quiet { disk: blank() },
                arena: seq![seq![9u8], Seq::<u8>::empty()],
                cur: seq![seq![9u8], Seq::<u8>::empty()],
                dirty: Set::empty(),
                phase: Phase::Idle,
                reached: Set::empty(),
                ..states()[2]
            },
            Step::Crash(blank(), seq![seq![9u8], Seq::<u8>::empty()]),
        ),
{
    lemma_plans();
    let m = states()[2];
    assert(m.dirty.contains(0));
    assert(rec_root(cfg().codec, blank()) is None);
    assert(reach(cfg(), m.reached, blank()) == Set::<nat>::empty());
}

/// The value of the cell in a third store.
pub open spec fn v3() -> Value {
    seq![9u8]
}

/// The disk a failed slot commit of root 2 may leave for reads: both slots valid,
/// root 2 newest.
pub open spec fn d2() -> Disk {
    Disk { a: Slot::Valid(p1().checkpoint(cfg())), b: Slot::Valid(p2().checkpoint(cfg())) }
}

/// The state after the slot commit of root 2 failed with the new root in what reads
/// return.
pub open spec fn m8_landed() -> Machine {
    Machine {
        slots: Slots::Pending { from: d1(), next: p2().checkpoint(cfg()), view: d2() },
        phase: Phase::Idle,
        ..states()[7]
    }
}

/// A plan made on what reads return without the flush of step 2.
pub open spec fn unflushed_plan() -> Plan {
    Plan {
        good: rec_root(cfg().codec, view(m8_landed().slots)),
        resumed: 2,
        base: store2(),
        store: map![0nat => v3()],
    }
}

/// Why the flush of step 2 is needed (negative control).
///
/// After a slot commit that failed with the new root in what reads return (a reachable
/// state of the machine, in which the invariant holds), a commit that planned on that
/// root without flushing first would write block 0, which epoch 1 of the durable root
/// refers to. A crash that keeps that write and brings back the durable root leaves
/// epoch 1 reading as something other than its store. `Step::Start` plans only after a
/// successful flush, and `retry_plans_on_durable` shows that then no such crash
/// outcome exists.
pub proof fn witness_flush_is_needed()
    ensures
        step(cfg(), states()[7], m8_landed(), Step::SlotFailed(d2())),
        inv(cfg(), m8_landed()),
        unflushed_plan().writes(cfg())[0].0 == 0,
        slot_outcome(m8_landed().slots, d1()),
        rec_root(cfg().codec, d1()) == Some(r1()),
        r1().entries.dom().contains(1),
        read(m8_landed().arena.update(0, v3()), r1().entries[1]) != Some(m8_landed().stores[1]),
{
    witness_trace();
    lemma_plans();
    let c = cfg();
    let tr = states();
    let st = steps();
    let ck1 = p1().checkpoint(c);
    let ck2 = p2().checkpoint(c);
    lemma_trace_inv(c, tr, st, 7);
    // The failed slot commit left root 2 in slot B of what reads return.
    lemma_root_decodes(c.codec, p2().root(c));
    let r2 = p2().root(c);
    assert(r2.entries.dom().len() > 0) by {
        assert(r2.entries.dom().contains(2));
    }
    assert(keyed(r2)) by {
        assert(r2.entries[2] == p2().entry(c));
    }
    lemma_root_decodes(c.codec, r2);
    assert(ck2.epoch == 2) by {
        assert(is_max(r2.entries.dom(), 2));
        lemma_max_is(r2.entries.dom(), 2);
    }
    assert(commit_pre(d1(), Which::B, ck2) && commit_step(d1(), d2(), Which::B, ck2));
    assert(commit_outcome(d1(), d2(), ck2));
    assert(step(c, tr[7], m8_landed(), Step::SlotFailed(d2())));
    crate::proofs::lemma_step_inv(c, tr[7], m8_landed(), Step::SlotFailed(d2()));
    // Planning on root 2 frees block 0, which root 1 still refers to.
    assert(recover(d2()) == Some(ck2));
    assert(rec_root(c.codec, d2()) == Some(r2));
    let q = unflushed_plan();
    assert(q.good_root() == r2);
    assert(r2.entries.dom() =~= set![2nat]);
    assert(referenced(r2).contains(1)) by {
        assert(r2.entries[2].cells.dom().contains(0));
        lemma_in_referenced(r2, 2, 0);
    }
    assert(!referenced(r2).contains(0)) by {
        if referenced(r2).contains(0) {
            let w = lemma_referenced_has_ref(r2, 0);
            assert(w.0 == 2);
        }
    }
    reveal_with_fuel(free_below, 3);
    assert(free_below(r2, 2) =~= seq![0nat]);
    assert(v2() != v3()) by {
        assert(v2()[0] != v3()[0]);
    }
    let s3 = map![0nat => v3()];
    assert(q.delta() =~= s3) by {
        assert(store2().dom() =~= s3.dom());
    }
    lemma_cells_of_store(s3);
    assert(s3.dom() =~= set![0nat]);
    lemma_index_of(s3, 0);
    assert(q.writes(c)[0].0 == 0);
    // A crash that brings back root 1 and keeps the write of block 0.
    assert(slot_outcome(m8_landed().slots, d1()));
    assert(recover(d1()) == Some(ck1));
    let e1 = r1().entries[1];
    assert(e1 == p1().entry(c));
    assert(m8_landed().stores[1] == store1());
    let a = m8_landed().arena.update(0, v3());
    assert(a[0] == v3());
    assert(v1() != v3()) by {
        assert(v1()[0] != v3()[0]);
    }
    if read(a, e1) is Some {
        assert(read(a, e1).unwrap()[0] == a[0]);
        assert(store1()[0] == v1());
    }
}

} // verus!

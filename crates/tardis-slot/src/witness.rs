//! Checks that the specifications are not vacuous.
//!
//! A lemma whose preconditions nothing satisfies, or an axiom set that nothing
//! satisfies, proves nothing. This module exhibits, for each lemma, concrete values
//! that meet its preconditions, and for the crash axioms a concrete crash relation that
//! satisfies both of them and still allows a crash to leave old, new and damaged
//! sectors behind.
use vstd::prelude::*;

#[cfg(verus_only)]
use crate::algebra::Store;
#[cfg(verus_only)]
use crate::axioms::{
    after_write, crash_model, lemma_after_write_wf, lemma_quiescent_reads_intact,
    lemma_with_sector, sector, with_sector, DevState,
};
#[cfg(verus_only)]
use crate::codec::{
    ascending, cells_of, cells_representable, decode_checkpoint, decode_header, encode,
    encode_canonical, encode_cells, lemma_cells_of_store_of, magic, representable, store_of, zeros,
    CellList, SECTOR_SIZE,
};
#[cfg(verus_only)]
use crate::model::{
    commit_pre, commit_step, commit_trace, history, recover, run_history, Checkpoint, Disk, Run,
    Slot, Which,
};
#[cfg(verus_only)]
use crate::proofs::{
    ack_implies_durable, commit_step_safe, commit_step_safe_first, commit_trace_safe,
    epochs_monotone,
};

verus! {

/// A checkpoint at `epoch` with an empty store.
pub open spec fn sample(epoch: nat) -> Checkpoint {
    Checkpoint { epoch, store: Map::empty() }
}

/// A disk with checkpoint 1 in slot A and whatever `b` is in slot B.
pub open spec fn disk_with(b: Slot) -> Disk {
    Disk { a: Slot::Valid(sample(1)), b }
}

/// Lemma 1 is not vacuous: a step that commits epoch 2 next to a good epoch 1 meets its
/// preconditions, and so does a step that leaves a stale epoch-0 target in place. The
/// first-commit form is met by an empty disk.
pub proof fn witness_commit_step_safe()
    ensures
        recover(disk_with(Slot::Valid(sample(2)))) == Some(sample(2)),
        recover(disk_with(Slot::Invalid)) == Some(sample(1)),
        recover(disk_with(Slot::Valid(sample(0)))) == Some(sample(1)),
{
    let pre = disk_with(Slot::Invalid);
    let committed = disk_with(Slot::Valid(sample(2)));
    let stale = disk_with(Slot::Valid(sample(0)));
    assert(commit_step(pre, committed, Which::B, sample(2)));
    commit_step_safe(pre, committed, Which::B, sample(2), sample(1));
    assert(commit_step(stale, stale, Which::B, sample(2)));
    commit_step_safe(stale, stale, Which::B, sample(2), sample(1));
    let blank = Disk { a: Slot::Invalid, b: Slot::Invalid };
    let first = Disk { a: Slot::Valid(sample(1)), b: Slot::Invalid };
    assert(commit_step(blank, first, Which::A, sample(1)));
    commit_step_safe_first(blank, first, Which::A, sample(1));
    assert(recover(first) == Some(sample(1)));
}

/// Lemma 3 is not vacuous: stale target, torn target, committed target is a commit
/// trace, and at its end recovery returns the new checkpoint.
pub proof fn witness_commit_trace_safe()
    ensures
        exists|tr: Seq<Disk>|
            #![trigger commit_trace(tr, Which::B, sample(2))]
            commit_trace(tr, Which::B, sample(2)) && tr.len() == 3 && recover(tr[2]) == Some(
                sample(2),
            ) && recover(tr[1]) == Some(sample(1)),
{
    let tr = seq![
        disk_with(Slot::Valid(sample(0))),
        disk_with(Slot::Invalid),
        disk_with(Slot::Valid(sample(2))),
    ];
    assert(commit_pre(tr[0], Which::B, sample(2)));
    assert(commit_step(tr[0], tr[1], Which::B, sample(2)));
    assert(commit_step(tr[1], tr[2], Which::B, sample(2)));
    assert(commit_trace(tr, Which::B, sample(2)));
    commit_trace_safe(tr, Which::B, sample(2), 2);
}

/// Lemma 4 is not vacuous: blank disk, epoch 1 in A, epoch 2 in B, then a crashed
/// commit of epoch 3 that tore A, is a history whose recovered epochs are 0, 1, 2, 2.
pub proof fn witness_epochs_monotone()
    ensures
        exists|h: Seq<Disk>|
            #![trigger history(h)]
            history(h) && h.len() == 4 && recover(h[0]) is None && recover(h[3]) == Some(sample(2)),
{
    let h = seq![
        Disk { a: Slot::Invalid, b: Slot::Invalid },
        Disk { a: Slot::Valid(sample(1)), b: Slot::Invalid },
        Disk { a: Slot::Valid(sample(1)), b: Slot::Valid(sample(2)) },
        Disk { a: Slot::Invalid, b: Slot::Valid(sample(2)) },
    ];
    assert(commit_pre(h[0], Which::A, sample(1)) && commit_step(h[0], h[1], Which::A, sample(1)));
    assert(commit_pre(h[1], Which::B, sample(2)) && commit_step(h[1], h[2], Which::B, sample(2)));
    assert(commit_pre(h[2], Which::A, sample(3)) && commit_step(h[2], h[3], Which::A, sample(3)));
    assert(history(h));
    epochs_monotone(h, 0, 3);
}

/// Lemma 5 is not vacuous: a run that acknowledges epoch 1, then crashes while
/// committing epoch 2, is a run history, and the acknowledged epoch 1 is still
/// recovered afterwards.
pub proof fn witness_ack_implies_durable()
    ensures
        exists|h: Seq<Run>|
            #![trigger run_history(h)]
            run_history(h) && h.len() == 3 && h[1].acked == 1 && recover(h[2].disk) == Some(
                sample(1),
            ),
{
    let h = seq![
        Run { disk: Disk { a: Slot::Invalid, b: Slot::Invalid }, acked: 0 },
        Run { disk: Disk { a: Slot::Valid(sample(1)), b: Slot::Invalid }, acked: 1 },
        Run { disk: Disk { a: Slot::Valid(sample(1)), b: Slot::Invalid }, acked: 1 },
    ];
    assert(commit_pre(h[0].disk, Which::A, sample(1)) && commit_step(
        h[0].disk,
        h[1].disk,
        Which::A,
        sample(1),
    ));
    assert(run_history(h));
    ack_implies_durable(h, 1, 2);
}

/// A store with the single cell 7 holding the bytes 1, 2, 3.
pub open spec fn one_cell() -> CellList {
    seq![(7nat, seq![1u8, 2u8, 3u8])]
}

/// Lemma 6 is not vacuous: the empty checkpoint and a one-cell checkpoint are both
/// representable, their encodings have the expected lengths, and they decode back.
pub proof fn witness_encode_canonical()
    ensures
        representable(sample(1)),
        encode(sample(1)).len() == SECTOR_SIZE,
        decode_checkpoint(encode(sample(1))) == Some(sample(1)),
        representable(Checkpoint { epoch: 5, store: store_of(one_cell()) }),
        encode(Checkpoint { epoch: 5, store: store_of(one_cell()) }).len() == SECTOR_SIZE + 19,
        decode_checkpoint(encode(Checkpoint { epoch: 5, store: store_of(one_cell()) })) == Some(
            Checkpoint { epoch: 5, store: store_of(one_cell()) },
        ),
{
    vstd::bytes::lemma_auto_spec_u64_to_from_le_bytes();
    let empty: Store = Map::empty();
    assert(empty.dom().len() == 0);
    assert(cells_of(empty) =~= Seq::empty());
    assert(encode_cells(cells_of(empty)) =~= Seq::empty());
    encode_canonical(sample(1), sample(1), Seq::empty());

    let l = one_cell();
    assert(ascending(l));
    assert(cells_representable(l));
    lemma_cells_of_store_of(l);
    let c = Checkpoint { epoch: 5, store: store_of(l) };
    assert(l.skip(1) =~= Seq::empty());
    assert(encode_cells(l.skip(1)) =~= Seq::empty());
    assert(encode_cells(l).len() == 19);
    encode_canonical(c, c, Seq::empty());
}

/// The crash axioms are consistent: reading the crash relation as `crash_model`
/// makes both axioms true, and that reading is not empty, because the persisted
/// contents are always a possible crash outcome.
pub proof fn lemma_crash_axioms_have_a_model(s: DevState, c: Seq<u8>, lba: nat)
    requires
        s.wf(),
        crash_model(s, c),
    ensures
        c.len() == s.persisted.len(),
        lba < s.sectors() && !s.in_flight(lba) ==> sector(c, lba) == sector(s.persisted, lba),
        (lba == 0 || lba == s.slot_sectors) && s.header_writes_clean(lba) && decode_header(
            sector(c, lba),
        ) is Some ==> sector(c, lba) == sector(s.persisted, lba) || s.written(lba, sector(c, lba)),
        crash_model(s, s.persisted),
{
}

/// A well-formed device state exists: one sector per slot, all zero, nothing pending.
pub open spec fn blank_device() -> DevState {
    DevState {
        slot_sectors: 1,
        arena_sectors: 0,
        persisted: zeros(2 * SECTOR_SIZE as nat),
        current: zeros(2 * SECTOR_SIZE as nat),
        pending: Seq::empty(),
    }
}

/// A well-formed device state with an arena exists: one sector per slot and one arena
/// sector, all zero, nothing pending.
pub open spec fn arena_device() -> DevState {
    DevState {
        slot_sectors: 1,
        arena_sectors: 1,
        persisted: zeros(3 * SECTOR_SIZE as nat),
        current: zeros(3 * SECTOR_SIZE as nat),
        pending: Seq::empty(),
    }
}

/// A sector of zeros does not pass the header checks.
pub proof fn lemma_zero_sector_is_not_a_header()
    ensures
        decode_header(zeros(SECTOR_SIZE as nat)) is None,
{
    let z = zeros(SECTOR_SIZE as nat);
    assert(z.subrange(0, 8)[0] == 0u8);
    assert(magic()[0] == 0x54u8);
}

/// The crash model is not degenerate. After one write to a quiescent device, a crash
/// may leave the old contents, the new contents, or the sector zeroed (standing for a
/// damaged sector that does not pass the header checks).
pub proof fn witness_crash_model(s: DevState, lba: nat, data: Seq<u8>)
    requires
        s.wf(),
        s.pending.len() == 0,
        lba < s.sectors(),
        data.len() == SECTOR_SIZE,
    ensures
        blank_device().wf(),
        arena_device().wf(),
        arena_device().in_arena(2),
        after_write(s, lba, data).wf(),
        crash_model(after_write(s, lba, data), s.persisted),
        crash_model(after_write(s, lba, data), after_write(s, lba, data).current),
        crash_model(
            after_write(s, lba, data),
            with_sector(s.persisted, lba, zeros(SECTOR_SIZE as nat)),
        ),
{
    let t = after_write(s, lba, data);
    lemma_after_write_wf(s, lba, data);
    lemma_with_sector(s.current, s.sectors(), lba, data);
    assert(crash_model(t, t.current)) by {
        assert forall|other: nat|
            (other == 0 || other == t.slot_sectors) && decode_header(
                #[trigger] sector(t.current, other),
            ) is Some implies sector(t.current, other) == sector(t.persisted, other) || t.written(
            other,
            sector(t.current, other),
        ) by {
            if other != lba {
                assert(!s.in_flight(other));
                assert(!t.in_flight(other));
            }
        }
    }
    let z = zeros(SECTOR_SIZE as nat);
    let torn = with_sector(s.persisted, lba, z);
    lemma_with_sector(s.persisted, s.sectors(), lba, z);
    lemma_zero_sector_is_not_a_header();
    assert(crash_model(t, torn)) by {
        assert forall|other: nat|
            (other == 0 || other == t.slot_sectors) && decode_header(
                #[trigger] sector(torn, other),
            ) is Some implies sector(torn, other) == sector(t.persisted, other) || t.written(
            other,
            sector(torn, other),
        ) by {
            if other != lba {
                assert(sector(torn, other) == sector(s.persisted, other));
            }
        }
    }
    let b = blank_device();
    assert(b.wf()) by {
        lemma_quiescent_reads_intact(b, 0);
        lemma_quiescent_reads_intact(b, b.slot_sectors);
        assert forall|k: nat| k < b.sectors() && !b.in_flight(k) implies #[trigger] sector(
            b.current,
            k,
        ) == sector(b.persisted, k) by {}
    }
    let a = arena_device();
    assert(a.wf()) by {
        lemma_quiescent_reads_intact(a, 0);
        lemma_quiescent_reads_intact(a, a.slot_sectors);
        assert forall|k: nat| k < a.sectors() && !a.in_flight(k) implies #[trigger] sector(
            a.current,
            k,
        ) == sector(a.persisted, k) by {}
    }
}

} // verus!

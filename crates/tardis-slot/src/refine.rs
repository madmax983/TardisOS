//! The refinement of the abstract slot model by the device: lemma 7
//! (`bytes_refine_slots`) and the link from the contract of `commit_exec` to lemma 5.
//!
//! # The protocol as device states
//!
//! A commit starts from a quiescent device `s0` (nothing pending) and moves through
//! four phases. Each phase is a predicate over the device state that mentions only what
//! a crash can see: the persisted contents and the pending writes.
//!
//! | Phase | Persisted | Pending |
//! |---|---|---|
//! | `phase_clear` | as before the commit | a zero sector for the target's header |
//! | `phase_payload` | target header harmless | payload sectors of the target, and a zero sector for its header |
//! | `phase_header` | target header zeros, new payload in place | the new header |
//! | `phase_done` | target decodes to the new checkpoint | nothing |
//!
//! In every phase the other slot is as persisted before the commit and nothing is
//! pending to it.
//!
//! A header sector is *harmless* when it does not pass the header checks, or carries an
//! epoch that recovery does not prefer over the other slot. While the target's header
//! is harmless, no payload a crash leaves behind can make recovery choose the target.
//!
//! # Why the header is zeroed first
//!
//! A new header is written only over a header sector that durably holds zeros. So the
//! commit first writes zeros over whatever the target's header sector holds, in the
//! same flush as the payload, and writes the new header after that flush. This is the
//! discipline under which the hash assumption is made (`header_writes_clean` in
//! [`crate::axioms`]). Without it, a torn header write over the remnant of an earlier
//! torn header write can reassemble the earlier header, and the checkpoint of a commit
//! that was abandoned would be recovered.
//!
//! The clear phase, with a flush of its own, exists for one case: the target is
//! invalid but its header sector still passes the header checks (what outside damage
//! to a payload leaves). Such a header may carry any epoch and is not harmless, so it
//! must be gone durably before the payload under it is touched.
//!
//! # Lemma 7
//!
//! `bytes_refine_slots`: in any of the four phases, whatever bytes a crash leaves
//! behind under the crash model decode to a disk that is one `commit_step` from the
//! disk before the commit. The hash assumption (trusted assumption 3) is used for the
//! target's header sector only: while a zero sector is pending to it, and while the new
//! header is pending to it.
//!
//! The same holds for the bytes the device reads back without a crash
//! (`lemma_model_refines_slots` with `lemma_reads_obey_model`), which is what covers a
//! caller that carries on after a device error.
//!
//! # From the model to `commit_exec`
//!
//! `commit_post` is the contract of `commit_exec`. The corollaries at the end of this
//! file state the design's invariants for it: `commit_exec_recovers_old_or_new` (I1
//! and I3), `recovered_epochs_never_decrease` (lemma 4) and
//! `acknowledged_commits_stay_durable` (lemma 5, I4).
use vstd::prelude::*;

use crate::axioms::DevState;
#[cfg(verus_only)]
use crate::axioms::{
    after_failed_write, after_flush, after_write, crash_model, crash_possible,
    lemma_after_flush_wf, lemma_after_write_wf, lemma_crash_obeys_model,
    lemma_images_equal_by_sector, lemma_reads_obey_model, lemma_with_sector, sector,
};
#[cfg(verus_only)]
use crate::codec::{
    decode, decode_checkpoint, decode_header, encode, encode_canonical, encode_header,
    encode_store, fits, lemma_decode_encode_header, magic, representable, slot_bytes, slot_of,
    zeros,
};
use crate::model::Checkpoint;
#[cfg(verus_only)]
use crate::model::{
    attempt, commit_pre, commit_step, epoch_of, get, history, latest, other, recover, run_history,
    run_step, Disk, Run, Slot, Which,
};
#[cfg(verus_only)]
use crate::proofs::{ack_implies_durable, commit_step_recovers, epochs_monotone, recover_is_max};

verus! {

// ---------------------------------------------------------------------------------------
// Geometry
// ---------------------------------------------------------------------------------------
/// The LBA of the header sector of slot `w` when a slot is `ss` sectors long.
pub open spec fn slot_base(ss: nat, w: Which) -> nat {
    match w {
        Which::A => 0,
        Which::B => ss,
    }
}

/// Whether sector `lba` belongs to slot `w`.
pub open spec fn in_slot(ss: nat, w: Which, lba: nat) -> bool {
    slot_base(ss, w) <= lba < slot_base(ss, w) + ss
}

/// Sectors needed to hold `len` bytes.
pub open spec fn sectors_for(len: nat) -> nat {
    ((len + 511) / 512) as nat
}

/// Sector `j` of the bytes `enc` laid out from the start of a slot, the last sector
/// padded with zeros.
pub open spec fn chunk(enc: Seq<u8>, j: nat) -> Seq<u8> {
    Seq::new(
        512,
        |i: int|
            if j * 512 + i < enc.len() {
                enc[j * 512 + i]
            } else {
                0u8
            },
    )
}

/// The abstract disk a device state persists.
pub open spec fn disk_of(s: DevState) -> Disk {
    decode(s.persisted, s.slot_sectors)
}

// ---------------------------------------------------------------------------------------
// The phases of a commit
// ---------------------------------------------------------------------------------------
/// Whether the header sector `h` in target `t` cannot make recovery choose the target:
/// it fails the header checks, or its epoch loses against the other slot of `d0`.
pub open spec fn header_harmless(h: Seq<u8>, d0: Disk, t: Which) -> bool {
    match decode_header(h) {
        None => true,
        Some(hd) => match get(d0, other(t)) {
            Slot::Invalid => false,
            Slot::Valid(g) => match t {
                Which::A => g.epoch > hd.epoch,
                Which::B => g.epoch >= hd.epoch,
            },
        },
    }
}

/// Whether sector `lba` of a device like `s0` lies outside the slot `t`: in the other
/// slot or in the arena.
pub open spec fn outside_target(s0: DevState, t: Which, lba: nat) -> bool {
    lba < s0.sectors() && !in_slot(s0.slot_sectors, t, lba)
}

/// What holds in every phase: every sector outside the target (the other slot and the
/// arena) is persisted as before the commit, and every pending write goes to the
/// target slot.
pub open spec fn frame(s0: DevState, s: DevState, t: Which) -> bool {
    &&& s.wf()
    &&& s.slot_sectors == s0.slot_sectors
    &&& s.arena_sectors == s0.arena_sectors
    &&& forall|lba: nat|
        outside_target(s0, t, lba) ==> #[trigger] sector(s.persisted, lba) == sector(
            s0.persisted,
            lba,
        )
    &&& forall|k: int|
        0 <= k < s.pending.len() ==> in_slot(s0.slot_sectors, t, (#[trigger] s.pending[k]).0)
}

/// Clearing a leftover header: nothing is persisted yet, and the only write that can
/// be pending is a zero sector for the target's header.
pub open spec fn phase_clear(s0: DevState, s: DevState, t: Which) -> bool {
    &&& frame(s0, s, t)
    &&& s.persisted == s0.persisted
    &&& forall|k: int|
        0 <= k < s.pending.len() ==> #[trigger] s.pending[k] == (
            slot_base(s0.slot_sectors, t),
            zeros(512),
        )
}

/// Writing the payload: the target's persisted header is harmless, and the only thing
/// being written to it is a sector of zeros.
pub open spec fn phase_payload(s0: DevState, s: DevState, t: Which) -> bool {
    &&& frame(s0, s, t)
    &&& header_harmless(sector(s.persisted, slot_base(s0.slot_sectors, t)), disk_of(s0), t)
    &&& forall|k: int|
        0 <= k < s.pending.len() && (#[trigger] s.pending[k]).0 == slot_base(s0.slot_sectors, t)
            ==> s.pending[k].1 == zeros(512)
}

/// Whether sectors 1 onwards of slot `t` in the image `img` hold the encoding `enc`.
pub open spec fn payload_in_place(img: Seq<u8>, ss: nat, t: Which, enc: Seq<u8>) -> bool {
    forall|j: nat|
        1 <= j < sectors_for(enc.len()) ==> #[trigger] sector(img, slot_base(ss, t) + j) == chunk(
            enc,
            j,
        )
}

/// Writing the header: the new payload is persisted, the target's persisted header is
/// a sector of zeros, and the only write that can be pending is the new header.
pub open spec fn phase_header(s0: DevState, s: DevState, t: Which, next: Checkpoint) -> bool {
    &&& frame(s0, s, t)
    &&& sector(s.persisted, slot_base(s0.slot_sectors, t)) == zeros(512)
    &&& payload_in_place(s.persisted, s0.slot_sectors, t, encode(next))
    &&& forall|k: int|
        0 <= k < s.pending.len() ==> #[trigger] s.pending[k] == (
            slot_base(s0.slot_sectors, t),
            chunk(encode(next), 0),
        )
}

/// Committed: nothing is pending and the target persists the new checkpoint.
pub open spec fn phase_done(s0: DevState, s: DevState, t: Which, next: Checkpoint) -> bool {
    &&& frame(s0, s, t)
    &&& s.pending.len() == 0
    &&& get(disk_of(s), t) == Slot::Valid(next)
}

/// What a commit needs before its first write: a quiescent device, a target recovery
/// would not choose, a later epoch, and a checkpoint that fits a slot.
pub open spec fn commit_setup(s0: DevState, t: Which, next: Checkpoint) -> bool {
    &&& s0.wf()
    &&& s0.pending.len() == 0
    &&& commit_pre(disk_of(s0), t, next)
    &&& fits(next, s0.slot_sectors)
}

/// Whether `s` is a device state of a commit of `next` into target `t` that started
/// from the quiescent state `s0`.
pub open spec fn in_commit(s0: DevState, s: DevState, t: Which, next: Checkpoint) -> bool {
    &&& commit_setup(s0, t, next)
    &&& {
        ||| phase_clear(s0, s, t)
        ||| phase_payload(s0, s, t)
        ||| phase_header(s0, s, t, next)
        ||| phase_done(s0, s, t, next)
    }
}

// ---------------------------------------------------------------------------------------
// Sectors and slots
// ---------------------------------------------------------------------------------------
/// The slot `w` of a decoded device is what the bytes of that slot decode to.
pub proof fn lemma_get_decode(device: Seq<u8>, ss: nat, w: Which)
    ensures
        get(decode(device, ss), w) == slot_of(slot_bytes(device, ss, w)),
{
}

/// The first sector of the bytes of a slot is the slot's header sector, and the slot
/// is `ss` sectors long.
pub proof fn lemma_slot_header(device: Seq<u8>, ss: nat, w: Which)
    requires
        ss >= 1,
        device.len() >= 2 * ss * 512,
    ensures
        slot_bytes(device, ss, w).len() == ss * 512,
        slot_bytes(device, ss, w).subrange(0, 512) == sector(device, slot_base(ss, w)),
{
    assert(slot_bytes(device, ss, w).subrange(0, 512) =~= sector(device, slot_base(ss, w)));
}

/// Two device images that agree on every sector of a slot agree on the slot.
pub proof fn lemma_slot_bytes_by_sector(a: Seq<u8>, b: Seq<u8>, ss: nat, w: Which)
    requires
        a.len() >= 2 * ss * 512,
        b.len() >= 2 * ss * 512,
        forall|lba: nat| in_slot(ss, w, lba) ==> #[trigger] sector(a, lba) == sector(b, lba),
    ensures
        slot_bytes(a, ss, w) == slot_bytes(b, ss, w),
{
    let x = slot_bytes(a, ss, w);
    let y = slot_bytes(b, ss, w);
    let base = slot_base(ss, w);
    assert forall|i: int| 0 <= i < x.len() implies x[i] == y[i] by {
        let lba = (base + i / 512) as nat;
        let off = i % 512;
        assert(in_slot(ss, w, lba));
        assert(sector(a, lba) == sector(b, lba));
        assert(sector(a, lba)[off] == a[base * 512 + i]);
        assert(sector(b, lba)[off] == b[base * 512 + i]);
    }
    assert(x =~= y);
}

/// A slot whose sectors hold the chunks of `enc` starts with exactly `enc`.
pub proof fn lemma_slot_prefix(img: Seq<u8>, ss: nat, w: Which, enc: Seq<u8>)
    requires
        img.len() >= 2 * ss * 512,
        enc.len() <= ss * 512,
        forall|j: nat|
            j < sectors_for(enc.len()) ==> #[trigger] sector(img, slot_base(ss, w) + j) == chunk(
                enc,
                j,
            ),
    ensures
        slot_bytes(img, ss, w) == enc + slot_bytes(img, ss, w).subrange(
            enc.len() as int,
            ss * 512 as int,
        ),
{
    let slot = slot_bytes(img, ss, w);
    let base = slot_base(ss, w);
    let rest = slot.subrange(enc.len() as int, ss * 512 as int);
    assert forall|i: int| 0 <= i < enc.len() implies slot[i] == enc[i] by {
        let j = (i / 512) as nat;
        let off = i % 512;
        assert(j < sectors_for(enc.len()));
        assert(sector(img, base + j) == chunk(enc, j));
        assert(sector(img, base + j)[off] == img[base * 512 + i]);
        assert(chunk(enc, j)[off] == enc[i]);
    }
    assert(slot =~= enc + rest);
}

/// A sector of zeros is not a header.
pub proof fn lemma_zero_sector_is_no_header()
    ensures
        decode_header(zeros(512)) is None,
{
    assert(zeros(512).subrange(0, 8)[0] == 0u8);
    assert(magic()[0] == 0x54u8);
}

/// The first sector of the encoding of a representable checkpoint is its header
/// sector, and it passes the header checks.
pub proof fn lemma_header_chunk(next: Checkpoint)
    requires
        representable(next),
    ensures
        decode_header(chunk(encode(next), 0)) is Some,
{
    let payload = encode_store(next.store);
    lemma_decode_encode_header(next.epoch as u64, payload);
    assert(chunk(encode(next), 0) =~= encode_header(next.epoch as u64, payload));
}

/// A slot that decodes to a checkpoint has a header sector that decodes, with the
/// checkpoint's epoch.
pub proof fn lemma_valid_slot_has_header(bytes: Seq<u8>)
    requires
        decode_checkpoint(bytes) is Some,
    ensures
        bytes.len() >= 512,
        decode_header(bytes.subrange(0, 512)) is Some,
        decode_header(bytes.subrange(0, 512)).unwrap().epoch == decode_checkpoint(
            bytes,
        ).unwrap().epoch,
{
}

/// While the target's header is harmless, the target is invalid or holds a checkpoint
/// recovery does not choose, whatever its payload bytes are.
pub proof fn lemma_harmless_target(d0: Disk, d: Disk, t: Which, target: Seq<u8>)
    requires
        get(d, other(t)) == get(d0, other(t)),
        get(d, t) == slot_of(target),
        target.len() >= 512,
        header_harmless(target.subrange(0, 512), d0, t),
    ensures
        get(d, t) is Valid ==> latest(d) == Some(other(t)),
{
    if decode_checkpoint(target) is Some {
        lemma_valid_slot_has_header(target);
    }
}

/// A valid target that recovery does not choose has a harmless header.
pub proof fn lemma_unchosen_valid_target_is_harmless(d0: Disk, t: Which, target: Seq<u8>)
    requires
        get(d0, t) == slot_of(target),
        get(d0, t) is Valid,
        latest(d0) != Some(t),
    ensures
        target.len() >= 512,
        header_harmless(target.subrange(0, 512), d0, t),
{
    lemma_valid_slot_has_header(target);
}

/// Assumption 1 for a whole slot: a crash leaves the other slot exactly as it was
/// before the commit.
pub proof fn lemma_crash_spares_other_slot(s0: DevState, s: DevState, c: Seq<u8>, t: Which)
    requires
        s0.wf(),
        frame(s0, s, t),
        crash_model(s, c),
    ensures
        get(decode(c, s0.slot_sectors), other(t)) == get(disk_of(s0), other(t)),
{
    let ss = s0.slot_sectors;
    assert forall|lba: nat| in_slot(ss, other(t), lba) implies #[trigger] sector(c, lba) == sector(
        s0.persisted,
        lba,
    ) by {
        if s.in_flight(lba) {
            let k = choose|k: int| 0 <= k < s.pending.len() && (#[trigger] s.pending[k]).0 == lba;
            assert(in_slot(ss, t, s.pending[k].0));
        }
        assert(sector(c, lba) == sector(s.persisted, lba));
        assert(sector(s.persisted, lba) == sector(s0.persisted, lba));
    }
    lemma_slot_bytes_by_sector(c, s0.persisted, ss, other(t));
    lemma_get_decode(c, ss, other(t));
    lemma_get_decode(s0.persisted, ss, other(t));
}

/// Assumption 1 for the arena: a crash during a commit leaves every arena sector exactly
/// as it was persisted before the commit, because no write is ever pending to one.
pub proof fn lemma_crash_spares_arena(s0: DevState, s: DevState, c: Seq<u8>, t: Which)
    requires
        s0.wf(),
        frame(s0, s, t),
        crash_model(s, c),
    ensures
        arena_kept(s0, c),
{
    let ss = s0.slot_sectors;
    assert forall|lba: nat| s0.in_arena(lba) implies #[trigger] sector(c, lba) == sector(
        s0.persisted,
        lba,
    ) by {
        if s.in_flight(lba) {
            let k = choose|k: int| 0 <= k < s.pending.len() && (#[trigger] s.pending[k]).0 == lba;
            assert(in_slot(ss, t, s.pending[k].0));
        }
        assert(outside_target(s0, t, lba));
        assert(sector(c, lba) == sector(s.persisted, lba));
    }
}

// ---------------------------------------------------------------------------------------
// The arena is invisible to the slot layer
// ---------------------------------------------------------------------------------------
/// Whether two device images agree on every sector of both slots.
pub open spec fn slots_agree(a: Seq<u8>, b: Seq<u8>, ss: nat) -> bool {
    forall|lba: nat| lba < 2 * ss ==> #[trigger] sector(a, lba) == sector(b, lba)
}

/// The abstract disk depends only on the two slots: images that agree on every slot
/// sector decode to the same disk, whatever their arenas hold. So `recover`, and with
/// it the result of `recover_exec`, does not depend on the arena, and neither does
/// anything the contract of `commit_exec` says about the slots.
pub proof fn lemma_decode_ignores_arena(a: Seq<u8>, b: Seq<u8>, ss: nat)
    requires
        a.len() >= 2 * ss * 512,
        b.len() >= 2 * ss * 512,
        slots_agree(a, b, ss),
    ensures
        decode(a, ss) == decode(b, ss),
{
    assert forall|lba: nat| in_slot(ss, Which::A, lba) implies #[trigger] sector(a, lba) == sector(
        b,
        lba,
    ) by {
        assert(lba < 2 * ss);
    }
    assert forall|lba: nat| in_slot(ss, Which::B, lba) implies #[trigger] sector(a, lba) == sector(
        b,
        lba,
    ) by {
        assert(lba < 2 * ss);
    }
    lemma_slot_bytes_by_sector(a, b, ss, Which::A);
    lemma_slot_bytes_by_sector(a, b, ss, Which::B);
}

/// `disk_of` of two well-formed device states with the same slot size depends only on
/// their persisted slot sectors.
pub proof fn lemma_disk_of_ignores_arena(s: DevState, s2: DevState)
    requires
        s.wf(),
        s2.wf(),
        s.slot_sectors == s2.slot_sectors,
        slots_agree(s.persisted, s2.persisted, s.slot_sectors),
    ensures
        disk_of(s) == disk_of(s2),
{
    lemma_decode_ignores_arena(s.persisted, s2.persisted, s.slot_sectors);
}

// ---------------------------------------------------------------------------------------
// Lemma 7
// ---------------------------------------------------------------------------------------
/// A crash while the clearing write is pending.
proof fn lemma_crash_in_clear(s0: DevState, s: DevState, c: Seq<u8>, t: Which, next: Checkpoint)
    requires
        s0.wf(),
        s0.pending.len() == 0,
        commit_pre(disk_of(s0), t, next),
        phase_clear(s0, s, t),
        crash_model(s, c),
    ensures
        commit_step(disk_of(s0), decode(c, s0.slot_sectors), t, next),
{
    let ss = s0.slot_sectors;
    let d0 = disk_of(s0);
    let d = decode(c, ss);
    let tb = slot_base(ss, t);
    let hs = sector(c, tb);
    lemma_crash_spares_other_slot(s0, s, c, t);
    lemma_slot_header(c, ss, t);
    lemma_get_decode(c, ss, t);
    lemma_get_decode(s0.persisted, ss, t);
    if decode_header(hs) is Some {
        assert(s.header_writes_clean(tb));
        assert(s.intact_header(c, tb));
        assert(hs == sector(s.persisted, tb) || s.written(tb, hs));
        if s.written(tb, hs) {
            let k = choose|k: int| 0 <= k < s.pending.len() && #[trigger] s.pending[k] == (tb, hs);
            assert(hs == zeros(512));
            lemma_zero_sector_is_no_header();
        }
        assert(hs == sector(s0.persisted, tb));
        assert forall|lba: nat| in_slot(ss, t, lba) implies #[trigger] sector(c, lba) == sector(
            s0.persisted,
            lba,
        ) by {
            if lba != tb {
                if s.in_flight(lba) {
                    let k = choose|k: int|
                        0 <= k < s.pending.len() && (#[trigger] s.pending[k]).0 == lba;
                    assert(s.pending[k] == (tb, zeros(512)));
                }
                assert(sector(c, lba) == sector(s.persisted, lba));
            }
        }
        lemma_slot_bytes_by_sector(c, s0.persisted, ss, t);
        assert(get(d, t) == get(d0, t));
    } else {
        assert(decode_checkpoint(slot_bytes(c, ss, t)) is None);
    }
}

/// A crash while payload sectors are pending.
proof fn lemma_crash_in_payload(s0: DevState, s: DevState, c: Seq<u8>, t: Which, next: Checkpoint)
    requires
        s0.wf(),
        s0.pending.len() == 0,
        commit_pre(disk_of(s0), t, next),
        phase_payload(s0, s, t),
        crash_model(s, c),
    ensures
        commit_step(disk_of(s0), decode(c, s0.slot_sectors), t, next),
{
    let ss = s0.slot_sectors;
    let d0 = disk_of(s0);
    let d = decode(c, ss);
    let tb = slot_base(ss, t);
    let hs = sector(c, tb);
    lemma_crash_spares_other_slot(s0, s, c, t);
    lemma_slot_header(c, ss, t);
    lemma_get_decode(c, ss, t);
    if decode_header(hs) is Some {
        // The header passes, so it is not the zero sector being written over it: it is
        // the persisted header, which is harmless.
        assert(s.header_writes_clean(tb));
        assert(s.intact_header(c, tb));
        if s.written(tb, hs) {
            let k = choose|k: int| 0 <= k < s.pending.len() && #[trigger] s.pending[k] == (tb, hs);
            assert(hs == zeros(512));
            lemma_zero_sector_is_no_header();
        }
        assert(hs == sector(s.persisted, tb));
    }
    lemma_harmless_target(d0, d, t, slot_bytes(c, ss, t));
}

/// A crash while the new header is pending. This is the commit point.
proof fn lemma_crash_in_header(s0: DevState, s: DevState, c: Seq<u8>, t: Which, next: Checkpoint)
    requires
        s0.wf(),
        s0.pending.len() == 0,
        commit_pre(disk_of(s0), t, next),
        fits(next, s0.slot_sectors),
        phase_header(s0, s, t, next),
        crash_model(s, c),
    ensures
        commit_step(disk_of(s0), decode(c, s0.slot_sectors), t, next),
{
    let ss = s0.slot_sectors;
    let d0 = disk_of(s0);
    let d = decode(c, ss);
    let tb = slot_base(ss, t);
    let hs = sector(c, tb);
    let enc = encode(next);
    let slot = slot_bytes(c, ss, t);
    lemma_crash_spares_other_slot(s0, s, c, t);
    lemma_slot_header(c, ss, t);
    lemma_get_decode(c, ss, t);
    if decode_header(hs) is Some {
        lemma_header_chunk(next);
        assert(s.header_writes_clean(tb));
        assert(s.intact_header(c, tb));
        assert(hs == sector(s.persisted, tb) || s.written(tb, hs));
        if hs == sector(s.persisted, tb) {
            lemma_zero_sector_is_no_header();
        } else {
            let k = choose|k: int| 0 <= k < s.pending.len() && #[trigger] s.pending[k] == (tb, hs);
            assert(hs == chunk(enc, 0));
            assert forall|j: nat| j < sectors_for(enc.len()) implies #[trigger] sector(c, tb + j)
                == chunk(enc, j) by {
                if j != 0 {
                    let lba = tb + j;
                    if s.in_flight(lba) {
                        let k2 = choose|k2: int|
                            0 <= k2 < s.pending.len() && (#[trigger] s.pending[k2]).0 == lba;
                        assert(s.pending[k2] == (tb, chunk(enc, 0)));
                    }
                    assert(sector(c, lba) == sector(s.persisted, lba));
                }
            }
            lemma_slot_prefix(c, ss, t, enc);
            encode_canonical(next, next, slot.subrange(enc.len() as int, ss * 512 as int));
            assert(get(d, t) == Slot::Valid(next));
        }
    } else {
        assert(decode_checkpoint(slot) is None);
    }
}

/// Lemma 7 in its general form: the same statement for any bytes that obey
/// `crash_model`, which covers a crash and also the device simply being read back.
pub proof fn lemma_model_refines_slots(
    s0: DevState,
    s: DevState,
    c: Seq<u8>,
    t: Which,
    next: Checkpoint,
)
    requires
        in_commit(s0, s, t, next),
        crash_model(s, c),
    ensures
        commit_step(disk_of(s0), decode(c, s0.slot_sectors), t, next),
{
    if phase_clear(s0, s, t) {
        lemma_crash_in_clear(s0, s, c, t, next);
    } else if phase_payload(s0, s, t) {
        lemma_crash_in_payload(s0, s, c, t, next);
    } else if phase_header(s0, s, t, next) {
        lemma_crash_in_header(s0, s, c, t, next);
    } else {
        lemma_crash_spares_other_slot(s0, s, c, t);
        assert forall|lba: nat| lba < s.sectors() implies #[trigger] sector(c, lba) == sector(
            s.persisted,
            lba,
        ) by {
            assert(!s.in_flight(lba));
        }
        lemma_images_equal_by_sector(c, s.persisted, s.sectors());
    }
}

/// Lemma 7: the byte layer refines the slot layer.
///
/// Take any device state `s` of a commit of `next` into target `t` that started from
/// the quiescent state `s0`, and any bytes `c` a crash in `s` can leave behind under
/// the crash model: each pending write torn, dropped or completed. Then the disk `c`
/// decodes to is one `commit_step` away from the disk before the commit. So the other
/// slot is untouched, and the target is invalid, exactly `next`, or a checkpoint
/// recovery does not choose.
pub proof fn bytes_refine_slots(s0: DevState, s: DevState, c: Seq<u8>, t: Which, next: Checkpoint)
    requires
        in_commit(s0, s, t, next),
        crash_possible(s, c),
    ensures
        commit_step(disk_of(s0), decode(c, s0.slot_sectors), t, next),
{
    lemma_crash_obeys_model(s, c);
    lemma_model_refines_slots(s0, s, c, t, next);
}

// ---------------------------------------------------------------------------------------
// The contract of a commit
// ---------------------------------------------------------------------------------------
/// Whether the next reader of the device can find the bytes `c` when the device was
/// left in state `s`: a crash left them, or there was no crash and they are what the
/// device reads back.
pub open spec fn observable(s: DevState, c: Seq<u8>) -> bool {
    crash_possible(s, c) || c == s.current
}

/// Whether the disk `d` is a legal outcome of a commit of `next` that started from the
/// disk `d0`: nothing happened, or `d` is one `commit_step` of a commit whose
/// precondition held.
pub open spec fn commit_outcome(d0: Disk, d: Disk, next: Checkpoint) -> bool {
    ||| d == d0
    ||| exists|t: Which| #[trigger] commit_pre(d0, t, next) && commit_step(d0, d, t, next)
}

/// Whether the image `c` holds every arena sector exactly as the device state `s0`
/// persists it.
pub open spec fn arena_kept(s0: DevState, c: Seq<u8>) -> bool {
    forall|lba: nat| s0.in_arena(lba) ==> #[trigger] sector(c, lba) == sector(s0.persisted, lba)
}

/// Whether everything observable in device state `s` is a legal outcome of a commit of
/// `next` that started from the device state `s0`, with the arena as `s0` persisted it.
pub open spec fn crash_safe(s0: DevState, s: DevState, next: Checkpoint) -> bool {
    forall|c: Seq<u8>| #[trigger]
        observable(s, c) ==> commit_outcome(disk_of(s0), decode(c, s0.slot_sectors), next)
            && arena_kept(s0, c)
}

/// Whether the device state `s` has the geometry of `s0` and no write pending to the
/// arena.
pub open spec fn spares_arena(s0: DevState, s: DevState) -> bool {
    &&& s.slot_sectors == s0.slot_sectors
    &&& s.arena_sectors == s0.arena_sectors
    &&& forall|k: int| 0 <= k < s.pending.len() ==> !s0.in_arena((#[trigger] s.pending[k]).0)
}

/// One write request to sector `lba`, successful or failed.
pub open spec fn write_step(pre: DevState, post: DevState, lba: nat, data: Seq<u8>) -> bool {
    &&& lba < pre.sectors()
    &&& data.len() == 512
    &&& (post == after_write(pre, lba, data) || after_failed_write(pre, post, lba, data))
}

/// One request to the device that can change its state: a write that succeeded or
/// failed, or a flush that succeeded or failed.
pub open spec fn device_step(pre: DevState, post: DevState) -> bool {
    ||| post == pre
    ||| post == after_flush(pre)
    ||| exists|lba: nat, data: Seq<u8>| #[trigger] write_step(pre, post, lba, data)
}

/// The device states a commit went through, in order: `trace[0]` is the state before
/// the commit, the last element is the state when the commit returned, and
/// consecutive states are one device request apart.
pub open spec fn device_trace(trace: Seq<DevState>, first: DevState, last: DevState) -> bool {
    &&& trace.len() >= 1
    &&& trace[0] == first
    &&& trace[trace.len() - 1] == last
    &&& forall|i: int| 0 <= i < trace.len() - 1 ==> device_step(#[trigger] trace[i], trace[i + 1])
}

/// The contract of `commit_exec`, relating the device state `s0` before the call to the
/// state `s` when it returned, with `ok` saying whether it returned `Ok`.
///
/// - Whatever is observable afterwards, after a crash or by reading the device back,
///   is a legal outcome of the commit, and holds the arena exactly as before.
/// - No write is left pending to the arena (`spares_arena`).
/// - `Ok` is the acknowledgement: nothing is pending, the device persists `next` as the
///   checkpoint recovery returns, and its epoch is later than the one recovered before.
pub open spec fn commit_post(s0: DevState, s: DevState, next: Checkpoint, ok: bool) -> bool {
    &&& s.wf()
    &&& s.slot_sectors == s0.slot_sectors
    &&& spares_arena(s0, s)
    &&& crash_safe(s0, s, next)
    &&& ok ==> {
        &&& s.pending.len() == 0
        &&& recover(disk_of(s)) == Some(next)
        &&& next.epoch > epoch_of(recover(disk_of(s0)))
    }
}

/// The contract of `commit_exec` in terms of the device state `called` it was called
/// in, which may have writes pending that an earlier failed call left behind.
///
/// Either the commit stopped before its first flush succeeded, was not acknowledged and
/// left the device as it was; or it ran from the state after that flush and met
/// `commit_post` for it.
pub open spec fn commit_result(called: DevState, s: DevState, next: Checkpoint, ok: bool) -> bool {
    &&& s.wf()
    &&& s.slot_sectors == called.slot_sectors
    &&& s.arena_sectors == called.arena_sectors
    &&& (s == called && !ok) || commit_post(after_flush(called), s, next, ok)
}

/// On a quiescent device the flush a commit starts with changes nothing, so the commit
/// meets `commit_post` for the state it was called in.
pub proof fn lemma_quiescent_commit_result(
    called: DevState,
    s: DevState,
    next: Checkpoint,
    ok: bool,
)
    requires
        called.wf(),
        called.pending.len() == 0,
        (s == called && !ok) || commit_post(after_flush(called), s, next, ok),
    ensures
        commit_post(called, s, next, ok),
{
    lemma_quiescent_images(called);
    assert(called.pending =~= Seq::empty());
    assert(after_flush(called) == called);
    lemma_quiescent_is_crash_safe(called, next);
}

/// A device trace with one more state in front.
pub proof fn lemma_trace_prepend(
    first: DevState,
    trace: Seq<DevState>,
    s0: DevState,
    last: DevState,
)
    requires
        device_trace(trace, s0, last),
        device_step(first, s0),
    ensures
        device_trace(seq![first] + trace, first, last),
{
    let whole = seq![first] + trace;
    assert forall|i: int| 0 <= i < whole.len() - 1 implies device_step(
        #[trigger] whole[i],
        whole[i + 1],
    ) by {
        if i >= 1 {
            assert(whole[i] == trace[i - 1]);
            assert(whole[i + 1] == trace[i - 1 + 1]);
            assert(device_step(trace[i - 1], trace[i - 1 + 1]));
        }
    }
}

/// Whatever is observable obeys `crash_model`.
pub proof fn lemma_observable_obeys_model(s: DevState, c: Seq<u8>)
    requires
        s.wf(),
        observable(s, c),
    ensures
        crash_model(s, c),
{
    if crash_possible(s, c) {
        lemma_crash_obeys_model(s, c);
    } else {
        lemma_reads_obey_model(s);
    }
}

/// Lemma 7 applied to a state of the protocol: everything observable in it is safe.
pub proof fn lemma_in_commit_is_crash_safe(s0: DevState, s: DevState, t: Which, next: Checkpoint)
    requires
        in_commit(s0, s, t, next),
    ensures
        crash_safe(s0, s, next),
{
    assert forall|c: Seq<u8>| #[trigger] observable(s, c) implies commit_outcome(
        disk_of(s0),
        decode(c, s0.slot_sectors),
        next,
    ) && arena_kept(s0, c) by {
        lemma_observable_obeys_model(s, c);
        lemma_model_refines_slots(s0, s, c, t, next);
        assert(commit_pre(disk_of(s0), t, next));
        lemma_crash_spares_arena(s0, s, c, t);
    }
}

/// A quiescent device has one image: what reads return is what is persisted.
pub proof fn lemma_quiescent_images(s: DevState)
    requires
        s.wf(),
        s.pending.len() == 0,
    ensures
        s.current == s.persisted,
{
    assert forall|lba: nat| lba < s.sectors() implies #[trigger] sector(s.current, lba) == sector(
        s.persisted,
        lba,
    ) by {
        assert(!s.in_flight(lba));
    }
    lemma_images_equal_by_sector(s.current, s.persisted, s.sectors());
}

/// A commit that returns before its first write leaves the device as it was, which is
/// a legal outcome.
pub proof fn lemma_quiescent_is_crash_safe(s0: DevState, next: Checkpoint)
    requires
        s0.wf(),
        s0.pending.len() == 0,
    ensures
        crash_safe(s0, s0, next),
{
    assert forall|c: Seq<u8>| #[trigger] observable(s0, c) implies commit_outcome(
        disk_of(s0),
        decode(c, s0.slot_sectors),
        next,
    ) && arena_kept(s0, c) by {
        lemma_observable_obeys_model(s0, c);
        assert forall|lba: nat| lba < s0.sectors() implies #[trigger] sector(c, lba) == sector(
            s0.persisted,
            lba,
        ) by {
            assert(!s0.in_flight(lba));
        }
        lemma_images_equal_by_sector(c, s0.persisted, s0.sectors());
    }
}

// ---------------------------------------------------------------------------------------
// The protocol moves from phase to phase
// ---------------------------------------------------------------------------------------
/// Before its first write a commit is in the clear phase.
pub proof fn lemma_commit_starts(s0: DevState, t: Which)
    requires
        s0.wf(),
        s0.pending.len() == 0,
    ensures
        phase_clear(s0, s0, t),
{
}

/// Issuing the clearing write, whether it succeeds or fails, stays in the clear phase.
pub proof fn lemma_clear_write(s0: DevState, s: DevState, t: Which)
    requires
        s0.wf(),
        s0.pending.len() == 0,
        s.wf(),
        s.slot_sectors == s0.slot_sectors,
        s.arena_sectors == s0.arena_sectors,
        s.persisted == s0.persisted,
        s.pending == s0.pending.push((slot_base(s0.slot_sectors, t), zeros(512))),
    ensures
        phase_clear(s0, s, t),
{
}

/// Once the clearing write is flushed, the target's header is harmless and the payload
/// phase begins.
pub proof fn lemma_clear_flushed(s0: DevState, s: DevState, t: Which)
    requires
        s0.wf(),
        s0.pending.len() == 0,
        s == after_flush(after_write(s0, slot_base(s0.slot_sectors, t), zeros(512))),
    ensures
        s.wf(),
        s.pending.len() == 0,
        s.current == s.persisted,
        sector(s.current, slot_base(s0.slot_sectors, t)) == zeros(512),
        phase_payload(s0, s, t),
{
    let base = slot_base(s0.slot_sectors, t);
    lemma_quiescent_images(s0);
    lemma_after_write_wf(s0, base, zeros(512));
    lemma_after_flush_wf(after_write(s0, base, zeros(512)));
    lemma_with_sector(s0.current, s0.sectors(), base, zeros(512));
    lemma_zero_sector_is_no_header();
}

/// With a harmless header in the target, a commit can start in the payload phase.
pub proof fn lemma_payload_starts(s0: DevState, t: Which)
    requires
        s0.wf(),
        s0.pending.len() == 0,
        header_harmless(sector(s0.persisted, slot_base(s0.slot_sectors, t)), disk_of(s0), t),
    ensures
        phase_payload(s0, s0, t),
{
}

/// Issuing a write to a payload sector of the target, or a write of zeros to its
/// header sector, stays in the payload phase whether it succeeds or fails.
pub proof fn lemma_payload_write(
    s0: DevState,
    s: DevState,
    s2: DevState,
    t: Which,
    lba: nat,
    data: Seq<u8>,
)
    requires
        phase_payload(s0, s, t),
        s2.wf(),
        s2.slot_sectors == s.slot_sectors,
        s2.arena_sectors == s.arena_sectors,
        s2.persisted == s.persisted,
        s2.pending == s.pending.push((lba, data)),
        in_slot(s0.slot_sectors, t, lba),
        lba == slot_base(s0.slot_sectors, t) ==> data == zeros(512),
    ensures
        phase_payload(s0, s2, t),
{
    let last = s.pending.len() as int;
    assert forall|k: int| 0 <= k < s2.pending.len() implies in_slot(
        s0.slot_sectors,
        t,
        (#[trigger] s2.pending[k]).0,
    ) && (s2.pending[k].0 == slot_base(s0.slot_sectors, t) ==> s2.pending[k].1 == zeros(512)) by {
        if k < last {
            assert(s2.pending[k] == s.pending[k]);
        }
    }
}

/// Once the payload is flushed, the header phase begins. The hypotheses about
/// `s.current` are what the commit knows about the contents it wrote.
pub proof fn lemma_payload_flushed(s0: DevState, s: DevState, t: Which, next: Checkpoint)
    requires
        phase_payload(s0, s, t),
        forall|lba: nat|
            outside_target(s0, t, lba) ==> #[trigger] sector(s.current, lba) == sector(
                s0.persisted,
                lba,
            ),
        sector(s.current, slot_base(s0.slot_sectors, t)) == zeros(512),
        payload_in_place(s.current, s0.slot_sectors, t, encode(next)),
    ensures
        after_flush(s).wf(),
        after_flush(s).pending.len() == 0,
        phase_header(s0, after_flush(s), t, next),
{
    lemma_after_flush_wf(s);
}

/// Issuing the header write, whether it succeeds or fails, stays in the header phase.
pub proof fn lemma_header_write(s0: DevState, s: DevState, s2: DevState, t: Which, next: Checkpoint)
    requires
        phase_header(s0, s, t, next),
        s.pending.len() == 0,
        s2.wf(),
        s2.slot_sectors == s.slot_sectors,
        s2.arena_sectors == s.arena_sectors,
        s2.persisted == s.persisted,
        s2.pending == s.pending.push((slot_base(s0.slot_sectors, t), chunk(encode(next), 0))),
    ensures
        phase_header(s0, s2, t, next),
{
}

/// Once the header is flushed, the target persists the new checkpoint. The hypotheses
/// about `s.current` are what the commit knows about the contents it wrote.
pub proof fn lemma_header_flushed(s0: DevState, s: DevState, t: Which, next: Checkpoint)
    requires
        s0.wf(),
        fits(next, s0.slot_sectors),
        frame(s0, s, t),
        forall|lba: nat|
            outside_target(s0, t, lba) ==> #[trigger] sector(s.current, lba) == sector(
                s0.persisted,
                lba,
            ),
        sector(s.current, slot_base(s0.slot_sectors, t)) == chunk(encode(next), 0),
        payload_in_place(s.current, s0.slot_sectors, t, encode(next)),
    ensures
        after_flush(s).wf(),
        phase_done(s0, after_flush(s), t, next),
{
    let ss = s0.slot_sectors;
    let s2 = after_flush(s);
    let enc = encode(next);
    let base = slot_base(ss, t);
    lemma_after_flush_wf(s);
    assert forall|j: nat| j < sectors_for(enc.len()) implies #[trigger] sector(
        s2.persisted,
        base + j,
    ) == chunk(enc, j) by {}
    lemma_slot_prefix(s2.persisted, ss, t, enc);
    let slot = slot_bytes(s2.persisted, ss, t);
    encode_canonical(next, next, slot.subrange(enc.len() as int, ss * 512 as int));
    lemma_get_decode(s2.persisted, ss, t);
}

/// A completed commit recovers the new checkpoint, at an epoch later than before.
pub proof fn lemma_done_recovers(s0: DevState, s: DevState, t: Which, next: Checkpoint)
    requires
        commit_setup(s0, t, next),
        phase_done(s0, s, t, next),
    ensures
        recover(disk_of(s)) == Some(next),
        next.epoch > epoch_of(recover(disk_of(s0))),
{
    lemma_model_refines_slots(s0, s, s.persisted, t, next);
    commit_step_recovers(disk_of(s0), disk_of(s), t, next);
}

/// The device states of a commit so far: a `device_trace` whose every state is a state
/// of the protocol.
pub open spec fn commit_trace_so_far(
    trace: Seq<DevState>,
    s0: DevState,
    last: DevState,
    t: Which,
    next: Checkpoint,
) -> bool {
    &&& device_trace(trace, s0, last)
    &&& forall|i: int| 0 <= i < trace.len() ==> in_commit(s0, #[trigger] trace[i], t, next)
}

/// A write request is a device step.
pub proof fn lemma_write_is_device_step(pre: DevState, post: DevState, lba: nat, data: Seq<u8>)
    requires
        write_step(pre, post, lba, data),
    ensures
        device_step(pre, post),
{
}

/// Extends the trace of a commit by the state after one more device request.
pub proof fn lemma_trace_push(
    trace: Seq<DevState>,
    s0: DevState,
    last: DevState,
    s: DevState,
    t: Which,
    next: Checkpoint,
)
    requires
        commit_trace_so_far(trace, s0, last, t, next),
        device_step(last, s),
        in_commit(s0, s, t, next),
    ensures
        commit_trace_so_far(trace.push(s), s0, s, t, next),
{
    let ext = trace.push(s);
    assert forall|i: int| 0 <= i < ext.len() - 1 implies device_step(
        #[trigger] ext[i],
        ext[i + 1],
    ) by {
        if i < trace.len() - 1 {
            assert(device_step(trace[i], trace[i + 1]));
        }
    }
    assert forall|i: int| 0 <= i < ext.len() implies in_commit(s0, #[trigger] ext[i], t, next) by {
        if i < trace.len() {
            assert(in_commit(s0, trace[i], t, next));
        }
    }
}

/// Every state in the trace of a commit is crash safe (lemma 7 for each of them).
pub proof fn lemma_trace_is_crash_safe(
    trace: Seq<DevState>,
    s0: DevState,
    last: DevState,
    t: Which,
    next: Checkpoint,
)
    requires
        commit_trace_so_far(trace, s0, last, t, next),
    ensures
        device_trace(trace, s0, last),
        forall|i: int| 0 <= i < trace.len() ==> crash_safe(s0, #[trigger] trace[i], next),
        crash_safe(s0, last, next),
        last.wf(),
        last.slot_sectors == s0.slot_sectors,
        spares_arena(s0, last),
{
    assert forall|i: int| 0 <= i < trace.len() implies crash_safe(
        s0,
        #[trigger] trace[i],
        next,
    ) by {
        lemma_in_commit_is_crash_safe(s0, trace[i], t, next);
    }
    assert(in_commit(s0, trace[trace.len() - 1], t, next));
    assert forall|k: int| 0 <= k < last.pending.len() implies !s0.in_arena(
        (#[trigger] last.pending[k]).0,
    ) by {
        assert(in_slot(s0.slot_sectors, t, last.pending[k].0));
    }
}

// ---------------------------------------------------------------------------------------
// The link to lemma 5
// ---------------------------------------------------------------------------------------
/// One commit as one `run_step` of the abstract model.
///
/// Let a commit of `next` start from the device state `s0` and return in the crash-safe
/// state `s`, and let `c` be what the next reader of the device finds. If the commit
/// was acknowledged (`acked`), it promised that recovery returns `next`. Then the
/// machine moved by one `run_step`: from (disk before, last acknowledged epoch) to
/// (disk found, acknowledged epoch after).
pub proof fn lemma_commit_is_run_step(
    s0: DevState,
    s: DevState,
    c: Seq<u8>,
    next: Checkpoint,
    acked: bool,
    last_ack: nat,
)
    requires
        crash_safe(s0, s, next),
        observable(s, c),
        acked ==> recover(decode(c, s0.slot_sectors)) == Some(next) && next.epoch > epoch_of(
            recover(disk_of(s0)),
        ),
    ensures
        run_step(
            Run { disk: disk_of(s0), acked: last_ack },
            Run {
                disk: decode(c, s0.slot_sectors),
                acked: if acked {
                    next.epoch
                } else {
                    last_ack
                },
            },
        ),
{
    let d0 = disk_of(s0);
    let d = decode(c, s0.slot_sectors);
    let pre = Run { disk: d0, acked: last_ack };
    let post = Run {
        disk: d,
        acked: if acked {
            next.epoch
        } else {
            last_ack
        },
    };
    assert(commit_outcome(d0, d, next));
    if d == d0 {
        // An acknowledged commit recovers `next`, whose epoch is later than the one
        // recovered before, so the disk changed.
        assert(!acked);
        assert(post == pre);
    } else {
        let t = choose|t: Which| #[trigger] commit_pre(d0, t, next) && commit_step(d0, d, t, next);
        commit_step_recovers(d0, d, t, next);
        if acked {
            // Recovery returns `next` and did not before. The other slot is unchanged
            // and could only give the old result, so `next` is in the target.
            assert(get(d, t) == Slot::Valid(next));
        }
        assert(commit_pre(pre.disk, t, next) && commit_step(pre.disk, post.disk, t, next));
    }
}

/// An acknowledged commit is durable: whatever the next reader of the device finds,
/// crash or no crash, recovery returns exactly the committed checkpoint.
pub proof fn lemma_acknowledged_commit_is_durable(
    s0: DevState,
    s: DevState,
    next: Checkpoint,
    c: Seq<u8>,
)
    requires
        commit_post(s0, s, next, true),
        observable(s, c),
    ensures
        c == s.persisted,
        recover(decode(c, s0.slot_sectors)) == Some(next),
{
    lemma_observable_obeys_model(s, c);
    assert forall|lba: nat| lba < s.sectors() implies #[trigger] sector(c, lba) == sector(
        s.persisted,
        lba,
    ) by {
        assert(!s.in_flight(lba));
    }
    lemma_images_equal_by_sector(c, s.persisted, s.sectors());
}

/// I1 and I3 for the executable commit, at any device state that is crash safe: every
/// state `commit_exec` goes through, and the state it returns in.
///
/// Whatever the next reader of the device finds, after a crash or by reading it back,
/// recovery returns exactly the checkpoint it returned before the commit or exactly
/// the new one (I3), at an epoch that is not lower. If there was a checkpoint before
/// the commit, a slot still holds that checkpoint or the new one (I1).
pub proof fn lemma_crash_safe_recovers(s0: DevState, s: DevState, next: Checkpoint, c: Seq<u8>)
    requires
        crash_safe(s0, s, next),
        observable(s, c),
    ensures
        recover(decode(c, s0.slot_sectors)) == recover(disk_of(s0)) || recover(
            decode(c, s0.slot_sectors),
        ) == Some(next),
        epoch_of(recover(decode(c, s0.slot_sectors))) >= epoch_of(recover(disk_of(s0))),
        recover(disk_of(s0)) is Some ==> exists|w: Which|
            {
                ||| #[trigger] get(decode(c, s0.slot_sectors), w) == Slot::Valid(
                    recover(disk_of(s0)).unwrap(),
                )
                ||| get(decode(c, s0.slot_sectors), w) == Slot::Valid(next)
            },
{
    let d0 = disk_of(s0);
    let d = decode(c, s0.slot_sectors);
    assert(commit_outcome(d0, d, next));
    if d != d0 {
        let t = choose|t: Which| #[trigger] commit_pre(d0, t, next) && commit_step(d0, d, t, next);
        commit_step_recovers(d0, d, t, next);
    }
    recover_is_max(d);
}

/// I1 and I3 for `commit_exec`, stated on its contract.
///
/// Let `commit_exec` be called on a device in state `s0` (after the flush it starts
/// with) and return in state `s`, with `ok` saying whether it returned `Ok`. Whatever
/// the next reader of the device finds, recovery returns exactly the checkpoint it
/// returned before the commit or exactly `next`, never an earlier epoch and never a
/// blend. After `Ok` it returns `next`.
pub proof fn commit_exec_recovers_old_or_new(
    s0: DevState,
    s: DevState,
    next: Checkpoint,
    ok: bool,
    c: Seq<u8>,
)
    requires
        commit_post(s0, s, next, ok),
        observable(s, c),
    ensures
        recover(decode(c, s0.slot_sectors)) == recover(disk_of(s0)) || recover(
            decode(c, s0.slot_sectors),
        ) == Some(next),
        epoch_of(recover(decode(c, s0.slot_sectors))) >= epoch_of(recover(disk_of(s0))),
        ok ==> recover(decode(c, s0.slot_sectors)) == Some(next),
{
    lemma_crash_safe_recovers(s0, s, next, c);
    if ok {
        lemma_acknowledged_commit_is_durable(s0, s, next, c);
    }
}

/// One call of `commit_exec` in the life of a machine, and what the next reader of the
/// device found afterwards.
pub struct Attempt {
    /// The device state the commit started from: the state when it was called, after
    /// the flush it issues before its first write.
    pub before: DevState,
    /// The device state when the commit returned.
    pub after: DevState,
    /// The checkpoint the commit was asked to make durable.
    pub next: Checkpoint,
    /// Whether the commit returned `Ok`.
    pub acked: bool,
    /// The device contents the next reader found: after a crash, or read back as left.
    pub found: Seq<u8>,
}

/// Whether an attempt meets the contract of `commit_exec`.
pub open spec fn attempt_ok(e: Attempt) -> bool {
    &&& commit_post(e.before, e.after, e.next, e.acked)
    &&& observable(e.after, e.found)
}

/// Whether each attempt starts from the device contents the previous one left.
pub open spec fn chained(es: Seq<Attempt>) -> bool {
    forall|k: int|
        1 <= k < es.len() ==> (#[trigger] es[k]).before.persisted == es[k - 1].found
            && es[k].before.slot_sectors == es[k - 1].before.slot_sectors
}

/// One attempt that meets the contract is one `run_step` of the abstract model.
pub proof fn lemma_attempt_is_run_step(e: Attempt, last_ack: nat)
    requires
        attempt_ok(e),
    ensures
        run_step(
            Run { disk: disk_of(e.before), acked: last_ack },
            Run {
                disk: decode(e.found, e.before.slot_sectors),
                acked: if e.acked {
                    e.next.epoch
                } else {
                    last_ack
                },
            },
        ),
{
    if e.acked {
        lemma_acknowledged_commit_is_durable(e.before, e.after, e.next, e.found);
    }
    lemma_commit_is_run_step(e.before, e.after, e.found, e.next, e.acked, last_ack);
}

/// The last epoch acknowledged by the first `k` attempts, 0 if none was.
pub open spec fn acked_after(es: Seq<Attempt>, k: nat) -> nat
    decreases k,
{
    if k == 0 {
        0
    } else if es[k - 1].acked {
        es[k - 1].next.epoch
    } else {
        acked_after(es, (k - 1) as nat)
    }
}

/// The abstract machine state after the first `k` attempts.
pub open spec fn run_after(es: Seq<Attempt>, k: nat) -> Run {
    Run {
        disk: if k == 0 {
            disk_of(es[0].before)
        } else {
            decode(es[k - 1].found, es[k - 1].before.slot_sectors)
        },
        acked: acked_after(es, k),
    }
}

/// I4 for the executable commit: lemma 5 (`ack_implies_durable`) applied to the device.
///
/// Take any sequence of calls of `commit_exec`, each meeting its contract, with crashes
/// and reboots anywhere between and during them. If call `i` was acknowledged, then
/// after every later call `j`, whatever is found on the device recovers an epoch at
/// least as high as the acknowledged one.
pub proof fn acknowledged_commits_stay_durable(es: Seq<Attempt>, i: int, j: int)
    requires
        forall|k: int| 0 <= k < es.len() ==> attempt_ok(#[trigger] es[k]),
        chained(es),
        0 <= i <= j < es.len(),
        es[i].acked,
    ensures
        epoch_of(recover(decode(es[j].found, es[j].before.slot_sectors))) >= es[i].next.epoch,
{
    let h = Seq::new(es.len() + 1, |k: int| run_after(es, k as nat));
    assert forall|k: int| 0 <= k < h.len() - 1 implies run_step(#[trigger] h[k], h[k + 1]) by {
        let e = es[k];
        assert(attempt_ok(e));
        assert(h[k].disk == disk_of(e.before));
        lemma_attempt_is_run_step(e, acked_after(es, k as nat));
        assert(h[k + 1] == run_after(es, (k + 1) as nat));
    }
    assert(h[0].acked == 0);
    ack_implies_durable(h, i + 1, j + 1);
    assert(h[i + 1].acked == es[i].next.epoch);
}

/// Lemma 4 for the executable commit: `epochs_monotone` applied to the device.
///
/// Take any sequence of calls of `commit_exec`, each meeting its contract, with crashes
/// and reboots anywhere between and during them, acknowledged or not. The epoch
/// recovery returns never goes backward: what is found after call `j` recovers an epoch
/// at least as high as what was on the device before call `i`, and at least as high as
/// what was found after call `i`.
pub proof fn recovered_epochs_never_decrease(es: Seq<Attempt>, i: int, j: int)
    requires
        forall|k: int| 0 <= k < es.len() ==> attempt_ok(#[trigger] es[k]),
        chained(es),
        0 <= i <= j < es.len(),
    ensures
        epoch_of(recover(disk_of(es[i].before))) <= epoch_of(
            recover(decode(es[j].found, es[j].before.slot_sectors)),
        ),
        epoch_of(recover(decode(es[i].found, es[i].before.slot_sectors))) <= epoch_of(
            recover(decode(es[j].found, es[j].before.slot_sectors)),
        ),
{
    let h = Seq::new(es.len() + 1, |k: int| run_after(es, k as nat).disk);
    assert forall|k: int| 0 <= k < h.len() - 1 implies (#[trigger] h[k]) == h[k + 1] || attempt(
        h[k],
        h[k + 1],
    ) by {
        let e = es[k];
        assert(attempt_ok(e));
        assert(h[k] == disk_of(e.before));
        assert(commit_outcome(h[k], h[k + 1], e.next));
        if h[k] != h[k + 1] {
            let t = choose|t: Which| #[trigger]
                commit_pre(h[k], t, e.next) && commit_step(h[k], h[k + 1], t, e.next);
            assert(commit_pre(h[k], t, e.next) && commit_step(h[k], h[k + 1], t, e.next));
        }
    }
    assert(history(h));
    epochs_monotone(h, i, j + 1);
    epochs_monotone(h, i + 1, j + 1);
}

} // verus!

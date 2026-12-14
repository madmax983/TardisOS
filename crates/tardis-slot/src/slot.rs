//! Recovery and commit against a block device: [`recover_exec`] and [`commit_exec`].
//!
//! `recover_exec` is verified to return exactly `recover(decode(..))` of the contents
//! the device reads back. `commit_exec` is verified to keep the device, at every
//! request it makes after its first flush, in a state of the protocol described in
//! [`crate::refine`], for which lemma 7 shows that a crash, or reading the device back,
//! finds a legal outcome of the commit; and to return `Ok` only when the new checkpoint
//! is durable.
use alloc::vec::Vec;
use vstd::prelude::*;

use crate::axioms::DevState;
#[cfg(verus_only)]
use crate::axioms::{
    after_flush, after_write, lemma_after_failed_write_wf, lemma_after_flush_wf,
    lemma_after_write_wf, lemma_with_sector, sector, with_sector,
};
#[cfg(verus_only)]
use crate::codec::{decode, decode_checkpoint, decode_header, encode, slot_bytes, zeros};
use crate::device::BlockDevice;
use crate::error::{DevError, SlotError};
use crate::image::{decode_header_exec, decode_slot, encode_checkpoint};
use crate::model::Checkpoint;
#[cfg(verus_only)]
use crate::model::{epoch_of, get, latest, other, recover, Slot, Which};
#[cfg(verus_only)]
use crate::refine::{
    chunk, commit_post, commit_result, commit_setup, commit_trace_so_far, crash_safe, device_step,
    device_trace, disk_of, header_harmless, in_slot, lemma_clear_flushed, lemma_clear_write,
    lemma_commit_starts, lemma_done_recovers, lemma_get_decode, lemma_header_flushed,
    lemma_header_write, lemma_payload_flushed, lemma_payload_starts, lemma_payload_write,
    lemma_quiescent_commit_result, lemma_quiescent_images, lemma_slot_header,
    lemma_trace_is_crash_safe, lemma_trace_prepend, lemma_trace_push,
    lemma_unchosen_valid_target_is_harmless, outside_target, payload_in_place, phase_done,
    phase_header, phase_payload, sectors_for, slot_base, write_step,
};
use crate::types::{CheckpointImage, Epoch, Geometry, Lba, SlotId};

verus! {

/// Bytes in one sector, as a `u64` for sector arithmetic.
const SECTOR_BYTES: u64 = 512;

/// The most sectors a slot can have: with more, the byte offsets of a device of two
/// slots do not fit a `u64`. This is `u64::MAX / 1024`.
const MAX_SLOT_SECTORS: u64 = 0x3f_ffff_ffff_ffff;

/// What reading one slot found.
struct SlotRead {
    /// The checkpoint the slot holds, if it is valid.
    image: Option<CheckpointImage>,
    /// Whether the slot's header sector passes the header checks, whatever the payload.
    header_valid: bool,
    /// Whether the slot's header sector is all zeros.
    header_zero: bool,
}

/// The slot size of the device, checked at run time.
///
/// The device contract already promises a geometry that fits (`DevState::wf`), so in
/// verified code the error cannot happen. The check is for a driver that reports a
/// geometry it should not: the sector arithmetic below would overflow on it.
fn checked_slot_sectors<D: BlockDevice>(dev: &D) -> (r: Result<u64, SlotError>)
    requires
        dev.view().wf(),
    ensures
        r matches Ok(n) && n as nat == dev.view().slot_sectors,
{
    let geometry: Geometry = dev.geometry();
    if geometry.slot_sectors == 0 || geometry.slot_sectors > MAX_SLOT_SECTORS {
        return Err(SlotError::BadGeometry(geometry));
    }
    Ok(geometry.slot_sectors)
}

/// Whether every byte of a sector is zero.
const fn is_zero_sector(data: &[u8; 512]) -> (r: bool)
    ensures
        r == (data@ == zeros(512)),
{
    let mut i: usize = 0;
    while i < 512
        invariant
            i <= 512,
            forall|k: int| 0 <= k < i ==> data@[k] == 0u8,
        decreases 512 - i,
    {
        if data[i] != 0 {
            assert(zeros(512)[i as int] == 0u8);
            return false;
        }
        i += 1;
    }
    assert(data@ =~= zeros(512));
    true
}

/// The decoder agrees on a slot and on any prefix of it that holds the header sector
/// and, when the header is valid, the whole payload.
proof fn lemma_decode_prefix(full: Seq<u8>, prefix: Seq<u8>)
    requires
        512 <= prefix.len() <= full.len(),
        prefix == full.subrange(0, prefix.len() as int),
        decode_header(full.subrange(0, 512)) matches Some(h) ==> 512 + h.payload_len <= prefix.len()
            || 512 + h.payload_len > full.len(),
    ensures
        decode_checkpoint(prefix) == decode_checkpoint(full),
{
    assert(prefix.subrange(0, 512) =~= full.subrange(0, 512));
    if let Some(h) = decode_header(full.subrange(0, 512)) {
        if 512 + h.payload_len <= prefix.len() {
            assert(prefix.subrange(512, (512 + h.payload_len) as int) =~= full.subrange(
                512,
                (512 + h.payload_len) as int,
            ));
        }
    }
}

/// The LBA of the header sector of `slot`.
const fn slot_start(slot: SlotId, slot_sectors: u64) -> (lba: u64)
    ensures
        lba == slot_base(slot_sectors as nat, slot@),
{
    match slot {
        SlotId::A => 0,
        SlotId::B => slot_sectors,
    }
}

/// Reads and decodes one slot: the header sector, then only as many payload sectors as
/// the header announces.
fn read_slot<D: BlockDevice>(dev: &mut D, slot: SlotId, slot_sectors: u64) -> (r: Result<
    SlotRead,
    DevError,
>)
    requires
        old(dev).view().wf(),
        slot_sectors as nat == old(dev).view().slot_sectors,
    ensures
        final(dev).view() == old(dev).view(),
        r matches Ok(found) ==> {
            let s = old(dev).view();
            let d = decode(s.current, s.slot_sectors);
            &&& found.header_valid == decode_header(
                sector(s.current, slot_base(s.slot_sectors, slot@)),
            ) is Some
            &&& found.header_zero == (sector(s.current, slot_base(s.slot_sectors, slot@)) == zeros(
                512,
            ))
            &&& match found.image {
                Some(image) => get(d, slot@) == Slot::Valid(image@) && image.wf(),
                None => get(d, slot@) is Invalid,
            }
        },
{
    let ghost s = dev.view();
    let ghost ss = s.slot_sectors;
    let ghost full = slot_bytes(s.current, ss, slot@);
    let base = slot_start(slot, slot_sectors);
    proof {
        lemma_slot_header(s.current, ss, slot@);
        lemma_get_decode(s.current, ss, slot@);
    }
    let header = match dev.read_sector(Lba(base)) {
        Ok(header) => header,
        Err(e) => {
            return Err(e);
        },
    };
    let header_zero = is_zero_sector(&header);
    let Ok(fields) = decode_header_exec(header.as_slice()) else {
        return Ok(SlotRead { image: None, header_valid: false, header_zero });
    };
    if fields.payload_len > (slot_sectors - 1) * SECTOR_BYTES {
        return Ok(SlotRead { image: None, header_valid: true, header_zero });
    }
    let mut payload_sectors = fields.payload_len / SECTOR_BYTES;
    if payload_sectors * SECTOR_BYTES != fields.payload_len {
        payload_sectors += 1;
    }
    let mut bytes: Vec<u8> = Vec::new();
    bytes.extend_from_slice(header.as_slice());
    proof {
        assert(bytes@ =~= full.subrange(0, 512));
    }
    let mut j: u64 = 0;
    while j < payload_sectors
        invariant
            dev.view() == s,
            s == old(dev).view(),
            s.wf(),
            ss == s.slot_sectors,
            slot_sectors as nat == ss,
            base == slot_base(ss, slot@),
            full == slot_bytes(s.current, ss, slot@),
            full.len() == ss * 512,
            j <= payload_sectors <= slot_sectors - 1,
            bytes@ == full.subrange(0, (1 + j) * 512),
        decreases payload_sectors - j,
    {
        let data = match dev.read_sector(Lba(base + 1 + j)) {
            Ok(data) => data,
            Err(e) => {
                return Err(e);
            },
        };
        let ghost before = bytes@;
        bytes.extend_from_slice(data.as_slice());
        proof {
            assert(data@ =~= full.subrange((1 + j) * 512, (2 + j) * 512));
            assert(bytes@ =~= before + data@);
            assert(bytes@ =~= full.subrange(0, (2 + j) * 512));
        }
        j += 1;
    }
    assert(decode_checkpoint(bytes@) == decode_checkpoint(full)) by {
        lemma_decode_prefix(full, bytes@);
    };
    let image = decode_slot(bytes.as_slice()).ok();
    Ok(SlotRead { image, header_valid: true, header_zero })
}

/// Recovery: reads both slots and returns the valid checkpoint with the higher epoch.
///
/// The result is `recover` of the abstract disk that the current contents of the
/// device decode to, together with the slot `latest` chooses (slot A on a tie).
/// `Ok(None)` means neither slot holds a valid checkpoint: the caller must report it
/// and start from epoch 0. The device is only read.
///
/// The result describes what the device reads back, which includes writes no flush has
/// made durable yet. That matters only after a commit that returned a device error and
/// no reboot: recovery then returns the checkpoint from before that commit or the one
/// it was writing (`commit_exec_recovers_old_or_new`), and the latter can still be lost
/// in a crash until a later commit or flush succeeds.
///
/// # Errors
///
/// [`SlotError::Device`] when a read fails. A failed read is never taken for an
/// invalid slot.
///
/// [`SlotError::BadGeometry`] when the device reports a slot size of 0 or one whose
/// byte offsets do not fit a `u64`. A device that meets its contract never does.
pub fn recover_exec<D: BlockDevice>(dev: &mut D) -> (r: Result<
    Option<(SlotId, CheckpointImage)>,
    SlotError,
>)
    requires
        old(dev).view().wf(),
    ensures
        final(dev).view() == old(dev).view(),
        match r {
            Ok(Some((slot, image))) => {
                let d = decode(old(dev).view().current, old(dev).view().slot_sectors);
                &&& latest(d) == Some(slot@)
                &&& recover(d) == Some(image@)
                &&& image.wf()
            },
            Ok(None) => recover(
                decode(old(dev).view().current, old(dev).view().slot_sectors),
            ) is None,
            Err(e) => e is Device,
        },
{
    let slot_sectors = match checked_slot_sectors(dev) {
        Ok(slot_sectors) => slot_sectors,
        Err(e) => {
            return Err(e);
        },
    };
    let a = match read_slot(dev, SlotId::A, slot_sectors) {
        Ok(found) => found,
        Err(e) => {
            return Err(SlotError::Device(e));
        },
    };
    let b = match read_slot(dev, SlotId::B, slot_sectors) {
        Ok(found) => found,
        Err(e) => {
            return Err(SlotError::Device(e));
        },
    };
    match (a.image, b.image) {
        (Some(x), Some(y)) => if x.epoch.0 >= y.epoch.0 {
            Ok(Some((SlotId::A, x)))
        } else {
            Ok(Some((SlotId::B, y)))
        },
        (Some(x), None) => Ok(Some((SlotId::A, x))),
        (None, Some(y)) => Ok(Some((SlotId::B, y))),
        (None, None) => Ok(None),
    }
}

/// Sector `j` of the encoding `enc` laid out from the start of a slot, the last sector
/// padded with zeros.
fn sector_chunk(enc: &[u8], j: usize) -> (out: [u8; 512])
    requires
        j * 512 <= enc@.len(),
    ensures
        out@ == chunk(enc@, j as nat),
{
    let mut out = [0u8;512];
    let start = j * 512;
    let available = enc.len() - start;
    let mut i: usize = 0;
    while i < 512 && i < available
        invariant
            start == j * 512,
            available == enc@.len() - start,
            i <= 512,
            i <= available,
            forall|k: int| 0 <= k < i ==> out@[k] == enc@[start + k],
            forall|k: int| i <= k < 512 ==> out@[k] == 0u8,
        decreases 512 - i,
    {
        out[i] = enc[start + i];
        i += 1;
    }
    assert(out@ =~= chunk(enc@, j as nat));
    out
}

/// What the commit knows about the contents it wrote: every sector outside the target
/// (the other slot and the arena) reads as it was persisted before the commit, and
/// sectors `1..written` of the target read as the chunks of `enc`.
spec fn wrote(s0: DevState, s: DevState, t: Which, enc: Seq<u8>, written: nat) -> bool {
    &&& forall|lba: nat|
        outside_target(s0, t, lba) ==> #[trigger] sector(s.current, lba) == sector(
            s0.persisted,
            lba,
        )
    &&& forall|j: nat|
        1 <= j < written ==> #[trigger] sector(s.current, slot_base(s0.slot_sectors, t) + j)
            == chunk(enc, j)
}

/// Issues one write and reports how the device state moved.
fn write_one<D: BlockDevice>(dev: &mut D, lba: Lba, data: &[u8; 512]) -> (r: Result<(), DevError>)
    requires
        old(dev).view().wf(),
        (lba.0 as nat) < old(dev).view().sectors(),
    ensures
        final(dev).view().wf(),
        final(dev).view().slot_sectors == old(dev).view().slot_sectors,
        final(dev).view().arena_sectors == old(dev).view().arena_sectors,
        final(dev).view().persisted == old(dev).view().persisted,
        final(dev).view().pending == old(dev).view().pending.push((lba.0 as nat, data@)),
        device_step(old(dev).view(), final(dev).view()),
        r is Ok ==> {
            &&& final(dev).view() == after_write(old(dev).view(), lba.0 as nat, data@)
            &&& sector(final(dev).view().current, lba.0 as nat) == data@
            &&& forall|x: nat|
                x < old(dev).view().sectors() && x != lba.0 ==> #[trigger] sector(
                    final(dev).view().current,
                    x,
                ) == sector(old(dev).view().current, x)
        },
{
    let ghost pre = dev.view();
    let r = dev.write_sector(lba, data);
    assert(write_step(pre, dev.view(), lba.0 as nat, data@));
    assert(dev.view().wf()) by {
        if r is Ok {
            lemma_after_write_wf(pre, lba.0 as nat, data@);
        } else {
            lemma_after_failed_write_wf(pre, dev.view(), lba.0 as nat, data@);
        }
    };
    assert(r is Ok ==> dev.view().current == with_sector(pre.current, lba.0 as nat, data@));
    assert(lemma_with_sector_holds(pre.current, pre.sectors(), lba.0 as nat, data@)) by {
        lemma_with_sector(pre.current, pre.sectors(), lba.0 as nat, data@);
    };
    r
}

/// The conclusion of `lemma_with_sector`, as a predicate.
spec fn lemma_with_sector_holds(bytes: Seq<u8>, sectors: nat, lba: nat, data: Seq<u8>) -> bool {
    &&& sector(with_sector(bytes, lba, data), lba) == data
    &&& forall|x: nat|
        x < sectors && x != lba ==> #[trigger] sector(with_sector(bytes, lba, data), x) == sector(
            bytes,
            x,
        )
}

/// Issues one flush and reports how the device state moved.
fn flush_all<D: BlockDevice>(dev: &mut D) -> (r: Result<(), DevError>)
    requires
        old(dev).view().wf(),
    ensures
        final(dev).view().wf(),
        device_step(old(dev).view(), final(dev).view()),
        r is Ok ==> final(dev).view() == after_flush(old(dev).view()),
        r is Ok ==> final(dev).view().pending.len() == 0,
        r is Err ==> final(dev).view() == old(dev).view(),
{
    let ghost pre = dev.view();
    let r = dev.flush();
    assert(dev.view().wf()) by {
        lemma_after_flush_wf(pre);
    };
    r
}

/// What a commit decided before its first write.
struct Plan {
    /// The encoding of the checkpoint: header sector, then payload.
    enc: Vec<u8>,
    /// The slot to write: the one recovery would not choose.
    target: SlotId,
    /// Sectors in one slot.
    slot_sectors: u64,
    /// Whether the target holds a leftover header that passes the header checks over
    /// an invalid payload. It must be zeroed and flushed before the payload is touched.
    clear: bool,
    /// Whether the target's header sector must be zeroed along with the payload,
    /// because it holds something other than zeros and `clear` does not apply.
    wipe: bool,
}

/// Whether `plan` is a sound plan for committing `next` from the quiescent state `s0`.
spec fn plan_ok(plan: Plan, s0: DevState, next: Checkpoint) -> bool {
    &&& commit_setup(s0, plan.target@, next)
    &&& plan.enc@ == encode(next)
    &&& plan.slot_sectors == s0.slot_sectors
    &&& !plan.clear ==> header_harmless(
        sector(s0.persisted, slot_base(s0.slot_sectors, plan.target@)),
        disk_of(s0),
        plan.target@,
    )
    &&& !plan.clear && !plan.wipe ==> sector(s0.persisted, slot_base(s0.slot_sectors, plan.target@))
        == zeros(512)
}

/// Everything a commit does before its first flush: validates and encodes the image,
/// reads both slots, and picks the target.
///
/// The plan is made from what the device reads back, and it is sound for the device
/// state after a flush, when those contents are the durable ones.
fn plan_commit<D: BlockDevice>(dev: &mut D, next: &CheckpointImage) -> (r: Result<Plan, SlotError>)
    requires
        old(dev).view().wf(),
    ensures
        final(dev).view() == old(dev).view(),
        r matches Ok(plan) ==> plan_ok(plan, after_flush(old(dev).view()), next@) && next.wf(),
        r matches Err(e) ==> (e is TooLarge ==> encode(next@).len() > old(dev).view().slot_sectors
            * 512),
{
    let ghost s0 = after_flush(dev.view());
    let ghost ss = s0.slot_sectors;
    let ghost d0 = disk_of(s0);
    assert(s0.wf() && s0.pending.len() == 0 && s0.current == s0.persisted) by {
        lemma_after_flush_wf(dev.view());
    };
    let enc = match encode_checkpoint(next) {
        Ok(enc) => enc,
        Err(e) => {
            return Err(e);
        },
    };
    let slot_sectors = match checked_slot_sectors(dev) {
        Ok(slot_sectors) => slot_sectors,
        Err(e) => {
            return Err(e);
        },
    };
    let available = slot_sectors * SECTOR_BYTES;
    let needed = enc.len() as u64;
    if needed > available {
        return Err(SlotError::TooLarge { needed, available });
    }
    let a = match read_slot(dev, SlotId::A, slot_sectors) {
        Ok(found) => found,
        Err(e) => {
            return Err(SlotError::Device(e));
        },
    };
    let b = match read_slot(dev, SlotId::B, slot_sectors) {
        Ok(found) => found,
        Err(e) => {
            return Err(SlotError::Device(e));
        },
    };
    let (target, recovered) = match (&a.image, &b.image) {
        (Some(x), Some(y)) => if x.epoch.0 >= y.epoch.0 {
            (SlotId::B, x.epoch)
        } else {
            (SlotId::A, y.epoch)
        },
        (Some(x), None) => (SlotId::B, x.epoch),
        (None, Some(y)) => (SlotId::A, y.epoch),
        (None, None) => (SlotId::A, Epoch(0)),
    };
    assert(latest(d0) != Some(target@));
    assert(recovered.0 == epoch_of(recover(d0)));
    if next.epoch.0 <= recovered.0 {
        return Err(SlotError::EpochNotNewer { recovered, requested: next.epoch });
    }
    let (target_valid, target_header, target_zero) = match target {
        SlotId::A => (a.image.is_some(), a.header_valid, a.header_zero),
        SlotId::B => (b.image.is_some(), b.header_valid, b.header_zero),
    };
    // A leftover header in an invalid target could validate against a payload that a
    // crash leaves behind, at an epoch nothing bounds. It must be cleared first.
    let clear = !target_valid && target_header;
    // The new header is only ever written over zeros: a torn write over anything else
    // could reassemble a header that was abandoned earlier.
    let wipe = !clear && !target_zero;
    assert(!clear ==> header_harmless(sector(s0.persisted, slot_base(ss, target@)), d0, target@))
        by {
        if target_valid {
            lemma_get_decode(s0.persisted, ss, target@);
            lemma_unchosen_valid_target_is_harmless(
                d0,
                target@,
                slot_bytes(s0.persisted, ss, target@),
            );
        }
        lemma_slot_header(s0.persisted, ss, target@);
    };
    Ok(Plan { enc, target, slot_sectors, clear, wipe })
}

/// Overwrites the target's header sector with zeros and flushes.
fn clear_header<D: BlockDevice>(
    dev: &mut D,
    plan: &Plan,
    Ghost(next): Ghost<Checkpoint>,
    Ghost(trace): Ghost<Seq<DevState>>,
) -> (r: (Result<(), DevError>, Ghost<Seq<DevState>>))
    requires
        plan_ok(*plan, old(dev).view(), next),
        trace == seq![old(dev).view()],
    ensures
        commit_trace_so_far(r.1@, old(dev).view(), final(dev).view(), plan.target@, next),
        r.0 is Ok ==> {
            &&& phase_payload(old(dev).view(), final(dev).view(), plan.target@)
            &&& final(dev).view().current == final(dev).view().persisted
            &&& wrote(old(dev).view(), final(dev).view(), plan.target@, plan.enc@, 1)
            &&& sector(
                final(dev).view().current,
                slot_base(old(dev).view().slot_sectors, plan.target@),
            ) == zeros(512)
        },
{
    let ghost s0 = dev.view();
    let ghost t = plan.target@;
    let ghost mut trace = trace;
    assert(commit_trace_so_far(trace, s0, s0, t, next)) by {
        lemma_commit_starts(s0, t);
    };
    assert(s0.current == s0.persisted) by {
        lemma_quiescent_images(s0);
    };
    let zero = [0u8;512];
    assert(zero@ =~= zeros(512));
    let written = write_one(dev, Lba(slot_start(plan.target, plan.slot_sectors)), &zero);
    let ghost s1 = dev.view();
    proof {
        lemma_clear_write(s0, s1, t);
        lemma_trace_push(trace, s0, s0, s1, t, next);
        trace = trace.push(s1);
    }
    if let Err(e) = written {
        return (Err(e), Ghost(trace));
    }
    let flushed = flush_all(dev);
    proof {
        if flushed is Ok {
            lemma_clear_flushed(s0, dev.view(), t);
        }
        lemma_trace_push(trace, s0, s1, dev.view(), t, next);
        trace = trace.push(dev.view());
    }
    (flushed, Ghost(trace))
}

/// Zeroes the target's header sector if `wipe` says it is not zero yet, writes the
/// payload sectors of the target, the last one padded with zeros, and flushes.
fn write_payload<D: BlockDevice>(
    dev: &mut D,
    plan: &Plan,
    wipe: bool,
    Ghost(s0): Ghost<DevState>,
    Ghost(next): Ghost<Checkpoint>,
    Ghost(trace): Ghost<Seq<DevState>>,
) -> (r: (Result<(), DevError>, Ghost<Seq<DevState>>))
    requires
        plan_ok(*plan, s0, next),
        commit_trace_so_far(trace, s0, old(dev).view(), plan.target@, next),
        phase_payload(s0, old(dev).view(), plan.target@),
        old(dev).view().current == old(dev).view().persisted,
        wrote(s0, old(dev).view(), plan.target@, plan.enc@, 1),
        !wipe ==> sector(old(dev).view().current, slot_base(s0.slot_sectors, plan.target@))
            == zeros(512),
    ensures
        commit_trace_so_far(r.1@, s0, final(dev).view(), plan.target@, next),
        r.0 is Ok ==> {
            &&& phase_header(s0, final(dev).view(), plan.target@, next)
            &&& final(dev).view().pending.len() == 0
            &&& wrote(s0, final(dev).view(), plan.target@, plan.enc@, sectors_for(plan.enc@.len()))
        },
{
    let ghost t = plan.target@;
    let ghost ss = s0.slot_sectors;
    let ghost quiet = dev.view();
    let ghost mut trace = trace;
    let base = slot_start(plan.target, plan.slot_sectors);
    if wipe {
        let zero = [0u8;512];
        assert(zero@ =~= zeros(512));
        let written = write_one(dev, Lba(base), &zero);
        proof {
            lemma_payload_write(s0, quiet, dev.view(), t, base as nat, zero@);
            lemma_trace_push(trace, s0, quiet, dev.view(), t, next);
            trace = trace.push(dev.view());
        }
        if let Err(e) = written {
            return (Err(e), Ghost(trace));
        }
    }
    let mut total = plan.enc.len() / 512;
    if total * 512 != plan.enc.len() {
        total += 1;
    }
    let mut j: usize = 1;
    while j < total
        invariant
            plan_ok(*plan, s0, next),
            t == plan.target@,
            ss == s0.slot_sectors,
            base == slot_base(ss, t),
            total == sectors_for(plan.enc@.len()),
            1 <= j,
            j <= total || total == 0,
            dev.view().wf(),
            dev.view().slot_sectors == ss,
            dev.view().arena_sectors == s0.arena_sectors,
            dev.view().persisted == quiet.persisted,
            phase_payload(s0, dev.view(), t),
            commit_trace_so_far(trace, s0, dev.view(), t, next),
            sector(dev.view().current, base as nat) == zeros(512),
            wrote(s0, dev.view(), t, plan.enc@, j as nat),
        decreases total - j,
    {
        let data = sector_chunk(plan.enc.as_slice(), j);
        let ghost pre = dev.view();
        let written = write_one(dev, Lba(base + j as u64), &data);
        proof {
            lemma_payload_write(s0, pre, dev.view(), t, (base + j) as nat, data@);
            lemma_trace_push(trace, s0, pre, dev.view(), t, next);
            trace = trace.push(dev.view());
        }
        if let Err(e) = written {
            return (Err(e), Ghost(trace));
        }
        assert(wrote(s0, dev.view(), t, plan.enc@, (j + 1) as nat)) by {
            assert(in_slot(ss, t, (base + j) as nat));
            assert forall|lba: nat| outside_target(s0, t, lba) implies #[trigger] sector(
                dev.view().current,
                lba,
            ) == sector(s0.persisted, lba) by {
                assert(lba < pre.sectors() && lba != base + j);
                assert(sector(pre.current, lba) == sector(s0.persisted, lba));
            }
            assert forall|i: nat| 1 <= i < j + 1 implies #[trigger] sector(
                dev.view().current,
                slot_base(ss, t) + i,
            ) == chunk(plan.enc@, i) by {
                if i < j {
                    assert(sector(pre.current, slot_base(ss, t) + i) == chunk(plan.enc@, i));
                }
            }
        };
        j += 1;
    }
    let ghost pre = dev.view();
    let flushed = flush_all(dev);
    proof {
        if flushed is Ok {
            assert(payload_in_place(pre.current, ss, t, plan.enc@));
            lemma_payload_flushed(s0, pre, t, next);
        }
        lemma_trace_push(trace, s0, pre, dev.view(), t, next);
        trace = trace.push(dev.view());
    }
    (flushed, Ghost(trace))
}

/// Writes the header sector of the target over the zeros it holds, which is the commit
/// point, and flushes.
fn write_header<D: BlockDevice>(
    dev: &mut D,
    plan: &Plan,
    Ghost(s0): Ghost<DevState>,
    Ghost(next): Ghost<Checkpoint>,
    Ghost(trace): Ghost<Seq<DevState>>,
) -> (r: (Result<(), DevError>, Ghost<Seq<DevState>>))
    requires
        plan_ok(*plan, s0, next),
        commit_trace_so_far(trace, s0, old(dev).view(), plan.target@, next),
        phase_header(s0, old(dev).view(), plan.target@, next),
        old(dev).view().pending.len() == 0,
        wrote(s0, old(dev).view(), plan.target@, plan.enc@, sectors_for(plan.enc@.len())),
    ensures
        commit_trace_so_far(r.1@, s0, final(dev).view(), plan.target@, next),
        r.0 is Ok ==> phase_done(s0, final(dev).view(), plan.target@, next),
{
    let ghost t = plan.target@;
    let ghost ss = s0.slot_sectors;
    let ghost mut trace = trace;
    let header = sector_chunk(plan.enc.as_slice(), 0);
    let ghost pre = dev.view();
    let written = write_one(dev, Lba(slot_start(plan.target, plan.slot_sectors)), &header);
    let ghost mid = dev.view();
    proof {
        lemma_header_write(s0, pre, mid, t, next);
        lemma_trace_push(trace, s0, pre, mid, t, next);
        trace = trace.push(mid);
    }
    if let Err(e) = written {
        return (Err(e), Ghost(trace));
    }
    let flushed = flush_all(dev);
    proof {
        if flushed is Ok {
            assert(payload_in_place(mid.current, ss, t, plan.enc@));
            lemma_header_flushed(s0, mid, t, next);
        }
        lemma_trace_push(trace, s0, mid, dev.view(), t, next);
        trace = trace.push(dev.view());
    }
    (flushed, Ghost(trace))
}

/// The writing half of a commit, from a quiescent device: clear and flush if needed,
/// zero the header and write the payload, flush, write the header, flush.
fn run_plan<D: BlockDevice>(dev: &mut D, plan: &Plan, Ghost(next): Ghost<Checkpoint>) -> (r: (
    Result<(), DevError>,
    Ghost<Seq<DevState>>,
))
    requires
        plan_ok(*plan, old(dev).view(), next),
    ensures
        commit_trace_so_far(r.1@, old(dev).view(), final(dev).view(), plan.target@, next),
        r.0 is Ok ==> phase_done(old(dev).view(), final(dev).view(), plan.target@, next),
{
    let ghost s0 = dev.view();
    let ghost t = plan.target@;
    let ghost mut trace = seq![s0];
    if plan.clear {
        let (cleared, Ghost(after)) = clear_header(dev, plan, Ghost(next), Ghost(trace));
        proof {
            trace = after;
        }
        if let Err(e) = cleared {
            return (Err(e), Ghost(trace));
        }
    } else {
        assert(commit_trace_so_far(trace, s0, s0, t, next)) by {
            lemma_commit_starts(s0, t);
        };
        assert(phase_payload(s0, s0, t)) by {
            lemma_payload_starts(s0, t);
        };
        assert(s0.current == s0.persisted) by {
            lemma_quiescent_images(s0);
        };
    }
    let wipe = plan.wipe && !plan.clear;
    let (payload, Ghost(after)) = write_payload(
        dev,
        plan,
        wipe,
        Ghost(s0),
        Ghost(next),
        Ghost(trace),
    );
    if let Err(e) = payload {
        return (Err(e), Ghost(after));
    }
    write_header(dev, plan, Ghost(s0), Ghost(next), Ghost(after))
}

/// The commit, together with the device states it went through.
///
/// This is [`commit_exec`] returning, as ghost data, the trace of device states: the
/// state when it was called, then the state after every flush and write request. The
/// contract says that the trace is faithful (consecutive states are one device request
/// apart and the last is the state at return) and that every state after the first
/// flush is crash safe: whatever a crash at that point leaves on the device, or the
/// device reads back, decodes to the disk as of that flush or to one `commit_step` from
/// it. See [`commit_exec`] for the behaviour.
///
/// # Errors
///
/// As [`commit_exec`].
pub fn commit_traced<D: BlockDevice>(dev: &mut D, next: &CheckpointImage) -> (r: (
    Result<(), SlotError>,
    Ghost<Seq<DevState>>,
))
    requires
        old(dev).view().wf(),
    ensures
        commit_result(old(dev).view(), final(dev).view(), next@, r.0 is Ok),
        old(dev).view().pending.len() == 0 ==> commit_post(
            old(dev).view(),
            final(dev).view(),
            next@,
            r.0 is Ok,
        ),
        device_trace(r.1@, old(dev).view(), final(dev).view()),
        forall|i: int|
            1 <= i < r.1@.len() ==> crash_safe(
                after_flush(old(dev).view()),
                #[trigger] r.1@[i],
                next@,
            ),
        r.0 is Ok ==> next.wf(),
        r.0 matches Err(e) ==> !(e is Device) ==> final(dev).view() == old(dev).view(),
        r.0 matches Err(e) ==> (e is TooLarge ==> encode(next@).len() > old(dev).view().slot_sectors
            * 512),
{
    let ghost called = dev.view();
    let ghost untouched = seq![called];
    let plan = match plan_commit(dev, next) {
        Ok(plan) => plan,
        Err(e) => {
            proof {
                if called.pending.len() == 0 {
                    lemma_quiescent_commit_result(called, called, next@, false);
                }
            }
            return (Err(e), Ghost(untouched));
        },
    };
    // Whatever an earlier call left unflushed becomes durable here or the commit stops:
    // the plan was made from what the device reads back, and nothing may be written
    // until that is what a crash would leave.
    if let Err(e) = flush_all(dev) {
        proof {
            if called.pending.len() == 0 {
                lemma_quiescent_commit_result(called, called, next@, false);
            }
        }
        return (Err(SlotError::Device(e)), Ghost(untouched));
    }
    let ghost s0 = dev.view();
    let (done, Ghost(trace)) = run_plan(dev, &plan, Ghost(next@));
    proof {
        lemma_trace_is_crash_safe(trace, s0, dev.view(), plan.target@, next@);
        if done is Ok {
            lemma_done_recovers(s0, dev.view(), plan.target@, next@);
        }
        lemma_trace_prepend(called, trace, s0, dev.view());
        assert forall|i: int| 1 <= i < (seq![called] + trace).len() implies crash_safe(
            s0,
            #[trigger] (seq![called] + trace)[i],
            next@,
        ) by {
            assert((seq![called] + trace)[i] == trace[i - 1]);
        }
        if called.pending.len() == 0 {
            lemma_quiescent_commit_result(called, dev.view(), next@, done is Ok);
        }
    }
    let ghost whole = seq![called] + trace;
    match done {
        Ok(()) => (Ok(()), Ghost(whole)),
        Err(e) => (Err(SlotError::Device(e)), Ghost(whole)),
    }
}

/// Makes the checkpoint `next` durable.
///
/// The protocol, with the target being the slot recovery would not choose (slot A when
/// neither slot is valid):
///
/// 1. Read both slots to find the target and the recovered epoch.
/// 2. Flush, so that everything read in step 1 is durable.
/// 3. Only if the target is invalid but its header sector still passes the header
///    checks: overwrite that header with zeros and flush.
/// 4. Unless the target's header sector is all zeros already: overwrite it with zeros.
/// 5. Write the payload sectors of the target, the last one padded with zeros.
/// 6. Flush.
/// 7. Write the header sector of the target, over zeros. This is the commit point.
/// 8. Flush. Only then return `Ok`, which is the acknowledgement.
///
/// The slot recovery would choose is never written, and neither is any sector of the
/// arena after the slots: a crash anywhere in the commit finds the arena as it was
/// persisted after step 2, and on return no write is pending to it. Wherever a crash stops the commit,
/// and whatever it returns, the next [`recover_exec`] returns the checkpoint it would
/// have returned after step 2 or exactly `next`, with or without a reboot in between.
/// After `Ok`, it returns `next`.
///
/// # After a device error
///
/// A commit that returned [`SlotError::Device`] is not acknowledged. It may have left
/// writes unflushed, so `recover_exec` without a reboot may return `next` although a
/// crash could still lose it. The caller may reboot, or carry on and commit again:
/// step 2 of the next commit makes the leftover writes durable before anything is
/// planned on them, or fails. An acknowledged checkpoint is never lost either way.
///
/// # Epochs
///
/// Any epoch later than the recovered one is accepted; the design's kernel advances it
/// by one per commit. `u64::MAX` is terminal: once it is committed, every later commit
/// fails with [`SlotError::EpochNotNewer`].
///
/// # Errors
///
/// Before any write or flush: [`SlotError::CellsNotAscending`] when the cell ids are
/// not strictly ascending, [`SlotError::ZeroEpoch`] for epoch 0,
/// [`SlotError::BadGeometry`] when the device reports a slot size of 0 or one whose
/// byte offsets do not fit a `u64`, [`SlotError::TooLarge`] when the encoding does not
/// fit a slot, and [`SlotError::EpochNotNewer`] when the epoch is not later than the
/// recovered one. For these the device is unchanged.
///
/// [`SlotError::Device`] when a read, write or flush fails. The commit is not
/// acknowledged; see "After a device error".
pub fn commit_exec<D: BlockDevice>(dev: &mut D, next: &CheckpointImage) -> (r: Result<
    (),
    SlotError,
>)
    requires
        old(dev).view().wf(),
    ensures
        commit_result(old(dev).view(), final(dev).view(), next@, r is Ok),
        old(dev).view().pending.len() == 0 ==> commit_post(
            old(dev).view(),
            final(dev).view(),
            next@,
            r is Ok,
        ),
        r is Ok ==> next.wf(),
        r matches Err(e) ==> !(e is Device) ==> final(dev).view() == old(dev).view(),
        r matches Err(e) ==> (e is TooLarge ==> encode(next@).len() > old(dev).view().slot_sectors
            * 512),
{
    commit_traced(dev, next).0
}

} // verus!

//! Everything this crate trusts and does not prove.
//!
//! Nothing outside this file is assumed: there is no `assume`, no `admit`, and no other
//! `axiom` or `external_body` anywhere else in the crate. `scripts/verify.sh` enforces
//! that.
//!
//! # The trusted surface, complete
//!
//! The design document lists three trusted assumptions about the device:
//!
//! 1. A crash only damages sectors that were being written. Other sectors keep their
//!    contents. Stated as the `axiom fn` `axiom_crash_spares_unwritten_sectors`.
//! 2. A write is durable once a flush after it returns. Stated as `after_flush`, the
//!    postcondition of `BlockDevice::flush`, with its consequence for crashes proved
//!    in `lemma_flush_is_durable`.
//! 3. The checksum never accepts damaged bytes. Stated as the `axiom fn`
//!    `axiom_checksum_rejects_damaged_header` for what a crash leaves behind, and as
//!    the last clause of `after_failed_write` for what reads return after a write that
//!    reported an error. Both are limited to header sectors written under the
//!    discipline `header_writes_clean`; see "The limits of assumption 3" below.
//!
//! Beyond those three, the proofs rest on the following and on nothing else:
//!
//! 4. [`hash_exec`], the only `external_body` in the crate: the `blake3` crate
//!    computes a function of its input bytes.
//! 5. The contract of the [`BlockDevice`](crate::device::BlockDevice) trait. An
//!    implementation (the virtio-blk driver, the simulated device of the tests) is
//!    not verified here and is trusted to behave as the contract says: `geometry`
//!    never changes, `read_sector` returns the current contents and changes nothing,
//!    `write_sector` changes one sector and records the write as pending, also when it
//!    fails, and `flush` is assumption 2. The caller of `recover_exec` and
//!    `commit_exec` must hand over a device whose state is well formed
//!    (`DevState::wf`), which holds at boot and is kept by every request. Nothing else
//!    is asked of the caller: `commit_exec` flushes before its first write, so writes a
//!    failed call left unflushed are not a precondition violation.
//! 6. The Verus standard library `vstd`, as for any Verus proof. The executable code
//!    calls these of its trusted items: `vstd::slice::slice_subrange` and
//!    `vstd::slice::slice_to_vec` (`external_body` wrappers of `&s[i..j]` and of a
//!    slice copy), and its specifications of `Vec::new`, `Vec::with_capacity`,
//!    `Vec::push`, `Vec::extend_from_slice`, `Vec::as_slice`, `Vec::len`,
//!    `Vec::is_empty`, `<[T; N]>::as_slice`, slice and array indexing, array fill,
//!    `u64::from_le_bytes`, `Option::is_some` and `Result::ok`.
//! 7. Verus itself, Z3 and the Rust compiler.
//!
//! The derives on the public types (`Clone`, `PartialEq`, `thiserror::Error` and so
//! on) are not verified, and no verified code calls them.
//!
//! # Why the hash is not assumed injective
//!
//! A 256-bit hash maps infinitely many byte strings to finitely many values, so "equal
//! hashes imply equal inputs" is false, and as an axiom it would let Verus prove
//! anything. The hash is therefore an uninterpreted function with no axioms at all.
//! The idealisation "the checksum never accepts damaged bytes" is made about the
//! *device* instead: it restricts which byte states a crash can leave behind
//! (assumption 3). That statement is a claim about what torn writes look like, it is
//! what collision resistance buys in practice, and it cannot make the logic
//! inconsistent: the three assumptions only ever exclude crash outcomes, so the empty
//! crash relation satisfies them, and so does the intended one
//! (`crate::witness::lemma_crash_axioms_have_a_model`).
//!
//! # The limits of assumption 3
//!
//! A torn write leaves a mixture of the bytes the sector held and the bytes being
//! written. "The checksum never accepts damaged bytes" is honest only where such a
//! mixture can pass the header checks by nothing but a hash accident. That is not so
//! in general. If a header is written over the damaged remnant of another header, or
//! over a different valid header, a second tear can put the missing bytes of the first
//! header back, and the result is an intact header that was never completely written
//! by any single write. No hash collision is involved. (This was a defect of an
//! earlier version of the protocol; `tests/slot/regress.rs` reproduces it.)
//!
//! Assumption 3 is therefore made only for a header sector written under this
//! discipline (`header_writes_clean`):
//!
//! - what is written to it is a sector of zeros or a sector that passes the header
//!   checks, and
//! - a header is written only over a sector that durably holds zeros; a sector that
//!   holds anything else is written with zeros only.
//!
//! Under the discipline the mixtures are these, and the assumption says they pass the
//! header checks only when they are one of their ingredients:
//!
//! - *Zeros and a header.* The mixture is the header with some bytes zeroed. Unless it
//!   is the whole header, its 32-byte hash field or its 56 hashed bytes differ from the
//!   header's in bytes that became zero, and it passes only if the hash of the changed
//!   fields happens to equal the changed hash field: a hash accident, of probability
//!   about 2^-168 over all ways to zero bytes.
//! - *Any contents and zeros.* The mixture is the old sector with some bytes zeroed. If
//!   the old sector is a header, this is the previous case. If the old sector is the
//!   remnant of a torn header write, it is that header with some bytes zeroed, and
//!   zeroing more bytes cannot restore it. This is the one place where the assumption
//!   depends on what the sector held before: it excludes a sector that fails the
//!   header checks only in bytes that zeroing would repair, for example an intact
//!   header followed by non-zero reserved bytes. `commit_exec` never produces such a
//!   sector, because it follows the discipline from the first write on. A device that
//!   held foreign data before must have its two header sectors zeroed when its image
//!   is built, or hold data unrelated to this format.
//!
//! The assumption is also limited to header sectors, which only this crate writes:
//! payload sectors hold task data, which could be chosen to look like a header, and
//! nothing is assumed about them. In particular nothing says a payload hash identifies
//! its payload. The proofs do not need that: a new payload is flushed before its header
//! is written, and until then the target's header is zeros or one that recovery does
//! not prefer.
//!
//! # What "being written" means
//!
//! The ghost state of a device, `DevState`, covers the whole device: both slots and the
//! arena after them, which the layer above uses and this crate never writes. Its
//! length may be 0. Assumptions 1 and 2 range over every sector of it; assumption 3
//! is about the two header sectors only. The ghost state records the contents as of the last
//! completed flush (`persisted`), the contents reads return (`current`), and every
//! write issued since that flush (`pending`). A sector is being written, or *in
//! flight*, while a write to it is pending. A crash may happen at any moment; the
//! bytes found afterwards are any `c` for which `crash_possible(state, c)` holds.
use vstd::prelude::*;

#[cfg(verus_only)]
use crate::codec::{decode_header, zeros, SECTOR_SIZE};

verus! {

// ---------------------------------------------------------------------------------------
// The hash
// ---------------------------------------------------------------------------------------
/// BLAKE3 as a mathematical function. Uninterpreted: the proofs use only that it is a
/// function, never that it is injective.
pub uninterp spec fn spec_blake3(data: Seq<u8>) -> [u8; 32];

/// The 32-byte hash of `data` as a byte sequence.
pub open spec fn hash(data: Seq<u8>) -> Seq<u8> {
    spec_blake3(data)@
}

/// A hash is 32 bytes long.
pub broadcast proof fn lemma_hash_len(data: Seq<u8>)
    ensures
        (#[trigger] hash(data)).len() == 32,
{
    broadcast use vstd::array::array_len_matches_n;

}

/// Computes the BLAKE3 hash of `data`.
///
/// **Trusted:** the body is the `blake3` crate, which Verus does not look into. The
/// assumption is that `blake3::hash` is a deterministic function of its input bytes,
/// which is what lets it be named by the specification function `hash`.
#[verifier::external_body]
#[must_use]
pub fn hash_exec(data: &[u8]) -> (out: [u8; 32])
    ensures
        out@ == hash(data@),
{
    *blake3::hash(data).as_bytes()
}

// ---------------------------------------------------------------------------------------
// The device state
// ---------------------------------------------------------------------------------------
/// Sector `lba` of a device image.
pub open spec fn sector(bytes: Seq<u8>, lba: nat) -> Seq<u8> {
    bytes.subrange(lba * SECTOR_SIZE, lba * SECTOR_SIZE + SECTOR_SIZE)
}

/// A device image with sector `lba` replaced by `data`.
pub open spec fn with_sector(bytes: Seq<u8>, lba: nat, data: Seq<u8>) -> Seq<u8> {
    bytes.subrange(0, lba * SECTOR_SIZE as int) + data + bytes.subrange(
        lba * SECTOR_SIZE + SECTOR_SIZE,
        bytes.len() as int,
    )
}

/// Ghost state of a block device.
///
/// The device is two slots and then an arena: slot A at LBA 0, slot B at LBA
/// `slot_sectors`, the arena from LBA `2 * slot_sectors` to the end. This crate writes
/// only the slots; the arena belongs to the layer above. An arena of length 0 is the
/// device of Milestone 0, two slots and nothing else.
pub struct DevState {
    /// Sectors in one slot.
    pub slot_sectors: nat,
    /// Sectors in the arena after slot B. May be 0.
    pub arena_sectors: nat,
    /// Contents as of the last flush that returned successfully.
    pub persisted: Seq<u8>,
    /// Contents that reads return now.
    pub current: Seq<u8>,
    /// Writes issued since the last successful flush, oldest first, as (LBA, data).
    pub pending: Seq<(nat, Seq<u8>)>,
}

impl DevState {
    /// Number of sectors on the device: both slots and the arena.
    pub open spec fn sectors(self) -> nat {
        2 * self.slot_sectors + self.arena_sectors
    }

    /// Whether sector `lba` lies in the arena, after both slots.
    pub open spec fn in_arena(self, lba: nat) -> bool {
        2 * self.slot_sectors <= lba < self.sectors()
    }

    /// Whether sector `lba` is being written: a write to it is pending.
    pub open spec fn in_flight(self, lba: nat) -> bool {
        exists|k: int| 0 <= k < self.pending.len() && (#[trigger] self.pending[k]).0 == lba
    }

    /// Whether a write of exactly `data` to sector `lba` is pending.
    pub open spec fn written(self, lba: nat, data: Seq<u8>) -> bool {
        exists|k: int| 0 <= k < self.pending.len() && #[trigger] self.pending[k] == (lba, data)
    }

    /// The header-write discipline for sector `lba`, under which trusted assumption 3
    /// is made (see the module documentation): every write pending to the sector is a
    /// sector of zeros or passes the header checks, and unless the sector durably
    /// holds zeros, every write pending to it is a sector of zeros.
    pub open spec fn header_writes_clean(self, lba: nat) -> bool {
        &&& forall|k: int|
            0 <= k < self.pending.len() && (#[trigger] self.pending[k]).0 == lba
                ==> self.pending[k].1 == zeros(SECTOR_SIZE as nat) || decode_header(
                self.pending[k].1,
            ) is Some
        &&& (sector(self.persisted, lba) == zeros(SECTOR_SIZE as nat) || forall|k: int|
            0 <= k < self.pending.len() && (#[trigger] self.pending[k]).0 == lba
                ==> self.pending[k].1 == zeros(SECTOR_SIZE as nat))
    }

    /// Whether sector `lba` of the image `bytes` is intact if it is a header: when it
    /// passes the header checks, it is exactly the sector's persisted contents or
    /// exactly the data of a write pending to it.
    pub open spec fn intact_header(self, bytes: Seq<u8>, lba: nat) -> bool {
        decode_header(sector(bytes, lba)) is Some ==> sector(bytes, lba) == sector(
            self.persisted,
            lba,
        ) || self.written(lba, sector(bytes, lba))
    }

    /// Whether what reads return for the header sector `lba` is intact, as far as the
    /// header-write discipline was followed for it.
    ///
    /// Opaque only to keep its quantifiers out of proofs that do not need them.
    #[verifier::opaque]
    pub open spec fn reads_intact(self, lba: nat) -> bool {
        self.header_writes_clean(lba) ==> self.intact_header(self.current, lba)
    }

    /// Well-formedness: the geometry is sane and fits a `u64` byte offset, both images
    /// have the device's size, pending writes are whole sectors inside the device,
    /// sectors that are not in flight read as persisted, and the two header sectors
    /// read intact.
    ///
    /// The last part holds trivially on a quiescent device and after a write that
    /// succeeded (reads return what was written). After a write that failed it is the
    /// last clause of `after_failed_write`.
    pub open spec fn wf(self) -> bool {
        &&& self.slot_sectors >= 1
        &&& self.sectors() * SECTOR_SIZE <= u64::MAX
        &&& self.persisted.len() == self.sectors() * SECTOR_SIZE
        &&& self.current.len() == self.sectors() * SECTOR_SIZE
        &&& forall|k: int|
            0 <= k < self.pending.len() ==> (#[trigger] self.pending[k]).0 < self.sectors()
                && self.pending[k].1.len() == SECTOR_SIZE
        &&& forall|lba: nat|
            lba < self.sectors() && !self.in_flight(lba) ==> #[trigger] sector(self.current, lba)
                == sector(self.persisted, lba)
        &&& self.reads_intact(0)
        &&& self.reads_intact(self.slot_sectors)
    }
}

/// The state after a write of `data` to sector `lba` returned successfully: reads see
/// the new data and the write is pending until the next flush.
pub open spec fn after_write(s: DevState, lba: nat, data: Seq<u8>) -> DevState {
    DevState {
        current: with_sector(s.current, lba, data),
        pending: s.pending.push((lba, data)),
        ..s
    }
}

/// The states possible after a write of `data` to sector `lba` returned an error: the
/// write may or may not have landed, in whole or in part, so the sector is in flight
/// and its current contents are a mixture of what it held and `data`. Nothing else
/// changed.
///
/// **Trusted assumption 3, for a failed write.** The last clause says of the mixture
/// what `axiom_checksum_rejects_damaged_header` says of a crash: on a header sector
/// written under the discipline `header_writes_clean`, it passes the header checks
/// only if it is the persisted sector or one of the pending writes, this one included.
/// It is part of the device contract and not an `axiom fn`, because an axiom about a
/// predicate that is defined here could contradict the definition.
pub open spec fn after_failed_write(s: DevState, t: DevState, lba: nat, data: Seq<u8>) -> bool {
    &&& t.slot_sectors == s.slot_sectors
    &&& t.arena_sectors == s.arena_sectors
    &&& t.persisted == s.persisted
    &&& t.pending == s.pending.push((lba, data))
    &&& t.current.len() == s.current.len()
    &&& forall|other: nat|
        other < s.sectors() && other != lba ==> #[trigger] sector(t.current, other) == sector(
            s.current,
            other,
        )
    &&& (lba == 0 || lba == s.slot_sectors) ==> t.reads_intact(lba)
}

/// **Trusted assumption 2: a write is durable once a flush after it returns.**
///
/// The state after a flush returned successfully: everything reads return is persisted
/// and no write is pending. `BlockDevice::flush` promises exactly this state, so an
/// implementation of the trait (the virtio-blk driver, the simulated device in the
/// tests) is trusted to return `Ok` from `flush` only when it is true. Under QEMU this
/// is `VIRTIO_BLK_T_FLUSH` reaching `fdatasync` on the image file.
pub open spec fn after_flush(s: DevState) -> DevState {
    DevState { persisted: s.current, pending: Seq::empty(), ..s }
}

// ---------------------------------------------------------------------------------------
// The crash model
// ---------------------------------------------------------------------------------------
/// Whether a crash in state `s` can leave the device holding the bytes `c`.
/// Uninterpreted: all that is known about it is what the axioms below say.
pub uninterp spec fn crash_outcome(s: DevState, c: Seq<u8>) -> bool;

/// Whether a crash in state `s` can leave the device holding the bytes `c`. A crash
/// never changes the size of the device.
pub open spec fn crash_possible(s: DevState, c: Seq<u8>) -> bool {
    c.len() == s.persisted.len() && crash_outcome(s, c)
}

/// **Trusted assumption 1: a crash only damages sectors that were being written.**
///
/// A sector with no pending write holds after the crash what it held at the last
/// flush. Sectors that are in flight are not constrained here: each may hold its old
/// contents, any of the data written to it, or an arbitrary mixture. The statement is
/// about every sector of the device, the arena included, not only the slots.
///
/// This is the standard sector-atomicity-free disk model. It excludes misdirected
/// writes and media decay, which no two-slot scheme survives without redundancy the
/// milestone does not have.
pub axiom fn axiom_crash_spares_unwritten_sectors(s: DevState, c: Seq<u8>, lba: nat)
    requires
        s.wf(),
        crash_possible(s, c),
        lba < s.sectors(),
        !s.in_flight(lba),
    ensures
        sector(c, lba) == sector(s.persisted, lba),
;

/// **Trusted assumption 3: the checksum never accepts damaged bytes.**
///
/// If, after a crash, the header sector of a slot (LBA 0 or LBA `slot_sectors`) passes
/// every header check, then it is not a damaged sector: it holds exactly its contents
/// as of the last flush, or exactly the data of one of the writes pending to it.
///
/// This is an idealisation, and it is assumed only when the writes pending to the
/// sector follow the discipline `header_writes_clean`: zeros or headers only, and a
/// header only over durable zeros. Then a torn write leaves a header with some bytes
/// zeroed, which passes the checks only by a hash accident. That is why the design
/// uses a 256-bit hash and not a CRC. Without the discipline the statement would be
/// false for ordinary tears. The module documentation, "The limits of assumption 3",
/// has the argument and the one case in which it depends on the earlier contents of
/// the sector.
pub axiom fn axiom_checksum_rejects_damaged_header(s: DevState, c: Seq<u8>, lba: nat)
    requires
        s.wf(),
        crash_possible(s, c),
        lba == 0 || lba == s.slot_sectors,
        s.header_writes_clean(lba),
        decode_header(sector(c, lba)) is Some,
    ensures
        sector(c, lba) == sector(s.persisted, lba) || s.written(lba, sector(c, lba)),
;

// ---------------------------------------------------------------------------------------
// Proved consequences
// ---------------------------------------------------------------------------------------
/// Two device images of the same size that agree on every sector are equal.
pub proof fn lemma_images_equal_by_sector(a: Seq<u8>, b: Seq<u8>, sectors: nat)
    requires
        a.len() == sectors * SECTOR_SIZE,
        b.len() == sectors * SECTOR_SIZE,
        forall|lba: nat| lba < sectors ==> #[trigger] sector(a, lba) == sector(b, lba),
    ensures
        a == b,
{
    assert forall|i: int| 0 <= i < a.len() implies a[i] == b[i] by {
        let lba = (i / SECTOR_SIZE as int) as nat;
        let off = i % SECTOR_SIZE as int;
        assert(lba < sectors);
        assert(sector(a, lba) == sector(b, lba));
        assert(sector(a, lba)[off] == a[i]);
        assert(sector(b, lba)[off] == b[i]);
    }
    assert(a =~= b);
}

/// Writing a sector changes that sector and no other.
pub proof fn lemma_with_sector(bytes: Seq<u8>, sectors: nat, lba: nat, data: Seq<u8>)
    requires
        bytes.len() == sectors * SECTOR_SIZE,
        lba < sectors,
        data.len() == SECTOR_SIZE,
    ensures
        with_sector(bytes, lba, data).len() == bytes.len(),
        sector(with_sector(bytes, lba, data), lba) == data,
        forall|other: nat|
            other < sectors && other != lba ==> #[trigger] sector(
                with_sector(bytes, lba, data),
                other,
            ) == sector(bytes, other),
{
    let w = with_sector(bytes, lba, data);
    assert(sector(w, lba) =~= data);
    assert forall|other: nat| other < sectors && other != lba implies #[trigger] sector(w, other)
        == sector(bytes, other) by {
        assert(sector(w, other) =~= sector(bytes, other));
    }
}

/// A successful write keeps the device state well formed.
pub proof fn lemma_after_write_wf(s: DevState, lba: nat, data: Seq<u8>)
    requires
        s.wf(),
        lba < s.sectors(),
        data.len() == SECTOR_SIZE,
    ensures
        after_write(s, lba, data).wf(),
        after_write(s, lba, data).in_flight(lba),
        after_write(s, lba, data).written(lba, data),
        forall|other: nat|
            #![trigger s.in_flight(other)]
            after_write(s, lba, data).in_flight(other) <==> (other == lba || s.in_flight(other)),
{
    let t = after_write(s, lba, data);
    lemma_with_sector(s.current, s.sectors(), lba, data);
    let last = s.pending.len() as int;
    assert(t.pending[last] == (lba, data));
    assert forall|other: nat|
        #![trigger s.in_flight(other)]
        t.in_flight(other) <==> (other == lba || s.in_flight(other)) by {
        if t.in_flight(other) {
            let k = choose|k: int| 0 <= k < t.pending.len() && (#[trigger] t.pending[k]).0 == other;
            if k < last {
                assert(s.pending[k].0 == other);
            }
        }
        if s.in_flight(other) {
            let k = choose|k: int| 0 <= k < s.pending.len() && (#[trigger] s.pending[k]).0 == other;
            assert(t.pending[k].0 == other);
        }
    }
    assert forall|k: int| 0 <= k < t.pending.len() implies (#[trigger] t.pending[k]).0 < t.sectors()
        && t.pending[k].1.len() == SECTOR_SIZE by {
        if k < last {
            assert(t.pending[k] == s.pending[k]);
        }
    }
    lemma_write_keeps_reads_intact(s, t, lba, data, 0);
    lemma_write_keeps_reads_intact(s, t, lba, data, s.slot_sectors);
}

/// One more pending write to sector `lba` keeps the header sector `h` reading intact:
/// if `h` is the written sector, because reads return the data written (or, for a
/// failed write, by the last clause of `after_failed_write`); otherwise because
/// nothing about `h` changed.
proof fn lemma_write_keeps_reads_intact(s: DevState, t: DevState, lba: nat, data: Seq<u8>, h: nat)
    requires
        s.wf(),
        lba < s.sectors(),
        h == 0 || h == s.slot_sectors,
        t.slot_sectors == s.slot_sectors,
        t.persisted == s.persisted,
        t.pending == s.pending.push((lba, data)),
        h != lba ==> sector(t.current, h) == sector(s.current, h),
        h == lba ==> sector(t.current, h) == data || t.reads_intact(h),
    ensures
        t.reads_intact(h),
{
    reveal(DevState::reads_intact);
    let last = s.pending.len() as int;
    assert(t.pending[last] == (lba, data));
    if h != lba && t.header_writes_clean(h) {
        assert forall|k: int|
            0 <= k < s.pending.len() && (#[trigger] s.pending[k]).0 == h implies s.pending[k]
            == t.pending[k] by {}
        assert(s.header_writes_clean(h)) by {
            assert forall|k: int|
                0 <= k < s.pending.len() && (#[trigger] s.pending[k]).0 == h implies (s.pending[k].1
                == zeros(SECTOR_SIZE as nat) || decode_header(s.pending[k].1) is Some) by {
                assert(t.pending[k].0 == h);
            }
            if sector(s.persisted, h) != zeros(SECTOR_SIZE as nat) {
                assert forall|k: int|
                    0 <= k < s.pending.len() && (#[trigger] s.pending[k]).0
                        == h implies s.pending[k].1 == zeros(SECTOR_SIZE as nat) by {
                    assert(t.pending[k].0 == h);
                }
            }
        }
        let x = sector(s.current, h);
        if decode_header(x) is Some && x != sector(s.persisted, h) {
            let k = choose|k: int| 0 <= k < s.pending.len() && #[trigger] s.pending[k] == (h, x);
            assert(t.pending[k] == (h, x));
        }
    }
}

/// A failed write keeps the device state well formed.
pub proof fn lemma_after_failed_write_wf(s: DevState, t: DevState, lba: nat, data: Seq<u8>)
    requires
        s.wf(),
        lba < s.sectors(),
        data.len() == SECTOR_SIZE,
        after_failed_write(s, t, lba, data),
    ensures
        t.wf(),
        forall|other: nat|
            #![trigger s.in_flight(other)]
            t.in_flight(other) <==> (other == lba || s.in_flight(other)),
{
    let last = s.pending.len() as int;
    assert(t.pending[last] == (lba, data));
    assert forall|other: nat|
        #![trigger s.in_flight(other)]
        t.in_flight(other) <==> (other == lba || s.in_flight(other)) by {
        if t.in_flight(other) {
            let k = choose|k: int| 0 <= k < t.pending.len() && (#[trigger] t.pending[k]).0 == other;
            if k < last {
                assert(s.pending[k].0 == other);
            }
        }
        if s.in_flight(other) {
            let k = choose|k: int| 0 <= k < s.pending.len() && (#[trigger] s.pending[k]).0 == other;
            assert(t.pending[k].0 == other);
        }
    }
    assert forall|k: int| 0 <= k < t.pending.len() implies (#[trigger] t.pending[k]).0 < t.sectors()
        && t.pending[k].1.len() == SECTOR_SIZE by {
        if k < last {
            assert(t.pending[k] == s.pending[k]);
        }
    }
    lemma_write_keeps_reads_intact(s, t, lba, data, 0);
    lemma_write_keeps_reads_intact(s, t, lba, data, s.slot_sectors);
}

/// Everything the proofs use about what a device can be found to hold: exactly the
/// conclusions of the two crash axioms and nothing more.
///
/// Every crash outcome satisfies it (`lemma_crash_obeys_model`), and so do the
/// persisted contents themselves and the contents reads return
/// (`lemma_reads_obey_model`). `crate::witness` uses it as the candidate meaning of
/// the uninterpreted crash relation to show that the axioms are consistent.
pub open spec fn crash_model(s: DevState, c: Seq<u8>) -> bool {
    &&& c.len() == s.persisted.len()
    &&& forall|lba: nat|
        lba < s.sectors() && !s.in_flight(lba) ==> #[trigger] sector(c, lba) == sector(
            s.persisted,
            lba,
        )
    &&& s.header_writes_clean(0) ==> s.intact_header(c, 0)
    &&& s.header_writes_clean(s.slot_sectors) ==> s.intact_header(c, s.slot_sectors)
}

/// Every crash outcome obeys `crash_model`: the two crash axioms, for all sectors at
/// once.
pub proof fn lemma_crash_obeys_model(s: DevState, c: Seq<u8>)
    requires
        s.wf(),
        crash_possible(s, c),
    ensures
        crash_model(s, c),
{
    assert forall|lba: nat| lba < s.sectors() && !s.in_flight(lba) implies #[trigger] sector(c, lba)
        == sector(s.persisted, lba) by {
        axiom_crash_spares_unwritten_sectors(s, c, lba);
    }
    if s.header_writes_clean(0) && decode_header(sector(c, 0)) is Some {
        axiom_checksum_rejects_damaged_header(s, c, 0);
    }
    if s.header_writes_clean(s.slot_sectors) && decode_header(sector(c, s.slot_sectors)) is Some {
        axiom_checksum_rejects_damaged_header(s, c, s.slot_sectors);
    }
}

/// What reads return obeys `crash_model` too: reading the device back without a crash
/// finds nothing a crash could not have left. This is what extends the guarantees of a
/// commit to a caller that carries on after a device error without rebooting.
pub proof fn lemma_reads_obey_model(s: DevState)
    requires
        s.wf(),
    ensures
        crash_model(s, s.current),
{
    reveal(DevState::reads_intact);
}

/// A successful flush keeps the device state well formed and leaves it quiescent.
pub proof fn lemma_after_flush_wf(s: DevState)
    requires
        s.wf(),
    ensures
        after_flush(s).wf(),
        after_flush(s).pending.len() == 0,
{
    reveal(DevState::reads_intact);
}

/// A quiescent device whose images agree is well formed as far as its header sectors
/// go: they read as persisted.
pub proof fn lemma_quiescent_reads_intact(s: DevState, lba: nat)
    requires
        s.current == s.persisted,
    ensures
        s.reads_intact(lba),
{
    reveal(DevState::reads_intact);
}

/// With no write pending, a crash leaves the device exactly as persisted.
pub proof fn lemma_quiescent_crash_is_identity(s: DevState, c: Seq<u8>)
    requires
        s.wf(),
        s.pending.len() == 0,
        crash_possible(s, c),
    ensures
        c == s.persisted,
        c == s.current,
{
    assert forall|lba: nat| lba < s.sectors() implies #[trigger] sector(c, lba) == sector(
        s.persisted,
        lba,
    ) by {
        axiom_crash_spares_unwritten_sectors(s, c, lba);
    }
    lemma_images_equal_by_sector(c, s.persisted, s.sectors());
    lemma_images_equal_by_sector(s.current, s.persisted, s.sectors());
}

/// Consequence of assumptions 1 and 2: once a flush has returned, every crash finds
/// exactly the contents the device had when the flush returned, so every write before
/// the flush is durable.
pub proof fn lemma_flush_is_durable(s: DevState, c: Seq<u8>)
    requires
        s.wf(),
        crash_possible(after_flush(s), c),
    ensures
        after_flush(s).wf(),
        c == s.current,
{
    lemma_after_flush_wf(s);
    lemma_quiescent_crash_is_identity(after_flush(s), c);
}

} // verus!

//! The byte layer: the canonical encoding of a checkpoint and its decoder, as
//! specifications over `Seq<u8>`, and lemma 6 (`encode_canonical`, invariant I5).
//!
//! # Slot layout
//!
//! A slot is one 512-byte header sector followed by payload sectors.
//!
//! | Header bytes | Field | Encoding |
//! |---|---|---|
//! | 0..8 | Magic and format version | `b"TARDIS"` then the version as `u16` little-endian |
//! | 8..16 | Epoch | `u64` little-endian, never 0 |
//! | 16..24 | Payload length in bytes | `u64` little-endian |
//! | 24..56 | Payload hash | BLAKE3 of the payload bytes |
//! | 56..88 | Header hash | BLAKE3 of header bytes 0..56 |
//! | 88..512 | Reserved | zero, and checked to be zero |
//!
//! The payload is the cells in ascending cell id order. Each cell is its id (`u64`
//! little-endian), the length of its value in bytes (`u64` little-endian) and the value
//! bytes. There is no cell count, no padding and no terminator: the payload length in
//! the header says where the last cell ends.
//!
//! `encode` produces the header sector followed by exactly the payload. Slot bytes
//! past the payload are not part of the checkpoint and the decoder ignores them.
//!
//! # Canonical form
//!
//! `decode_checkpoint` accepts only what `encode` produces: ids must be strictly
//! ascending, the reserved header bytes must be zero, the epoch must not be 0, and the
//! payload must end exactly at a cell boundary. So decoding inverts encoding in both
//! directions (`encode_canonical`, `lemma_decode_is_canonical`).
use vstd::prelude::*;

#[cfg(verus_only)]
use crate::algebra::Store;
use crate::algebra::{CellId, Value};
#[cfg(verus_only)]
use crate::axioms::hash;
#[cfg(verus_only)]
use crate::model::{Checkpoint, Disk, Slot, Which};
#[cfg(verus_only)]
use vstd::bytes::{
    lemma_auto_spec_u64_to_from_le_bytes, spec_u64_from_le_bytes, spec_u64_to_le_bytes,
};

verus! {

/// Bytes in one sector.
pub const SECTOR_SIZE: usize = 512;

/// Bytes in a hash.
pub const HASH_SIZE: usize = 32;

/// Length of the hashed part of the header: magic, epoch, payload length, payload hash.
pub const HEADER_FIELDS_SIZE: usize = 56;

/// Length of the meaningful part of the header: the hashed fields and the header hash.
pub const HEADER_USED_SIZE: usize = 88;

/// Magic and format version: `b"TARDIS"` followed by version 1 as `u16` little-endian.
pub const MAGIC: [u8; 8] = [0x54, 0x41, 0x52, 0x44, 0x49, 0x53, 0x01, 0x00];

/// [`MAGIC`] as a specification sequence.
pub open spec fn magic() -> Seq<u8> {
    seq![0x54u8, 0x41u8, 0x52u8, 0x44u8, 0x49u8, 0x53u8, 0x01u8, 0x00u8]
}

/// A sequence of `n` zero bytes.
pub open spec fn zeros(n: nat) -> Seq<u8> {
    Seq::new(n, |i: int| 0u8)
}

/// Cells as an ordered list, the form in which they are serialized.
pub type CellList = Seq<(CellId, Value)>;

/// Whether the cell ids of a list are strictly ascending.
pub open spec fn ascending(l: CellList) -> bool {
    forall|i: int, j: int| #![trigger l[i], l[j]] 0 <= i < j < l.len() ==> l[i].0 < l[j].0
}

/// Whether every id and every value length of a list fits a `u64` field.
pub open spec fn cells_representable(l: CellList) -> bool {
    forall|i: int| 0 <= i < l.len() ==> (#[trigger] l[i]).0 <= u64::MAX && l[i].1.len() <= u64::MAX
}

/// The store a cell list denotes.
pub open spec fn store_of(l: CellList) -> Store
    decreases l.len(),
{
    if l.len() == 0 {
        Map::empty()
    } else {
        store_of(l.skip(1)).insert(l[0].0, l[0].1)
    }
}

/// Whether `k` is the least element of `s`.
pub open spec fn is_min(s: Set<nat>, k: nat) -> bool {
    s.contains(k) && forall|j: nat| s.contains(j) ==> k <= j
}

/// The least element of a finite, non-empty set of cell ids.
pub open spec fn min_key(s: Set<nat>) -> nat {
    choose|k: nat| is_min(s, k)
}

/// The cells of a store in ascending id order. This is the one place where the order of
/// serialization is fixed, which is what makes the encoding a function of the store.
pub open spec fn cells_of(s: Store) -> CellList
    decreases s.dom().len(),
    via cells_of_decreases
{
    if s.dom().len() == 0 {
        Seq::empty()
    } else {
        let k = min_key(s.dom());
        seq![(k, s[k])] + cells_of(s.remove(k))
    }
}

#[via_fn]
proof fn cells_of_decreases(s: Store) {
    if s.dom().len() != 0 {
        lemma_min_exists(s.dom());
    }
}

/// The encoding of one cell: id, value length, value bytes.
pub open spec fn encode_cell(id: CellId, v: Value) -> Seq<u8> {
    spec_u64_to_le_bytes(id as u64) + spec_u64_to_le_bytes(v.len() as u64) + v
}

/// The payload encoding of a cell list: the cells one after another, nothing between.
pub open spec fn encode_cells(l: CellList) -> Seq<u8>
    decreases l.len(),
{
    if l.len() == 0 {
        Seq::empty()
    } else {
        encode_cell(l[0].0, l[0].1) + encode_cells(l.skip(1))
    }
}

/// The payload decoder. `None` for anything that is not the encoding of a strictly
/// ascending cell list.
pub open spec fn decode_cells(b: Seq<u8>) -> Option<CellList>
    decreases b.len(),
{
    if b.len() == 0 {
        Some(Seq::empty())
    } else if b.len() < 16 {
        None
    } else {
        let id = spec_u64_from_le_bytes(b.subrange(0, 8)) as nat;
        let n = spec_u64_from_le_bytes(b.subrange(8, 16)) as nat;
        if b.len() - 16 < n {
            None
        } else {
            match decode_cells(b.skip((16 + n) as int)) {
                None => None,
                Some(tail) => if tail.len() > 0 && tail[0].0 <= id {
                    None
                } else {
                    Some(seq![(id, b.subrange(16, (16 + n) as int))] + tail)
                },
            }
        }
    }
}

/// The payload encoding of a store.
pub open spec fn encode_store(s: Store) -> Seq<u8> {
    encode_cells(cells_of(s))
}

/// The hashed part of a header: magic, epoch, payload length, payload hash. 56 bytes.
pub open spec fn header_fields(epoch: u64, payload_len: u64, payload_hash: Seq<u8>) -> Seq<u8> {
    magic() + spec_u64_to_le_bytes(epoch) + spec_u64_to_le_bytes(payload_len) + payload_hash
}

/// The header sector for a payload committed at `epoch`. 512 bytes.
pub open spec fn encode_header(epoch: u64, payload: Seq<u8>) -> Seq<u8> {
    let fields = header_fields(epoch, payload.len() as u64, hash(payload));
    fields + hash(fields) + zeros((SECTOR_SIZE - HEADER_USED_SIZE) as nat)
}

/// Canonical encoding of a checkpoint: the header sector followed by exactly the
/// payload. Being a spec function of the checkpoint value is what gives determinism.
pub open spec fn encode(c: Checkpoint) -> Seq<u8> {
    let payload = encode_store(c.store);
    encode_header(c.epoch as u64, payload) + payload
}

/// Whether a checkpoint can be encoded at all: its epoch is a non-zero `u64`, and every id, value length and the payload length fit a `u64` field.
pub open spec fn representable(c: Checkpoint) -> bool {
    &&& 1 <= c.epoch <= u64::MAX
    &&& cells_representable(cells_of(c.store))
    &&& encode_store(c.store).len() <= u64::MAX
}

/// Whether a checkpoint fits a slot of `slot_sectors` sectors.
pub open spec fn fits(c: Checkpoint, slot_sectors: nat) -> bool {
    representable(c) && encode(c).len() <= slot_sectors * SECTOR_SIZE
}

/// The fields a valid header sector carries.
pub struct Header {
    /// Commit epoch, never 0.
    pub epoch: nat,
    /// Length of the payload in bytes.
    pub payload_len: nat,
    /// Hash the payload must have.
    pub payload_hash: Seq<u8>,
}

/// The header decoder. A sector is a header only if it is 512 bytes, starts with the
/// magic, carries a matching header hash, is zero after the hash, and has a non-zero
/// epoch.
pub open spec fn decode_header(sector: Seq<u8>) -> Option<Header> {
    if sector.len() == SECTOR_SIZE && sector.subrange(0, 8) == magic() && sector.subrange(
        HEADER_FIELDS_SIZE as int,
        HEADER_USED_SIZE as int,
    ) == hash(sector.subrange(0, HEADER_FIELDS_SIZE as int)) && sector.subrange(
        HEADER_USED_SIZE as int,
        SECTOR_SIZE as int,
    ) == zeros((SECTOR_SIZE - HEADER_USED_SIZE) as nat) && spec_u64_from_le_bytes(
        sector.subrange(8, 16),
    ) != 0 {
        Some(
            Header {
                epoch: spec_u64_from_le_bytes(sector.subrange(8, 16)) as nat,
                payload_len: spec_u64_from_le_bytes(sector.subrange(16, 24)) as nat,
                payload_hash: sector.subrange(24, HEADER_FIELDS_SIZE as int),
            },
        )
    } else {
        None
    }
}

/// The slot decoder. `bytes` is a whole slot or any prefix of one that is long enough;
/// bytes past the payload are ignored. `None` unless the header is valid, the payload
/// lies inside `bytes`, its hash matches, and it is a canonical cell list.
pub open spec fn decode_checkpoint(bytes: Seq<u8>) -> Option<Checkpoint> {
    if bytes.len() < SECTOR_SIZE {
        None
    } else {
        match decode_header(bytes.subrange(0, SECTOR_SIZE as int)) {
            None => None,
            Some(h) => if SECTOR_SIZE + h.payload_len > bytes.len() {
                None
            } else {
                let payload = bytes.subrange(SECTOR_SIZE as int, SECTOR_SIZE + h.payload_len);
                if hash(payload) != h.payload_hash {
                    None
                } else {
                    match decode_cells(payload) {
                        None => None,
                        Some(l) => Some(Checkpoint { epoch: h.epoch, store: store_of(l) }),
                    }
                }
            },
        }
    }
}

/// What the bytes of one slot decode to in the abstract model.
pub open spec fn slot_of(bytes: Seq<u8>) -> Slot {
    match decode_checkpoint(bytes) {
        Some(c) => Slot::Valid(c),
        None => Slot::Invalid,
    }
}

/// The bytes of slot `w` on a device with slots of `slot_sectors` sectors.
pub open spec fn slot_bytes(device: Seq<u8>, slot_sectors: nat, w: Which) -> Seq<u8> {
    let size = slot_sectors * SECTOR_SIZE;
    match w {
        Which::A => device.subrange(0, size as int),
        Which::B => device.subrange(size as int, 2 * size),
    }
}

/// Decoding of raw device bytes into the abstract disk: slot A then slot B.
pub open spec fn decode(device: Seq<u8>, slot_sectors: nat) -> Disk {
    Disk {
        a: slot_of(slot_bytes(device, slot_sectors, Which::A)),
        b: slot_of(slot_bytes(device, slot_sectors, Which::B)),
    }
}

/// A finite, non-empty set of cell ids has a least element.
pub proof fn lemma_min_exists(s: Set<nat>)
    requires
        s.len() > 0,
    ensures
        is_min(s, min_key(s)),
    decreases s.len(),
{
    let x = s.choose();
    let rest = s.remove(x);
    if rest.len() == 0 {
        assert forall|j: nat| s.contains(j) implies x <= j by {
            if j != x {
                assert(rest.contains(j));
            }
        }
        assert(is_min(s, x));
    } else {
        lemma_min_exists(rest);
        let m = min_key(rest);
        let k = if x <= m {
            x
        } else {
            m
        };
        assert forall|j: nat| s.contains(j) implies k <= j by {
            if j != x {
                assert(rest.contains(j));
            }
        }
        assert(is_min(s, k));
    }
}

/// Whether some cell of the list has id `k`.
pub open spec fn has_id(l: CellList, k: nat) -> bool {
    exists|i: int| 0 <= i < l.len() && (#[trigger] l[i]).0 == k
}

/// The domain of the store of a list is the set of its ids.
pub proof fn lemma_store_of_dom(l: CellList)
    ensures
        forall|k: nat| #[trigger] store_of(l).dom().contains(k) <==> has_id(l, k),
    decreases l.len(),
{
    if l.len() > 0 {
        let rest = l.skip(1);
        lemma_store_of_dom(rest);
        assert forall|k: nat| #[trigger] store_of(l).dom().contains(k) <==> has_id(l, k) by {
            if k == l[0].0 {
                assert(l[0].0 == k);
            } else {
                assert(store_of(l).dom().contains(k) == store_of(rest).dom().contains(k));
                if has_id(rest, k) {
                    let i = choose|i: int| 0 <= i < rest.len() && (#[trigger] rest[i]).0 == k;
                    assert(l[i + 1].0 == k);
                }
                if has_id(l, k) {
                    let i = choose|i: int| 0 <= i < l.len() && (#[trigger] l[i]).0 == k;
                    assert(rest[i - 1].0 == k);
                }
            }
        }
    }
}

/// Listing the cells of a store gives a strictly ascending list that denotes the store.
pub proof fn lemma_cells_of_store(s: Store)
    ensures
        ascending(cells_of(s)),
        store_of(cells_of(s)) == s,
        cells_of(s).len() == s.dom().len(),
        forall|i: int|
            0 <= i < cells_of(s).len() ==> s.dom().contains((#[trigger] cells_of(s)[i]).0),
    decreases s.dom().len(),
{
    if s.dom().len() != 0 {
        lemma_min_exists(s.dom());
        let k = min_key(s.dom());
        let rest = s.remove(k);
        let tail = cells_of(rest);
        let l = cells_of(s);
        lemma_cells_of_store(rest);
        assert(l == seq![(k, s[k])] + tail);
        assert(l.skip(1) =~= tail);
        assert(store_of(l) =~= s);
        assert forall|i: int| 0 <= i < l.len() implies s.dom().contains((#[trigger] l[i]).0) by {
            if i > 0 {
                assert(l[i] == tail[i - 1]);
            }
        }
        assert forall|i: int, j: int| #![trigger l[i], l[j]] 0 <= i < j < l.len() implies l[i].0
            < l[j].0 by {
            assert(l[j] == tail[j - 1]);
            assert(rest.dom().contains(tail[j - 1].0));
            if i > 0 {
                assert(l[i] == tail[i - 1]);
            }
        }
    } else {
        assert(s =~= Map::empty());
    }
}

/// Listing the cells of the store of a strictly ascending list gives the list back.
pub proof fn lemma_cells_of_store_of(l: CellList)
    requires
        ascending(l),
    ensures
        cells_of(store_of(l)) == l,
    decreases l.len(),
{
    let s = store_of(l);
    lemma_store_of_dom(l);
    if l.len() == 0 {
        assert(s.dom() =~= Set::empty());
    } else {
        let rest = l.skip(1);
        lemma_store_of_dom(rest);
        assert(ascending(rest)) by {
            assert forall|i: int, j: int|
                #![trigger rest[i], rest[j]]
                0 <= i < j < rest.len() implies rest[i].0 < rest[j].0 by {
                assert(l[i + 1].0 < l[j + 1].0);
            }
        }
        lemma_cells_of_store_of(rest);
        let k0 = l[0].0;
        assert(has_id(l, k0));
        assert(s.dom().contains(k0));
        assert(!store_of(rest).dom().contains(k0)) by {
            if store_of(rest).dom().contains(k0) {
                assert(has_id(rest, k0));
                let i = choose|i: int| 0 <= i < rest.len() && (#[trigger] rest[i]).0 == k0;
                assert(l[0].0 < l[i + 1].0);
            }
        }
        assert forall|j: nat| s.dom().contains(j) implies k0 <= j by {
            assert(has_id(l, j));
            let i = choose|i: int| 0 <= i < l.len() && (#[trigger] l[i]).0 == j;
            if i > 0 {
                assert(l[0].0 < l[i].0);
            }
        }
        assert(is_min(s.dom(), k0));
        let k = min_key(s.dom());
        assert(is_min(s.dom(), k));
        assert(k == k0);
        assert(s.remove(k) =~= store_of(rest));
        assert(s.dom().len() != 0);
        assert(cells_of(s) == seq![(k, s[k])] + cells_of(s.remove(k)));
        assert(seq![(k, s[k])] + rest =~= l);
    }
}

/// The encoding of a non-empty list is the first cell followed by the rest, and the
/// first cell is at least 16 bytes.
pub proof fn lemma_encode_cell_layout(id: CellId, v: Value)
    requires
        id <= u64::MAX,
        v.len() <= u64::MAX,
    ensures
        encode_cell(id, v).len() == 16 + v.len(),
        encode_cell(id, v).subrange(0, 8) == spec_u64_to_le_bytes(id as u64),
        encode_cell(id, v).subrange(8, 16) == spec_u64_to_le_bytes(v.len() as u64),
        encode_cell(id, v).subrange(16, (16 + v.len()) as int) == v,
        spec_u64_from_le_bytes(encode_cell(id, v).subrange(0, 8)) == id,
        spec_u64_from_le_bytes(encode_cell(id, v).subrange(8, 16)) == v.len(),
{
    lemma_auto_spec_u64_to_from_le_bytes();
    let e = encode_cell(id, v);
    assert(e.subrange(0, 8) =~= spec_u64_to_le_bytes(id as u64));
    assert(e.subrange(8, 16) =~= spec_u64_to_le_bytes(v.len() as u64));
    assert(e.subrange(16, (16 + v.len()) as int) =~= v);
}

/// Decoding inverts encoding on payloads: a representable, strictly ascending cell list
/// decodes to itself.
pub proof fn lemma_decode_encode_cells(l: CellList)
    requires
        ascending(l),
        cells_representable(l),
    ensures
        decode_cells(encode_cells(l)) == Some(l),
    decreases l.len(),
{
    if l.len() > 0 {
        let rest = l.skip(1);
        let (id, v) = l[0];
        assert(ascending(rest)) by {
            assert forall|i: int, j: int|
                #![trigger rest[i], rest[j]]
                0 <= i < j < rest.len() implies rest[i].0 < rest[j].0 by {
                assert(l[i + 1].0 < l[j + 1].0);
            }
        }
        assert(cells_representable(rest)) by {
            assert forall|i: int| 0 <= i < rest.len() implies (#[trigger] rest[i]).0 <= u64::MAX
                && rest[i].1.len() <= u64::MAX by {
                assert(l[i + 1].0 <= u64::MAX);
            }
        }
        lemma_decode_encode_cells(rest);
        assert(l[0].0 <= u64::MAX && l[0].1.len() <= u64::MAX);
        lemma_encode_cell_layout(id, v);
        let cell = encode_cell(id, v);
        let b = encode_cells(l);
        assert(b == cell + encode_cells(rest));
        assert(b.subrange(0, 8) =~= cell.subrange(0, 8));
        assert(b.subrange(8, 16) =~= cell.subrange(8, 16));
        assert(b.subrange(16, (16 + v.len()) as int) =~= cell.subrange(16, (16 + v.len()) as int));
        assert(b.skip((16 + v.len()) as int) =~= encode_cells(rest));
        if rest.len() > 0 {
            assert(l[0].0 < l[1].0);
            assert(rest[0] == l[1]);
        }
        assert(seq![(id, v)] + rest =~= l);
    }
}

/// Encoding inverts decoding on payloads: bytes that decode are the encoding of the
/// list they decode to, and that list is strictly ascending and representable. So the
/// payload decoder accepts canonical input only.
pub proof fn lemma_encode_decode_cells(b: Seq<u8>)
    requires
        decode_cells(b) is Some,
    ensures
        encode_cells(decode_cells(b).unwrap()) == b,
        ascending(decode_cells(b).unwrap()),
        cells_representable(decode_cells(b).unwrap()),
    decreases b.len(),
{
    lemma_auto_spec_u64_to_from_le_bytes();
    let l = decode_cells(b).unwrap();
    if b.len() == 0 {
        assert(encode_cells(l) =~= b);
    } else {
        let id = spec_u64_from_le_bytes(b.subrange(0, 8)) as nat;
        let n = spec_u64_from_le_bytes(b.subrange(8, 16)) as nat;
        let v = b.subrange(16, (16 + n) as int);
        let rest_bytes = b.skip((16 + n) as int);
        let tail = decode_cells(rest_bytes).unwrap();
        lemma_encode_decode_cells(rest_bytes);
        assert(l == seq![(id, v)] + tail);
        assert(l.skip(1) =~= tail);
        assert(l[0] == (id, v));
        assert(spec_u64_to_le_bytes(id as u64) == b.subrange(0, 8));
        assert(spec_u64_to_le_bytes(n as u64) == b.subrange(8, 16));
        assert(encode_cells(l) == encode_cell(id, v) + encode_cells(tail));
        assert(encode_cells(l) =~= b);
        assert forall|i: int, j: int| #![trigger l[i], l[j]] 0 <= i < j < l.len() implies l[i].0
            < l[j].0 by {
            assert(l[j] == tail[j - 1]);
            if i > 0 {
                assert(l[i] == tail[i - 1]);
            } else if j > 1 {
                assert(tail[0].0 < tail[j - 1].0);
            }
        }
        assert forall|i: int| 0 <= i < l.len() implies (#[trigger] l[i]).0 <= u64::MAX
            && l[i].1.len() <= u64::MAX by {
            if i > 0 {
                assert(l[i] == tail[i - 1]);
            }
        }
    }
}

/// The header sector is 512 bytes and decodes to the fields it was built from.
pub proof fn lemma_decode_encode_header(epoch: u64, payload: Seq<u8>)
    requires
        epoch != 0,
        payload.len() <= u64::MAX,
    ensures
        encode_header(epoch, payload).len() == SECTOR_SIZE,
        decode_header(encode_header(epoch, payload)) == Some(
            Header { epoch: epoch as nat, payload_len: payload.len(), payload_hash: hash(payload) },
        ),
{
    lemma_auto_spec_u64_to_from_le_bytes();
    let fields = header_fields(epoch, payload.len() as u64, hash(payload));
    let sector = encode_header(epoch, payload);
    assert(hash(payload).len() == HASH_SIZE);
    assert(hash(fields).len() == HASH_SIZE);
    assert(fields.len() == HEADER_FIELDS_SIZE);
    assert(sector.subrange(0, 8) =~= magic());
    assert(sector.subrange(8, 16) =~= spec_u64_to_le_bytes(epoch));
    assert(sector.subrange(16, 24) =~= spec_u64_to_le_bytes(payload.len() as u64));
    assert(sector.subrange(24, HEADER_FIELDS_SIZE as int) =~= hash(payload));
    assert(sector.subrange(0, HEADER_FIELDS_SIZE as int) =~= fields);
    assert(sector.subrange(HEADER_FIELDS_SIZE as int, HEADER_USED_SIZE as int) =~= hash(fields));
    assert(sector.subrange(HEADER_USED_SIZE as int, SECTOR_SIZE as int) =~= zeros(
        (SECTOR_SIZE - HEADER_USED_SIZE) as nat,
    ));
}

/// A sector that decodes as a header is exactly the header sector built from the
/// decoded epoch and any payload of the decoded length and hash.
pub proof fn lemma_encode_decode_header(sector: Seq<u8>, payload: Seq<u8>)
    requires
        decode_header(sector) is Some,
        payload.len() == decode_header(sector).unwrap().payload_len,
        hash(payload) == decode_header(sector).unwrap().payload_hash,
    ensures
        1 <= decode_header(sector).unwrap().epoch <= u64::MAX,
        payload.len() <= u64::MAX,
        encode_header(decode_header(sector).unwrap().epoch as u64, payload) == sector,
{
    lemma_auto_spec_u64_to_from_le_bytes();
    let h = decode_header(sector).unwrap();
    let fields = header_fields(h.epoch as u64, payload.len() as u64, hash(payload));
    assert(spec_u64_to_le_bytes(h.epoch as u64) == sector.subrange(8, 16));
    assert(spec_u64_to_le_bytes(payload.len() as u64) == sector.subrange(16, 24));
    assert(fields =~= sector.subrange(0, HEADER_FIELDS_SIZE as int));
    assert(encode_header(h.epoch as u64, payload) =~= sector);
}

/// Lemma 6: the encoding is canonical (I5 at the storage layer).
///
/// - Equal checkpoints, meaning equal epochs and stores that agree on every cell, give
///   equal bytes: the encoding depends on nothing but the checkpoint value.
/// - Decoding inverts encoding: a slot that starts with the encoding of a representable
///   checkpoint decodes to exactly that checkpoint, whatever bytes follow it.
pub proof fn encode_canonical(c1: Checkpoint, c2: Checkpoint, rest: Seq<u8>)
    requires
        c1.epoch == c2.epoch,
        c1.store =~= c2.store,
        representable(c1),
    ensures
        c1 == c2,
        encode(c1) == encode(c2),
        encode(c1).len() == SECTOR_SIZE + encode_store(c1.store).len(),
        decode_checkpoint(encode(c1)) == Some(c1),
        decode_checkpoint(encode(c1) + rest) == Some(c1),
{
    let payload = encode_store(c1.store);
    let l = cells_of(c1.store);
    let header = encode_header(c1.epoch as u64, payload);
    lemma_cells_of_store(c1.store);
    lemma_decode_encode_cells(l);
    lemma_decode_encode_header(c1.epoch as u64, payload);
    assert forall|tail: Seq<u8>| decode_checkpoint(#[trigger] (encode(c1) + tail)) == Some(c1) by {
        let bytes = encode(c1) + tail;
        assert(bytes.subrange(0, SECTOR_SIZE as int) =~= header);
        assert(bytes.subrange(SECTOR_SIZE as int, SECTOR_SIZE + payload.len()) =~= payload);
    }
    assert(encode(c1) + Seq::<u8>::empty() =~= encode(c1));
}

/// The converse of lemma 6: the decoder accepts canonical input only.
///
/// Bytes that decode to a checkpoint start with exactly the encoding of that
/// checkpoint, and the checkpoint is representable.
pub proof fn lemma_decode_is_canonical(bytes: Seq<u8>)
    requires
        decode_checkpoint(bytes) is Some,
    ensures
        representable(decode_checkpoint(bytes).unwrap()),
        encode(decode_checkpoint(bytes).unwrap()).len() <= bytes.len(),
        bytes.subrange(0, encode(decode_checkpoint(bytes).unwrap()).len() as int) == encode(
            decode_checkpoint(bytes).unwrap(),
        ),
{
    let c = decode_checkpoint(bytes).unwrap();
    let sector = bytes.subrange(0, SECTOR_SIZE as int);
    let h = decode_header(sector).unwrap();
    let payload = bytes.subrange(SECTOR_SIZE as int, SECTOR_SIZE + h.payload_len);
    let l = decode_cells(payload).unwrap();
    lemma_encode_decode_cells(payload);
    lemma_store_of_dom(l);
    lemma_cells_of_store_of(l);
    lemma_encode_decode_header(sector, payload);
    assert(encode_store(c.store) == payload);
    assert(encode(c) == sector + payload);
    assert(bytes.subrange(0, encode(c).len() as int) =~= sector + payload);
}

/// The encoding is injective on representable checkpoints: different checkpoints never
/// share bytes.
pub proof fn lemma_encode_injective(c1: Checkpoint, c2: Checkpoint)
    requires
        representable(c1),
        representable(c2),
        encode(c1) == encode(c2),
    ensures
        c1 == c2,
{
    encode_canonical(c1, c1, Seq::empty());
    encode_canonical(c2, c2, Seq::empty());
}

} // verus!

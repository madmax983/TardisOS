//! The executable codec: [`encode_checkpoint`] and [`decode_slot`], verified to compute
//! exactly the specification functions `codec::encode` and `codec::decode_checkpoint`.
//!
//! Both are pure functions over bytes and touch no device. Verus proves every index
//! and every arithmetic operation in them in range, so neither can panic on any input.
use alloc::vec::Vec;
use vstd::prelude::*;
use vstd::slice::{slice_subrange, slice_to_vec};

use crate::axioms::hash_exec;
#[cfg(verus_only)]
use crate::axioms::{hash, lemma_hash_len};
#[cfg(verus_only)]
use crate::codec::{
    ascending, cells_of, cells_representable, decode_cells, decode_checkpoint, decode_header,
    encode, encode_cell, encode_cells, encode_header, header_fields, lemma_cells_of_store_of,
    lemma_encode_decode_cells, magic, representable, store_of, zeros, CellList,
};
use crate::codec::{HEADER_FIELDS_SIZE, HEADER_USED_SIZE, MAGIC, SECTOR_SIZE};
use crate::error::{DecodeError, SlotError};
use crate::types::{CellId, CheckpointImage, Epoch};
#[cfg(verus_only)]
use vstd::bytes::{
    lemma_auto_spec_u64_to_from_le_bytes, spec_u64_from_le_bytes, spec_u64_to_le_bytes,
    spec_u64_to_le_bytes_to_open,
};

verus! {

// ---------------------------------------------------------------------------------------
// Specification helpers
// ---------------------------------------------------------------------------------------
/// Executable cells as a specification list.
pub open spec fn cells_view(cells: Seq<(CellId, Vec<u8>)>) -> CellList {
    Seq::new(cells.len(), |i: int| (cells[i].0.0 as nat, cells[i].1@))
}

/// What the payload decoder returns after it has decoded the cells `done` and still
/// has the bytes `rem` to read: the forward form of `decode_cells`.
pub open spec fn resume(done: CellList, rem: Seq<u8>) -> Option<CellList> {
    match decode_cells(rem) {
        None => None,
        Some(tail) => if done.len() > 0 && tail.len() > 0 && tail[0].0 <= done.last().0 {
            None
        } else {
            Some(done + tail)
        },
    }
}

/// The payload encoding of a list extended by one cell is the encoding of the list
/// followed by the encoding of the cell.
pub proof fn lemma_encode_cells_push(l: CellList, id: nat, v: Seq<u8>)
    ensures
        encode_cells(l.push((id, v))) == encode_cells(l) + encode_cell(id, v),
    decreases l.len(),
{
    let ext = l.push((id, v));
    if l.len() == 0 {
        assert(ext.skip(1) =~= Seq::empty());
        assert(encode_cells(ext.skip(1)) =~= Seq::empty());
        assert(encode_cells(ext) =~= encode_cell(id, v));
        assert(encode_cells(l) + encode_cell(id, v) =~= encode_cell(id, v));
    } else {
        lemma_encode_cells_push(l.skip(1), id, v);
        assert(ext.skip(1) =~= l.skip(1).push((id, v)));
        assert(encode_cells(ext) =~= encode_cells(l) + encode_cell(id, v));
    }
}

/// One step of the forward payload decoder.
pub proof fn lemma_resume_step(done: CellList, rem: Seq<u8>)
    requires
        rem.len() > 0,
    ensures
        rem.len() < 16 ==> resume(done, rem) is None,
        rem.len() >= 16 ==> {
            let id = spec_u64_from_le_bytes(rem.subrange(0, 8)) as nat;
            let n = spec_u64_from_le_bytes(rem.subrange(8, 16)) as nat;
            &&& rem.len() - 16 < n ==> resume(done, rem) is None
            &&& rem.len() - 16 >= n && done.len() > 0 && id <= done.last().0 ==> resume(
                done,
                rem,
            ) is None
            &&& rem.len() - 16 >= n && !(done.len() > 0 && id <= done.last().0) ==> resume(
                done,
                rem,
            ) == resume(
                done.push((id, rem.subrange(16, (16 + n) as int))),
                rem.skip((16 + n) as int),
            )
        },
{
    if rem.len() >= 16 {
        let id = spec_u64_from_le_bytes(rem.subrange(0, 8)) as nat;
        let n = spec_u64_from_le_bytes(rem.subrange(8, 16)) as nat;
        if rem.len() - 16 >= n {
            let v = rem.subrange(16, (16 + n) as int);
            let rest = rem.skip((16 + n) as int);
            match decode_cells(rest) {
                None => {},
                Some(tail) => {
                    if !(tail.len() > 0 && tail[0].0 <= id) {
                        let full = seq![(id, v)] + tail;
                        assert(decode_cells(rem) == Some(full));
                        assert(full[0].0 == id);
                        if !(done.len() > 0 && id <= done.last().0) {
                            assert(done + full =~= done.push((id, v)) + tail);
                            assert(done.push((id, v)).last().0 == id);
                        }
                    }
                },
            }
        }
    }
}

// ---------------------------------------------------------------------------------------
// Byte helpers
// ---------------------------------------------------------------------------------------
/// Appends `x` in little-endian order.
fn put_u64(out: &mut Vec<u8>, x: u64)
    ensures
        final(out)@ == old(out)@ + spec_u64_to_le_bytes(x),
{
    out.push((x & 0xff) as u8);
    out.push(((x >> 8) & 0xff) as u8);
    out.push(((x >> 16) & 0xff) as u8);
    out.push(((x >> 24) & 0xff) as u8);
    out.push(((x >> 32) & 0xff) as u8);
    out.push(((x >> 40) & 0xff) as u8);
    out.push(((x >> 48) & 0xff) as u8);
    out.push(((x >> 56) & 0xff) as u8);
    assert(out@ =~= old(out)@ + spec_u64_to_le_bytes(x)) by {
        spec_u64_to_le_bytes_to_open(x);
    };
}

/// Reads the little-endian `u64` at byte offset `at`.
fn get_u64(bytes: &[u8], at: usize) -> (x: u64)
    requires
        at + 8 <= bytes@.len(),
    ensures
        x == spec_u64_from_le_bytes(bytes@.subrange(at as int, at + 8)),
{
    let raw = [
        bytes[at],
        bytes[at + 1],
        bytes[at + 2],
        bytes[at + 3],
        bytes[at + 4],
        bytes[at + 5],
        bytes[at + 6],
        bytes[at + 7],
    ];
    proof {
        assert(raw@ =~= bytes@.subrange(at as int, at + 8));
    }
    u64::from_le_bytes(raw)
}

/// Whether two byte slices are equal.
fn bytes_eq(a: &[u8], b: &[u8]) -> (r: bool)
    ensures
        r == (a@ == b@),
{
    if a.len() != b.len() {
        return false;
    }
    let mut i: usize = 0;
    while i < a.len()
        invariant
            i <= a@.len(),
            a@.len() == b@.len(),
            forall|k: int| 0 <= k < i ==> a@[k] == b@[k],
        decreases a@.len() - i,
    {
        if a[i] != b[i] {
            return false;
        }
        i += 1;
    }
    proof {
        assert(a@ =~= b@);
    }
    true
}

/// Whether every byte of a slice is zero.
fn all_zero(a: &[u8]) -> (r: bool)
    ensures
        r == (a@ == zeros(a@.len())),
{
    let mut i: usize = 0;
    while i < a.len()
        invariant
            i <= a@.len(),
            forall|k: int| 0 <= k < i ==> a@[k] == 0u8,
        decreases a@.len() - i,
    {
        if a[i] != 0 {
            proof {
                assert(zeros(a@.len())[i as int] == 0u8);
            }
            return false;
        }
        i += 1;
    }
    proof {
        assert(a@ =~= zeros(a@.len()));
    }
    true
}

// ---------------------------------------------------------------------------------------
// Encoding
// ---------------------------------------------------------------------------------------
/// Whether the cell ids are strictly ascending.
fn cells_ascending(cells: &[(CellId, Vec<u8>)]) -> (r: bool)
    ensures
        r == ascending(cells_view(cells@)),
{
    let ghost l = cells_view(cells@);
    let mut i: usize = 1;
    while i < cells.len()
        invariant
            1 <= i,
            l == cells_view(cells@),
            forall|a: int, b: int|
                #![trigger l[a], l[b]]
                0 <= a < b < i && b < l.len() ==> l[a].0 < l[b].0,
        decreases cells@.len() - i,
    {
        if cells[i - 1].0.0 >= cells[i].0.0 {
            proof {
                assert(!(l[i - 1].0 < l[i as int].0));
            }
            return false;
        }
        proof {
            assert forall|a: int, b: int|
                #![trigger l[a], l[b]]
                0 <= a < b < i + 1 && b < l.len() implies l[a].0 < l[b].0 by {
                if b == i && a < i - 1 {
                    assert(l[a].0 < l[i - 1].0);
                }
            }
        }
        i += 1;
    }
    true
}

/// Serializes the cells one after another: id, value length, value bytes.
fn encode_payload(cells: &[(CellId, Vec<u8>)]) -> (out: Vec<u8>)
    ensures
        out@ == encode_cells(cells_view(cells@)),
        cells_representable(cells_view(cells@)),
{
    let ghost l = cells_view(cells@);
    let mut out: Vec<u8> = Vec::new();
    let mut i: usize = 0;
    proof {
        assert(l.take(0) =~= Seq::empty());
    }
    while i < cells.len()
        invariant
            i <= cells@.len(),
            l == cells_view(cells@),
            out@ == encode_cells(l.take(i as int)),
            forall|k: int|
                0 <= k < i ==> (#[trigger] l[k]).0 <= u64::MAX && l[k].1.len() <= u64::MAX,
        decreases cells@.len() - i,
    {
        let ghost before = out@;
        let id = cells[i].0.0;
        let value = &cells[i].1;
        put_u64(&mut out, id);
        put_u64(&mut out, value.len() as u64);
        out.extend_from_slice(value.as_slice());
        proof {
            lemma_encode_cells_push(l.take(i as int), id as nat, value@);
            assert(l.take(i + 1) =~= l.take(i as int).push((id as nat, value@)));
            assert(out@ =~= before + encode_cell(id as nat, value@));
        }
        i += 1;
    }
    proof {
        assert(l.take(cells@.len() as int) =~= l);
    }
    out
}

/// Encodes a checkpoint: the 512-byte header sector followed by exactly the payload.
///
/// The result is the specification encoding `codec::encode` of the image, so it
/// depends on nothing but the epoch and the cells: equal images give equal bytes.
///
/// # Errors
///
/// [`SlotError::CellsNotAscending`] when the cell ids are not strictly ascending, and
/// [`SlotError::ZeroEpoch`] when the epoch is 0. Nothing else can fail.
pub fn encode_checkpoint(image: &CheckpointImage) -> (r: Result<Vec<u8>, SlotError>)
    ensures
        match r {
            Ok(bytes) => {
                &&& image.wf()
                &&& representable(image@)
                &&& bytes@ == encode(image@)
            },
            Err(e) => {
                &&& e is CellsNotAscending || e is ZeroEpoch
                &&& e is CellsNotAscending <==> !image.wf()
                &&& e is ZeroEpoch ==> image.epoch.0 == 0
            },
        },
{
    let ghost l = image.cell_list();
    proof {
        assert(l =~= cells_view(image.cells@));
    }
    if !cells_ascending(image.cells.as_slice()) {
        return Err(SlotError::CellsNotAscending);
    }
    let epoch = image.epoch.0;
    if epoch == 0 {
        return Err(SlotError::ZeroEpoch);
    }
    let payload = encode_payload(image.cells.as_slice());
    let payload_hash = hash_exec(payload.as_slice());

    let mut out: Vec<u8> = Vec::with_capacity(SECTOR_SIZE);
    out.extend_from_slice(MAGIC.as_slice());
    put_u64(&mut out, epoch);
    put_u64(&mut out, payload.len() as u64);
    out.extend_from_slice(payload_hash.as_slice());
    let ghost fields = out@;
    let fields_hash = hash_exec(out.as_slice());
    out.extend_from_slice(fields_hash.as_slice());
    let ghost used = out@;
    let mut i: usize = HEADER_USED_SIZE;
    proof {
        lemma_auto_spec_u64_to_from_le_bytes();
        lemma_hash_len(payload@);
        lemma_hash_len(fields);
        assert(MAGIC@ =~= magic());
        assert(fields =~= header_fields(epoch, payload@.len() as u64, hash(payload@)));
        assert(used =~= fields + hash(fields));
    }
    while i < SECTOR_SIZE
        invariant
            HEADER_USED_SIZE <= i <= SECTOR_SIZE,
            out@.len() == i,
            used.len() == HEADER_USED_SIZE,
            out@ =~= used + zeros((i - HEADER_USED_SIZE) as nat),
        decreases SECTOR_SIZE - i,
    {
        out.push(0);
        i += 1;
    }
    let ghost header = out@;
    out.extend_from_slice(payload.as_slice());
    proof {
        lemma_cells_of_store_of(l);
        assert(image@.store == store_of(l));
        assert(cells_of(image@.store) == l);
        assert(cells_representable(l));
        assert(header =~= encode_header(epoch, payload@));
        assert(out@ =~= header + payload@);
    }
    Ok(out)
}

// ---------------------------------------------------------------------------------------
// Decoding
// ---------------------------------------------------------------------------------------
/// The fields of a header sector that passed every header check.
pub struct HeaderFields {
    /// The commit epoch, never 0.
    pub epoch: Epoch,
    /// The length of the payload in bytes.
    pub payload_len: u64,
}

/// Checks a header sector and extracts its fields.
///
/// Succeeds exactly when the specification `codec::decode_header` accepts the sector.
///
/// # Errors
///
/// The first check that fails: [`DecodeError::BadMagic`],
/// [`DecodeError::BadHeaderHash`], [`DecodeError::NonZeroReserved`] or
/// [`DecodeError::ZeroEpoch`].
pub fn decode_header_exec(sector: &[u8]) -> (r: Result<HeaderFields, DecodeError>)
    requires
        sector@.len() == SECTOR_SIZE,
    ensures
        match r {
            Ok(h) => decode_header(sector@) matches Some(spec_h) && spec_h.epoch == h.epoch.0
                && spec_h.payload_len == h.payload_len,
            Err(e) => decode_header(sector@) is None && (e is BadMagic || e is BadHeaderHash
                || e is NonZeroReserved || e is ZeroEpoch),
        },
{
    proof {
        assert(MAGIC@ =~= magic());
    }
    if !bytes_eq(slice_subrange(sector, 0, 8), MAGIC.as_slice()) {
        return Err(DecodeError::BadMagic);
    }
    let fields_hash = hash_exec(slice_subrange(sector, 0, HEADER_FIELDS_SIZE));
    if !bytes_eq(
        slice_subrange(sector, HEADER_FIELDS_SIZE, HEADER_USED_SIZE),
        fields_hash.as_slice(),
    ) {
        return Err(DecodeError::BadHeaderHash);
    }
    if !all_zero(slice_subrange(sector, HEADER_USED_SIZE, SECTOR_SIZE)) {
        return Err(DecodeError::NonZeroReserved);
    }
    let epoch = get_u64(sector, 8);
    if epoch == 0 {
        return Err(DecodeError::ZeroEpoch);
    }
    let payload_len = get_u64(sector, 16);
    Ok(HeaderFields { epoch: Epoch(epoch), payload_len })
}

/// Decodes a payload into its cells. `None` unless the bytes are the encoding of a
/// strictly ascending cell list.
// The cast of a value length to `usize` cannot truncate: Verus proves it is at most the
// number of bytes left in the slice.
#[allow(clippy::cast_possible_truncation)]
fn decode_payload(payload: &[u8]) -> (r: Option<Vec<(CellId, Vec<u8>)>>)
    ensures
        match r {
            Some(cells) => decode_cells(payload@) == Some(cells_view(cells@)),
            None => decode_cells(payload@) is None,
        },
{
    let mut cells: Vec<(CellId, Vec<u8>)> = Vec::new();
    let mut pos: usize = 0;
    proof {
        assert(payload@.skip(0) =~= payload@);
        if decode_cells(payload@) is Some {
            assert(cells_view(cells@) + decode_cells(payload@).unwrap() =~= decode_cells(
                payload@,
            ).unwrap());
        }
    }
    while pos < payload.len()
        invariant
            pos <= payload@.len(),
            decode_cells(payload@) == resume(cells_view(cells@), payload@.skip(pos as int)),
        decreases payload@.len() - pos,
    {
        let ghost done = cells_view(cells@);
        let ghost rem = payload@.skip(pos as int);
        proof {
            lemma_resume_step(done, rem);
        }
        let left = payload.len() - pos;
        if left < 16 {
            return None;
        }
        let id = get_u64(payload, pos);
        let len = get_u64(payload, pos + 8);
        proof {
            assert(rem.subrange(0, 8) =~= payload@.subrange(pos as int, pos + 8));
            assert(rem.subrange(8, 16) =~= payload@.subrange(pos + 8, pos + 16));
        }
        if len > (left - 16) as u64 {
            return None;
        }
        if !cells.is_empty() && id <= cells[cells.len() - 1].0.0 {
            return None;
        }
        let start = pos + 16;
        let end = start + len as usize;
        let value = slice_to_vec(slice_subrange(payload, start, end));
        proof {
            assert(rem.subrange(16, 16 + len) =~= value@);
            assert(rem.skip(16 + len) =~= payload@.skip(end as int));
        }
        cells.push((CellId(id), value));
        proof {
            assert(cells_view(cells@) =~= done.push((id as nat, value@)));
        }
        pos = end;
    }
    proof {
        assert(payload@.skip(pos as int) =~= Seq::empty());
        assert(cells_view(cells@) + Seq::empty() =~= cells_view(cells@));
    }
    Some(cells)
}

/// Decodes the bytes of a slot into the checkpoint they hold.
///
/// `bytes` is a whole slot, or any prefix of one that holds the header sector and the
/// payload; bytes past the payload are ignored. The result is `Ok` exactly when the
/// specification `codec::decode_checkpoint` accepts the bytes, and then the image is
/// the checkpoint the specification returns. The decoder accepts canonical input only:
/// re-encoding the result gives back the first bytes of the input.
///
/// # Errors
///
/// The first check that fails, in the order of the variants of [`DecodeError`].
// The cast of the payload length to `usize` cannot truncate: Verus proves it is at most
// the number of bytes after the header sector.
#[allow(clippy::cast_possible_truncation)]
pub fn decode_slot(bytes: &[u8]) -> (r: Result<CheckpointImage, DecodeError>)
    ensures
        match r {
            Ok(image) => decode_checkpoint(bytes@) == Some(image@) && image.wf(),
            Err(e) => decode_checkpoint(bytes@) is None && ((e is TooShort || e is BadMagic
                || e is BadHeaderHash || e is NonZeroReserved || e is ZeroEpoch) <==> (bytes@.len()
                < SECTOR_SIZE || decode_header(bytes@.subrange(0, SECTOR_SIZE as int)) is None)),
        },
{
    if bytes.len() < SECTOR_SIZE {
        return Err(DecodeError::TooShort);
    }
    let header = slice_subrange(bytes, 0, SECTOR_SIZE);
    let fields = match decode_header_exec(header) {
        Ok(fields) => fields,
        Err(e) => {
            return Err(e);
        },
    };
    if fields.payload_len > (bytes.len() - SECTOR_SIZE) as u64 {
        return Err(DecodeError::PayloadOutOfBounds);
    }
    let payload = slice_subrange(bytes, SECTOR_SIZE, SECTOR_SIZE + fields.payload_len as usize);
    let payload_hash = hash_exec(payload);
    proof {
        assert(header@.subrange(24, HEADER_FIELDS_SIZE as int) =~= bytes@.subrange(
            0,
            SECTOR_SIZE as int,
        ).subrange(24, HEADER_FIELDS_SIZE as int));
    }
    if !bytes_eq(payload_hash.as_slice(), slice_subrange(header, 24, HEADER_FIELDS_SIZE)) {
        return Err(DecodeError::BadPayloadHash);
    }
    let Some(cells) = decode_payload(payload) else {
        return Err(DecodeError::MalformedPayload);
    };
    let image = CheckpointImage { epoch: fields.epoch, cells };
    assert(decode_checkpoint(bytes@) == Some(image@) && image.wf()) by {
        assert(image.cell_list() =~= cells_view(image.cells@));
        lemma_encode_decode_cells(payload@);
    };
    Ok(image)
}

} // verus!

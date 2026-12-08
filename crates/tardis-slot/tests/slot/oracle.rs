//! A plain-Rust oracle for the slot format: an encoder, a decoder and `recover`,
//! written from the layout in `docs/milestone-0.md` and the crate documentation, and
//! sharing no code with the crate under test. Hashes come from `blake3` directly.
//!
//! Layout of a slot: one 512-byte header sector, then the payload.
//!
//! | Header bytes | Field |
//! |---|---|
//! | 0..8 | `b"TARDIS"`, then version 1 as `u16` little-endian |
//! | 8..16 | epoch, `u64` little-endian, never 0 |
//! | 16..24 | payload length in bytes, `u64` little-endian |
//! | 24..56 | BLAKE3 of the payload |
//! | 56..88 | BLAKE3 of header bytes 0..56 |
//! | 88..512 | zero |
//!
//! Payload: per cell, in strictly ascending id order: id (`u64` LE), value length
//! (`u64` LE), value bytes.

use tardis_slot::{CellId, CheckpointImage, Epoch, SlotId};

use crate::sim::SECTOR;

/// Magic and format version.
pub const MAGIC: [u8; 8] = *b"TARDIS\x01\x00";

/// What recovery returns: the chosen slot and its checkpoint, or nothing.
pub type Recovered = Option<(SlotId, CheckpointImage)>;

/// The epoch of a recovery result; 0 when there is no checkpoint.
pub fn epoch_of(recovered: &Recovered) -> u64 {
    recovered.as_ref().map_or(0, |(_, image)| image.epoch.0)
}

/// The payload bytes of a cell list, in the order given (ascending or not).
pub fn payload_of(cells: &[(CellId, Vec<u8>)]) -> Vec<u8> {
    let mut out = Vec::new();
    for (id, value) in cells {
        out.extend_from_slice(&id.0.to_le_bytes());
        out.extend_from_slice(&u64::try_from(value.len()).unwrap().to_le_bytes());
        out.extend_from_slice(value);
    }
    out
}

/// A header sector with correct hashes for `payload`, claiming `payload_len` bytes.
pub fn header_for(epoch: u64, payload_len: u64, payload: &[u8]) -> [u8; SECTOR] {
    let mut header = [0u8; SECTOR];
    header[0..8].copy_from_slice(&MAGIC);
    header[8..16].copy_from_slice(&epoch.to_le_bytes());
    header[16..24].copy_from_slice(&payload_len.to_le_bytes());
    header[24..56].copy_from_slice(blake3::hash(payload).as_bytes());
    seal_header(&mut header);
    header
}

/// Recomputes the header hash over bytes 0..56, after a test edited a field.
pub fn seal_header(header: &mut [u8]) {
    let hash = blake3::hash(&header[0..56]);
    header[56..88].copy_from_slice(hash.as_bytes());
}

/// Header and payload with correct hashes around an arbitrary payload, canonical or
/// not. This is how tests build inputs the crate's encoder would refuse to produce.
pub fn raw_slot(epoch: u64, payload: &[u8]) -> Vec<u8> {
    let mut out = header_for(epoch, u64::try_from(payload.len()).unwrap(), payload).to_vec();
    out.extend_from_slice(payload);
    out
}

/// The expected encoding of an image: header sector, then exactly the payload.
pub fn encode(image: &CheckpointImage) -> Vec<u8> {
    raw_slot(image.epoch.0, &payload_of(&image.cells))
}

fn u64_at(bytes: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap())
}

fn decode_cells(mut payload: &[u8]) -> Option<Vec<(CellId, Vec<u8>)>> {
    let mut cells: Vec<(CellId, Vec<u8>)> = Vec::new();
    while !payload.is_empty() {
        if payload.len() < 16 {
            return None;
        }
        let id = u64_at(payload, 0);
        let len = usize::try_from(u64_at(payload, 8)).ok()?;
        let rest = &payload[16..];
        if rest.len() < len {
            return None;
        }
        if cells.last().is_some_and(|(last, _)| last.0 >= id) {
            return None;
        }
        cells.push((CellId(id), rest[..len].to_vec()));
        payload = &rest[len..];
    }
    Some(cells)
}

/// Decodes the bytes of one slot, or any prefix holding header and payload.
pub fn decode(slot: &[u8]) -> Option<CheckpointImage> {
    if slot.len() < SECTOR {
        return None;
    }
    let (header, body) = slot.split_at(SECTOR);
    if header[0..8] != MAGIC
        || header[56..88] != *blake3::hash(&header[0..56]).as_bytes()
        || header[88..].iter().any(|b| *b != 0)
    {
        return None;
    }
    let epoch = u64_at(header, 8);
    if epoch == 0 {
        return None;
    }
    let len = usize::try_from(u64_at(header, 16)).ok()?;
    let payload = body.get(..len)?;
    if header[24..56] != *blake3::hash(payload).as_bytes() {
        return None;
    }
    Some(CheckpointImage {
        epoch: Epoch(epoch),
        cells: decode_cells(payload)?,
    })
}

/// Recovery over the durable bytes of a whole device: the valid slot with the higher
/// epoch, slot A on a tie.
pub fn recover(image: &[u8], slot_sectors: u64) -> Recovered {
    let slot_bytes = usize::try_from(slot_sectors).unwrap() * SECTOR;
    let (a, b) = image.split_at(slot_bytes);
    match (decode(a), decode(b)) {
        (Some(x), Some(y)) if x.epoch >= y.epoch => Some((SlotId::A, x)),
        (_, Some(y)) => Some((SlotId::B, y)),
        (Some(x), None) => Some((SlotId::A, x)),
        (None, None) => None,
    }
}

//! `encode_checkpoint` and `decode_slot`: layout, determinism (I5), round trip, and
//! rejection of everything that is not a canonical encoding.

use proptest::prelude::*;
use tardis_slot::{
    decode_slot, encode_checkpoint, CellId, CheckpointImage, DecodeError, Epoch, SlotError,
};

use crate::oracle::{self, header_for, payload_of, raw_slot, seal_header, MAGIC};
use crate::sim::SECTOR;
use crate::strategies::{cells, cells_at_least, image};

fn image_of(epoch: u64, cells: &[(u64, &[u8])]) -> CheckpointImage {
    CheckpointImage {
        epoch: Epoch(epoch),
        cells: cells
            .iter()
            .map(|(id, value)| (CellId(*id), value.to_vec()))
            .collect(),
    }
}

/// A two-cell image and its encoding by the oracle.
fn sample() -> (CheckpointImage, Vec<u8>) {
    let image = image_of(7, &[(1, b"counter"), (2, &[0xEE; 40])]);
    let bytes = oracle::encode(&image);
    (image, bytes)
}

// ---- encode ----

#[test]
fn encode_lays_out_the_header_as_documented() {
    let image = image_of(
        0x0102_0304_0506_0708,
        &[(3, b"abc"), (0x1122_3344_5566_7788, b"")],
    );
    let bytes = encode_checkpoint(&image).unwrap();

    let payload = [
        3u64.to_le_bytes().as_slice(),
        3u64.to_le_bytes().as_slice(),
        b"abc",
        0x1122_3344_5566_7788_u64.to_le_bytes().as_slice(),
        0u64.to_le_bytes().as_slice(),
    ]
    .concat();
    assert_eq!(bytes.len(), SECTOR + payload.len());
    assert_eq!(bytes[0..8], *b"TARDIS\x01\x00");
    assert_eq!(bytes[8..16], [8, 7, 6, 5, 4, 3, 2, 1]);
    assert_eq!(bytes[16..24], 35u64.to_le_bytes());
    assert_eq!(bytes[24..56], *blake3::hash(&payload).as_bytes());
    assert_eq!(bytes[56..88], *blake3::hash(&bytes[0..56]).as_bytes());
    assert!(bytes[88..SECTOR].iter().all(|b| *b == 0));
    assert_eq!(bytes[SECTOR..], payload);
}

#[test]
fn encode_of_the_empty_store_is_one_header_sector() {
    let bytes = encode_checkpoint(&image_of(1, &[])).unwrap();
    assert_eq!(bytes.len(), SECTOR);
    assert_eq!(bytes[16..24], [0; 8]);
    assert_eq!(bytes[24..56], *blake3::hash(&[]).as_bytes());
    assert_eq!(decode_slot(&bytes), Ok(image_of(1, &[])));
}

#[test]
fn encode_accepts_the_extreme_epoch_and_cell_ids() {
    let image = image_of(u64::MAX, &[(0, b"low"), (u64::MAX, b"high")]);
    let bytes = encode_checkpoint(&image).unwrap();
    assert_eq!(bytes, oracle::encode(&image));
    assert_eq!(decode_slot(&bytes), Ok(image));
}

#[test]
fn encode_rejects_epoch_zero() {
    assert_eq!(
        encode_checkpoint(&image_of(0, &[(1, b"x")])),
        Err(SlotError::ZeroEpoch)
    );
}

#[test]
fn encode_rejects_cells_out_of_order() {
    let descending = image_of(1, &[(2, b"x"), (1, b"y")]);
    let duplicate = image_of(1, &[(2, b"x"), (2, b"y")]);
    let late_disorder = image_of(1, &[(1, b""), (5, b""), (4, b"")]);
    for image in [descending, duplicate, late_disorder] {
        assert_eq!(encode_checkpoint(&image), Err(SlotError::CellsNotAscending));
    }
}

// ---- decode: accepted input ----

#[test]
fn decode_ignores_bytes_past_the_payload() {
    let (image, mut bytes) = sample();
    bytes.extend_from_slice(&[0xFF; 700]);
    assert_eq!(decode_slot(&bytes), Ok(image));
}

#[test]
fn decode_accepts_a_zero_length_value_as_the_last_cell() {
    let image = image_of(2, &[(1, b"x"), (2, b"")]);
    assert_eq!(decode_slot(&oracle::encode(&image)), Ok(image));
}

// ---- decode: each way to be invalid ----

#[test]
fn decode_rejects_input_shorter_than_a_header_sector() {
    let (_, bytes) = sample();
    assert_eq!(decode_slot(&[]), Err(DecodeError::TooShort));
    assert_eq!(
        decode_slot(&bytes[..SECTOR - 1]),
        Err(DecodeError::TooShort)
    );
}

#[test]
fn decode_rejects_a_blank_slot() {
    assert_eq!(decode_slot(&[0; 4 * SECTOR]), Err(DecodeError::BadMagic));
}

#[test]
fn decode_rejects_a_wrong_magic_or_version_even_with_a_valid_header_hash() {
    let (_, good) = sample();
    for at in 0..8 {
        let mut bytes = good.clone();
        bytes[at] ^= 0x01;
        seal_header(&mut bytes);
        assert_eq!(decode_slot(&bytes), Err(DecodeError::BadMagic), "byte {at}");
    }
}

#[test]
fn decode_rejects_a_header_whose_hash_does_not_match() {
    let (_, good) = sample();
    // Epoch, payload length, payload hash and the header hash itself.
    for at in [8, 15, 16, 23, 24, 55, 56, 87] {
        let mut bytes = good.clone();
        bytes[at] ^= 0x80;
        assert_eq!(
            decode_slot(&bytes),
            Err(DecodeError::BadHeaderHash),
            "byte {at}"
        );
    }
}

#[test]
fn decode_rejects_non_zero_reserved_bytes() {
    let (_, good) = sample();
    for at in [88, 300, SECTOR - 1] {
        let mut bytes = good.clone();
        bytes[at] = 1;
        assert_eq!(
            decode_slot(&bytes),
            Err(DecodeError::NonZeroReserved),
            "byte {at}"
        );
    }
}

#[test]
fn decode_rejects_epoch_zero_even_with_valid_hashes() {
    let payload = payload_of(&[(CellId(1), b"x".to_vec())]);
    assert_eq!(
        decode_slot(&raw_slot(0, &payload)),
        Err(DecodeError::ZeroEpoch)
    );
    assert_eq!(decode_slot(&raw_slot(0, &[])), Err(DecodeError::ZeroEpoch));
}

#[test]
fn decode_rejects_a_payload_that_reaches_past_the_input() {
    let (_, good) = sample();
    assert_eq!(
        decode_slot(&good[..good.len() - 1]),
        Err(DecodeError::PayloadOutOfBounds)
    );
    assert_eq!(
        decode_slot(&good[..SECTOR]),
        Err(DecodeError::PayloadOutOfBounds)
    );

    // A length near u64::MAX must not overflow the bounds check.
    for len in [u64::MAX, u64::MAX - 511, u64::MAX - 512, 1 << 63] {
        let mut bytes = header_for(1, len, &[]).to_vec();
        bytes.extend_from_slice(&[0; SECTOR]);
        assert_eq!(
            decode_slot(&bytes),
            Err(DecodeError::PayloadOutOfBounds),
            "length {len}"
        );
    }
}

#[test]
fn decode_rejects_a_payload_whose_hash_does_not_match() {
    let (_, good) = sample();
    for at in [SECTOR, SECTOR + 16, good.len() - 1] {
        let mut bytes = good.clone();
        bytes[at] ^= 0x01;
        assert_eq!(
            decode_slot(&bytes),
            Err(DecodeError::BadPayloadHash),
            "byte {at}"
        );
    }
}

#[test]
fn decode_rejects_non_canonical_payloads_even_with_valid_hashes() {
    let cell = |id: u64, value: &[u8]| (CellId(id), value.to_vec());
    let descending = payload_of(&[cell(2, b"x"), cell(1, b"y")]);
    let duplicate = payload_of(&[cell(2, b"x"), cell(2, b"x")]);
    let late_disorder = payload_of(&[cell(1, b""), cell(5, b""), cell(4, b"")]);
    let mut cut_in_cell_header = payload_of(&[cell(1, b"x")]);
    cut_in_cell_header.extend_from_slice(&[0; 15]);
    let mut value_too_long = payload_of(&[cell(1, b"abcd")]);
    value_too_long.truncate(16 + 3);
    let mut huge_value_length = 1u64.to_le_bytes().to_vec();
    huge_value_length.extend_from_slice(&u64::MAX.to_le_bytes());
    let mut trailing_byte = payload_of(&[cell(1, b"x")]);
    trailing_byte.push(0);

    for (name, payload) in [
        ("descending ids", descending),
        ("duplicate id", duplicate),
        ("disorder after the first pair", late_disorder),
        ("cut inside a cell header", cut_in_cell_header),
        ("value longer than the payload", value_too_long),
        ("value length near u64::MAX", huge_value_length),
        ("one trailing byte", trailing_byte),
    ] {
        let bytes = raw_slot(3, &payload);
        assert_eq!(
            decode_slot(&bytes),
            Err(DecodeError::MalformedPayload),
            "{name}"
        );
    }
}

#[test]
fn decode_reports_the_first_failing_check() {
    let (_, good) = sample();

    // Bad magic wins over the header hash it also breaks.
    let mut bytes = good;
    bytes[0] ^= 1;
    assert_eq!(decode_slot(&bytes), Err(DecodeError::BadMagic));

    // A bad header hash wins over reserved bytes, epoch 0 and the payload.
    let mut bytes = raw_slot(0, b"not cells");
    bytes[200] = 1;
    bytes[60] ^= 1;
    assert_eq!(decode_slot(&bytes), Err(DecodeError::BadHeaderHash));

    // Reserved bytes win over epoch 0.
    let mut bytes = raw_slot(0, &[]);
    bytes[200] = 1;
    assert_eq!(decode_slot(&bytes), Err(DecodeError::NonZeroReserved));

    // Epoch 0 wins over a payload out of bounds.
    let bytes = header_for(0, 10, &[]);
    assert_eq!(decode_slot(&bytes), Err(DecodeError::ZeroEpoch));

    // A bad payload hash wins over a malformed payload.
    let mut bytes = raw_slot(1, b"not cells");
    bytes[SECTOR] ^= 1;
    assert_eq!(decode_slot(&bytes), Err(DecodeError::BadPayloadHash));
}

#[test]
fn the_oracle_agrees_on_the_magic() {
    assert_eq!(MAGIC, tardis_slot::codec::MAGIC);
    assert_eq!(SECTOR, tardis_slot::codec::SECTOR_SIZE);
}

// ---- properties ----

/// Applies a mutation to a valid encoding: a bit flip, a truncation, or an edited
/// header field with the header hash recomputed.
#[derive(Clone, Debug)]
enum Mutation {
    FlipBit(prop::sample::Index, u8),
    Truncate(prop::sample::Index),
    SetEpoch(u64),
    SetPayloadLen(u64),
    None,
}

fn mutation() -> impl Strategy<Value = Mutation> {
    prop_oneof![
        (any::<prop::sample::Index>(), 0u8..8).prop_map(|(at, bit)| Mutation::FlipBit(at, bit)),
        any::<prop::sample::Index>().prop_map(Mutation::Truncate),
        any::<u64>().prop_map(Mutation::SetEpoch),
        prop_oneof![0u64..2048, any::<u64>()].prop_map(Mutation::SetPayloadLen),
        Just(Mutation::None),
    ]
}

fn mutate(mut bytes: Vec<u8>, mutation: &Mutation) -> Vec<u8> {
    match mutation {
        Mutation::FlipBit(at, bit) => {
            let at = at.index(bytes.len());
            bytes[at] ^= 1 << bit;
        }
        Mutation::Truncate(at) => bytes.truncate(at.index(bytes.len())),
        Mutation::SetEpoch(epoch) => {
            bytes[8..16].copy_from_slice(&epoch.to_le_bytes());
            seal_header(&mut bytes);
        }
        Mutation::SetPayloadLen(len) => {
            bytes[16..24].copy_from_slice(&len.to_le_bytes());
            seal_header(&mut bytes);
        }
        Mutation::None => {}
    }
    bytes
}

proptest! {
    /// I5: the encoding is a function of the image. Two images built separately from
    /// the same cells give the same bytes, and those are the bytes the layout dictates.
    #[test]
    fn encode_is_deterministic(epoch in 1..=u64::MAX, cells in cells()) {
        let first = CheckpointImage { epoch: Epoch(epoch), cells: cells.clone() };
        let second = CheckpointImage { epoch: Epoch(epoch), cells: cells.into_iter().collect() };
        let bytes = encode_checkpoint(&first).unwrap();
        prop_assert_eq!(&bytes, &encode_checkpoint(&second).unwrap());
        prop_assert_eq!(&bytes, &encode_checkpoint(&first).unwrap());
        prop_assert_eq!(bytes, oracle::encode(&first));
    }

    #[test]
    fn encode_length_is_header_plus_cells(image in image()) {
        let cell_bytes: usize = image.cells.iter().map(|(_, value)| 16 + value.len()).sum();
        prop_assert_eq!(encode_checkpoint(&image).unwrap().len(), SECTOR + cell_bytes);
    }

    #[test]
    fn decode_inverts_encode(image in image(), tail in prop::collection::vec(any::<u8>(), 0..600)) {
        let mut bytes = encode_checkpoint(&image).unwrap();
        prop_assert_eq!(decode_slot(&bytes), Ok(image.clone()));
        bytes.extend_from_slice(&tail);
        prop_assert_eq!(decode_slot(&bytes), Ok(image));
    }

    /// The converse: whatever decodes, re-encodes to a prefix of the input.
    #[test]
    fn decoded_input_is_canonical(image in image(), mutation in mutation()) {
        let bytes = mutate(oracle::encode(&image), &mutation);
        if let Ok(decoded) = decode_slot(&bytes) {
            let again = encode_checkpoint(&decoded).unwrap();
            prop_assert!(bytes.starts_with(&again));
        }
    }

    #[test]
    fn any_flipped_bit_is_rejected(
        image in image(),
        at in any::<prop::sample::Index>(),
        bit in 0u8..8,
    ) {
        let mut bytes = encode_checkpoint(&image).unwrap();
        let at = at.index(bytes.len());
        bytes[at] ^= 1 << bit;
        prop_assert!(decode_slot(&bytes).is_err(), "bit {} of byte {} flipped", bit, at);
    }

    #[test]
    fn encode_rejects_any_unsorted_cell_list(
        mut cells in cells_at_least(2),
        swap in any::<prop::sample::Index>(),
    ) {
        let i = swap.index(cells.len() - 1);
        cells.swap(i, i + 1);
        let image = CheckpointImage { epoch: Epoch(1), cells };
        prop_assert_eq!(encode_checkpoint(&image), Err(SlotError::CellsNotAscending));
    }

    #[test]
    fn decode_matches_the_oracle_on_mutated_encodings(image in image(), mutation in mutation()) {
        let bytes = mutate(oracle::encode(&image), &mutation);
        prop_assert_eq!(decode_slot(&bytes).ok(), oracle::decode(&bytes));
    }

    #[test]
    fn decode_matches_the_oracle_on_arbitrary_payloads(
        epoch in any::<u64>(),
        payload in prop::collection::vec(any::<u8>(), 0..200),
    ) {
        let bytes = raw_slot(epoch, &payload);
        prop_assert_eq!(decode_slot(&bytes).ok(), oracle::decode(&bytes));
    }

    #[test]
    fn decode_never_accepts_arbitrary_bytes(bytes in prop::collection::vec(any::<u8>(), 0..1200)) {
        prop_assert_eq!(decode_slot(&bytes).ok(), oracle::decode(&bytes));
    }
}

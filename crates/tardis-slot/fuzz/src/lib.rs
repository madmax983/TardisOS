//! Checks shared by the fuzz targets of `tardis-slot`.
//!
//! The harness never trusts the decoder's own idea of validity: it recomputes both
//! hashes with `blake3` directly and re-derives every header field from the input.

use tardis_slot::{decode_slot, encode_checkpoint};

/// Bytes in a sector, and so in a header.
pub const SECTOR: usize = 512;

/// Magic and format version.
pub const MAGIC: [u8; 8] = *b"TARDIS\x01\x00";

/// Runs the decoder on `data` and panics if it accepted something it must not.
///
/// `decode_slot` must never panic. When it returns a checkpoint, then in `data`:
///
/// - the header sector is present, starts with the magic, and is zero after byte 88;
/// - the header hash is the BLAKE3 of bytes 0..56;
/// - the payload lies inside the input and its BLAKE3 is the payload hash;
/// - the epoch is the one in the header and is not 0;
/// - encoding the checkpoint again gives exactly the header and payload of the input.
///
/// Returns whether the input decoded, so a target can tell how deep it got.
///
/// # Panics
///
/// When the decoder accepted input that fails one of the checks above.
#[must_use]
pub fn check_decode(data: &[u8]) -> bool {
    let Ok(image) = decode_slot(data) else {
        return false;
    };

    assert!(
        data.len() >= SECTOR,
        "decoded {} bytes, less than a header sector",
        data.len()
    );
    let (header, body) = data.split_at(SECTOR);
    assert_eq!(header[0..8], MAGIC, "decoded with a bad magic");
    assert_eq!(
        header[56..88],
        *blake3::hash(&header[0..56]).as_bytes(),
        "decoded with a failing header hash"
    );
    assert!(
        header[88..].iter().all(|b| *b == 0),
        "decoded with non-zero reserved bytes"
    );

    let field = |at: usize| {
        let mut bytes = [0u8; 8];
        bytes.copy_from_slice(&header[at..at + 8]);
        u64::from_le_bytes(bytes)
    };
    let epoch = field(8);
    assert_ne!(epoch, 0, "decoded epoch 0");
    assert_eq!(
        image.epoch.0, epoch,
        "decoded an epoch that is not in the header"
    );

    let payload = usize::try_from(field(16))
        .ok()
        .and_then(|len| body.get(..len));
    let Some(payload) = payload else {
        panic!("decoded with a payload length past the end of the input");
    };
    assert_eq!(
        header[24..56],
        *blake3::hash(payload).as_bytes(),
        "decoded with a failing payload hash"
    );

    let Ok(again) = encode_checkpoint(&image) else {
        panic!("decoded an image the encoder rejects");
    };
    assert_eq!(
        again,
        data[..SECTOR + payload.len()],
        "decoded input that is not canonical"
    );
    true
}

/// Makes the hashes and the payload length of `data` valid.
///
/// Rewrites the payload length, payload hash and header hash so that only the magic,
/// the reserved bytes, the epoch and the payload grammar are left to reject the input.
/// Without this a fuzzer cannot get past the hashes to the payload decoder.
///
/// Input shorter than a header sector is returned unchanged.
#[must_use]
pub fn rehash(data: &[u8]) -> Vec<u8> {
    let mut out = data.to_vec();
    if out.len() < SECTOR {
        return out;
    }
    let (header, payload) = out.split_at_mut(SECTOR);
    header[16..24].copy_from_slice(
        &u64::try_from(payload.len())
            .unwrap_or(u64::MAX)
            .to_le_bytes(),
    );
    header[24..56].copy_from_slice(blake3::hash(payload).as_bytes());
    let header_hash = blake3::hash(&header[0..56]);
    header[56..88].copy_from_slice(header_hash.as_bytes());
    out
}

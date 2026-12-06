//! Fuzz target: the same checks as `decode_slot`, on input whose hashes the harness
//! has made valid, so the fuzzer reaches the checks and the payload decoder behind
//! them.
//!
//! The first input byte steers the harness:
//!
//! - bit 0: also force the magic and zero the reserved bytes;
//! - bit 1: after fixing the hashes, flip one payload bit, so the header is valid and
//!   the payload hash is not. Such input must never decode.
//!
//! Whatever decodes must decode again, to the same checkpoint, with trailing bytes
//! appended.
//!
//! ```sh
//! cd crates/tardis-slot && cargo +nightly fuzz run decode_slot_rehashed
//! ```
#![no_main]

use libfuzzer_sys::fuzz_target;
use tardis_slot::decode_slot;
use tardis_slot_fuzz::{check_decode, rehash, MAGIC, SECTOR};

fuzz_target!(|data: &[u8]| {
    let Some((flags, rest)) = data.split_first() else {
        return;
    };
    let mut input = rest.to_vec();
    if flags & 1 == 1 && input.len() >= SECTOR {
        input[0..8].copy_from_slice(&MAGIC);
        input[88..SECTOR].fill(0);
    }
    let mut input = rehash(&input);

    if flags & 2 == 2 && input.len() > SECTOR {
        let at = SECTOR + usize::from(flags >> 2) % (input.len() - SECTOR);
        input[at] ^= 0x01;
        assert!(
            !check_decode(&input),
            "decoded a payload with one bit flipped"
        );
        return;
    }

    if check_decode(&input) {
        let decoded = decode_slot(&input);
        input.extend_from_slice(&[0xA5; 37]);
        assert_eq!(
            decode_slot(&input),
            decoded,
            "trailing bytes changed the result"
        );
    }
});

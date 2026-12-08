//! Fuzz target: arbitrary bytes never panic `decode_slot`, and never decode as valid
//! when a hash recomputed by the harness fails.
//!
//! ```sh
//! cd crates/tardis-slot && cargo +nightly fuzz run decode_slot
//! ```
#![no_main]

use libfuzzer_sys::fuzz_target;
use tardis_slot_fuzz::check_decode;

fuzz_target!(|data: &[u8]| {
    // Whether the input decoded does not matter here: the checks are in `check_decode`.
    let _decoded = check_decode(data);
});

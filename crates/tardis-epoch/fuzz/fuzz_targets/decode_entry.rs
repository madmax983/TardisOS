//! Fuzz target: arbitrary bytes never panic `decode_entry`, and whatever decodes has
//! exactly the fields the harness reads from the bytes and encodes back to them.
//!
//! ```sh
//! cd crates/tardis-epoch && cargo +nightly fuzz run decode_entry
//! ```
#![no_main]

use libfuzzer_sys::fuzz_target;
use tardis_epoch_fuzz::check_entry;

fuzz_target!(|data: &[u8]| {
    // Whether the input decoded does not matter here: the checks are in `check_entry`.
    let _decoded = check_entry(data);
});

#!/usr/bin/env bash
# Verifies crates/tardis-slot with Verus and fails on any error.
#
#   scripts/verify.sh          full run: verifies vstd, then the crate (about 3 minutes)
#   scripts/verify.sh --fast   skips re-verifying vstd (about 30 seconds); for iterating
#
# CI calls this script with no arguments. It needs `verus` and `cargo-verus` on PATH,
# built from the Verus release that matches the `vstd` version in Cargo.toml.
set -euo pipefail

cd "$(dirname "$0")/.."
src=crates/tardis-slot/src

fail() {
    echo "verify.sh: $1" >&2
    exit 1
}

# House rules that Verus itself does not enforce.
if grep -rnE '\b(assume|admit)[[:space:]]*\(' "$src"; then
    fail "assume/admit found in $src"
fi
if grep -rnE 'external_body|external_fn_specification|assume_specification|axiom[[:space:]]+fn|verifier::external\b' \
    "$src" --include='*.rs' | grep -v "^$src/axioms.rs:"; then
    fail "trusted item outside $src/axioms.rs"
fi

subcommand=verify
if [[ "${1:-}" == "--fast" ]]; then
    subcommand=focus
fi

log=$(mktemp)
trap 'rm -f "$log"' EXIT

# `cargo verus` exits non-zero when any proof obligation fails.
cargo verus "$subcommand" -p tardis-slot 2>&1 | tee "$log"

# Guard against a run that verified nothing, for example if verification were switched
# off in Cargo.toml: the last result line is the crate's and must show work done.
result=$(grep -E 'verification results:: [0-9]+ verified, [0-9]+ errors' "$log" | tail -n 1 || true)
if [[ ! "$result" =~ ::\ ([0-9]+)\ verified,\ 0\ errors ]]; then
    fail "no clean verification result for tardis-slot (got: ${result:-nothing})"
fi
if (( BASH_REMATCH[1] < 50 )); then
    fail "only ${BASH_REMATCH[1]} items verified; expected the whole crate"
fi
echo "verify.sh: tardis-slot verified (${BASH_REMATCH[1]} items, 0 errors)"

#!/usr/bin/env bash
# Verifies crates/tardis-slot with Verus and fails on any error.
#
#   scripts/verify.sh          full run: verifies vstd, then the crate (about 3 minutes)
#   scripts/verify.sh --fast   skips re-verifying vstd (about 30 seconds); for iterating
#
# CI calls this script with no arguments (.github/workflows/ci.yml). It needs `verus` and `cargo-verus` on PATH,
# built from the Verus release that matches the `vstd` version in Cargo.toml.
set -euo pipefail

cd "$(dirname "$0")/.."
src=crates/tardis-slot/src

fail() {
    echo "verify.sh: $1" >&2
    exit 1
}

# House rules that Verus itself does not enforce. Set VERIFY_SH_GUARD_ONLY=1 to run
# only these checks, on the directory named by VERIFY_SH_SRC (used to test the guard).
src=${VERIFY_SH_SRC:-$src}

# 1. No assume, no admit.
if grep -rnE '\b(assume|admit)[[:space:]]*\(' "$src" --include='*.rs'; then
    fail "assume/admit found in $src"
fi

# 2. Trusted items only in axioms.rs. Every Verus attribute is rejected unless it is on
#    the allow-list below, so an attribute this script has never heard of fails too.
#      axioms.rs: external_body (the BLAKE3 binding), opaque (hides a definition from
#                 the solver until revealed; it assumes nothing)
#      error.rs:  external_derive (the derives of the error enums are not verified and
#                 no verified code calls them)
if grep -rnE 'verifier[[:space:]]*(::|\()' "$src" --include='*.rs' \
    | grep -vE "^$src/axioms\.rs:[0-9]+:[[:space:]]*#\[verifier::(external_body|opaque)\][[:space:]]*$" \
    | grep -vE "^$src/error\.rs:[0-9]+:[[:space:]]*#\[verifier::external_derive\][[:space:]]*$"; then
    fail "Verus attribute outside the allow-list (see scripts/verify.sh)"
fi
if grep -rnE 'axiom[[:space:]]+fn|assume_specification|external_fn_specification|external_body|external_type_specification|external_trait|assume_termination|exec_allows_no_decreases_clause|verus::trusted' \
    "$src" --include='*.rs' | grep -v "^$src/axioms.rs:"; then
    fail "trusted item outside $src/axioms.rs"
fi

# 3. No unsafe code.
if grep -rnE '\bunsafe\b' "$src" --include='*.rs'; then
    fail "unsafe found in $src"
fi

if [[ -n "${VERIFY_SH_GUARD_ONLY:-}" ]]; then
    echo "verify.sh: guard passed for $src"
    exit 0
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
# The crate has 168 verified items. The floor is a little below that, so that removing
# a few helper lemmas does not need an edit here but losing a module does.
if (( BASH_REMATCH[1] < 160 )); then
    fail "only ${BASH_REMATCH[1]} items verified; expected the whole crate (at least 160)"
fi
echo "verify.sh: tardis-slot verified (${BASH_REMATCH[1]} items, 0 errors)"

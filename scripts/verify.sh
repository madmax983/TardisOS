#!/usr/bin/env bash
# Verifies crates/tardis-slot and crates/tardis-epoch with Verus and fails on any error.
#
#   scripts/verify.sh          full run: verifies vstd, then both crates (about 3 minutes)
#   scripts/verify.sh --fast   skips re-verifying vstd (about 35 seconds); for iterating
#
# CI calls this script with no arguments (.github/workflows/ci.yml). It needs `verus` and `cargo-verus` on PATH,
# built from the Verus release that matches the `vstd` version in Cargo.toml.
set -euo pipefail

cd "$(dirname "$0")/.."

fail() {
    echo "verify.sh: $1" >&2
    exit 1
}

# House rules that Verus itself does not enforce, for one source directory.
#
#   guard DIR         tardis-slot's rules: trusted items only in DIR/axioms.rs, and only
#                     the allow-listed Verus attributes below
#   guard DIR strict  tardis-epoch's rules: no trusted item and no Verus attribute at all
#
# Set VERIFY_SH_GUARD_ONLY=1 to run only these checks, on the directory named by
# VERIFY_SH_SRC, strict when VERIFY_SH_STRICT=1 (used to test the guard).
guard() {
    local src=$1 mode=${2:-}

    # 1. No assume, no admit.
    if grep -rnE '\b(assume|admit)[[:space:]]*\(' "$src" --include='*.rs'; then
        fail "assume/admit found in $src"
    fi

    # 2. Trusted items only in axioms.rs, and none in strict mode. Every Verus attribute
    #    is rejected unless it is on the allow-list below, so an attribute this script
    #    has never heard of fails too.
    #      axioms.rs: external_body (the BLAKE3 binding), opaque (hides a definition from
    #                 the solver until revealed; it assumes nothing)
    #      error.rs:  external_derive (the derives of the error enums are not verified and
    #                 no verified code calls them)
    local attrs
    attrs=$(grep -rnE 'verifier[[:space:]]*(::|\()' "$src" --include='*.rs' || true)
    if [[ "$mode" != strict ]]; then
        attrs=$(printf '%s\n' "$attrs" \
            | grep -vE "^$src/axioms\.rs:[0-9]+:[[:space:]]*#\[verifier::(external_body|opaque)\][[:space:]]*$" \
            | grep -vE "^$src/error\.rs:[0-9]+:[[:space:]]*#\[verifier::external_derive\][[:space:]]*$" \
            || true)
    fi
    if [[ -n "$attrs" ]]; then
        printf '%s\n' "$attrs"
        fail "Verus attribute outside the allow-list in $src (see scripts/verify.sh)"
    fi
    local trusted
    trusted=$(grep -rnE 'axiom[[:space:]]+fn|assume_specification|external_fn_specification|external_body|external_type_specification|external_trait|assume_termination|exec_allows_no_decreases_clause|verus::trusted' \
        "$src" --include='*.rs' || true)
    if [[ "$mode" != strict ]]; then
        trusted=$(printf '%s\n' "$trusted" | grep -v "^$src/axioms.rs:" || true)
    fi
    if [[ -n "$trusted" ]]; then
        printf '%s\n' "$trusted"
        fail "trusted item in $src outside what its rules allow"
    fi

    # 3. No unsafe code.
    if grep -rnE '\bunsafe\b' "$src" --include='*.rs'; then
        fail "unsafe found in $src"
    fi
}

if [[ -n "${VERIFY_SH_GUARD_ONLY:-}" ]]; then
    src=${VERIFY_SH_SRC:-crates/tardis-slot/src}
    if [[ -n "${VERIFY_SH_STRICT:-}" ]]; then
        guard "$src" strict
    else
        guard "$src"
    fi
    echo "verify.sh: guard passed for $src"
    exit 0
fi

guard crates/tardis-slot/src
guard crates/tardis-epoch/src strict

subcommand=verify
if [[ "${1:-}" == "--fast" ]]; then
    subcommand=focus
fi

log=$(mktemp)
trap 'rm -f "$log"' EXIT

# `cargo verus` exits non-zero when any proof obligation fails.
cargo verus "$subcommand" -p tardis-slot -p tardis-epoch 2>&1 | tee "$log"

# Guard against a run that verified nothing, for example if verification were switched
# off in a Cargo.toml: each crate's result line must show work done. A result line
# belongs to the crate whose `Checking` line came last before it.
result_of() {
    # Cargo colours its output when CARGO_TERM_COLOR=always (as in CI), so the escape
    # sequences are stripped before the `Checking` lines are matched.
    sed -E 's/\x1b\[[0-9;]*m//g' "$log" | awk -v crate="$1" '
        /^ *Checking / { current = $2 }
        /verification results:: [0-9]+ verified, [0-9]+ errors/ { if (current == crate) line = $0 }
        END { print line }
    '
}

# The floors are a little below the current counts (tardis-slot 171, tardis-epoch 288),
# so that removing a few helper lemmas does not need an edit here but losing a module
# does.
check() {
    local crate=$1 floor=$2 result
    result=$(result_of "$crate")
    if [[ ! "$result" =~ ::\ ([0-9]+)\ verified,\ 0\ errors ]]; then
        fail "no clean verification result for $crate (got: ${result:-nothing})"
    fi
    if (( BASH_REMATCH[1] < floor )); then
        fail "only ${BASH_REMATCH[1]} items verified in $crate; expected the whole crate (at least $floor)"
    fi
    echo "verify.sh: $crate verified (${BASH_REMATCH[1]} items, 0 errors)"
}
check tardis-slot 160
check tardis-epoch 270

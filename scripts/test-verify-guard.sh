#!/usr/bin/env bash
# Tests the trusted-item guard of scripts/verify.sh: every line below must make the
# guard fail when it appears in a source file, and the real sources must pass it.
set -euo pipefail

cd "$(dirname "$0")/.."
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

guard() {
    VERIFY_SH_GUARD_ONLY=1 VERIFY_SH_SRC="$1" scripts/verify.sh >/dev/null 2>&1
}

guard crates/tardis-slot/src || { echo "guard rejects the real sources" >&2; exit 1; }

rejected=(
    'assume(false);'
    'admit();'
    '#[verifier::external_body]'
    '#[verifier::external]'
    '#[verifier(external)]'
    '#[verifier(external_body)]'
    '#[verifier::external_fn_specification]'
    '#[verifier::external_type_specification]'
    '#[verifier::external_trait_specification]'
    '#[verifier::external_trait_extension(Spec via Impl)]'
    '#[verifier::external_derive]'
    '#[verifier::assume_termination]'
    '#[verifier::exec_allows_no_decreases_clause]'
    '#[verifier::trusted]'
    '#[verifier::opaque]'
    '#[verifier::some_attribute_added_later]'
    'pub axiom fn anything() ensures false;'
    'pub assume_specification[ f ](x: u8) -> u8;'
    'unsafe { core::hint::unreachable_unchecked() }'
)
for line in "${rejected[@]}"; do
    mkdir -p "$tmp/src"
    printf '%s\n' "$line" >"$tmp/src/other.rs"
    if guard "$tmp/src"; then
        echo "guard accepts: $line" >&2
        exit 1
    fi
done

# The allow-list is per file: the same attributes pass only where they are expected.
printf '%s\n' '#[verifier::external_body]' '#[verifier::opaque]' 'pub axiom fn a();' >"$tmp/src/axioms.rs"
printf '%s\n' '#[verifier::external_derive]' >"$tmp/src/error.rs"
printf '%s\n' 'fn plain() {}' >"$tmp/src/other.rs"
guard "$tmp/src" || { echo "guard rejects the allow-listed attributes" >&2; exit 1; }

echo "test-verify-guard.sh: ${#rejected[@]} trusted items rejected, allow-list accepted"

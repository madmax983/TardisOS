# tardis-slot: notes for agents

Read `README.md` in this directory first. It has the verify, build and test commands.

## Rules specific to this crate

- Verify with `scripts/verify.sh` (from the repository root) before committing. Use
  `scripts/verify.sh --fast` while iterating.
- No `assume`, no `admit`. Trusted items (`axiom fn`, `external_body`) go in
  `src/axioms.rs` and nowhere else. `scripts/verify.sh` enforces both.
- Do not add an axiom about the hash. It is an uninterpreted function on purpose; an
  injectivity axiom is false and makes every proof worthless. See the module docs of
  `src/axioms.rs`.
- The crate must keep building three ways: under Verus, with plain stable `cargo` on the
  host, and `no_std` for `x86_64-unknown-none`.

## Things that bite

- A plain build erases spec and proof functions. Guard a `use` of ghost-only items with
  `#[cfg(verus_only)]`. A type used in a struct field, a type alias or an associated
  type is not erased and needs an ordinary `use`.
- Doc comments on items that survive erasure (modules, structs, exec functions, the
  trait) must not link to spec or proof functions with ``[`name`]``: rustdoc cannot
  resolve them. Write `` `name` `` instead.
- `#[derive(thiserror::Error)]` inside `verus!` needs `#[verifier::external_derive]`, or
  Verus tries to verify the generated `Display` code.
- `Set` and `Map` in this `vstd` are always finite. `ISet` and `IMap` are the infinite
  ones.
- Two formatters: `cargo fmt` for ordinary code, `cargo verus fmt` for `verus!` blocks.
- Clippy lints the erased code inside `verus!`, so exec functions there need
  `#[must_use]`, `const` and `# Errors` sections like any other.

## Tests

- `tests/slot/` is a single test binary; add a module there, not a new file in `tests/`.
- The oracle in `tests/slot/oracle.rs` must stay independent: it may use the public
  types, never `encode_checkpoint`, `decode_slot` or anything in `codec`.
- `SimDevice::inject` counts requests from the moment the fault is armed.
- Clippy runs on test code with the same lints as the library.

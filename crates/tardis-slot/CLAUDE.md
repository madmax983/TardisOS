# tardis-slot: notes for agents

Read `README.md` in this directory first. It has the verify, build and test commands.

## Rules specific to this crate

- Verify with `scripts/verify.sh` (from the repository root) before committing. Use
  `scripts/verify.sh --fast` while iterating.
- No `assume`, no `admit`, no `unsafe`. Trusted items (`axiom fn`, `external_body`) go
  in `src/axioms.rs` and nowhere else. `scripts/verify.sh` enforces this with an
  allow-list: any `verifier::` attribute it does not list fails the script. If you add
  one that assumes nothing (like `opaque`), add it to the list there and to
  `scripts/test-verify-guard.sh`.
- A new header is written only over a header sector that durably holds zeros, and a
  header sector that holds anything else is written with zeros only
  (`header_writes_clean`). Trusted assumption 3 is stated only under that discipline.
  Do not "optimise" the zeroing write away: without it two torn header writes can
  reassemble the header of an abandoned commit (`tests/slot/regress.rs`).
- `commit_exec` flushes before its first write. That flush is what makes a retry after
  a device error safe without a reboot; it is not redundant.
- Do not add an axiom about the hash. It is an uninterpreted function on purpose; an
  injectivity axiom is false and makes every proof worthless. See the module docs of
  `src/axioms.rs`.
- The device model covers the whole device: two slots, then an arena (possibly empty)
  that belongs to the layer above. The slot code must never read or write an arena
  sector; `commit_post` (`spares_arena`, `arena_kept` in `crash_safe`) and
  `lemma_decode_ignores_arena` are the frame `tardis-epoch` builds on, and
  `tests/slot/arena.rs` checks it on the simulated device.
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
- Two formatters: `cargo fmt` for ordinary code, `verusfmt crates/tardis-slot/src/*.rs`
  for `verus!` blocks. Never run `cargo verus fmt` without paths: it reformats the
  tests, the benchmark and the fuzz crate in a style `cargo fmt --check` rejects.
- A `proof { .. }` block as the last statement of an exec function or block trips
  `clippy::semicolon_if_nothing_returned`. Write `assert(..) by { .. };` instead.
- Clippy suggestions Verus cannot take: `%` on `usize` (`is_multiple_of`), `if` to
  integer (`u64::from(bool)`), `map_or` with closures. Restructure the code instead;
  `src/slot.rs` rounds up with a multiply-and-compare.
- A struct or function signature that names a ghost-only type (`Ghost<Seq<DevState>>`)
  survives erasure, so the type needs an ordinary `use`.
- Negative controls are cheap and worth doing after a proof goes through easily: add
  `assert(false)` at the end of the proof and check that Verus rejects it.
- Clippy lints the erased code inside `verus!`, so exec functions there need
  `#[must_use]`, `const` and `# Errors` sections like any other.

## Tests

- `tests/slot/` is a single test binary; add a module there, not a new file in `tests/`.
- The oracle in `tests/slot/oracle.rs` must stay independent: it may use the public
  types, never `encode_checkpoint`, `decode_slot` or anything in `codec`.
- `SimDevice::inject` counts requests from the moment the fault is armed. The flushes
  of a commit are: the first one, the payload flush, the header flush.
- A bug gets a regression test in `tests/slot/regress.rs` before it is fixed.
- A crash test that starts only from clean devices is not enough. Bugs of the protocol
  have needed two crashes in a row; `crash::crashes_of_commits_started_from_post_crash_images_are_safe`
  is the test to extend.
- `tests/slot` builds `blake3` optimised (`[profile.dev.package.blake3]` in the root
  `Cargo.toml`); the multi-crash test still takes about 15 seconds.
- Clippy runs on test code with the same lints as the library.

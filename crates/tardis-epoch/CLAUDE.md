# tardis-epoch: notes for agents

Read `README.md` in this directory first (model, invariant table, lemma names), then
`docs/milestone-1.md` and `crates/tardis-slot/CLAUDE.md`: everything that bites there
bites here too.

## Module map

| Module | What lives there |
|---|---|
| `delta` | `changed`, `delta_of`, lemma 1 |
| `retain` | `max_of`, `last_k`, the policy `retain`, window lemmas |
| `root` | `CellRef`, `Entry`, `Root`, `Codec`, `read`, `referenced`, `ckpt_of`/`root_of`/`rec_root`, lemma 3 |
| `alloc` | `free_below`, `alloc_writes`, `placement`, lemma 2 |
| `plan` | `Config` (K, cells, blocks, codec), `Plan` and everything derived from it, lemma 8 |
| `machine` | `Slots`, `Phase`, `Machine`, `Step`, `step`, `trace`, `inv` and its parts |
| `proofs` | one lemma per step kind, lemma 4 to 7, the projection to `tardis-slot`'s run model |
| `witness` | concrete image and trace; the negative control for the flush before planning |
| `types` | `BlockNo`, `Retention` |
| `layout` | `Layout`, `BLOCK_BYTES`/`BLOCK_SECTORS`, `block_lba`, `root_slot_bytes`, the space check of `Layout::new` |
| `error` | `EpochError`, `Damage`; `Display` written by hand (no `thiserror` derive: it would need a Verus attribute) |
| `entry` | `enc_entry`/`dec_entry` as specs, `lemma_dec_enc`, `lemma_enc_dec` |
| `image` | `encode_entry`, `decode_entry`, `RootImage::decode`, `Snapshot` |
| `arena` | `arena_of` (the block bytes of a device), `check_geometry`, `read_block` |
| `planner` | `plan_commit` (pure), verified to compute `plan`'s `Plan` (`plan_matches`) |
| `frame` | closed `block_frame`: what one block write may change; `lemma_frame_facts` opens it |
| `steps` | closed phase predicates of a commit (`hyp`, `writing_at`, `stopped`, `written`, `finished`) |
| `commit` | `write_block`, `write_blocks`, `commit_epoch`, `commit_epoch_traced` |
| `recover` | `read_root`, `read_epoch`, `recover_epoch` |
| `refinement` | `refines`, `reachable`, `crash_ok`, lemma 9 `bytes_refine_epochs` |
| `start` | `commit_hyp` where a chain of commits starts: `lemma_blank_hyp`, `lemma_boot_hyp`, `witness_blank_device` |

## Rules specific to this crate

- No trusted item at all: no `assume`, `admit`, `axiom`, `external_body`, and no
  `verifier::` attribute of any kind (not even `opaque`). `scripts/verify.sh` checks this
  crate in strict mode. If a proof seems to need an assumption, stop and report it.
- Never assume, and never let a proof rely on, a hash identifying its value. `read`
  returns the bytes found in the arena; an entry reads back because no step wrote its
  blocks (framing through `dirty` and `referenced`), and the hash check then passes
  because equal values have equal hashes.
- Use `tardis-slot`'s lemmas (`commit_step_recovers`, `recover_is_max`,
  `epochs_monotone`, `ack_implies_durable`) instead of proving slot facts again. The
  slot layer enters only through `commit_outcome`, which is what `commit_post` gives.
- `Step::Start` reads the root from `view` and plans only after its flush succeeded.
  That flush is what makes a retry after a failed commit safe
  (`retry_plans_on_durable`, `witness_flush_is_needed`). Do not split it into "plan" and
  "flush" steps in that order.
- `stores` is ghost history and may be overwritten for an epoch number that never
  reached its commit point (a failed commit's epoch is reused by the retry). Epochs that
  reached it are never reused, because a new epoch is one past the good root's newest.
- `reached` means "became the durable root" (a flush returned after the header write,
  or a crash outcome kept it), not "its header write was issued".

## Things that bite

- `Set` and `Map` are finite in this vstd. `Set::new` returns an `Option`; build sets
  with `filter`, `map`, `flatten`, `insert`, and maps with `Map::new(set, f)`.
- `matches` binds only to the right through `==>` and `&&` in some positions; write
  `x matches Some(g) ==> (P(g) ==> Q(g))` and add parentheses when Verus complains.
- A struct with a private field needs `closed spec fn view` (`Retention`).
- `Root` appears in struct fields (`Plan::good`), so `use crate::root::Root` is an
  ordinary `use` in `plan.rs`; in modules that use it only in spec signatures, guard the
  `use` with `#[cfg(verus_only)]` or the plain build warns.
- Recursive spec functions unfold once by default; concrete computations in `witness`
  use `reveal_with_fuel(free_below, 3)` and `lemma_last_k_insert_top` instead of
  unfolding `last_k` by hand.
- Negative controls: after a proof goes through easily, add `assert(false)` at its end
  and check Verus rejects it. The witness module was checked this way too, which shows
  the witness image is not inconsistent.
- Executable functions whose context holds `inv`, `step` or `refines` unfolded run out
  of solver resources. Keep such predicates `closed` in their own module (`frame`,
  `steps`) and export only the facts a caller needs through lemmas. Lemmas used by
  `commit` export `reachable`, not `step`.
- A `while` loop forgets every fact about the state before it unless the invariant
  repeats it: `s0 == old(dev).view()`, the ghost tuple equal to its destructured parts,
  an `Option` being `None`. Most "postcondition not satisfied" errors after a loop are
  this.
- Prefer a witness lemma (`lemma_entry_has` returns the index) over an `exists` in an
  `ensures`: the trigger chosen for the postcondition rarely matches the one the caller
  needs.
- Ghost parameters of executable functions are written `Ghost(x): Ghost<T>` and ghost
  results bound as `let (r, Ghost(t)) = ...`; a plain `g: Ghost<T>` that is used only
  in specs is an unused variable in the plain build. Types that appear in such
  signatures (`Machine`, `Plan`, `DevState`, `Store`) are ordinary `use`s.
- Some Clippy lints cannot be met in verified code without extra spec work (a closure
  for `map_or`, `Option<&T>` for a root the specs match on). Those few are allowed on
  the function, with a comment saying why.
- Two formatters, as in `tardis-slot`: `verusfmt crates/tardis-epoch/src/*.rs`, then
  `cargo fmt --all`. Never `cargo verus fmt` without paths.

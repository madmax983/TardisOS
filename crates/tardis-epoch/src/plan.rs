//! The plan of a commit (proof order, lemma 8, at the abstract level).
//!
//! The delta, the new entry, the new root and the block writes are pure functions of
//! the good root, the epoch resumed from, its store and the new store.
//!
//! Steps 3 to 5 of the commit protocol (ADR 0002) compute the plan; nothing in it is
//! chosen. The byte-level entry codec, the other half of lemma 8, is the next build
//! step's.
use vstd::prelude::*;

#[cfg(verus_only)]
use crate::alloc::{alloc_is_free_and_total, alloc_writes, placement};
#[cfg(verus_only)]
use crate::delta::delta_of;
#[cfg(verus_only)]
use crate::retain::retain;
#[cfg(verus_only)]
use crate::root::{
    cell_ref, ckpt_of, codec_inverts, keyed, lemma_root_decodes, newest, root_of, Entry,
};
use crate::root::{Codec, Root};
use tardis_slot::algebra::{CellId, Store};
#[cfg(verus_only)]
use tardis_slot::algebra::{Delta, Value};
#[cfg(verus_only)]
use tardis_slot::model::Checkpoint;

verus! {

/// The fixed parameters of an image: K, the cells of the store, the arena size in
/// blocks, and the entry codec.
pub struct Config {
    /// How many epochs a root retains.
    pub k: nat,
    /// The cell ids of every store, fixed for the life of the image.
    pub cells: Set<CellId>,
    /// The number of blocks in the arena.
    pub blocks: nat,
    /// The encoding of entries in the checkpoint of a root.
    pub codec: Codec,
}

impl Config {
    /// The geometry check: at least one epoch retained, and an arena of at least
    /// `(K + 1) * S` blocks for `S` cells.
    pub open spec fn wf(self) -> bool {
        &&& self.k >= 1
        &&& self.blocks >= (self.k + 1) * self.cells.len()
    }
}

/// The inputs of a commit: the good root it plans on (`None` on a device with no valid
/// checkpoint), the epoch the task resumed from (0 when there was none), that epoch's
/// store, and the new store.
pub struct Plan {
    /// The root recovery returns at the start of the commit, made durable by step 2.
    pub good: Option<Root>,
    /// The epoch the task resumed from: the newest, or the one the boot named.
    pub resumed: nat,
    /// The store of the resumed epoch; the empty store when there is none.
    pub base: Store,
    /// The store to commit.
    pub store: Store,
}

impl Plan {
    /// The good root, or the empty root when there is none.
    pub open spec fn good_root(self) -> Root {
        match self.good {
            Some(r) => r,
            None => Root { entries: Map::empty() },
        }
    }

    /// The new epoch: one past the newest of the good root, 1 on a blank device.
    pub open spec fn epoch(self) -> nat {
        match self.good {
            Some(r) => newest(r) + 1,
            None => 1,
        }
    }

    /// The cells that changed since the resumed epoch.
    pub open spec fn delta(self) -> Delta {
        delta_of(self.base, self.store)
    }

    /// The block writes of the commit, in ascending cell id order.
    pub open spec fn writes(self, cfg: Config) -> Seq<(nat, Value)> {
        alloc_writes(self.good_root(), self.delta(), cfg.blocks)
    }

    /// The new entry: changed cells in their new blocks, the others shared with the
    /// resumed epoch.
    pub open spec fn entry(self, cfg: Config) -> Entry {
        Entry {
            epoch: self.epoch(),
            parent: self.resumed,
            cells: Map::new(
                self.store.dom(),
                |c: CellId|
                    if self.delta().dom().contains(c) {
                        cell_ref(
                            self.store[c],
                            placement(self.good_root(), self.delta(), cfg.blocks, c),
                        )
                    } else {
                        self.good_root().entries[self.resumed].cells[c]
                    },
            ),
        }
    }

    /// The epochs of the new root: the retention policy applied to the good root's.
    pub open spec fn kept(self, cfg: Config) -> Set<nat> {
        retain(cfg.k, self.good_root().entries.dom(), self.epoch())
    }

    /// The new root: the entries of the good root that the policy keeps, and the new
    /// entry.
    pub open spec fn root(self, cfg: Config) -> Root {
        Root {
            entries: Map::new(
                self.kept(cfg),
                |ep: nat|
                    if ep == self.epoch() {
                        self.entry(cfg)
                    } else {
                        self.good_root().entries[ep]
                    },
            ),
        }
    }

    /// The checkpoint the slot commit writes.
    pub open spec fn checkpoint(self, cfg: Config) -> Checkpoint {
        ckpt_of(cfg.codec, self.root(cfg))
    }
}

/// Lemma 8, `root_canonical`, at the abstract level.
///
/// The new epoch, the delta, the new root, the block writes and the checkpoint are
/// functions of the good root, the epoch resumed from, its store and the new store:
/// two commits that agree on those agree on all of them, whatever else differs (the
/// arena's free blocks, stale bytes of abandoned commits, pending writes). When the
/// codec inverts on the new root, the checkpoint decodes back to exactly that root.
/// That the store of the resumed epoch is itself what the live image reads is
/// `proofs::lemma_base_is_live`.
pub proof fn root_canonical(cfg: Config, p1: Plan, p2: Plan)
    requires
        p1.good == p2.good,
        p1.resumed == p2.resumed,
        p1.base == p2.base,
        p1.store == p2.store,
    ensures
        p1.epoch() == p2.epoch(),
        p1.delta() == p2.delta(),
        p1.root(cfg) == p2.root(cfg),
        p1.writes(cfg) == p2.writes(cfg),
        p1.checkpoint(cfg) == p2.checkpoint(cfg),
        codec_inverts(cfg.codec, p1.root(cfg)) && keyed(p1.root(cfg)) && p1.root(
            cfg,
        ).entries.dom().len() > 0 ==> root_of(cfg.codec, p1.checkpoint(cfg)) == Some(p1.root(cfg)),
{
    assert(p1 == p2);
    if codec_inverts(cfg.codec, p1.root(cfg)) && keyed(p1.root(cfg)) && p1.root(
        cfg,
    ).entries.dom().len() > 0 {
        lemma_root_decodes(cfg.codec, p1.root(cfg));
    }
}

/// J5 for a plan: the delta of a store with the image's cells fits the free blocks of
/// a good root of at most K entries over the same cells, in an accepted geometry.
pub proof fn lemma_plan_fits(cfg: Config, p: Plan)
    requires
        cfg.wf(),
        p.store.dom() == cfg.cells,
        p.good_root().entries.dom().len() <= cfg.k,
        forall|ep: nat| #[trigger]
            p.good_root().entries.dom().contains(ep) ==> p.good_root().entries[ep].cells.dom()
                == cfg.cells,
    ensures
        crate::alloc::alloc_fits(p.good_root(), p.delta(), cfg.blocks),
{
    vstd::set_lib::lemma_len_subset(p.delta().dom(), cfg.cells);
    alloc_is_free_and_total(p.good_root(), p.delta(), cfg.blocks, cfg.k, cfg.cells.len());
}

} // verus!

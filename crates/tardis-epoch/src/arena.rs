//! The arena on the device: which bytes a block is, the abstract arena a device image
//! holds, and reading a block.
//!
//! Block `b` is the `BLOCK_SECTORS` sectors from LBA `layout.block_lba(b)`. The
//! abstract arena of a device image (`arena_of`) is the sequence of its blocks' bytes,
//! one value per block; sectors after the last whole block are not part of it.
use heap::vec::Vec;
use vstd::prelude::*;

use crate::error::EpochError;
use crate::layout::{Layout, BLOCK_SECTORS};
#[cfg(verus_only)]
use crate::layout::{LayoutView, MAX_SECTORS};
#[cfg(verus_only)]
use tardis_slot::algebra::Value;
#[cfg(verus_only)]
use tardis_slot::axioms::{sector, DevState};
use tardis_slot::{BlockDevice, Lba};

verus! {

/// The bytes of block `b` in the device image `dev`.
pub open spec fn block_bytes(dev: Seq<u8>, l: LayoutView, b: nat) -> Value {
    dev.subrange((l.block_lba(b) * 512) as int, (l.block_lba(b) * 512 + 4096) as int)
}

/// The abstract arena a device image holds: one value per block.
pub open spec fn arena_of(dev: Seq<u8>, l: LayoutView) -> Seq<Value> {
    Seq::new(l.blocks, |b: int| block_bytes(dev, l, b as nat))
}

/// Whether the device state has the layout's geometry: its slots are the layout's and
/// its arena holds the layout's blocks.
pub open spec fn dev_fits(s: DevState, l: LayoutView) -> bool {
    &&& s.wf()
    &&& l.wf()
    &&& s.slot_sectors == l.slot_sectors
    &&& s.arena_sectors >= BLOCK_SECTORS as nat * l.blocks
}

/// Sector `k` of block `b` is bytes `512 k .. 512 k + 512` of the block.
pub proof fn lemma_block_sector(dev: Seq<u8>, l: LayoutView, b: nat, k: nat)
    requires
        k < 8,
        dev.len() >= (l.block_lba(b) + 8) * 512,
    ensures
        sector(dev, l.block_lba(b) + k) == block_bytes(dev, l, b).subrange(
            (512 * k) as int,
            (512 * k + 512) as int,
        ),
{
    assert(sector(dev, l.block_lba(b) + k) =~= block_bytes(dev, l, b).subrange(
        (512 * k) as int,
        (512 * k + 512) as int,
    ));
}

/// Two images whose sectors of block `b` agree have the same block `b`.
pub proof fn lemma_block_by_sectors(x: Seq<u8>, y: Seq<u8>, l: LayoutView, b: nat)
    requires
        x.len() >= (l.block_lba(b) + 8) * 512,
        y.len() >= (l.block_lba(b) + 8) * 512,
        forall|k: nat|
            k < 8 ==> #[trigger] sector(x, l.block_lba(b) + k) == sector(y, l.block_lba(b) + k),
    ensures
        block_bytes(x, l, b) == block_bytes(y, l, b),
{
    let base = l.block_lba(b) * 512;
    assert forall|i: int| 0 <= i < 4096 implies block_bytes(x, l, b)[i] == block_bytes(
        y,
        l,
        b,
    )[i] by {
        let k = (i / 512) as nat;
        let o = i % 512;
        assert(k < 8);
        assert(sector(x, l.block_lba(b) + k) == sector(y, l.block_lba(b) + k));
        assert(sector(x, l.block_lba(b) + k)[o] == x[base + i]);
        assert(sector(y, l.block_lba(b) + k)[o] == y[base + i]);
    }
    assert(block_bytes(x, l, b) =~= block_bytes(y, l, b));
}

/// Checks that the device has the layout's geometry.
///
/// # Errors
///
/// [`EpochError::GeometryMismatch`] when its slot size differs from the layout's or its
/// arena is shorter than the layout's blocks.
pub fn check_geometry<D: BlockDevice>(dev: &D, layout: &Layout) -> (r: Result<(), EpochError>)
    requires
        dev.view().wf(),
        layout@.wf(),
    ensures
        r is Ok ==> dev_fits(dev.view(), layout@),
        r matches Err(e) ==> e == EpochError::GeometryMismatch,
{
    let g = dev.geometry();
    if g.slot_sectors != layout.slot_sectors() || g.arena_sectors / BLOCK_SECTORS
        < layout.blocks() {
        return Err(EpochError::GeometryMismatch);
    }
    Ok(())
}

/// Reads block `b`: what reads return for its sectors, pending writes included.
///
/// # Errors
///
/// [`EpochError::Device`] when a sector read fails.
pub fn read_block<D: BlockDevice>(dev: &mut D, layout: &Layout, b: u64) -> (r: Result<
    Vec<u8>,
    EpochError,
>)
    requires
        dev_fits(old(dev).view(), layout@),
        (b as nat) < layout@.blocks,
    ensures
        final(dev).view() == old(dev).view(),
        r matches Ok(v) ==> v@ == block_bytes(old(dev).view().current, layout@, b as nat),
        r matches Err(e) ==> e is Device,
{
    let ghost l = layout@;
    let ghost cur = dev.view().current;
    proof {
        assert(8 * b <= 8 * l.blocks) by (nonlinear_arith)
            requires
                b < l.blocks,
        ;
        assert(l.block_lba(b as nat) + 8 <= dev.view().sectors()) by (nonlinear_arith)
            requires
                l.block_lba(b as nat) == 2 * l.slot_sectors + 8 * b,
                b + 1 <= l.blocks,
                dev.view().sectors() == 2 * l.slot_sectors + dev.view().arena_sectors,
                dev.view().arena_sectors >= 8 * l.blocks,
        ;
        assert(l.block_lba(b as nat) + 8 <= MAX_SECTORS as nat);
    }
    let base = 2 * layout.slot_sectors() + BLOCK_SECTORS * b;
    let mut out: Vec<u8> = Vec::new();
    let mut k: u64 = 0;
    while k < BLOCK_SECTORS
        invariant
            dev.view() == old(dev).view(),
            dev_fits(dev.view(), l),
            cur == dev.view().current,
            base as nat == l.block_lba(b as nat),
            base + 8 <= dev.view().sectors(),
            k <= 8,
            out@ == block_bytes(cur, l, b as nat).subrange(0, 512 * k as int),
        decreases 8 - k,
    {
        let data = match dev.read_sector(Lba(base + k)) {
            Ok(data) => data,
            Err(e) => {
                return Err(EpochError::Device(e));
            },
        };
        let ghost before = out@;
        out.extend_from_slice(data.as_slice());
        proof {
            lemma_block_sector(cur, l, b as nat, k as nat);
            assert(out@ =~= block_bytes(cur, l, b as nat).subrange(0, 512 * (k + 1) as int));
        }
        k += 1;
    }
    proof {
        assert(out@ =~= block_bytes(cur, l, b as nat));
    }
    Ok(out)
}

} // verus!

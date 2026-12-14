//! The block device contract.
//!
//! [`BlockDevice`] is the only thing the slot code knows about storage. Its ghost view
//! is a `DevState`, and the crash model is carried by that view: every write is
//! recorded as pending until a flush returns, and what a crash can leave behind is
//! defined from the pending writes in [`crate::axioms`].
//!
//! Implementations are trusted to meet this contract. The virtio-blk driver in the
//! kernel and the simulated tearing device in the host tests are both written against
//! it.
use vstd::prelude::*;

#[cfg(verus_only)]
use crate::axioms::{after_failed_write, after_flush, after_write, sector, DevState};
use crate::codec::SECTOR_SIZE;
use crate::error::DevError;
use crate::types::{Geometry, Lba};

verus! {

/// A device of 512-byte sectors holding two checkpoint slots and, after them, an arena
/// of `Geometry::arena_sectors` sectors (possibly none). Reads and writes accept any
/// LBA of the device, arena included.
pub trait BlockDevice {
    /// The ghost state of the device: persisted contents, current contents and the
    /// writes still pending.
    spec fn view(&self) -> DevState;

    /// The geometry of the device. It never changes.
    fn geometry(&self) -> (g: Geometry)
        requires
            self.view().wf(),
        ensures
            g.slot_sectors as nat == self.view().slot_sectors,
            g.arena_sectors as nat == self.view().arena_sectors,
    ;

    /// Reads sector `lba`.
    ///
    /// On success the result is the current contents of the sector, including any
    /// write that has not been flushed yet. Reading never changes the device state.
    ///
    /// # Errors
    ///
    /// [`DevError`] when the device cannot read the sector.
    fn read_sector(&mut self, lba: Lba) -> (r: Result<[u8; SECTOR_SIZE], DevError>)
        requires
            old(self).view().wf(),
            (lba.0 as nat) < old(self).view().sectors(),
        ensures
            final(self).view() == old(self).view(),
            r matches Ok(data) ==> data@ == sector(old(self).view().current, lba.0 as nat),
    ;

    /// Writes `data` to sector `lba`.
    ///
    /// On success reads see the new data, and the write is pending: until a later
    /// [`flush`](BlockDevice::flush) returns, a crash may leave the sector with its old
    /// contents, the new data, or damaged bytes. On failure the sector is pending all
    /// the same and reads return some mixture of its old contents and the new data
    /// (for a header sector, a mixture that does not pass the header checks unless it
    /// is one of the two; see trusted assumption 3 in [`crate::axioms`]). No other
    /// sector is affected either way.
    ///
    /// # Errors
    ///
    /// [`DevError`] when the device cannot complete the write.
    fn write_sector(&mut self, lba: Lba, data: &[u8; SECTOR_SIZE]) -> (r: Result<(), DevError>)
        requires
            old(self).view().wf(),
            (lba.0 as nat) < old(self).view().sectors(),
        ensures
            r is Ok ==> final(self).view() == after_write(old(self).view(), lba.0 as nat, data@),
            r is Err ==> after_failed_write(
                old(self).view(),
                final(self).view(),
                lba.0 as nat,
                data@,
            ),
    ;

    /// Makes every write issued so far durable.
    ///
    /// On success the persisted contents equal the current contents and nothing is
    /// pending, so no later crash can undo or damage those writes (trusted assumption 2
    /// in [`crate::axioms`]). On failure the device state is unchanged: the writes
    /// stay pending.
    ///
    /// # Errors
    ///
    /// [`DevError`] when the device cannot confirm that the writes are durable.
    fn flush(&mut self) -> (r: Result<(), DevError>)
        requires
            old(self).view().wf(),
        ensures
            r is Ok ==> final(self).view() == after_flush(old(self).view()),
            r is Err ==> final(self).view() == old(self).view(),
    ;
}

} // verus!

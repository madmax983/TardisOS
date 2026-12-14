//! A simulated block device for crash testing.
//!
//! Writes are buffered until a flush returns. A crash decides the fate of every
//! buffered write independently: kept, dropped, torn at a byte offset, torn over a
//! window of bytes, mixed byte by byte with the old contents, or replaced by garbage. That is the crash model of `tardis_slot::axioms`: only sectors with a
//! write in flight can change, and each ends up old, new or damaged.
//!
//! The device is two slots and then an arena of `arena_sectors` sectors, which may be
//! empty. The crash model covers the arena like any other sector.

use tardis_slot::{BlockDevice, DevError, Geometry, Lba, SlotId};

/// Bytes in a sector.
pub const SECTOR: usize = 512;

/// The contents of one sector.
pub type Sector = [u8; SECTOR];

/// One request the device received, in order of arrival.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    /// `read_sector` of this LBA.
    Read(u64),
    /// `write_sector` of this LBA.
    Write(u64),
    /// `flush`.
    Flush,
}

/// What a crash does to one write that no flush had made durable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fate {
    /// The write reached the medium whole.
    Kept,
    /// The write was lost; the sector keeps its previous contents.
    Dropped,
    /// The first `n` bytes are new, the rest are the previous contents.
    TornPrefix(usize),
    /// The first `n` bytes are the previous contents, the rest are new.
    TornSuffix(usize),
    /// Bytes `from..to` are new, the rest are the previous contents.
    TornWindow(usize, usize),
    /// Every byte is independently new or previous, chosen by this seed.
    Scattered(u64),
    /// The sector holds bytes unrelated to either, generated from this seed.
    Garbage(u64),
}

/// A single injected I/O failure: the n-th request of one kind after the fault is
/// armed (counted from 0) fails once with `DevError::Io`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fault {
    /// Fail the n-th read.
    Read(usize),
    /// Fail the n-th write. The sector is left half written and still pending.
    Write(usize),
    /// Fail the n-th flush. Nothing becomes durable.
    Flush(usize),
}

/// The simulated device. See the module documentation.
#[derive(Clone, Debug)]
pub struct SimDevice {
    slot_sectors: u64,
    arena_sectors: u64,
    persisted: Vec<u8>,
    pending: Vec<(u64, Sector)>,
    ops: Vec<Op>,
    faults: Vec<Fault>,
    reads: usize,
    writes: usize,
    flushes: usize,
    power_budget: Option<usize>,
    dead: bool,
    out_of_range: usize,
}

/// Deterministic filler bytes for `Fate::Garbage` (splitmix64).
pub fn garbage(seed: u64) -> Sector {
    let mut state = seed;
    let mut out = [0u8; SECTOR];
    for chunk in out.chunks_mut(8) {
        state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^= z >> 31;
        chunk.copy_from_slice(&z.to_le_bytes()[..chunk.len()]);
    }
    out
}

fn sector_range(lba: u64) -> std::ops::Range<usize> {
    let start = usize::try_from(lba).unwrap() * SECTOR;
    start..start + SECTOR
}

impl SimDevice {
    /// A device of two slots of `slot_sectors` sectors and no arena, all zero.
    pub fn blank(slot_sectors: u64) -> Self {
        Self::blank_with_arena(slot_sectors, 0)
    }

    /// A device of two slots of `slot_sectors` sectors and an arena of `arena_sectors`
    /// sectors, all zero.
    pub fn blank_with_arena(slot_sectors: u64, arena_sectors: u64) -> Self {
        let bytes = usize::try_from(slot_sectors * 2 + arena_sectors).unwrap() * SECTOR;
        Self::from_image_with_arena(slot_sectors, arena_sectors, vec![0; bytes])
    }

    /// A device of two slots and no arena whose durable contents are `image`.
    pub fn from_image(slot_sectors: u64, image: Vec<u8>) -> Self {
        Self::from_image_with_arena(slot_sectors, 0, image)
    }

    /// A device of two slots and an arena of `arena_sectors` sectors whose durable
    /// contents are `image`.
    pub fn from_image_with_arena(slot_sectors: u64, arena_sectors: u64, image: Vec<u8>) -> Self {
        assert_eq!(
            image.len(),
            usize::try_from(slot_sectors * 2 + arena_sectors).unwrap() * SECTOR
        );
        Self {
            slot_sectors,
            arena_sectors,
            persisted: image,
            pending: Vec::new(),
            ops: Vec::new(),
            faults: Vec::new(),
            reads: 0,
            writes: 0,
            flushes: 0,
            power_budget: None,
            dead: false,
            out_of_range: 0,
        }
    }

    /// Sectors on the device: both slots and the arena.
    pub const fn sectors(&self) -> u64 {
        self.slot_sectors * 2 + self.arena_sectors
    }

    /// The first LBA of the arena, right after slot B.
    pub const fn arena_start(&self) -> u64 {
        self.slot_sectors * 2
    }

    /// The durable contents of the arena.
    pub fn arena_image(&self) -> &[u8] {
        let start = usize::try_from(self.arena_start()).unwrap() * SECTOR;
        &self.persisted[start..]
    }

    /// Bytes in one slot.
    pub fn slot_bytes(&self) -> usize {
        usize::try_from(self.slot_sectors).unwrap() * SECTOR
    }

    /// The first LBA of a slot.
    pub const fn slot_start(&self, slot: SlotId) -> u64 {
        match slot {
            SlotId::A => 0,
            SlotId::B => self.slot_sectors,
        }
    }

    /// The slot an LBA belongs to. Only meaningful for an LBA in a slot.
    pub const fn slot_of(&self, lba: u64) -> SlotId {
        if lba < self.slot_sectors {
            SlotId::A
        } else {
            SlotId::B
        }
    }

    /// The durable contents: what a crash that drops every pending write leaves.
    pub fn image(&self) -> &[u8] {
        &self.persisted
    }

    /// The durable contents of one slot.
    pub fn slot_image(&self, slot: SlotId) -> &[u8] {
        let start = usize::try_from(self.slot_start(slot)).unwrap() * SECTOR;
        &self.persisted[start..start + self.slot_bytes()]
    }

    /// Writes not yet made durable by a flush.
    pub const fn pending_len(&self) -> usize {
        self.pending.len()
    }

    /// Every request received since the device was created or the log was cleared.
    pub fn ops(&self) -> &[Op] {
        &self.ops
    }

    /// Forgets the request log.
    pub fn clear_ops(&mut self) {
        self.ops.clear();
    }

    /// The LBAs written since the log was last cleared, in order.
    pub fn written_lbas(&self) -> Vec<u64> {
        self.ops
            .iter()
            .filter_map(|op| match op {
                Op::Write(lba) => Some(*lba),
                Op::Read(_) | Op::Flush => None,
            })
            .collect()
    }

    /// Writes and flushes received since the log was last cleared.
    pub fn mutation_count(&self) -> usize {
        self.ops
            .iter()
            .filter(|op| !matches!(op, Op::Read(_)))
            .count()
    }

    /// Requests that named a sector outside the device.
    pub const fn out_of_range_requests(&self) -> usize {
        self.out_of_range
    }

    /// Whether the power has been cut.
    pub const fn is_dead(&self) -> bool {
        self.dead
    }

    /// Arms an I/O failure, counting requests from now on: `Fault::Write(0)` fails the
    /// next write.
    pub fn inject(&mut self, fault: Fault) {
        self.faults.push(match fault {
            Fault::Read(n) => Fault::Read(self.reads + n),
            Fault::Write(n) => Fault::Write(self.writes + n),
            Fault::Flush(n) => Fault::Flush(self.flushes + n),
        });
    }

    /// Cuts the power after `n` more writes and flushes have succeeded. The request
    /// after those is in flight when the power goes: a write stays pending, so the
    /// crash may tear it, and a flush makes nothing durable. That request and every
    /// later one fail with `DevError::Io`.
    pub const fn cut_power_after(&mut self, n: usize) {
        self.power_budget = Some(n);
    }

    /// Crashes and reboots: applies a fate to every pending write, in the order the
    /// writes were issued, and returns the healthy device that comes back up.
    ///
    /// Write `i` gets `fates[i % fates.len()]`; with no fates, every write is dropped.
    pub fn crash(mut self, fates: &[Fate]) -> Self {
        let pending = std::mem::take(&mut self.pending);
        for (i, (lba, new)) in pending.into_iter().enumerate() {
            let fate = if fates.is_empty() {
                Fate::Dropped
            } else {
                fates[i % fates.len()]
            };
            let old = &mut self.persisted[sector_range(lba)];
            match fate {
                Fate::Kept => old.copy_from_slice(&new),
                Fate::Dropped => {}
                Fate::TornPrefix(n) => {
                    let n = n.min(SECTOR);
                    old[..n].copy_from_slice(&new[..n]);
                }
                Fate::TornSuffix(n) => {
                    let n = n.min(SECTOR);
                    old[n..].copy_from_slice(&new[n..]);
                }
                Fate::TornWindow(from, to) => {
                    let to = to.min(SECTOR);
                    let from = from.min(to);
                    old[from..to].copy_from_slice(&new[from..to]);
                }
                Fate::Scattered(seed) => {
                    let choice = garbage(seed);
                    for (i, byte) in old.iter_mut().enumerate() {
                        if choice[i] & 1 == 1 {
                            *byte = new[i];
                        }
                    }
                }
                Fate::Garbage(seed) => old.copy_from_slice(&garbage(seed)),
            }
        }
        Self::from_image_with_arena(self.slot_sectors, self.arena_sectors, self.persisted)
    }

    /// A clean power cycle: nothing may be pending.
    pub fn reboot(self) -> Self {
        assert_eq!(
            self.pending_len(),
            0,
            "a clean reboot needs every write flushed"
        );
        self.crash(&[])
    }

    /// Damage from outside: overwrites durable bytes starting at byte `offset`.
    pub fn overwrite(&mut self, offset: usize, bytes: &[u8]) {
        assert!(
            self.pending.is_empty(),
            "damage is applied to a quiescent device"
        );
        self.persisted[offset..offset + bytes.len()].copy_from_slice(bytes);
    }

    /// Damage from outside: flips one bit of the durable contents.
    pub fn flip_bit(&mut self, offset: usize, bit: u8) {
        assert!(
            self.pending.is_empty(),
            "damage is applied to a quiescent device"
        );
        self.persisted[offset] ^= 1 << (bit % 8);
    }

    fn current(&self, lba: u64) -> Sector {
        let mut data = [0u8; SECTOR];
        data.copy_from_slice(&self.persisted[sector_range(lba)]);
        for (pending_lba, pending) in &self.pending {
            if *pending_lba == lba {
                data = *pending;
            }
        }
        data
    }

    const fn check_range(&mut self, lba: Lba) -> Result<(), DevError> {
        if lba.0 < self.sectors() {
            Ok(())
        } else {
            self.out_of_range += 1;
            Err(DevError::OutOfRange(lba))
        }
    }

    fn take_fault(&mut self, fault: Fault) -> bool {
        self.faults
            .iter()
            .position(|f| *f == fault)
            .is_some_and(|i| {
                self.faults.swap_remove(i);
                true
            })
    }

    /// Spends one unit of the power budget. `false` means the power is gone.
    const fn power_holds(&mut self) -> bool {
        match &mut self.power_budget {
            Some(0) => {
                self.dead = true;
                false
            }
            Some(n) => {
                *n -= 1;
                true
            }
            None => true,
        }
    }
}

impl BlockDevice for SimDevice {
    fn geometry(&self) -> Geometry {
        Geometry {
            slot_sectors: self.slot_sectors,
            arena_sectors: self.arena_sectors,
        }
    }

    fn read_sector(&mut self, lba: Lba) -> Result<Sector, DevError> {
        self.ops.push(Op::Read(lba.0));
        if self.dead {
            return Err(DevError::Io);
        }
        self.check_range(lba)?;
        let n = self.reads;
        self.reads += 1;
        if self.take_fault(Fault::Read(n)) {
            return Err(DevError::Io);
        }
        Ok(self.current(lba.0))
    }

    fn write_sector(&mut self, lba: Lba, data: &Sector) -> Result<(), DevError> {
        self.ops.push(Op::Write(lba.0));
        if self.dead {
            return Err(DevError::Io);
        }
        self.check_range(lba)?;
        if !self.power_holds() {
            // In flight when the power went: the crash decides what reached the medium.
            self.pending.push((lba.0, *data));
            return Err(DevError::Io);
        }
        let n = self.writes;
        self.writes += 1;
        if self.take_fault(Fault::Write(n)) {
            // A failed write leaves the sector pending with unknown contents; here,
            // half new and half old.
            let mut half = self.current(lba.0);
            half[..SECTOR / 2].copy_from_slice(&data[..SECTOR / 2]);
            self.pending.push((lba.0, half));
            return Err(DevError::Io);
        }
        self.pending.push((lba.0, *data));
        Ok(())
    }

    fn flush(&mut self) -> Result<(), DevError> {
        self.ops.push(Op::Flush);
        if self.dead || !self.power_holds() {
            return Err(DevError::Io);
        }
        let n = self.flushes;
        self.flushes += 1;
        if self.take_fault(Fault::Flush(n)) {
            return Err(DevError::Io);
        }
        for (lba, data) in std::mem::take(&mut self.pending) {
            self.persisted[sector_range(lba)].copy_from_slice(&data);
        }
        Ok(())
    }
}

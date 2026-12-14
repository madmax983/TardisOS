//! Disk images: creating, inspecting and damaging the two checkpoint slots.
//!
//! An image is a raw file of two slots, A then B, and after them the arena of
//! Milestone 1: blocks of cell values that the roots in the slots refer to. The slot
//! size is fixed (`slot-sectors.txt`, compiled into the kernel); every sector after the
//! two slots is the arena, for the kernel as for the harness. The layout inside a slot
//! comes from `tardis-slot`, so the harness finds headers and payloads with the code the
//! kernel commits with, and never with offsets of its own.
//!
//! Damage is applied to the file while no machine runs. It stands for what the crash
//! model does not cover: bytes that change outside any write.
use std::collections::BTreeSet;
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::ops::Range;
use std::path::{Path, PathBuf};

use anyhow::{bail, ensure, Context, Result};
use tardis_epoch::{
    decode_entry, read_epoch, read_root, BlockNo, EntryImage, EpochError, Layout, Retention,
    Snapshot, BLOCK_SECTORS,
};
use tardis_slot::codec::SECTOR_SIZE;
use tardis_slot::image::decode_header_exec;
use tardis_slot::{
    decode_slot, recover_exec, BlockDevice, CellId, CheckpointImage, DecodeError, DevError, Epoch,
    Geometry, Lba, SlotId,
};

use crate::kill::{Seed, SeededRng};

/// Bytes in one sector, as a file offset.
const SECTOR: u64 = SECTOR_SIZE as u64;

/// Sectors in one slot of the images the harness and `scripts/make-disk.sh` create.
///
/// The number lives in `crates/tardis-harness/slot-sectors.txt`, which the script and
/// the kernel's build read too. The kernel uses slots of this size on every device.
pub const DEFAULT_SLOT_SECTORS: u64 = parse_decimal(include_str!("../slot-sectors.txt"));

/// Sectors of the arena of the images the harness and `scripts/make-disk.sh` create.
///
/// The number lives in `crates/tardis-harness/arena-sectors.txt`: exactly the arena
/// `tardis_epoch::Layout` requires for the default K = 8 and the kernel task's cells,
/// which the kernel's build checks.
pub const DEFAULT_ARENA_SECTORS: u64 = parse_decimal(include_str!("../arena-sectors.txt"));

/// The geometry of the images the harness and `scripts/make-disk.sh` create: two slots
/// and the arena.
pub const DEFAULT_GEOMETRY: Geometry = Geometry {
    slot_sectors: DEFAULT_SLOT_SECTORS,
    arena_sectors: DEFAULT_ARENA_SECTORS,
};

/// Parses the decimal number in a geometry file at compile time. Anything but digits
/// and surrounding white space stops the build.
const fn parse_decimal(text: &str) -> u64 {
    let bytes = text.as_bytes();
    let mut value: u64 = 0;
    let mut digits = 0;
    let mut i = 0;
    while i < bytes.len() {
        let byte = bytes[i];
        if byte.is_ascii_digit() {
            value = value * 10 + (byte - b'0') as u64;
            digits += 1;
        } else {
            assert!(
                byte.is_ascii_whitespace(),
                "a geometry file must hold one decimal number"
            );
        }
        i += 1;
    }
    assert!(
        digits > 0 && value > 0,
        "a geometry file must hold a positive number"
    );
    value
}

/// The geometry of an image file of `len` bytes with slots of `slot_sectors` sectors:
/// the two slots, and every sector after them as the arena.
///
/// # Errors
///
/// When the length is not whole sectors, or shorter than two slots, or the slot size is
/// zero.
pub fn geometry_for_len(len: u64, slot_sectors: u64) -> Result<Geometry> {
    let slots = slot_sectors
        .checked_mul(2 * SECTOR)
        .filter(|bytes| *bytes > 0)
        .with_context(|| format!("{slot_sectors} sectors per slot cannot be addressed"))?;
    ensure!(
        len.is_multiple_of(SECTOR) && len >= slots,
        "an image of {len} bytes is not two slots of {slot_sectors} sectors and an arena of \
         whole 512-byte sectors"
    );
    Ok(Geometry {
        slot_sectors,
        arena_sectors: (len - slots) / SECTOR,
    })
}

/// Bytes of a whole image of this geometry: two slots and the arena.
///
/// # Errors
///
/// When the geometry has no slot sectors or its length overflows.
pub fn image_len(geometry: Geometry) -> Result<u64> {
    let slots = 2 * slot_len(geometry)?;
    geometry
        .arena_sectors
        .checked_mul(SECTOR)
        .and_then(|arena| arena.checked_add(slots))
        .with_context(|| format!("{geometry:?} cannot be addressed"))
}

/// The byte range of the arena in an image of this geometry: everything after slot B.
///
/// # Errors
///
/// When the geometry has no slot sectors or its offsets overflow.
pub fn arena_range(geometry: Geometry) -> Result<Range<u64>> {
    Ok(slot_range(geometry, SlotId::B)?.end..image_len(geometry)?)
}

/// Bytes in one slot.
fn slot_len(geometry: Geometry) -> Result<u64> {
    geometry
        .slot_sectors
        .checked_mul(SECTOR)
        .filter(|len| *len > 0 && len.checked_mul(2).is_some())
        .with_context(|| {
            format!(
                "{} sectors per slot cannot be addressed",
                geometry.slot_sectors
            )
        })
}

/// The byte offsets of `slot` in an image of this geometry.
///
/// # Errors
///
/// When the geometry has no sectors or its offsets overflow.
pub fn slot_range(geometry: Geometry, slot: SlotId) -> Result<Range<u64>> {
    let len = slot_len(geometry)?;
    Ok(match slot {
        SlotId::A => 0..len,
        SlotId::B => len..2 * len,
    })
}

/// What one slot holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SlotState {
    /// A complete checkpoint that recovery accepts.
    Valid {
        /// The epoch of the checkpoint.
        epoch: Epoch,
        /// The length of its payload in bytes.
        payload_len: u64,
    },
    /// Nothing recovery accepts.
    Invalid {
        /// The first check of the decoder that failed.
        reason: DecodeError,
        /// Whether the header sector is all zeros, as on an image that was never
        /// committed to and during a commit before its header write.
        header_is_zero: bool,
    },
}

impl SlotState {
    /// The epoch of a valid slot.
    #[must_use]
    pub const fn epoch(&self) -> Option<Epoch> {
        match self {
            Self::Valid { epoch, .. } => Some(*epoch),
            Self::Invalid { .. } => None,
        }
    }
}

/// What the two slots of an image hold.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DiskReport {
    /// Slot A.
    pub a: SlotState,
    /// Slot B.
    pub b: SlotState,
}

impl DiskReport {
    /// The state of `slot`.
    #[must_use]
    pub const fn state(&self, slot: SlotId) -> SlotState {
        match slot {
            SlotId::A => self.a,
            SlotId::B => self.b,
        }
    }

    /// The slot recovery chooses: the valid one with the higher epoch, slot A on a tie.
    #[must_use]
    pub fn newer(&self) -> Option<SlotId> {
        match (self.a.epoch(), self.b.epoch()) {
            (Some(a), Some(b)) => Some(if a >= b { SlotId::A } else { SlotId::B }),
            (Some(_), None) => Some(SlotId::A),
            (None, Some(_)) => Some(SlotId::B),
            (None, None) => None,
        }
    }

    /// The slot the next commit writes: the one recovery does not choose, slot A when
    /// neither is valid.
    #[must_use]
    pub fn older(&self) -> SlotId {
        self.newer().map_or(SlotId::A, SlotId::other)
    }

    /// Whether both header sectors are all zeros, as on an image that was never
    /// committed to. Headers wiped by damage and a first commit cut before its commit
    /// point look the same; only an image whose every byte is zero is blank.
    #[must_use]
    pub const fn looks_blank(&self) -> bool {
        matches!(
            (self.a, self.b),
            (
                SlotState::Invalid {
                    header_is_zero: true,
                    ..
                },
                SlotState::Invalid {
                    header_is_zero: true,
                    ..
                }
            )
        )
    }
}

/// Decodes the bytes of one slot.
#[must_use]
pub fn inspect_slot(slot: &[u8]) -> SlotState {
    match decode_slot(slot) {
        Ok(image) => SlotState::Valid {
            epoch: image.epoch,
            payload_len: header_payload_len(slot).unwrap_or(0),
        },
        Err(reason) => SlotState::Invalid {
            reason,
            header_is_zero: slot.len() >= SECTOR_SIZE
                && slot[..SECTOR_SIZE].iter().all(|b| *b == 0),
        },
    }
}

/// The payload length in a header sector that passes the header checks.
fn header_payload_len(slot: &[u8]) -> Option<u64> {
    let header = slot.get(..SECTOR_SIZE)?;
    decode_header_exec(header).ok().map(|h| h.payload_len)
}

/// Decodes both slots of a whole image.
///
/// # Errors
///
/// When `bytes` is not an image of `geometry`.
pub fn inspect_bytes(bytes: &[u8], geometry: Geometry) -> Result<DiskReport> {
    let len = usize::try_from(slot_len(geometry)?).context("slot too large for this host")?;
    let total = image_len(geometry)?;
    ensure!(
        bytes.len() as u64 == total,
        "image is {} bytes, the geometry needs {total}",
        bytes.len(),
    );
    Ok(DiskReport {
        a: inspect_slot(&bytes[..len]),
        b: inspect_slot(&bytes[len..2 * len]),
    })
}

/// A part of a slot to damage.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Region {
    /// The header sector.
    Header,
    /// The payload bytes the header announces. The header must pass the header checks,
    /// and the payload must not be empty.
    Payload,
    /// `count` sectors starting at sector `first` of the slot; sector 0 is the header.
    Sectors {
        /// The first sector, counted from the start of the slot.
        first: u64,
        /// How many sectors.
        count: u64,
    },
    /// `len` bytes starting `offset` bytes into the slot.
    Bytes {
        /// The first byte, counted from the start of the slot.
        offset: u64,
        /// How many bytes.
        len: u64,
    },
    /// Every byte of the slot.
    Whole,
}

/// The byte range of `region` inside the slot whose bytes are `slot`.
///
/// # Errors
///
/// When the region is empty or reaches past the slot, and for [`Region::Payload`] when
/// the header does not announce a payload.
pub fn resolve_region(slot: &[u8], region: Region) -> Result<Range<usize>> {
    let (start, len) = match region {
        Region::Header => (0, SECTOR),
        Region::Payload => {
            let len = header_payload_len(slot).context(
                "the header does not pass the header checks, so it announces no payload",
            )?;
            (SECTOR, len)
        }
        Region::Sectors { first, count } => (
            first
                .checked_mul(SECTOR)
                .context("sector offset overflows")?,
            count
                .checked_mul(SECTOR)
                .context("sector count overflows")?,
        ),
        Region::Bytes { offset, len } => (offset, len),
        Region::Whole => (0, slot.len() as u64),
    };
    let end = start.checked_add(len).context("region end overflows")?;
    ensure!(len > 0, "{region:?} is empty");
    ensure!(
        end <= slot.len() as u64,
        "{region:?} reaches byte {end} of a slot of {} bytes",
        slot.len()
    );
    Ok(usize::try_from(start)?..usize::try_from(end)?)
}

/// How bytes are damaged.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Damage {
    /// Invert every bit. Every byte changes.
    Flip,
    /// Overwrite with zeros. Bytes that were zero do not change.
    Zero,
    /// Overwrite with one value. Bytes that held it do not change.
    Fill(u8),
    /// Exclusive-or with non-zero pseudo-random bytes. Every byte changes.
    Noise(Seed),
}

/// Damages `bytes` in place.
pub fn apply_damage(bytes: &mut [u8], damage: Damage) {
    match damage {
        Damage::Flip => bytes.iter_mut().for_each(|b| *b = !*b),
        Damage::Zero => bytes.fill(0),
        Damage::Fill(value) => bytes.fill(value),
        Damage::Noise(seed) => {
            let mut rng = SeededRng::new(seed);
            for byte in bytes {
                // 1..=255, so the exclusive-or always changes the byte.
                let mask = u8::try_from(1 + rng.up_to(254)).unwrap_or(u8::MAX);
                *byte ^= mask;
            }
        }
    }
}

/// BLAKE3 digests of the two slots of an image, in hexadecimal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SlotDigests {
    /// The digest of every byte of slot A.
    pub a: String,
    /// The digest of every byte of slot B.
    pub b: String,
}

/// A raw disk image file of two slots and an arena.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiskImage {
    path: PathBuf,
    geometry: Geometry,
}

impl DiskImage {
    /// Creates an image of zeros, replacing any file at `path`.
    ///
    /// # Errors
    ///
    /// When the geometry cannot be addressed or the file cannot be written.
    pub fn create_blank(path: impl Into<PathBuf>, geometry: Geometry) -> Result<Self> {
        let path = path.into();
        let len = image_len(geometry)?;
        let file = File::create(&path).with_context(|| format!("creating {}", path.display()))?;
        file.set_len(len)
            .and_then(|()| file.sync_all())
            .with_context(|| format!("sizing {}", path.display()))?;
        Ok(Self { path, geometry })
    }

    /// Opens an existing image with slots of [`DEFAULT_SLOT_SECTORS`]; its arena is the
    /// rest of the file.
    ///
    /// # Errors
    ///
    /// When the file cannot be read or is not two such slots and whole sectors.
    pub fn open(path: impl Into<PathBuf>) -> Result<Self> {
        Self::open_with_slot_sectors(path, DEFAULT_SLOT_SECTORS)
    }

    /// Opens an existing image with slots of `slot_sectors` sectors; its arena is the
    /// rest of the file.
    ///
    /// # Errors
    ///
    /// When the file cannot be read or is not two such slots and whole sectors.
    pub fn open_with_slot_sectors(path: impl Into<PathBuf>, slot_sectors: u64) -> Result<Self> {
        let path = path.into();
        let len = std::fs::metadata(&path)
            .with_context(|| format!("reading {}", path.display()))?
            .len();
        let geometry =
            geometry_for_len(len, slot_sectors).with_context(|| path.display().to_string())?;
        Ok(Self { path, geometry })
    }

    /// The file.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The geometry.
    #[must_use]
    pub const fn geometry(&self) -> Geometry {
        self.geometry
    }

    /// Every byte of the image.
    ///
    /// # Errors
    ///
    /// When the file cannot be read or its length changed since it was opened.
    pub fn read_bytes(&self) -> Result<Vec<u8>> {
        let bytes = std::fs::read(&self.path)
            .with_context(|| format!("reading {}", self.path.display()))?;
        ensure!(
            bytes.len() as u64 == image_len(self.geometry)?,
            "{} changed length to {} bytes",
            self.path.display(),
            bytes.len()
        );
        Ok(bytes)
    }

    /// Every byte of one slot.
    ///
    /// # Errors
    ///
    /// When the file cannot be read.
    pub fn read_slot(&self, slot: SlotId) -> Result<Vec<u8>> {
        let range = slot_range(self.geometry, slot)?;
        let mut bytes = self.read_bytes()?;
        bytes.truncate(usize::try_from(range.end)?);
        Ok(bytes.split_off(usize::try_from(range.start)?))
    }

    /// Decodes both slots.
    ///
    /// # Errors
    ///
    /// When the file cannot be read.
    pub fn inspect(&self) -> Result<DiskReport> {
        inspect_bytes(&self.read_bytes()?, self.geometry)
    }

    /// Runs the kernel's recovery, `recover_exec`, on the file.
    ///
    /// # Errors
    ///
    /// When the file cannot be read.
    pub fn recover(&self) -> Result<Option<(SlotId, CheckpointImage)>> {
        let mut device =
            FileDevice::open_with_slot_sectors(&self.path, self.geometry.slot_sectors)?;
        recover_exec(&mut device).with_context(|| format!("recovering {}", self.path.display()))
    }

    /// The entries of the recovered root, oldest first.
    ///
    /// `None` when no slot holds a valid checkpoint. An empty list when the checkpoint is
    /// not a root: no cell is the encoding of an entry. The entries are decoded with
    /// `tardis-epoch`'s codec, the one the kernel commits with.
    ///
    /// # Errors
    ///
    /// When the file cannot be read, and when some cells of the checkpoint are entries
    /// and others are not.
    pub fn root_entries(&self) -> Result<Option<Vec<EntryImage>>> {
        self.recover()?
            .map(|(_, checkpoint)| entries_of(&checkpoint))
            .transpose()
            .with_context(|| self.path.display().to_string())
    }

    /// The arena blocks the recovered root refers to, from every entry it retains.
    ///
    /// `None` when no slot holds a valid checkpoint; the empty set when the checkpoint is
    /// not a root (see [`root_entries`](Self::root_entries)).
    ///
    /// # Errors
    ///
    /// As [`root_entries`](Self::root_entries).
    pub fn root_blocks(&self) -> Result<Option<BTreeSet<BlockNo>>> {
        Ok(self.root_entries()?.map(|entries| blocks_of(&entries)))
    }

    /// Reads every epoch the recovered root retains back from the arena, as recovery
    /// does: each block is checked against the length and hash in its entry. Oldest
    /// first; the inner `Err` is the [`EpochError`] of an epoch that does not read back
    /// (`EpochError::Damaged` names the block).
    ///
    /// `None` when no slot holds a valid checkpoint. The layout is the one a kernel
    /// with `retention` and the root's cells uses.
    ///
    /// # Errors
    ///
    /// When the file cannot be read, the root holds no entry, or the layout of
    /// `retention` and the root's cells does not accept the image.
    pub fn read_back(&self, retention: Retention) -> Result<Option<Vec<ReadBack>>> {
        let Some(entries) = self.root_entries()? else {
            return Ok(None);
        };
        let first = entries
            .first()
            .with_context(|| format!("{}: the checkpoint is not a root", self.path.display()))?;
        let cells: Vec<CellId> = first.cells.iter().map(|(id, _)| *id).collect();
        let layout = Layout::new(self.geometry, retention, cells)
            .map_err(|error| anyhow::anyhow!("{}: the layout: {error}", self.path.display()))?;
        let mut device =
            FileDevice::open_with_slot_sectors(&self.path, self.geometry.slot_sectors)?;
        let root = read_root(&mut device, &layout)
            .map_err(|error| anyhow::anyhow!("{}: the root: {error}", self.path.display()))?
            .with_context(|| format!("{}: the root is gone", self.path.display()))?;
        Ok(Some(
            entries
                .iter()
                .map(|entry| ReadBack {
                    epoch: entry.epoch,
                    store: read_epoch(&mut device, &layout, &root, entry.epoch),
                })
                .collect(),
        ))
    }

    /// Damages one arena block: its eight sectors. Returns the byte range of the file
    /// that was overwritten.
    ///
    /// # Errors
    ///
    /// When the block is outside the arena or the file cannot be read or written.
    pub fn corrupt_block(&self, block: BlockNo, damage: Damage) -> Result<Range<u64>> {
        let arena = arena_range(self.geometry)?;
        let block_bytes = BLOCK_SECTORS * SECTOR;
        let start = block
            .0
            .checked_mul(block_bytes)
            .and_then(|offset| offset.checked_add(arena.start))
            .context("the block's offset overflows")?;
        let end = start
            .checked_add(block_bytes)
            .filter(|end| *end <= arena.end)
            .with_context(|| format!("block {} is outside the arena", block.0))?;
        let mut bytes = self.read_bytes()?;
        let range = usize::try_from(start)?..usize::try_from(end)?;
        apply_damage(&mut bytes[range.clone()], damage);
        let mut file = OpenOptions::new()
            .write(true)
            .open(&self.path)
            .with_context(|| format!("opening {} for writing", self.path.display()))?;
        file.seek(SeekFrom::Start(start))
            .and_then(|_| file.write_all(&bytes[range]))
            .and_then(|()| file.sync_all())
            .with_context(|| format!("writing {}", self.path.display()))?;
        Ok(start..end)
    }

    /// The BLAKE3 digest of the live image: both slots, then every arena block that
    /// the root of either valid slot refers to, in ascending block order.
    ///
    /// This is what the determinism claim of Milestone 1 is about. Free blocks may hold
    /// stale bytes of abandoned commits and are left out.
    ///
    /// # Errors
    ///
    /// When the file cannot be read, or a slot holds a checkpoint that is partly a root.
    pub fn live_digest(&self) -> Result<String> {
        let bytes = self.read_bytes()?;
        let mut blocks = BTreeSet::new();
        let mut hasher = blake3::Hasher::new();
        for slot in [SlotId::A, SlotId::B] {
            let range = slot_range(self.geometry, slot)?;
            let part = &bytes[usize::try_from(range.start)?..usize::try_from(range.end)?];
            hasher.update(part);
            if let Ok(checkpoint) = decode_slot(part) {
                blocks.extend(blocks_of(&entries_of(&checkpoint)?));
            }
        }
        let arena = arena_range(self.geometry)?;
        let block_bytes = BLOCK_SECTORS * SECTOR;
        for block in blocks {
            let start = block
                .0
                .checked_mul(block_bytes)
                .and_then(|offset| offset.checked_add(arena.start))
                .context("a block offset overflows")?;
            let range = usize::try_from(start)?..usize::try_from(start + block_bytes)?;
            let part = bytes
                .get(range)
                .with_context(|| format!("block {} is outside the image", block.0))?;
            hasher.update(part);
        }
        Ok(hasher.finalize().to_hex().to_string())
    }

    /// Damages a region of one slot and returns the byte range of the file that was
    /// overwritten.
    ///
    /// # Errors
    ///
    /// When the region does not resolve (see [`resolve_region`]) or the file cannot be
    /// read or written.
    pub fn corrupt(&self, slot: SlotId, region: Region, damage: Damage) -> Result<Range<u64>> {
        let mut bytes = self.read_slot(slot)?;
        let range = resolve_region(&bytes, region)?;
        apply_damage(&mut bytes[range.clone()], damage);
        let start = slot_range(self.geometry, slot)?.start + range.start as u64;
        let mut file = OpenOptions::new()
            .write(true)
            .open(&self.path)
            .with_context(|| format!("opening {} for writing", self.path.display()))?;
        file.seek(SeekFrom::Start(start))
            .and_then(|_| file.write_all(&bytes[range.clone()]))
            .and_then(|()| file.sync_all())
            .with_context(|| format!("writing {}", self.path.display()))?;
        Ok(start..start + range.len() as u64)
    }

    /// Copies the image to `dest`, replacing any file there.
    ///
    /// # Errors
    ///
    /// When the copy fails.
    pub fn copy_to(&self, dest: impl Into<PathBuf>) -> Result<Self> {
        let dest = dest.into();
        std::fs::copy(&self.path, &dest)
            .with_context(|| format!("copying {} to {}", self.path.display(), dest.display()))?;
        Ok(Self {
            path: dest,
            geometry: self.geometry,
        })
    }

    /// The digests of the two slots.
    ///
    /// A root holds the hash of every block it refers to, so equal slots mean equal
    /// live images; the arena's free blocks may hold stale bytes and are not digested.
    ///
    /// # Errors
    ///
    /// When the file cannot be read.
    pub fn digests(&self) -> Result<SlotDigests> {
        let bytes = self.read_bytes()?;
        let digest = |slot| -> Result<String> {
            let range = slot_range(self.geometry, slot)?;
            let part = bytes
                .get(usize::try_from(range.start)?..usize::try_from(range.end)?)
                .context("the image is shorter than its slots")?;
            Ok(blake3::hash(part).to_hex().to_string())
        };
        Ok(SlotDigests {
            a: digest(SlotId::A)?,
            b: digest(SlotId::B)?,
        })
    }
}

/// An image file as the block device of `tardis-slot`: two slots and the arena.
///
/// Writes go to the file at once and a flush is `fdatasync`, which is what QEMU does
/// with a raw image under `cache=writethrough`.
#[derive(Debug)]
pub struct FileDevice {
    file: File,
    geometry: Geometry,
}

impl FileDevice {
    /// Opens an image with slots of [`DEFAULT_SLOT_SECTORS`] for reading and writing.
    ///
    /// # Errors
    ///
    /// When the file cannot be opened or is not two such slots and whole sectors.
    pub fn open(path: &Path) -> Result<Self> {
        Self::open_with_slot_sectors(path, DEFAULT_SLOT_SECTORS)
    }

    /// Opens an image with slots of `slot_sectors` sectors for reading and writing.
    ///
    /// # Errors
    ///
    /// When the file cannot be opened or is not two such slots and whole sectors.
    pub fn open_with_slot_sectors(path: &Path, slot_sectors: u64) -> Result<Self> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(path)
            .with_context(|| format!("opening {}", path.display()))?;
        let len = file
            .metadata()
            .with_context(|| format!("reading {}", path.display()))?
            .len();
        let geometry =
            geometry_for_len(len, slot_sectors).with_context(|| path.display().to_string())?;
        Ok(Self { file, geometry })
    }

    /// The file offset of a sector of the device.
    const fn offset(&self, lba: Lba) -> Result<u64, DevError> {
        let slots = self.geometry.slot_sectors.saturating_mul(2);
        if lba.0 < slots.saturating_add(self.geometry.arena_sectors) {
            Ok(lba.0 * SECTOR)
        } else {
            Err(DevError::OutOfRange(lba))
        }
    }
}

impl BlockDevice for FileDevice {
    fn geometry(&self) -> Geometry {
        self.geometry
    }

    fn read_sector(&mut self, lba: Lba) -> Result<[u8; SECTOR_SIZE], DevError> {
        let offset = self.offset(lba)?;
        let mut sector = [0; SECTOR_SIZE];
        self.file
            .seek(SeekFrom::Start(offset))
            .and_then(|_| self.file.read_exact(&mut sector))
            .map_err(|_| DevError::Io)?;
        Ok(sector)
    }

    fn write_sector(&mut self, lba: Lba, data: &[u8; SECTOR_SIZE]) -> Result<(), DevError> {
        let offset = self.offset(lba)?;
        self.file
            .seek(SeekFrom::Start(offset))
            .and_then(|_| self.file.write_all(data))
            .map_err(|_| DevError::Io)
    }

    fn flush(&mut self) -> Result<(), DevError> {
        self.file.sync_data().map_err(|_| DevError::Io)
    }
}

/// Fails unless `image` holds no valid checkpoint. For tests that need a proof that a
/// kill landed before the first commit point.
///
/// # Errors
///
/// When either slot is valid or the file cannot be read.
pub fn ensure_no_checkpoint(image: &DiskImage) -> Result<()> {
    if let Some((slot, checkpoint)) = image.recover()? {
        bail!(
            "slot {slot:?} of {} holds epoch {}",
            image.path().display(),
            checkpoint.epoch
        );
    }
    Ok(())
}

/// One epoch of a root read back from the arena ([`DiskImage::read_back`]).
#[derive(Debug)]
pub struct ReadBack {
    /// The retained epoch.
    pub epoch: Epoch,
    /// Its store, or why it does not read back.
    pub store: Result<Snapshot, EpochError>,
}

/// The entries of a checkpoint that is a root, in cell order (oldest first). The empty
/// list when no cell is an entry, as for a checkpoint of Milestone 0.
///
/// # Errors
///
/// When some cells are entries and others are not.
pub fn entries_of(checkpoint: &CheckpointImage) -> Result<Vec<EntryImage>> {
    let entries: Vec<_> = checkpoint
        .cells
        .iter()
        .filter_map(|(_, value)| decode_entry(value))
        .collect();
    ensure!(
        entries.is_empty() || entries.len() == checkpoint.cells.len(),
        "{} of the {} cells of the checkpoint are entries; a root holds entries only",
        entries.len(),
        checkpoint.cells.len()
    );
    Ok(entries)
}

/// Every arena block the entries refer to.
#[must_use]
pub fn blocks_of(entries: &[EntryImage]) -> BTreeSet<BlockNo> {
    entries
        .iter()
        .flat_map(|entry| entry.cells.iter().map(|(_, reference)| reference.block))
        .collect()
}

/// The arena blocks whose bytes differ between two images of `geometry`.
///
/// # Errors
///
/// When either is not an image of `geometry`.
pub fn changed_blocks(
    before: &[u8],
    after: &[u8],
    geometry: Geometry,
) -> Result<BTreeSet<BlockNo>> {
    let total = image_len(geometry)?;
    ensure!(
        before.len() as u64 == total && after.len() as u64 == total,
        "the images are {} and {} bytes, the geometry needs {total}",
        before.len(),
        after.len()
    );
    let arena = arena_range(geometry)?;
    let start = usize::try_from(arena.start)?;
    let block_bytes = usize::try_from(BLOCK_SECTORS * SECTOR)?;
    Ok(before[start..]
        .chunks(block_bytes)
        .zip(after[start..].chunks(block_bytes))
        .enumerate()
        .filter(|(_, (a, b))| a != b)
        .map(|(index, _)| BlockNo(index as u64))
        .collect())
}

/// The entries of the root that recovery finds in the image `bytes` of `geometry`:
/// `None` without a valid checkpoint, the empty list for a checkpoint that is not a
/// root (see [`entries_of`]).
///
/// # Errors
///
/// When `bytes` is not an image of `geometry`, or the checkpoint is partly a root.
pub fn root_entries_in(bytes: &[u8], geometry: Geometry) -> Result<Option<Vec<EntryImage>>> {
    let total = image_len(geometry)?;
    ensure!(
        bytes.len() as u64 == total,
        "image is {} bytes, the geometry needs {total}",
        bytes.len()
    );
    let mut device = BytesDevice { bytes, geometry };
    recover_exec(&mut device)
        .map_err(|error| anyhow::anyhow!("recovering from bytes: {error}"))?
        .map(|(_, checkpoint)| entries_of(&checkpoint))
        .transpose()
}

/// An image in memory as a read-only block device.
struct BytesDevice<'a> {
    bytes: &'a [u8],
    geometry: Geometry,
}

impl BlockDevice for BytesDevice<'_> {
    fn geometry(&self) -> Geometry {
        self.geometry
    }

    fn read_sector(&mut self, lba: Lba) -> Result<[u8; SECTOR_SIZE], DevError> {
        let start = usize::try_from(lba.0)
            .ok()
            .and_then(|lba| lba.checked_mul(SECTOR_SIZE))
            .ok_or(DevError::OutOfRange(lba))?;
        self.bytes
            .get(start..start.saturating_add(SECTOR_SIZE))
            .and_then(|sector| <[u8; SECTOR_SIZE]>::try_from(sector).ok())
            .ok_or(DevError::OutOfRange(lba))
    }

    fn write_sector(&mut self, _lba: Lba, _data: &[u8; SECTOR_SIZE]) -> Result<(), DevError> {
        Err(DevError::Io)
    }

    fn flush(&mut self) -> Result<(), DevError> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;
    use tardis_slot::{commit_exec, encode_checkpoint, CellId};

    use super::*;

    const SMALL: Geometry = Geometry {
        slot_sectors: 8,
        arena_sectors: 16,
    };

    /// Bytes of an image of [`SMALL`].
    const SMALL_LEN: usize = (2 * 8 + 16) * 512;

    fn checkpoint(epoch: u64, value: u64) -> CheckpointImage {
        CheckpointImage {
            epoch: Epoch(epoch),
            cells: vec![(CellId(0), value.to_le_bytes().to_vec())],
        }
    }

    /// A blank image in a temporary directory, with `epochs` commits made to it.
    fn image_with(epochs: u64) -> (tempfile::TempDir, DiskImage) {
        let dir = tempfile::tempdir().unwrap();
        let image = DiskImage::create_blank(dir.path().join("disk.img"), SMALL).unwrap();
        let mut device = FileDevice::open_with_slot_sectors(image.path(), 8).unwrap();
        for epoch in 1..=epochs {
            commit_exec(&mut device, &checkpoint(epoch, epoch * 100)).unwrap();
        }
        (dir, image)
    }

    #[test]
    fn the_default_geometry_comes_from_the_shared_file() {
        assert_eq!(DEFAULT_SLOT_SECTORS, 256);
        assert_eq!(DEFAULT_GEOMETRY.slot_sectors, DEFAULT_SLOT_SECTORS);
        // (K + 1) blocks of 8 sectors for each of the kernel task's 37 cells, K = 8.
        assert_eq!(DEFAULT_ARENA_SECTORS, 9 * 37 * 8);
        assert_eq!(DEFAULT_GEOMETRY.arena_sectors, DEFAULT_ARENA_SECTORS);
        assert_eq!(parse_decimal(" 42\n"), 42);
    }

    #[test]
    fn geometry_follows_the_file_length() {
        assert_eq!(geometry_for_len(SMALL_LEN as u64, 8).unwrap(), SMALL);
        assert_eq!(geometry_for_len(8192, 8).unwrap().arena_sectors, 0);
        assert_eq!(geometry_for_len(8704, 8).unwrap().arena_sectors, 1);
        for bad in [0, 1, 512, 8191, 8193] {
            assert!(geometry_for_len(bad, 8).is_err(), "length {bad}");
        }
        assert!(geometry_for_len(8192, 0).is_err());
        assert!(geometry_for_len(8192, u64::MAX).is_err());
        assert_eq!(image_len(SMALL).unwrap(), SMALL_LEN as u64);
        assert_eq!(arena_range(SMALL).unwrap(), 8192..SMALL_LEN as u64);
        assert!(image_len(Geometry {
            slot_sectors: 8,
            arena_sectors: u64::MAX,
        })
        .is_err());
    }

    #[test]
    fn slots_are_adjacent_and_cover_the_image() {
        assert_eq!(slot_range(SMALL, SlotId::A).unwrap(), 0..4096);
        assert_eq!(slot_range(SMALL, SlotId::B).unwrap(), 4096..8192);
        assert!(slot_range(
            Geometry {
                slot_sectors: 0,
                arena_sectors: 0,
            },
            SlotId::A
        )
        .is_err());
        let huge = Geometry {
            slot_sectors: u64::MAX / 512,
            arena_sectors: 0,
        };
        assert!(slot_range(huge, SlotId::B).is_err());
    }

    #[test]
    fn a_blank_image_is_zeros_and_looks_blank() {
        let (_dir, image) = image_with(0);
        assert_eq!(image.geometry(), SMALL);
        assert_eq!(image.read_bytes().unwrap(), vec![0; SMALL_LEN]);
        let report = image.inspect().unwrap();
        assert!(report.looks_blank());
        assert_eq!(report.newer(), None);
        assert_eq!(report.older(), SlotId::A);
        assert_eq!(report.a.epoch(), None);
        assert!(image.recover().unwrap().is_none());
        ensure_no_checkpoint(&image).unwrap();
    }

    #[test]
    fn commits_alternate_and_the_report_names_the_newer_slot() {
        let (_dir, image) = image_with(1);
        let report = image.inspect().unwrap();
        assert_eq!(
            report.a,
            SlotState::Valid {
                epoch: Epoch(1),
                payload_len: 24
            }
        );
        assert_eq!(report.state(SlotId::A), report.a);
        assert!(!report.looks_blank());
        assert_eq!(
            (report.newer(), report.older()),
            (Some(SlotId::A), SlotId::B)
        );
        assert!(ensure_no_checkpoint(&image).is_err());

        let (_dir, image) = image_with(2);
        let report = image.inspect().unwrap();
        assert_eq!(report.state(SlotId::B).epoch(), Some(Epoch(2)));
        assert_eq!(
            (report.newer(), report.older()),
            (Some(SlotId::B), SlotId::A)
        );
        let (slot, recovered) = image.recover().unwrap().unwrap();
        assert_eq!((slot, recovered), (SlotId::B, checkpoint(2, 200)));

        let (_dir, image) = image_with(3);
        assert_eq!(image.inspect().unwrap().newer(), Some(SlotId::A));
    }

    #[test]
    fn equal_epochs_choose_slot_a() {
        let valid = SlotState::Valid {
            epoch: Epoch(4),
            payload_len: 0,
        };
        let report = DiskReport { a: valid, b: valid };
        assert_eq!(
            (report.newer(), report.older()),
            (Some(SlotId::A), SlotId::B)
        );
    }

    #[test]
    fn the_blocks_of_a_root_are_those_its_entries_name() {
        use tardis_epoch::{encode_entry, BlockRef, EntryImage};

        // A checkpoint that is not a root, and no checkpoint at all.
        let (_dir, image) = image_with(1);
        assert_eq!(image.root_blocks().unwrap(), Some(BTreeSet::new()));
        let (_dir, blank) = image_with(0);
        assert_eq!(blank.root_blocks().unwrap(), None);

        let entry = |epoch: u64, blocks: &[u64]| {
            let cells = blocks
                .iter()
                .zip(0..)
                .map(|(block, id)| {
                    let reference = BlockRef {
                        block: BlockNo(*block),
                        len: 4096,
                        hash: [0; 32],
                    };
                    (CellId(id), reference)
                })
                .collect();
            let image = EntryImage {
                epoch: Epoch(epoch),
                parent: Epoch(epoch - 1),
                cells,
            };
            (CellId(epoch), encode_entry(&image).unwrap())
        };
        let root = CheckpointImage {
            epoch: Epoch(2),
            cells: vec![entry(1, &[0, 1]), entry(2, &[2, 1])],
        };
        let mut device = FileDevice::open_with_slot_sectors(image.path(), 8).unwrap();
        commit_exec(&mut device, &root).unwrap();
        assert_eq!(
            image.root_blocks().unwrap(),
            Some([0, 1, 2].into_iter().map(BlockNo).collect())
        );

        // A checkpoint with an entry and a cell that is not one is neither.
        let mixed = CheckpointImage {
            epoch: Epoch(3),
            cells: vec![entry(1, &[0]), (CellId(9), vec![1, 2, 3])],
        };
        commit_exec(&mut device, &mixed).unwrap();
        assert!(image.root_blocks().is_err());
    }

    #[test]
    fn reading_a_slot_returns_its_bytes() {
        let (_dir, image) = image_with(2);
        let bytes = image.read_bytes().unwrap();
        assert_eq!(image.read_slot(SlotId::A).unwrap(), bytes[..4096]);
        assert_eq!(image.read_slot(SlotId::B).unwrap(), bytes[4096..8192]);
        let encoded = encode_checkpoint(&checkpoint(2, 200)).unwrap();
        assert_eq!(
            image.read_slot(SlotId::B).unwrap()[..encoded.len()],
            encoded
        );
    }

    #[test]
    fn damage_to_the_newer_header_falls_back_to_the_older_slot() {
        let (_dir, image) = image_with(2);
        let before_a = image.read_slot(SlotId::A).unwrap();
        let written = image
            .corrupt(SlotId::B, Region::Header, Damage::Flip)
            .unwrap();
        assert_eq!(written, 4096..4608);
        let report = image.inspect().unwrap();
        assert_eq!(
            report.b,
            SlotState::Invalid {
                reason: DecodeError::BadMagic,
                header_is_zero: false
            }
        );
        assert_eq!(
            (report.newer(), report.older()),
            (Some(SlotId::A), SlotId::B)
        );
        assert_eq!(image.read_slot(SlotId::A).unwrap(), before_a);
        assert_eq!(image.recover().unwrap().unwrap().1, checkpoint(1, 100));
    }

    #[test]
    fn damage_to_the_payload_leaves_a_header_that_passes_its_checks() {
        let (_dir, image) = image_with(2);
        let written = image
            .corrupt(SlotId::B, Region::Payload, Damage::Noise(Seed(3)))
            .unwrap();
        assert_eq!(written, 4608..4632);
        assert_eq!(
            image.inspect().unwrap().b,
            SlotState::Invalid {
                reason: DecodeError::BadPayloadHash,
                header_is_zero: false
            }
        );
    }

    #[test]
    fn damage_to_both_slots_leaves_no_checkpoint_and_no_blank_look() {
        let (_dir, image) = image_with(2);
        image
            .corrupt(SlotId::A, Region::Whole, Damage::Fill(0xa5))
            .unwrap();
        image
            .corrupt(SlotId::B, Region::Header, Damage::Zero)
            .unwrap();
        let report = image.inspect().unwrap();
        assert_eq!(report.newer(), None);
        assert!(!report.looks_blank());
        assert!(matches!(
            report.b,
            SlotState::Invalid {
                header_is_zero: true,
                ..
            }
        ));
        assert!(image.recover().unwrap().is_none());
    }

    #[test]
    fn damage_past_the_payload_changes_nothing_recovery_reads() {
        let (_dir, image) = image_with(2);
        image
            .corrupt(
                SlotId::B,
                Region::Sectors { first: 2, count: 6 },
                Damage::Flip,
            )
            .unwrap();
        assert_eq!(image.inspect().unwrap().newer(), Some(SlotId::B));
    }

    #[test]
    fn regions_resolve_inside_the_slot_or_fail() {
        let (_dir, image) = image_with(1);
        let slot = image.read_slot(SlotId::A).unwrap();
        assert_eq!(resolve_region(&slot, Region::Header).unwrap(), 0..512);
        assert_eq!(resolve_region(&slot, Region::Payload).unwrap(), 512..536);
        assert_eq!(resolve_region(&slot, Region::Whole).unwrap(), 0..4096);
        assert_eq!(
            resolve_region(&slot, Region::Sectors { first: 7, count: 1 }).unwrap(),
            3584..4096
        );
        assert_eq!(
            resolve_region(&slot, Region::Bytes { offset: 10, len: 5 }).unwrap(),
            10..15
        );
        for bad in [
            Region::Sectors { first: 7, count: 2 },
            Region::Sectors { first: 0, count: 0 },
            Region::Sectors {
                first: u64::MAX,
                count: 1,
            },
            Region::Sectors {
                first: 0,
                count: u64::MAX,
            },
            Region::Bytes {
                offset: 4096,
                len: 1,
            },
            Region::Bytes {
                offset: u64::MAX,
                len: 2,
            },
            Region::Bytes { offset: 0, len: 0 },
        ] {
            assert!(resolve_region(&slot, bad).is_err(), "{bad:?}");
        }
        // The other slot is blank: its header announces no payload.
        let blank = image.read_slot(SlotId::B).unwrap();
        assert!(resolve_region(&blank, Region::Payload).is_err());
        assert!(image
            .corrupt(SlotId::B, Region::Payload, Damage::Flip)
            .is_err());
    }

    #[test]
    fn copies_and_digests_follow_the_bytes() {
        let (dir, image) = image_with(2);
        let copy = image.copy_to(dir.path().join("copy.img")).unwrap();
        assert_eq!(copy.geometry(), image.geometry());
        assert_eq!(copy.read_bytes().unwrap(), image.read_bytes().unwrap());
        let digests = image.digests().unwrap();
        assert_eq!(digests, copy.digests().unwrap());
        assert_ne!(digests.a, digests.b);
        assert_eq!(digests.a.len(), 64);
        copy.corrupt(
            SlotId::A,
            Region::Bytes {
                offset: 4000,
                len: 1,
            },
            Damage::Flip,
        )
        .unwrap();
        let changed = copy.digests().unwrap();
        assert_ne!(changed.a, digests.a);
        assert_eq!(changed.b, digests.b);
        assert_eq!(
            DiskImage::open_with_slot_sectors(copy.path(), 8).unwrap(),
            copy
        );
        // A change in the arena leaves the slot digests alone.
        let mut device = FileDevice::open_with_slot_sectors(copy.path(), 8).unwrap();
        device.write_sector(Lba(20), &[9; SECTOR_SIZE]).unwrap();
        assert_eq!(copy.digests().unwrap(), changed);
    }

    #[test]
    fn files_that_are_not_images_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("odd.img");
        assert!(DiskImage::open(&path).is_err());
        assert!(FileDevice::open(&path).is_err());
        std::fs::write(&path, [0; 100]).unwrap();
        assert!(DiskImage::open(&path).is_err());
        assert!(FileDevice::open(&path).is_err());
        assert!(DiskImage::create_blank(
            &path,
            Geometry {
                slot_sectors: 0,
                arena_sectors: 0,
            }
        )
        .is_err());
        assert!(DiskImage::create_blank(dir.path().join("no/such/dir.img"), SMALL).is_err());
        assert!(inspect_bytes(&[0; 100], SMALL).is_err());

        // An image whose file was truncated after it was opened.
        let image = DiskImage::create_blank(dir.path().join("cut.img"), SMALL).unwrap();
        std::fs::write(image.path(), [0; 1024]).unwrap();
        assert!(image.read_bytes().is_err());
        assert!(image.copy_to(dir.path().join("no/such/copy.img")).is_err());
    }

    #[test]
    fn the_file_device_refuses_sectors_outside_the_image() {
        let (_dir, image) = image_with(0);
        let mut device = FileDevice::open_with_slot_sectors(image.path(), 8).unwrap();
        assert_eq!(BlockDevice::geometry(&device), SMALL);
        assert_eq!(
            device.read_sector(Lba(32)),
            Err(DevError::OutOfRange(Lba(32)))
        );
        // The arena is part of the device.
        device.write_sector(Lba(31), &[5; SECTOR_SIZE]).unwrap();
        assert_eq!(device.read_sector(Lba(31)), Ok([5; SECTOR_SIZE]));
        // With the default slot size the small image is too short.
        assert!(FileDevice::open(image.path()).is_err());
        assert!(DiskImage::open(image.path()).is_err());
        assert_eq!(
            device.write_sector(Lba(u64::MAX), &[0; SECTOR_SIZE]),
            Err(DevError::OutOfRange(Lba(u64::MAX)))
        );
        device.write_sector(Lba(15), &[7; SECTOR_SIZE]).unwrap();
        device.flush().unwrap();
        assert_eq!(device.read_sector(Lba(15)), Ok([7; SECTOR_SIZE]));
        assert_eq!(
            image.read_bytes().unwrap()[15 * 512..16 * 512],
            [7; SECTOR_SIZE]
        );
    }

    #[test]
    fn a_short_slot_is_invalid_and_not_blank() {
        assert_eq!(
            inspect_slot(&[0; 10]),
            SlotState::Invalid {
                reason: DecodeError::TooShort,
                header_is_zero: false
            }
        );
    }

    fn damage() -> impl Strategy<Value = Damage> {
        prop_oneof![
            Just(Damage::Flip),
            Just(Damage::Zero),
            any::<u8>().prop_map(Damage::Fill),
            any::<u64>().prop_map(|s| Damage::Noise(Seed(s))),
        ]
    }

    proptest! {
        #[test]
        fn flip_and_noise_change_every_byte(
            bytes in proptest::collection::vec(any::<u8>(), 0..200),
            seed in any::<u64>(),
        ) {
            for damage in [Damage::Flip, Damage::Noise(Seed(seed))] {
                let mut damaged = bytes.clone();
                apply_damage(&mut damaged, damage);
                prop_assert!(damaged.iter().zip(&bytes).all(|(d, b)| d != b));
            }
            let mut filled = bytes;
            apply_damage(&mut filled, Damage::Fill(seed.to_le_bytes()[0]));
            prop_assert!(filled.iter().all(|b| *b == seed.to_le_bytes()[0]));
            apply_damage(&mut filled, Damage::Zero);
            prop_assert!(filled.iter().all(|b| *b == 0));
        }

        /// Damage confined to one slot never changes what the other slot decodes to,
        /// and recovery on the file agrees with the report.
        #[test]
        fn damage_stays_in_its_slot(
            epochs in 0u64..5,
            target_b in any::<bool>(),
            first in 0u64..8,
            count in 1u64..8,
            damage in damage(),
        ) {
            let (_dir, image) = image_with(epochs);
            let (target, other) = if target_b { (SlotId::B, SlotId::A) } else { (SlotId::A, SlotId::B) };
            let before = image.inspect().unwrap();
            let other_bytes = image.read_slot(other).unwrap();
            let count = count.min(8 - first);
            image.corrupt(target, Region::Sectors { first, count }, damage).unwrap();

            let after = image.inspect().unwrap();
            prop_assert_eq!(after.state(other), before.state(other));
            prop_assert_eq!(image.read_slot(other).unwrap(), other_bytes);
            let recovered = image.recover().unwrap();
            prop_assert_eq!(recovered.as_ref().map(|(slot, _)| *slot), after.newer());
            prop_assert_eq!(
                recovered.map(|(_, image)| image.epoch),
                after.newer().and_then(|slot| after.state(slot).epoch())
            );
            // With the other slot valid, the image still recovers.
            if before.state(other).epoch().is_some() {
                prop_assert!(after.newer().is_some());
            }
        }
    }
}

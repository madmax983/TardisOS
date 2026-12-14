//! Recovery at boot, the report that goes with it, and the list of retained epochs.
//!
//! [`recover_and_report`] runs the verified `tardis_epoch::recover_epoch` for the epoch
//! the boot asked for (the `opt/tardis/resume_epoch` knob) or for the newest one, and
//! prints whatever the boot report needs before the task is touched:
//!
//! | Outcome | What is printed here | What the boot does |
//! |---|---|---|
//! | No valid root | `NO VALID CHECKPOINT` and a `# DISK` line, blank or damaged | Starts the task fresh |
//! | An epoch read back whole | a `# DAMAGED BLOCK` line for every newer epoch skipped | Resumes it; `machine` prints `RESUME` |
//! | The named epoch is not retained | `NO SUCH EPOCH <epoch>` | Lists the retained epochs and halts |
//! | The named epoch has a damaged block | `NO VALID CHECKPOINT`, `# DAMAGED BLOCK`, a `# DISK DAMAGED` line | Lists the retained epochs and halts |
//! | No epoch named, and none reads back whole | `NO VALID CHECKPOINT`, a `# DAMAGED BLOCK` line per epoch, a `# DISK DAMAGED` line | Starts the task fresh; its first commit is one past the newest epoch |
//!
//! After the boot report, [`report_retained`] prints one `RETAIN <epoch> <parent>
//! <counter>` line per retained epoch, oldest first, with the counter read from that
//! epoch's state page in the arena (checked against its hash like any block).
//!
//! # Blank or damaged
//!
//! When no slot holds a valid root the `# DISK` line says what the device looked like:
//! blank or damaged, one of the two words and never both. The cases are told apart by
//! reading every sector, the arena's included, never by guessing:
//!
//! | Line | Meaning |
//! |---|---|
//! | `# DISK BLANK` | Every sector is zero. Nothing was ever written. |
//! | `# DISK DAMAGED: both header sectors are zero ...` | Both header sectors are zero and other sectors hold data. Either both headers of a committed device were wiped, or a first commit was cut before its commit point (its blocks may already be in the arena). The device cannot tell which, so the line names the worse reading and says that the other is possible. |
//! | `# DISK DAMAGED: slot A: ...; slot B: ...` | At least one header sector holds something, and neither slot decodes. The reason for each slot follows. |
//!
//! A device that holds anything is never called blank: what is left of acknowledged
//! checkpoints must not pass for a device that was never used.
use core::fmt;

use tardis_epoch::arena::read_block;
use tardis_epoch::{
    recover_epoch, Damage, EntryImage, EpochError, Layout, Recovery, RootImage, Snapshot,
};
use tardis_slot::axioms::hash_exec;
use tardis_slot::codec::SECTOR_SIZE;
use tardis_slot::image::decode_header_exec;
use tardis_slot::{BlockDevice, DecodeError, Epoch, Lba, SlotError};

use crate::serial_println;
use crate::task::{self, Counter};

/// What the boot does after recovery.
#[derive(Debug)]
pub enum Boot {
    /// Start the task as if it had never run.
    Fresh {
        /// The root on the device when it holds one but no retained epoch reads back
        /// whole; `None` when no slot holds a valid root.
        root: Option<RootImage>,
    },
    /// Resume the task from a retained epoch.
    Resume {
        /// The root on the device.
        root: RootImage,
        /// The store of the epoch resumed, checked against its hashes.
        snapshot: Snapshot,
    },
    /// The boot named an epoch that cannot be resumed. The report is printed; the boot
    /// lists the retained epochs and halts without committing.
    Refused {
        /// The root on the device.
        root: RootImage,
    },
}

/// Runs recovery for `wanted` (or the newest epoch) and prints the report described in
/// the [module documentation](self).
///
/// # Errors
///
/// [`EpochError`] when the device fails a read, has a geometry the layout does not
/// accept, or holds a valid checkpoint that is not a root of this kernel's layout.
/// Nothing is printed then; the caller must report it and must not start from epoch 0
/// as if the device were blank.
pub fn recover_and_report<D: BlockDevice>(
    device: &mut D,
    layout: &Layout,
    wanted: Option<Epoch>,
) -> Result<Boot, EpochError> {
    match recover_epoch(device, layout, wanted)? {
        Recovery::NoCheckpoint => {
            let look = inspect_device(device).map_err(EpochError::Slot)?;
            serial_println!("NO VALID CHECKPOINT");
            serial_println!("# {look}");
            if let Some(epoch) = wanted {
                serial_println!(
                    "# RESUME EPOCH {epoch} was asked for, but no slot holds a root; the \
                     task starts fresh"
                );
            }
            Ok(Boot::Fresh { root: None })
        }
        Recovery::Resumed {
            root,
            snapshot,
            skipped,
        } => {
            for damage in &skipped {
                serial_println!("# {}", DamageLine::Skipped(*damage));
            }
            Ok(Boot::Resume { root, snapshot })
        }
        Recovery::NotRetained { root, wanted } => {
            serial_println!("NO SUCH EPOCH {wanted}");
            Ok(Boot::Refused { root })
        }
        Recovery::Damaged { root, damage } => {
            serial_println!("NO VALID CHECKPOINT");
            for found in &damage {
                serial_println!("# {}", DamageLine::Unreadable(*found));
            }
            if let Some(epoch) = wanted {
                serial_println!(
                    "# DISK DAMAGED: epoch {epoch}, which the boot named, has a damaged block; \
                     nothing is resumed and nothing is committed"
                );
                Ok(Boot::Refused { root })
            } else {
                let newest = root.newest();
                serial_println!(
                    "# DISK DAMAGED: none of the {} retained epochs reads back whole; the \
                     task starts from counter 0 and its first commit is epoch {}",
                    root.entries().len(),
                    newest.0.saturating_add(1)
                );
                Ok(Boot::Fresh { root: Some(root) })
            }
        }
    }
}

/// Prints one `RETAIN <epoch> <parent> <counter>` line per epoch `root` retains.
///
/// Oldest first. The counter is read from the epoch's state page in the arena; a state
/// page that fails its check gets a `# DAMAGED BLOCK` line instead of a `RETAIN` line.
///
/// # Errors
///
/// [`EpochError::Device`] when a read fails.
pub fn report_retained<D: BlockDevice>(
    device: &mut D,
    layout: &Layout,
    root: &RootImage,
) -> Result<(), EpochError> {
    for entry in root.entries() {
        match retained_counter(device, layout, entry)? {
            Ok(counter) => serial_println!(
                "{}",
                RetainLine {
                    epoch: entry.epoch,
                    parent: entry.parent,
                    counter
                }
            ),
            Err(damage) => serial_println!("# {}", DamageLine::NotListed(damage)),
        }
    }
    Ok(())
}

/// The counter of a retained epoch: its state page, read from the arena and checked.
/// The inner `Err` is a state page that fails its check.
fn retained_counter<D: BlockDevice>(
    device: &mut D,
    layout: &Layout,
    entry: &EntryImage,
) -> Result<Result<Counter, Damage>, EpochError> {
    let Some((cell, reference)) = entry.cells.iter().find(|(id, _)| *id == task::STATE_CELL) else {
        // `RootImage::decode` accepted the entry, so it has every cell of the layout,
        // the state cell among them; an entry without one cannot be read here.
        return Err(EpochError::CellsMismatch);
    };
    let value = read_block(device, layout, reference.block.0)?;
    Ok(state_counter(entry.epoch, *cell, reference, &value))
}

/// The counter in a state page read from block `reference.block`, if the bytes are the
/// ones the entry recorded: the length and the hash match.
fn state_counter(
    epoch: Epoch,
    cell: tardis_slot::CellId,
    reference: &tardis_epoch::BlockRef,
    value: &[u8],
) -> Result<Counter, Damage> {
    let damage = Damage {
        epoch,
        cell,
        block: reference.block,
    };
    if value.len() as u64 != reference.len || hash_exec(value) != reference.hash {
        return Err(damage);
    }
    task::counter_in_state_page(value).ok_or(damage)
}

/// A `RETAIN` line of the serial contract.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RetainLine {
    /// The retained epoch.
    pub epoch: Epoch,
    /// The epoch its store was derived from; 0 for a first commit.
    pub parent: Epoch,
    /// The counter its state page holds: what its `COMMIT` line announced.
    pub counter: Counter,
}

impl fmt::Display for RetainLine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "RETAIN {} {} {}", self.epoch, self.parent, self.counter)
    }
}

/// The text of a `# DAMAGED BLOCK` line, without the `# `.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DamageLine {
    /// A newer epoch that recovery skipped to resume an older whole one.
    Skipped(Damage),
    /// An epoch that cannot be resumed: named and damaged, or every epoch damaged.
    Unreadable(Damage),
    /// The state page of a retained epoch, so it has no `RETAIN` line.
    NotListed(Damage),
}

impl fmt::Display for DamageLine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (damage, consequence) = match self {
            Self::Skipped(damage) => (damage, "skipped; an older whole epoch is resumed"),
            Self::Unreadable(damage) => (damage, "cannot be resumed"),
            Self::NotListed(damage) => (damage, "has no RETAIN line: its counter is unreadable"),
        };
        write!(
            f,
            "DAMAGED BLOCK {} of cell {:#x} in epoch {} fails its check; epoch {} {consequence}",
            damage.block, damage.cell.0, damage.epoch, damage.epoch
        )
    }
}

/// What a slot without a valid checkpoint holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SlotFinding {
    /// The header sector is all zeros.
    HeaderZero,
    /// The header sector fails a header check.
    HeaderInvalid(DecodeError),
    /// The header passes its checks, so the payload under it is what fails.
    PayloadMismatch {
        /// The epoch the header carries.
        epoch: Epoch,
        /// The payload length the header carries.
        payload_len: u64,
    },
}

impl fmt::Display for SlotFinding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::HeaderZero => f.write_str("header sector is zero"),
            Self::HeaderInvalid(error) => write!(f, "header: {error}"),
            Self::PayloadMismatch { epoch, payload_len } => write!(
                f,
                "header is intact (epoch {epoch}, {payload_len} payload bytes) but the payload does not match it"
            ),
        }
    }
}

/// Reads every sector of the device and says what it looked like.
fn inspect_device<D: BlockDevice>(device: &mut D) -> Result<DeviceLook, SlotError> {
    let geometry = device.geometry();
    let slot_sectors = geometry.slot_sectors;
    let slot_a = inspect_slot(device, Lba(0), slot_sectors)?;
    let slot_b = inspect_slot(device, Lba(slot_sectors), slot_sectors)?;
    let arena_start = slot_sectors.saturating_mul(2);
    let arena_data = count_data_sectors(device, arena_start, geometry.arena_sectors)?;
    Ok(DeviceLook::of(
        slot_a,
        slot_b,
        arena_data,
        arena_start.saturating_add(geometry.arena_sectors),
    ))
}

/// What a device without a valid checkpoint looked like. Its `Display` is the text of
/// the `# DISK` line: it says `BLANK` or `DAMAGED`, never both and never neither.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DeviceLook {
    /// Every sector is zero.
    Blank {
        /// Sectors on the device.
        sectors: u64,
    },
    /// Both header sectors are zero, and other sectors are not.
    HeadersGone {
        /// Sectors that hold data.
        data_sectors: u64,
    },
    /// A header sector holds something.
    Damaged {
        /// What slot A holds.
        slot_a: SlotFinding,
        /// What slot B holds.
        slot_b: SlotFinding,
    },
}

impl DeviceLook {
    /// The look of a device of `sectors` sectors whose slots are `slot_a` and `slot_b`
    /// and whose arena has `arena_data` sectors that are not all zeros.
    const fn of(
        slot_a: SlotInspection,
        slot_b: SlotInspection,
        arena_data: u64,
        sectors: u64,
    ) -> Self {
        let data_sectors = slot_a
            .data_sectors
            .saturating_add(slot_b.data_sectors)
            .saturating_add(arena_data);
        match (slot_a.finding, slot_b.finding) {
            (SlotFinding::HeaderZero, SlotFinding::HeaderZero) if data_sectors == 0 => {
                Self::Blank { sectors }
            }
            (SlotFinding::HeaderZero, SlotFinding::HeaderZero) => {
                Self::HeadersGone { data_sectors }
            }
            (slot_a, slot_b) => Self::Damaged { slot_a, slot_b },
        }
    }
}

impl fmt::Display for DeviceLook {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Blank { sectors } => write!(
                f,
                "DISK BLANK: all {sectors} sectors are zero; nothing was ever committed"
            ),
            Self::HeadersGone { data_sectors } => write!(
                f,
                "DISK DAMAGED: both header sectors are zero and {data_sectors} other sectors \
                 hold data; both headers were wiped, or a first commit was cut before its \
                 commit point (then nothing acknowledged is lost)"
            ),
            Self::Damaged { slot_a, slot_b } => {
                write!(f, "DISK DAMAGED: slot A: {slot_a}; slot B: {slot_b}")
            }
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct SlotInspection {
    finding: SlotFinding,
    /// Sectors after the header sector that are not all zeros.
    data_sectors: u64,
}

/// Reads every sector of the slot that starts at `start`.
fn inspect_slot<D: BlockDevice>(
    device: &mut D,
    start: Lba,
    slot_sectors: u64,
) -> Result<SlotInspection, SlotError> {
    let header = device.read_sector(start)?;
    let finding = if is_zero(&header) {
        SlotFinding::HeaderZero
    } else {
        match decode_header_exec(&header) {
            Ok(fields) => SlotFinding::PayloadMismatch {
                epoch: fields.epoch,
                payload_len: fields.payload_len,
            },
            Err(error) => SlotFinding::HeaderInvalid(error),
        }
    };
    let data_sectors = count_data_sectors(
        device,
        start.0.saturating_add(1),
        slot_sectors.saturating_sub(1),
    )?;
    Ok(SlotInspection {
        finding,
        data_sectors,
    })
}

/// The sectors among the `count` from `first` that are not all zeros.
fn count_data_sectors<D: BlockDevice>(
    device: &mut D,
    first: u64,
    count: u64,
) -> Result<u64, SlotError> {
    let mut data_sectors = 0;
    for offset in 0..count {
        // The layout accepted the geometry, so the address does not overflow.
        let sector = device.read_sector(Lba(first.saturating_add(offset)))?;
        if !is_zero(&sector) {
            data_sectors += 1;
        }
    }
    Ok(data_sectors)
}

fn is_zero(sector: &[u8; SECTOR_SIZE]) -> bool {
    sector.iter().all(|&byte| byte == 0)
}

#[cfg(test)]
mod tests {
    use alloc::string::ToString;
    use alloc::vec;

    use tardis_epoch::{BlockNo, BlockRef};
    use tardis_slot::CellId;

    use super::*;

    const fn slot(finding: SlotFinding, data_sectors: u64) -> SlotInspection {
        SlotInspection {
            finding,
            data_sectors,
        }
    }

    /// Whether the line says blank, and whether it says damaged.
    fn words(look: DeviceLook) -> (bool, bool) {
        let line = look.to_string().to_lowercase();
        (line.contains("blank"), line.contains("damaged"))
    }

    #[test]
    fn only_a_device_of_zeros_is_blank() {
        let look = DeviceLook::of(
            slot(SlotFinding::HeaderZero, 0),
            slot(SlotFinding::HeaderZero, 0),
            0,
            3176,
        );
        assert_eq!(look, DeviceLook::Blank { sectors: 3176 });
        assert_eq!(words(look), (true, false));
        assert!(look.to_string().starts_with("DISK BLANK: all 3176 sectors"));
    }

    /// Found in review: zero headers over data were reported as `UNCOMMITTED`, neither
    /// blank nor damaged, also when the headers of acknowledged checkpoints were wiped.
    #[test]
    fn zero_headers_over_data_are_damage() {
        // Both headers of a committed device wiped, and a first commit cut before its
        // header write: the device looks the same.
        for (data_a, data_b) in [(6, 6), (12, 0), (0, 1)] {
            let look = DeviceLook::of(
                slot(SlotFinding::HeaderZero, data_a),
                slot(SlotFinding::HeaderZero, data_b),
                0,
                512,
            );
            assert_eq!(
                look,
                DeviceLook::HeadersGone {
                    data_sectors: data_a + data_b
                }
            );
            assert_eq!(words(look), (false, true), "{look}");
            assert!(look.to_string().contains("first commit was cut"));
        }
    }

    /// A first commit writes its blocks before the slot: cut there, the slots are all
    /// zero and only the arena holds data. That is not a blank device.
    #[test]
    fn data_in_the_arena_alone_is_damage() {
        let look = DeviceLook::of(
            slot(SlotFinding::HeaderZero, 0),
            slot(SlotFinding::HeaderZero, 0),
            8,
            3176,
        );
        assert_eq!(look, DeviceLook::HeadersGone { data_sectors: 8 });
        assert_eq!(words(look), (false, true), "{look}");
    }

    #[test]
    fn anything_in_a_header_sector_is_damage() {
        let torn = SlotFinding::HeaderInvalid(DecodeError::BadHeaderHash);
        let stale = SlotFinding::PayloadMismatch {
            epoch: Epoch(7),
            payload_len: 4096,
        };
        for (a, b) in [
            (torn, SlotFinding::HeaderZero),
            (SlotFinding::HeaderZero, stale),
            (stale, torn),
        ] {
            let look = DeviceLook::of(slot(a, 0), slot(b, 3), 0, 512);
            assert_eq!(
                look,
                DeviceLook::Damaged {
                    slot_a: a,
                    slot_b: b
                }
            );
            assert_eq!(words(look), (false, true), "{look}");
        }
        let line = DeviceLook::of(slot(stale, 0), slot(torn, 0), 0, 512).to_string();
        assert_eq!(
            line,
            "DISK DAMAGED: slot A: header is intact (epoch 7, 4096 payload bytes) but the \
             payload does not match it; slot B: header: header hash mismatch"
        );
        assert_eq!(SlotFinding::HeaderZero.to_string(), "header sector is zero");
    }

    #[test]
    fn a_sector_is_zero_only_when_every_byte_is() {
        let mut sector = [0; SECTOR_SIZE];
        assert!(is_zero(&sector));
        sector[SECTOR_SIZE - 1] = 1;
        assert!(!is_zero(&sector));
    }

    #[test]
    fn a_retain_line_is_epoch_parent_counter() {
        let line = RetainLine {
            epoch: Epoch(12),
            parent: Epoch(9),
            counter: Counter(431),
        };
        assert_eq!(line.to_string(), "RETAIN 12 9 431");
    }

    fn state_page(counter: u64) -> vec::Vec<u8> {
        let mut page = vec![0_u8; task::PAGE_SIZE];
        page[..8].copy_from_slice(&counter.to_le_bytes());
        page
    }

    #[test]
    fn the_counter_of_a_retained_epoch_comes_from_a_checked_state_page() {
        let page = state_page(77);
        let reference = BlockRef {
            block: BlockNo(5),
            len: page.len() as u64,
            hash: hash_exec(&page),
        };
        assert_eq!(
            state_counter(Epoch(3), task::STATE_CELL, &reference, &page),
            Ok(Counter(77))
        );
        let damage = Damage {
            epoch: Epoch(3),
            cell: task::STATE_CELL,
            block: BlockNo(5),
        };
        // Another value under the same reference: the hash fails.
        assert_eq!(
            state_counter(Epoch(3), task::STATE_CELL, &reference, &state_page(78)),
            Err(damage)
        );
        // A short block: the length fails.
        assert_eq!(
            state_counter(Epoch(3), task::STATE_CELL, &reference, &page[..8]),
            Err(damage)
        );
        // A block that matches a reference but is too short to hold a counter.
        let tiny = BlockRef {
            block: BlockNo(5),
            len: 4,
            hash: hash_exec(&page[..4]),
        };
        assert_eq!(
            state_counter(Epoch(3), task::STATE_CELL, &tiny, &page[..4]),
            Err(damage)
        );
    }

    #[test]
    fn a_damaged_block_line_names_the_block_the_cell_and_the_epoch() {
        let damage = Damage {
            epoch: Epoch(6),
            cell: CellId(0x000f_ffff_fffd_0001),
            block: BlockNo(40),
        };
        let line = DamageLine::Skipped(damage).to_string();
        assert_eq!(
            line,
            "DAMAGED BLOCK 40 of cell 0xffffffffd0001 in epoch 6 fails its check; epoch 6 \
             skipped; an older whole epoch is resumed"
        );
        for line in [
            DamageLine::Skipped(damage),
            DamageLine::Unreadable(damage),
            DamageLine::NotListed(damage),
        ] {
            let text = line.to_string();
            assert!(text.starts_with("DAMAGED BLOCK "), "{text}");
            assert!(!text.to_lowercase().contains("blank"), "{text}");
        }
    }
}

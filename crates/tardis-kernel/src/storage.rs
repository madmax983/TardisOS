//! Recovery at boot and the report that goes with it.
//!
//! [`recover_and_report`] runs the verified `recover_exec`. When no slot holds a valid
//! checkpoint it prints `NO VALID CHECKPOINT` and then says, on a `# DISK` line, what the
//! device looked like. The three cases are told apart by reading the device, never by
//! guessing:
//!
//! | Line | Meaning |
//! |---|---|
//! | `# DISK BLANK` | Every sector is zero. Nothing was ever committed. |
//! | `# DISK UNCOMMITTED` | Both header sectors are zero and other sectors hold data. A first commit was cut before its commit point, or damage wiped both headers; the device cannot tell which. |
//! | `# DISK DAMAGED` | At least one header sector holds something, and neither slot decodes. The reason for each slot follows. |
use core::fmt;

use tardis_slot::codec::SECTOR_SIZE;
use tardis_slot::image::decode_header_exec;
use tardis_slot::{BlockDevice, CheckpointImage, DecodeError, Epoch, Lba, SlotError, SlotId};

use crate::serial_println;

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

/// Runs recovery and, when there is no valid checkpoint, prints `NO VALID CHECKPOINT`
/// followed by a `# DISK` line describing the device.
///
/// On `Ok(Some(_))` nothing is printed: the caller knows what the checkpoint means and
/// prints the `RESUME` line.
///
/// # Errors
///
/// [`SlotError`] when the device fails a read or reports a geometry `tardis-slot` cannot
/// address. Nothing is printed then; the caller must report it and must not start from
/// epoch 0 as if the device were blank.
pub fn recover_and_report<D: BlockDevice>(
    device: &mut D,
) -> Result<Option<(SlotId, CheckpointImage)>, SlotError> {
    let recovered = tardis_slot::recover_exec(device)?;
    if recovered.is_some() {
        return Ok(recovered);
    }
    let slot_sectors = device.geometry().slot_sectors;
    let slot_a = inspect_slot(device, Lba(0), slot_sectors)?;
    let slot_b = inspect_slot(device, Lba(slot_sectors), slot_sectors)?;

    serial_println!("NO VALID CHECKPOINT");
    let data_sectors = slot_a.data_sectors + slot_b.data_sectors;
    match (slot_a.finding, slot_b.finding) {
        (SlotFinding::HeaderZero, SlotFinding::HeaderZero) if data_sectors == 0 => {
            serial_println!(
                "# DISK BLANK: all {} sectors are zero; nothing was ever committed",
                slot_sectors.saturating_mul(2)
            );
        }
        (SlotFinding::HeaderZero, SlotFinding::HeaderZero) => serial_println!(
            "# DISK UNCOMMITTED: both header sectors are zero and {data_sectors} other sectors \
             hold data; a first commit was cut before its commit point, or both headers were wiped"
        ),
        (finding_a, finding_b) => {
            serial_println!("# DISK DAMAGED: slot A: {finding_a}; slot B: {finding_b}");
        }
    }
    Ok(None)
}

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
    let mut data_sectors = 0;
    for offset in 1..slot_sectors {
        // `recover_exec` accepted the geometry, so the address does not overflow.
        let sector = device.read_sector(Lba(start.0.saturating_add(offset)))?;
        if !is_zero(&sector) {
            data_sectors += 1;
        }
    }
    Ok(SlotInspection {
        finding,
        data_sectors,
    })
}

fn is_zero(sector: &[u8; SECTOR_SIZE]) -> bool {
    sector.iter().all(|&byte| byte == 0)
}

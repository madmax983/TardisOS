//! Recovery at boot and the report that goes with it.
//!
//! [`recover_and_report`] runs the verified `recover_exec`. When no slot holds a valid
//! checkpoint it prints `NO VALID CHECKPOINT` and then says, on a `# DISK` line, what the
//! device looked like: blank or damaged, one of the two words and never both. The cases
//! are told apart by reading the device, never by guessing:
//!
//! | Line | Meaning |
//! |---|---|
//! | `# DISK BLANK` | Every sector is zero. Nothing was ever written. |
//! | `# DISK DAMAGED: both header sectors are zero ...` | Both header sectors are zero and other sectors hold data. Either both headers of a committed device were wiped, or a first commit was cut before its commit point. The device cannot tell which, so the line names the worse reading and says that the other is possible. |
//! | `# DISK DAMAGED: slot A: ...; slot B: ...` | At least one header sector holds something, and neither slot decodes. The reason for each slot follows. |
//!
//! A device that holds anything is never called blank: what is left of acknowledged
//! checkpoints must not pass for a device that was never used.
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
    serial_println!("# {}", DeviceLook::of(slot_a, slot_b, slot_sectors));
    Ok(None)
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
    const fn of(slot_a: SlotInspection, slot_b: SlotInspection, slot_sectors: u64) -> Self {
        let data_sectors = slot_a.data_sectors.saturating_add(slot_b.data_sectors);
        match (slot_a.finding, slot_b.finding) {
            (SlotFinding::HeaderZero, SlotFinding::HeaderZero) if data_sectors == 0 => {
                Self::Blank {
                    sectors: slot_sectors.saturating_mul(2),
                }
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

#[cfg(test)]
mod tests {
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
            256,
        );
        assert_eq!(look, DeviceLook::Blank { sectors: 512 });
        assert_eq!(words(look), (true, false));
        assert!(look.to_string().starts_with("DISK BLANK: all 512 sectors"));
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
                256,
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
            let look = DeviceLook::of(slot(a, 0), slot(b, 3), 256);
            assert_eq!(
                look,
                DeviceLook::Damaged {
                    slot_a: a,
                    slot_b: b
                }
            );
            assert_eq!(words(look), (false, true), "{look}");
        }
        let line = DeviceLook::of(slot(stale, 0), slot(torn, 0), 256).to_string();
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
}

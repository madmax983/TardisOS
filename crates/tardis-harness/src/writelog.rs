//! The write log of the checkpoint device: every request that reached the image.
//!
//! A kill and a comparison of image bytes cannot show a write that put back the bytes
//! that were there. QEMU's `blklogwrites` driver can: placed over the image, it records
//! every write and flush request of the block layer, whoever in the guest issued it,
//! in the format of the Linux `dm-log-writes` target. [`read_write_log`] reads such a
//! file, and [`WriteLogWriter`] writes one, which is how the model machine keeps the
//! same log.
//!
//! The format, all integers little-endian, in sectors of the size the superblock names:
//!
//! | Where | Contents |
//! |---|---|
//! | Sector 0 | Superblock: magic `u64`, version `u64` (1), number of entries `u64`, sector size `u32` |
//! | Then, per entry | One sector: first sector `u64`, sector count `u64`, flags `u64`, data length `u64`; followed by the data, `count` sectors, unless the entry is a discard |
//!
//! A file of no bytes is the log of a device that received no request: QEMU writes the
//! superblock with the first entry.
//!
//! With `log-super-update-interval=1`, which the harness sets, QEMU rewrites the
//! superblock after every entry. A kill can still cut the log of the one request that
//! was in flight; every request completed before it is in the log.
use std::fs::File;
use std::io::{Seek, SeekFrom, Write};
use std::path::Path;

use anyhow::{bail, ensure, Context, Result};
use tardis_slot::codec::SECTOR_SIZE;
use tardis_slot::Lba;

/// The magic number of a `dm-log-writes` superblock.
const MAGIC: u64 = 0x006a_7366_7773_6872;

/// The version of the format.
const VERSION: u64 = 1;

/// Entry flag: the request was a flush, or carried one.
const FLAG_FLUSH: u64 = 1 << 0;

/// Entry flag: the request discarded its sectors; the entry has no data.
const FLAG_DISCARD: u64 = 1 << 2;

/// Bytes of the superblock that carry fields.
const SUPERBLOCK_FIELDS: usize = 28;

/// Bytes of an entry that carry fields.
const ENTRY_FIELDS: usize = 32;

/// The sector size of logs the harness writes, and of the checkpoint device.
const SECTOR: u64 = SECTOR_SIZE as u64;

/// One request the checkpoint device received.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoggedRequest {
    /// A request that changes `sectors` sectors from `lba` on: a write, a write of
    /// zeros or a discard.
    Write {
        /// The first sector.
        lba: Lba,
        /// How many sectors.
        sectors: u64,
    },
    /// A flush.
    Flush,
}

impl LoggedRequest {
    /// Whether the request can change the image.
    #[must_use]
    pub const fn is_write(&self) -> bool {
        matches!(self, Self::Write { .. })
    }
}

/// The little-endian `u64` at `offset`, or `None` past the end.
fn u64_at(bytes: &[u8], offset: u64) -> Option<u64> {
    let start = usize::try_from(offset).ok()?;
    let field = bytes.get(start..start.checked_add(8)?)?;
    Some(u64::from_le_bytes(field.try_into().ok()?))
}

/// The requests in the bytes of a write log, in the order the device received them.
///
/// # Errors
///
/// When the bytes are not a `dm-log-writes` log of version 1, or end before the entries
/// the superblock counts.
pub fn parse_write_log(bytes: &[u8]) -> Result<Vec<LoggedRequest>> {
    if bytes.is_empty() {
        return Ok(Vec::new());
    }
    ensure!(
        bytes.len() >= SUPERBLOCK_FIELDS,
        "a write log of {} bytes has no superblock",
        bytes.len()
    );
    let field = |offset| u64_at(bytes, offset).context("the write log ends inside a field");
    let (magic, version, entries) = (field(0)?, field(8)?, field(16)?);
    ensure!(
        magic == MAGIC,
        "not a write log: the magic number is {magic:#x}"
    );
    ensure!(
        version == VERSION,
        "write log version {version} is not known"
    );
    let sector = field(24)? & 0xffff_ffff;
    ensure!(
        sector >= ENTRY_FIELDS as u64,
        "a write log with sectors of {sector} bytes cannot hold an entry"
    );

    let mut requests = Vec::new();
    let mut offset = sector;
    for index in 0..entries {
        let entry = |at: u64| {
            offset
                .checked_add(at)
                .and_then(|position| u64_at(bytes, position))
                .with_context(|| format!("the write log ends inside entry {index} of {entries}"))
        };
        let (lba, sectors, flags) = (entry(0)?, entry(8)?, entry(16)?);
        let data = if flags & FLAG_DISCARD == 0 {
            sectors
        } else {
            0
        };
        offset = data
            .checked_add(1)
            .and_then(|count| count.checked_mul(sector))
            .and_then(|length| offset.checked_add(length))
            .with_context(|| format!("entry {index} of the write log is too long"))?;
        if sectors > 0 {
            requests.push(LoggedRequest::Write {
                lba: Lba(lba),
                sectors,
            });
        } else if flags & FLAG_FLUSH != 0 {
            requests.push(LoggedRequest::Flush);
        } else {
            bail!(
                "entry {index} of the write log is neither a write nor a flush: flags {flags:#x}"
            );
        }
    }
    Ok(requests)
}

/// The requests in the write log at `path`.
///
/// # Errors
///
/// When the file cannot be read or is not a write log.
pub fn read_write_log(path: &Path) -> Result<Vec<LoggedRequest>> {
    let bytes = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    parse_write_log(&bytes).with_context(|| path.display().to_string())
}

/// Writes a log that [`read_write_log`] and the `dm-log-writes` tools read.
///
/// Like QEMU with `log-super-update-interval=1`, it rewrites the superblock after every
/// entry, so the file is a complete log whenever the process is killed between two
/// requests.
#[derive(Debug)]
pub struct WriteLogWriter {
    file: File,
    entries: u64,
    /// The file offset of the next entry.
    end: u64,
}

impl WriteLogWriter {
    /// Starts an empty log at `path`, replacing the file.
    ///
    /// # Errors
    ///
    /// When the file cannot be created.
    pub fn create(path: &Path) -> Result<Self> {
        let file = File::create(path).with_context(|| format!("creating {}", path.display()))?;
        Ok(Self {
            file,
            entries: 0,
            end: SECTOR,
        })
    }

    /// Records a write of one sector.
    ///
    /// # Errors
    ///
    /// When the log cannot be written.
    pub fn log_write(&mut self, lba: Lba, data: &[u8; SECTOR_SIZE]) -> std::io::Result<()> {
        self.append(lba.0, 1, 0, data)
    }

    /// Records a flush.
    ///
    /// # Errors
    ///
    /// When the log cannot be written.
    pub fn log_flush(&mut self) -> std::io::Result<()> {
        self.append(0, 0, FLAG_FLUSH, &[])
    }

    fn append(&mut self, lba: u64, sectors: u64, flags: u64, data: &[u8]) -> std::io::Result<()> {
        let mut entry = [0; SECTOR_SIZE];
        for (index, value) in [lba, sectors, flags, 0].into_iter().enumerate() {
            entry[index * 8..index * 8 + 8].copy_from_slice(&value.to_le_bytes());
        }
        self.file.seek(SeekFrom::Start(self.end))?;
        self.file.write_all(&entry)?;
        self.file.write_all(data)?;
        self.end += SECTOR + data.len() as u64;
        self.entries += 1;

        let mut superblock = [0; SECTOR_SIZE];
        superblock[0..8].copy_from_slice(&MAGIC.to_le_bytes());
        superblock[8..16].copy_from_slice(&VERSION.to_le_bytes());
        superblock[16..24].copy_from_slice(&self.entries.to_le_bytes());
        let sector = u32::try_from(SECTOR_SIZE).map_err(std::io::Error::other)?;
        superblock[24..28].copy_from_slice(&sector.to_le_bytes());
        self.file.seek(SeekFrom::Start(0))?;
        self.file.write_all(&superblock)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A log as QEMU 8.2.2 wrote it for a write of sector 0, the flush after it, and a
    /// discard of two sectors: fields only, the rest of each sector zero.
    fn qemu_log() -> Vec<u8> {
        let mut bytes = vec![0; 5 * SECTOR_SIZE];
        let put = |bytes: &mut Vec<u8>, at: usize, value: u64| {
            bytes[at..at + 8].copy_from_slice(&value.to_le_bytes());
        };
        put(&mut bytes, 0, 0x006a_7366_7773_6872);
        put(&mut bytes, 8, 1);
        put(&mut bytes, 16, 3);
        bytes[24..28].copy_from_slice(&512_u32.to_le_bytes());
        // Entry 0 at sector 1, its data at sector 2.
        put(&mut bytes, 512, 0);
        put(&mut bytes, 512 + 8, 1);
        bytes[2 * 512..3 * 512].fill(0xab);
        // Entry 1 at sector 3: a flush.
        put(&mut bytes, 3 * 512 + 16, 1);
        // Entry 2 at sector 4: a discard, without data.
        put(&mut bytes, 4 * 512, 7);
        put(&mut bytes, 4 * 512 + 8, 2);
        put(&mut bytes, 4 * 512 + 16, 4);
        bytes
    }

    #[test]
    fn a_log_is_read_in_order() {
        assert_eq!(
            parse_write_log(&qemu_log()).unwrap(),
            [
                LoggedRequest::Write {
                    lba: Lba(0),
                    sectors: 1
                },
                LoggedRequest::Flush,
                LoggedRequest::Write {
                    lba: Lba(7),
                    sectors: 2
                },
            ]
        );
        assert!(LoggedRequest::Write {
            lba: Lba(0),
            sectors: 1
        }
        .is_write());
        assert!(!LoggedRequest::Flush.is_write());
    }

    #[test]
    fn an_empty_file_is_an_empty_log() {
        assert_eq!(parse_write_log(&[]).unwrap(), []);
    }

    #[test]
    fn anything_else_is_refused() {
        let good = qemu_log();
        let message = |bytes: &[u8]| parse_write_log(bytes).unwrap_err().to_string();
        assert!(message(&good[..20]).contains("no superblock"));
        let mut foreign = good.clone();
        foreign[0] ^= 1;
        assert!(message(&foreign).contains("magic"));
        let mut version = good.clone();
        version[8] = 2;
        assert!(message(&version).contains("version 2"));
        let mut tiny = good.clone();
        tiny[24..28].copy_from_slice(&16_u32.to_le_bytes());
        assert!(message(&tiny).contains("16 bytes"));
        // The superblock counts an entry the file does not hold.
        assert!(message(&good[..4 * 512]).contains("ends inside entry 2 of 3"));
        let mut long = good.clone();
        long[512 + 8..512 + 16].copy_from_slice(&u64::MAX.to_le_bytes());
        assert!(message(&long).contains("too long"));
        let mut neither = good;
        neither[3 * 512 + 16] = 8;
        assert!(message(&neither).contains("neither a write nor a flush"));
    }

    #[test]
    fn the_writer_writes_what_the_reader_reads() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("disk.log");
        let mut log = WriteLogWriter::create(&path).unwrap();
        assert_eq!(read_write_log(&path).unwrap(), []);
        log.log_write(Lba(0), &[0xab; SECTOR_SIZE]).unwrap();
        log.log_flush().unwrap();
        // The same bytes as QEMU's, after the superblock with its count.
        assert_eq!(
            std::fs::read(&path).unwrap()[512..],
            qemu_log()[512..4 * 512]
        );
        log.log_write(Lba(300), &[1; SECTOR_SIZE]).unwrap();
        assert_eq!(
            read_write_log(&path).unwrap(),
            [
                LoggedRequest::Write {
                    lba: Lba(0),
                    sectors: 1
                },
                LoggedRequest::Flush,
                LoggedRequest::Write {
                    lba: Lba(300),
                    sectors: 1
                },
            ]
        );
        assert!(read_write_log(&dir.path().join("absent.log")).is_err());
        assert!(WriteLogWriter::create(&dir.path().join("no/such/dir.log")).is_err());
    }
}

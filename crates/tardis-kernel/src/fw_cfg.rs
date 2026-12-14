//! QEMU's firmware configuration device, read through its I/O ports.
//!
//! The harness passes boot-time knobs as named files, for example
//! `-fw_cfg name=opt/tardis/halt_after_epoch,string=3`. A knob read here must never
//! influence checkpoint bytes, except that [`RESUME_EPOCH`] selects the state the task
//! resumes from, which becomes the parent of the next commit.
use tardis_slot::Epoch;

use crate::arch::port::{inb, outw, Port};

const SELECTOR: Port = Port(0x510);
const DATA: Port = Port(0x511);

const KEY_SIGNATURE: u16 = 0x0000;
const KEY_FILE_DIRECTORY: u16 = 0x0019;

const SIGNATURE: [u8; 4] = *b"QEMU";
const NAME_SIZE: usize = 56;
/// The longest value accepted: the 20 digits of `u64::MAX`, with head room for a
/// trailing newline.
const VALUE_SIZE: usize = 24;

/// Name of the knob that stops the kernel after it acknowledged a given epoch.
pub const HALT_AFTER_EPOCH: &str = "opt/tardis/halt_after_epoch";

/// Name of the knob that boots into a retained epoch instead of the newest one.
pub const RESUME_EPOCH: &str = "opt/tardis/resume_epoch";

/// Why a knob could not be read.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum FwCfgError {
    /// The device did not answer with its signature: not QEMU, or `fw_cfg` is absent.
    #[error("no fw_cfg device")]
    NoDevice,
    /// The file exists but its contents are longer than a decimal `u64`.
    #[error("the value is {0} bytes long, more than a decimal integer needs")]
    TooLong(u32),
    /// The file exists but does not hold a decimal integer.
    #[error("the value is not a decimal integer")]
    NotDecimal,
}

/// Reads [`HALT_AFTER_EPOCH`]. `Ok(None)` means the knob is not set.
///
/// # Errors
///
/// [`FwCfgError`] when the device is missing or the value is not a decimal integer.
/// The caller must report it and must not guess a value.
pub fn halt_after_epoch() -> Result<Option<Epoch>, FwCfgError> {
    Ok(read_decimal(HALT_AFTER_EPOCH)?.map(Epoch))
}

/// Reads [`RESUME_EPOCH`]. `Ok(None)` means the knob is not set: resume the newest epoch.
///
/// # Errors
///
/// [`FwCfgError`] when the device is missing or the value is not a decimal integer.
/// The caller must not fall back to the newest epoch: a boot that named an epoch gets
/// no substitute.
pub fn resume_epoch() -> Result<Option<Epoch>, FwCfgError> {
    Ok(read_decimal(RESUME_EPOCH)?.map(Epoch))
}

fn read_decimal(name: &str) -> Result<Option<u64>, FwCfgError> {
    let Some(file) = find_file(name)? else {
        return Ok(None);
    };
    let length = usize::try_from(file.size)
        .ok()
        .filter(|&length| length <= VALUE_SIZE)
        .ok_or(FwCfgError::TooLong(file.size))?;
    let mut buffer = [0u8; VALUE_SIZE];
    select(file.key);
    let value = buffer
        .get_mut(..length)
        .ok_or(FwCfgError::TooLong(file.size))?;
    value.fill_with(read_byte);
    parse_decimal(value).map(Some)
}

/// Parses decimal digits, allowing trailing white space or NUL bytes.
fn parse_decimal(bytes: &[u8]) -> Result<u64, FwCfgError> {
    let end = bytes
        .iter()
        .rposition(|byte| !matches!(byte, b' ' | b'\n' | b'\r' | b'\t' | 0))
        .map_or(0, |last| last + 1);
    let digits = bytes.get(..end).unwrap_or_default();
    if digits.is_empty() {
        return Err(FwCfgError::NotDecimal);
    }
    digits.iter().try_fold(0u64, |value, &byte| {
        if !byte.is_ascii_digit() {
            return Err(FwCfgError::NotDecimal);
        }
        value
            .checked_mul(10)
            .and_then(|value| value.checked_add(u64::from(byte - b'0')))
            .ok_or(FwCfgError::NotDecimal)
    })
}

struct File {
    size: u32,
    key: u16,
}

fn find_file(name: &str) -> Result<Option<File>, FwCfgError> {
    select(KEY_SIGNATURE);
    let mut signature = [0u8; 4];
    signature.fill_with(read_byte);
    if signature != SIGNATURE {
        return Err(FwCfgError::NoDevice);
    }
    select(KEY_FILE_DIRECTORY);
    let count = read_be32();
    for _ in 0..count {
        let size = read_be32();
        let key = read_be16();
        let _reserved = read_be16();
        let mut entry_name = [0u8; NAME_SIZE];
        entry_name.fill_with(read_byte);
        let end = entry_name
            .iter()
            .position(|&byte| byte == 0)
            .unwrap_or(NAME_SIZE);
        if entry_name.get(..end) == Some(name.as_bytes()) {
            return Ok(Some(File { size, key }));
        }
    }
    Ok(None)
}

fn select(key: u16) {
    // SAFETY: the selector port of fw_cfg; a write only moves its read position.
    unsafe { outw(SELECTOR, key) };
}

fn read_byte() -> u8 {
    // SAFETY: the data port of fw_cfg; a read returns the next byte of the selected item.
    unsafe { inb(DATA) }
}

fn read_be16() -> u16 {
    u16::from_be_bytes([read_byte(), read_byte()])
}

fn read_be32() -> u32 {
    u32::from_be_bytes([read_byte(), read_byte(), read_byte(), read_byte()])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decimal_values_are_parsed_with_trailing_padding() {
        assert_eq!(parse_decimal(b"0"), Ok(0));
        assert_eq!(parse_decimal(b"4"), Ok(4));
        assert_eq!(parse_decimal(b"1234567890"), Ok(1_234_567_890));
        assert_eq!(parse_decimal(b"42\n"), Ok(42));
        assert_eq!(parse_decimal(b"42 \t\r\n\0\0"), Ok(42));
        assert_eq!(parse_decimal(b"18446744073709551615"), Ok(u64::MAX));
    }

    #[test]
    fn anything_else_is_refused() {
        for value in [
            &b""[..],
            b"\n",
            b"\0\0\0",
            b" 4",
            b"4 2",
            b"-1",
            b"+1",
            b"0x10",
            b"four",
            b"4\0x",
            // One more than `u64::MAX`, and one digit more.
            b"18446744073709551616",
            b"184467440737095516150",
        ] {
            assert_eq!(
                parse_decimal(value),
                Err(FwCfgError::NotDecimal),
                "{value:?}"
            );
        }
    }
}

//! Reading the kernel's screen back from a screendump.
//!
//! The kernel draws four lines of text on the framebuffer with its own 5 by 7 font
//! (`crates/tardis-kernel/src/framebuffer.rs`): the title, the checkpoint interval, and
//! `EPOCH: <epoch>` and `COUNTER: <counter>`, which it draws again at boot and after
//! every acknowledged commit. A [`Picture`] is a screendump QEMU wrote through
//! [`crate::qmp::QmpClient::screendump`]; [`Picture::status`] reads the two numbers
//! from it by matching every character cell against the kernel's font, which this
//! module compiles from the kernel's own source file.
//!
//! Serial output stays the test oracle. [`check_status`] ties a picture to it: the
//! screen must show a state the serial line reported in the same boot.
//!
//! A screendump can catch the kernel in the middle of drawing. Such a picture has a
//! cell that is no glyph, or an epoch next to the counter of the commit before, and is
//! refused; the caller takes another one.
use std::path::Path;

use anyhow::{bail, ensure, Context, Result};
use tardis_slot::Epoch;

use crate::serial::{Counter, SerialEvent};
use crate::session::BootTranscript;

/// The kernel's font, compiled from the kernel's source so that the two cannot drift.
#[path = "../../tardis-kernel/src/font.rs"]
mod font;

use font::{glyph, Glyph, GLYPH_HEIGHT, GLYPH_WIDTH};

// The layout below repeats the private constants of the kernel's `framebuffer.rs`.
// `display::the_screen_follows_the_counter_across_a_kill` in `tests/qemu` fails when
// the kernel's layout moves away from it.

/// Screen pixels per font pixel.
const SCALE: usize = 4;
/// Horizontal advance per character, in screen pixels.
const CELL_WIDTH: usize = (GLYPH_WIDTH + 1) * SCALE;
/// Vertical advance per text row, in screen pixels.
const CELL_HEIGHT: usize = (GLYPH_HEIGHT + 3) * SCALE;
/// Margin around the text, in screen pixels.
const MARGIN: usize = 4 * SCALE;

/// The text of the title row.
pub const TITLE: &str = "TARDISOS";
/// The row of the title.
pub const TITLE_ROW: TextRow = TextRow(0);
/// The row of `EPOCH: <epoch>`.
pub const EPOCH_ROW: TextRow = TextRow(2);
/// The row of `COUNTER: <counter>`.
pub const COUNTER_ROW: TextRow = TextRow(3);

/// Every character the kernel's font can draw, in the form it is drawn.
const ALPHABET: &[u8] = b" 0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ:-.";

/// A text line on the screen, counted from the top, starting at 0.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TextRow(pub usize);

/// What the screen says about the task: the two numbers the kernel draws.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScreenStatus {
    /// The number after `EPOCH:`.
    pub epoch: Epoch,
    /// The number after `COUNTER:`.
    pub counter: Counter,
}

/// A screendump: 24-bit pixels, row by row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Picture {
    width: usize,
    height: usize,
    /// Three bytes per pixel: red, green, blue.
    pixels: Vec<u8>,
}

impl Picture {
    /// Parses a binary PPM file (`P6`, 8 bits per channel), the format of QEMU's
    /// `screendump`.
    ///
    /// # Errors
    ///
    /// When the bytes are not such a file or the pixel data is not complete.
    pub fn from_ppm(bytes: &[u8]) -> Result<Self> {
        let mut rest = bytes;
        ensure!(header_token(&mut rest)? == b"P6", "not a binary PPM (P6)");
        let width = header_number(&mut rest).context("the width")?;
        let height = header_number(&mut rest).context("the height")?;
        let depth = header_number(&mut rest).context("the colour depth")?;
        ensure!(depth == 255, "{depth} colour levels, not 255");
        // One white-space byte ends the header.
        let pixels = rest.get(1..).context("no pixel data")?;
        let expected = width
            .checked_mul(height)
            .and_then(|area| area.checked_mul(3))
            .context("the picture is too large")?;
        ensure!(
            pixels.len() == expected,
            "{width}x{height} needs {expected} bytes of pixels, found {}",
            pixels.len()
        );
        Ok(Self {
            width,
            height,
            pixels: pixels.to_vec(),
        })
    }

    /// Reads a PPM file.
    ///
    /// # Errors
    ///
    /// When the file cannot be read or is not a picture (see
    /// [`from_ppm`](Self::from_ppm)).
    pub fn read(file: &Path) -> Result<Self> {
        let bytes = std::fs::read(file).with_context(|| format!("reading {}", file.display()))?;
        Self::from_ppm(&bytes).with_context(|| format!("{} is no screendump", file.display()))
    }

    /// Width in pixels.
    #[must_use]
    pub const fn width(&self) -> usize {
        self.width
    }

    /// Height in pixels.
    #[must_use]
    pub const fn height(&self) -> usize {
        self.height
    }

    /// Whether the pixel is anything but black. Outside the picture nothing is lit.
    fn lit(&self, x: usize, y: usize) -> bool {
        if x >= self.width || y >= self.height {
            return false;
        }
        let at = (y * self.width + x) * 3;
        self.pixels
            .get(at..at + 3)
            .is_some_and(|pixel| pixel != [0, 0, 0])
    }

    /// The character in the cell whose top left corner is at `x`, `y`.
    ///
    /// Every font pixel is a square of screen pixels that must be lit as a whole or
    /// not at all, and the pattern must be a glyph of the font.
    fn character_at(&self, x: usize, y: usize) -> Option<u8> {
        let mut seen: Glyph = [0; GLYPH_HEIGHT];
        for (line, bits) in seen.iter_mut().enumerate() {
            for column in 0..GLYPH_WIDTH {
                let (left, top) = (x + column * SCALE, y + line * SCALE);
                let lit = (0..SCALE * SCALE)
                    .filter(|i| self.lit(left + i % SCALE, top + i / SCALE))
                    .count();
                match lit {
                    0 => {}
                    n if n == SCALE * SCALE => *bits |= 1 << (GLYPH_WIDTH - 1 - column),
                    _ => return None,
                }
            }
        }
        ALPHABET
            .iter()
            .copied()
            .find(|&character| *glyph(character) == seen)
    }

    /// The text on row `row`, without the spaces after it.
    ///
    /// # Errors
    ///
    /// When the row is outside the picture or a cell of it holds something that is not
    /// a character of the kernel's font, as in a picture taken while the kernel draws.
    pub fn text_row(&self, row: TextRow) -> Result<String> {
        let top = row
            .0
            .checked_mul(CELL_HEIGHT)
            .and_then(|above| above.checked_add(MARGIN))
            .filter(|top| top + GLYPH_HEIGHT * SCALE <= self.height)
            .with_context(|| format!("text row {} is outside the picture", row.0))?;
        let mut text = String::new();
        let mut x = MARGIN;
        while x + GLYPH_WIDTH * SCALE <= self.width {
            let character = self.character_at(x, top).with_context(|| {
                format!(
                    "text row {}, column {}: not a character of the font (after {text:?})",
                    row.0,
                    text.len()
                )
            })?;
            text.push(char::from(character));
            x += CELL_WIDTH;
        }
        text.truncate(text.trim_end().len());
        Ok(text)
    }

    /// The epoch and the counter the screen shows.
    ///
    /// # Errors
    ///
    /// When the picture is not the kernel's screen: the title is missing, or a row
    /// cannot be read (see [`text_row`](Self::text_row)) or is not the label with a
    /// number.
    pub fn status(&self) -> Result<ScreenStatus> {
        let title = self.text_row(TITLE_ROW)?;
        ensure!(
            title == TITLE,
            "the title row says {title:?}, not {TITLE:?}"
        );
        Ok(ScreenStatus {
            epoch: Epoch(self.labelled_number(EPOCH_ROW, "EPOCH")?),
            counter: Counter(self.labelled_number(COUNTER_ROW, "COUNTER")?),
        })
    }

    /// The number on a row of the form `<label>: <number>`.
    fn labelled_number(&self, row: TextRow, label: &str) -> Result<u64> {
        let text = self.text_row(row)?;
        text.strip_prefix(label)
            .and_then(|rest| rest.strip_prefix(": "))
            .filter(|digits| !digits.starts_with('+'))
            .and_then(|digits| digits.parse().ok())
            .with_context(|| {
                format!(
                    "text row {} says {text:?}, not \"{label}: <number>\"",
                    row.0
                )
            })
    }
}

/// Takes the next white-space separated token off a PPM header.
fn header_token<'a>(rest: &mut &'a [u8]) -> Result<&'a [u8]> {
    let start = rest
        .iter()
        .position(|byte| !byte.is_ascii_whitespace())
        .context("the PPM header ends early")?;
    let after = &rest[start..];
    let end = after
        .iter()
        .position(u8::is_ascii_whitespace)
        .context("the PPM header ends early")?;
    *rest = &after[end..];
    Ok(&after[..end])
}

/// Takes a decimal number off a PPM header.
fn header_number(rest: &mut &[u8]) -> Result<usize> {
    let token = header_token(rest)?;
    std::str::from_utf8(token)
        .ok()
        .filter(|text| text.bytes().all(|byte| byte.is_ascii_digit()))
        .and_then(|text| text.parse().ok())
        .with_context(|| format!("{:?} is not a number", String::from_utf8_lossy(token)))
}

/// The states the screen passes through during a boot, in order: the one of the boot
/// report (epoch 0 and counter 0 after `NO VALID CHECKPOINT`), then one per `COMMIT`.
#[must_use]
pub fn reported_states(boot: &BootTranscript) -> Vec<ScreenStatus> {
    boot.events
        .iter()
        .filter_map(|event| match *event {
            SerialEvent::NoValidCheckpoint => Some(ScreenStatus {
                epoch: Epoch(0),
                counter: Counter(0),
            }),
            SerialEvent::Resume { epoch, counter } | SerialEvent::Commit { epoch, counter } => {
                Some(ScreenStatus { epoch, counter })
            }
            _ => None,
        })
        .collect()
}

/// Checks that `status`, read from a screendump taken during `boot`, is a state the
/// serial line reported in that boot.
///
/// # Errors
///
/// When the screen shows an epoch and a counter that no boot report and no `COMMIT` of
/// the boot named together. A picture taken between the two rows of an update fails
/// this way too.
pub fn check_status(status: ScreenStatus, boot: &BootTranscript) -> Result<()> {
    if reported_states(boot).contains(&status) {
        return Ok(());
    }
    bail!(
        "the screen shows epoch {} with counter {}, which the serial line never reported \
         together: {}",
        status.epoch,
        status.counter,
        boot.summary()
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::BootEnd;

    const WIDTH: usize = 640;
    const HEIGHT: usize = 240;

    /// A black picture of the test size.
    fn black() -> Vec<u8> {
        vec![0; WIDTH * HEIGHT * 3]
    }

    /// Draws `text` on `row` the way the kernel does, in a colour that is not black.
    fn draw(pixels: &mut [u8], row: TextRow, text: &str) {
        let top = MARGIN + row.0 * CELL_HEIGHT;
        for (index, character) in text.bytes().enumerate() {
            let left = MARGIN + index * CELL_WIDTH;
            for (line, bits) in glyph(character).iter().enumerate() {
                for column in 0..GLYPH_WIDTH {
                    if bits & (1 << (GLYPH_WIDTH - 1 - column)) == 0 {
                        continue;
                    }
                    for i in 0..SCALE * SCALE {
                        let (x, y) = (
                            left + column * SCALE + i % SCALE,
                            top + line * SCALE + i / SCALE,
                        );
                        pixels[(y * WIDTH + x) * 3 + 1] = 0xff;
                    }
                }
            }
        }
    }

    fn ppm(pixels: &[u8]) -> Vec<u8> {
        let mut file = format!("P6\n{WIDTH} {HEIGHT}\n255\n").into_bytes();
        file.extend_from_slice(pixels);
        file
    }

    /// The kernel's screen with these numbers.
    fn screen(epoch: u64, counter: u64) -> Vec<u8> {
        let mut pixels = black();
        draw(&mut pixels, TITLE_ROW, TITLE);
        draw(&mut pixels, TextRow(1), "N: 10000000");
        draw(&mut pixels, EPOCH_ROW, &format!("EPOCH: {epoch}"));
        draw(&mut pixels, COUNTER_ROW, &format!("COUNTER: {counter}"));
        pixels
    }

    fn status(epoch: u64, counter: u64) -> ScreenStatus {
        ScreenStatus {
            epoch: Epoch(epoch),
            counter: Counter(counter),
        }
    }

    fn boot(events: Vec<SerialEvent>) -> BootTranscript {
        BootTranscript {
            events,
            tail: Vec::new(),
            end: BootEnd::Killed,
            stderr: String::new(),
        }
    }

    fn commit(epoch: u64, counter: u64) -> SerialEvent {
        SerialEvent::Commit {
            epoch: Epoch(epoch),
            counter: Counter(counter),
        }
    }

    #[test]
    fn the_numbers_are_read_back() {
        let picture = Picture::from_ppm(&ppm(&screen(12, 1_234_567_890))).unwrap();
        assert_eq!((picture.width(), picture.height()), (WIDTH, HEIGHT));
        assert_eq!(picture.text_row(TextRow(1)).unwrap(), "N: 10000000");
        assert_eq!(picture.status().unwrap(), status(12, 1_234_567_890));
    }

    #[test]
    fn every_character_of_the_font_is_read_back() {
        for chunk in ALPHABET[1..].chunks(13) {
            let text = String::from_utf8(chunk.to_vec()).unwrap();
            let mut pixels = black();
            draw(&mut pixels, TextRow(1), &text);
            let picture = Picture::from_ppm(&ppm(&pixels)).unwrap();
            assert_eq!(picture.text_row(TextRow(1)).unwrap(), text);
        }
    }

    #[test]
    fn a_black_row_is_empty_and_a_row_outside_is_an_error() {
        let picture = Picture::from_ppm(&ppm(&black())).unwrap();
        assert_eq!(picture.text_row(TextRow(4)).unwrap(), "");
        assert!(picture.text_row(TextRow(5)).is_err());
        assert!(picture.text_row(TextRow(usize::MAX)).is_err());
    }

    #[test]
    fn a_half_drawn_character_is_refused() {
        let mut pixels = screen(3, 28);
        // The kernel is clearing the counter row: its first pixel lines are black.
        let top = MARGIN + COUNTER_ROW.0 * CELL_HEIGHT;
        pixels[top * WIDTH * 3..(top + 6) * WIDTH * 3].fill(0);
        let picture = Picture::from_ppm(&ppm(&pixels)).unwrap();
        let error = format!("{:#}", picture.status().unwrap_err());
        assert!(error.contains("text row 3, column 0"), "{error}");

        // One screen pixel of a font pixel is missing.
        let mut pixels = screen(3, 28);
        let lit = pixels.iter().position(|&byte| byte != 0).unwrap();
        pixels[lit] = 0;
        assert!(Picture::from_ppm(&ppm(&pixels)).unwrap().status().is_err());
    }

    #[test]
    fn a_box_for_an_unknown_character_is_no_character() {
        let mut pixels = black();
        draw(&mut pixels, TITLE_ROW, "A?");
        let picture = Picture::from_ppm(&ppm(&pixels)).unwrap();
        let error = format!("{:#}", picture.text_row(TITLE_ROW).unwrap_err());
        assert!(
            error.contains("column 1") && error.contains("\"A\""),
            "{error}"
        );
    }

    #[test]
    fn a_screen_that_is_not_the_kernels_is_refused() {
        let cases: [(&str, &str, &str); 5] = [
            ("LIMINE", "EPOCH: 1", "COUNTER: 9"),
            (TITLE, "EPOCH 1", "COUNTER: 9"),
            (TITLE, "EPOCH: ", "COUNTER: 9"),
            (TITLE, "EPOCH: 1", "COUNTER: 9A"),
            (TITLE, "EPOCH: 1", "COUNTER: 99999999999999999999"),
        ];
        for (title, epoch, counter) in cases {
            let mut pixels = black();
            draw(&mut pixels, TITLE_ROW, title);
            draw(&mut pixels, EPOCH_ROW, epoch);
            draw(&mut pixels, COUNTER_ROW, counter);
            let picture = Picture::from_ppm(&ppm(&pixels)).unwrap();
            assert!(picture.status().is_err(), "{title} / {epoch} / {counter}");
        }
    }

    #[test]
    fn files_that_are_not_pictures_are_refused() {
        let good = ppm(&black());
        assert!(Picture::from_ppm(&good).is_ok());
        let cases: [&[u8]; 9] = [
            b"",
            b"P6",
            b"P5\n4 4\n255\n",
            b"P6\n4\n",
            b"P6\nfour 4\n255\n",
            b"P6\n-4 4\n255\n",
            b"P6\n4 4\n65535\n",
            b"P6\n4 4\n255",
            b"P6\n18446744073709551615 18446744073709551615\n255\n",
        ];
        for case in cases {
            assert!(Picture::from_ppm(case).is_err(), "{case:?}");
        }
        assert!(Picture::from_ppm(&good[..good.len() - 1]).is_err());
        let mut long = good;
        long.push(0);
        assert!(Picture::from_ppm(&long).is_err());
    }

    #[test]
    fn a_file_is_read_and_a_missing_one_is_named() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("screen.ppm");
        std::fs::write(&file, ppm(&screen(1, 9))).unwrap();
        assert_eq!(
            Picture::read(&file).unwrap().status().unwrap(),
            status(1, 9)
        );

        let absent = dir.path().join("absent.ppm");
        let error = format!("{:#}", Picture::read(&absent).unwrap_err());
        assert!(error.contains("absent.ppm"), "{error}");
        std::fs::write(&absent, b"not a picture").unwrap();
        let error = format!("{:#}", Picture::read(&absent).unwrap_err());
        assert!(error.contains("is no screendump"), "{error}");
    }

    #[test]
    fn the_screen_must_show_a_state_the_serial_line_reported() {
        let fresh = boot(vec![
            SerialEvent::NoValidCheckpoint,
            SerialEvent::Tick(Counter(9)),
            commit(1, 9),
            SerialEvent::Diagnostic("COMMIT FAILED".into()),
            commit(3, 28),
        ]);
        assert_eq!(
            reported_states(&fresh),
            vec![status(0, 0), status(1, 9), status(3, 28)]
        );
        for shown in reported_states(&fresh) {
            check_status(shown, &fresh).unwrap();
        }
        // A screen that never changed after a resume, a screen between the two rows of
        // an update, and a counter that was only a TICK.
        let resumed = boot(vec![
            SerialEvent::Resume {
                epoch: Epoch(3),
                counter: Counter(28),
            },
            SerialEvent::Tick(Counter(38)),
            commit(4, 38),
        ]);
        check_status(status(3, 28), &resumed).unwrap();
        check_status(status(4, 38), &resumed).unwrap();
        for wrong in [status(0, 0), status(4, 28), status(3, 38), status(1, 9)] {
            let error = check_status(wrong, &resumed).unwrap_err().to_string();
            assert!(error.contains("never reported"), "{error}");
        }
        // A boot that was killed before its report showed nothing of the kernel.
        assert!(check_status(status(0, 0), &boot(Vec::new())).is_err());
    }
}

//! A minimal text renderer on the framebuffer Limine provides.
//!
//! Serial is the test oracle; the framebuffer is for people. The renderer draws scaled
//! glyphs from [`crate::font`] into a 32-bit linear framebuffer and offers
//! [`Framebuffer::draw_labelled_number`] for lines such as `COUNTER: 123456`.
use core::fmt::{self, Write as _};

use crate::font::{glyph, GLYPH_HEIGHT, GLYPH_WIDTH};

/// Geometry and pixel format of a 32-bit linear framebuffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PixelLayout {
    /// Visible pixels per line.
    pub width: usize,
    /// Number of lines.
    pub height: usize,
    /// Bytes from the start of one line to the start of the next.
    pub pitch: usize,
    /// Bit position of the red channel in a pixel.
    pub red_shift: u8,
    /// Bit position of the green channel in a pixel.
    pub green_shift: u8,
    /// Bit position of the blue channel in a pixel.
    pub blue_shift: u8,
}

/// A colour, eight bits per channel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rgb {
    /// Red.
    pub red: u8,
    /// Green.
    pub green: u8,
    /// Blue.
    pub blue: u8,
}

impl Rgb {
    /// Black, the background.
    pub const BLACK: Self = Self {
        red: 0,
        green: 0,
        blue: 0,
    };
    /// White.
    pub const WHITE: Self = Self {
        red: 0xff,
        green: 0xff,
        blue: 0xff,
    };
    /// Amber, used for the title.
    pub const AMBER: Self = Self {
        red: 0xff,
        green: 0xb0,
        blue: 0x00,
    };
    /// Green, used for values.
    pub const GREEN: Self = Self {
        red: 0x40,
        green: 0xff,
        blue: 0x70,
    };
}

/// A text line on the screen, counted from the top, starting at 0.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TextRow(pub usize);

/// Screen pixels per font pixel.
const SCALE: usize = 4;
/// Horizontal advance per character, in screen pixels.
const CELL_WIDTH: usize = (GLYPH_WIDTH + 1) * SCALE;
/// Vertical advance per text row, in screen pixels.
const CELL_HEIGHT: usize = (GLYPH_HEIGHT + 3) * SCALE;
/// Margin around the text, in screen pixels.
const MARGIN: usize = 4 * SCALE;

/// The framebuffer handed over by the bootloader.
#[derive(Debug)]
pub struct Framebuffer {
    /// The first pixel. Lines are `words_per_line` pixels apart.
    base: *mut u32,
    words_per_line: usize,
    layout: PixelLayout,
}

impl Framebuffer {
    /// Wraps a framebuffer. Returns `None` for a layout whose lines do not fit its pitch
    /// or whose pixels are not 4-byte aligned.
    ///
    /// # Safety
    ///
    /// `base` must point to `layout.pitch * layout.height` bytes of mapped framebuffer
    /// memory that stay valid for the life of the value and that nothing else writes.
    #[must_use]
    pub unsafe fn new(base: *mut u8, layout: PixelLayout) -> Option<Self> {
        let line_bytes = layout.width.checked_mul(4)?;
        let aligned = base.align_offset(4) == 0 && layout.pitch.is_multiple_of(4);
        if base.is_null() || !aligned || line_bytes > layout.pitch {
            return None;
        }
        layout.pitch.checked_mul(layout.height)?;
        // The alignment was checked just above.
        #[allow(clippy::cast_ptr_alignment)]
        let base = base.cast::<u32>();
        Some(Self {
            base,
            words_per_line: layout.pitch / 4,
            layout,
        })
    }

    /// The geometry and pixel format.
    #[must_use]
    pub const fn layout(&self) -> PixelLayout {
        self.layout
    }

    /// Fills the whole screen with `colour`.
    pub fn clear(&mut self, colour: Rgb) {
        self.fill_rect(0, 0, self.layout.width, self.layout.height, colour);
    }

    /// Draws `label`, a colon and `value` in decimal on text row `row`, replacing what
    /// was on that row.
    pub fn draw_labelled_number(&mut self, row: TextRow, label: &str, value: u64) {
        let top = row_top(row);
        self.fill_rect(0, top, self.layout.width, CELL_HEIGHT, Rgb::BLACK);
        let mut cursor = Cursor {
            framebuffer: self,
            x: MARGIN,
            y: top,
            colour: Rgb::WHITE,
        };
        // `Cursor::write_str` never fails.
        let _ = write!(cursor, "{label}: ");
        cursor.colour = Rgb::GREEN;
        let _ = write!(cursor, "{value}");
    }

    /// Draws `text` in `colour` on text row `row`, replacing what was on that row.
    pub fn draw_text(&mut self, row: TextRow, text: &str, colour: Rgb) {
        let top = row_top(row);
        self.fill_rect(0, top, self.layout.width, CELL_HEIGHT, Rgb::BLACK);
        let mut cursor = Cursor {
            framebuffer: self,
            x: MARGIN,
            y: top,
            colour,
        };
        // `Cursor::write_str` never fails.
        let _ = cursor.write_str(text);
    }

    fn draw_glyph(&mut self, x: usize, y: usize, character: u8, colour: Rgb) {
        for (line, bits) in glyph(character).iter().enumerate() {
            for column in 0..GLYPH_WIDTH {
                if bits & (1 << (GLYPH_WIDTH - 1 - column)) != 0 {
                    self.fill_rect(x + column * SCALE, y + line * SCALE, SCALE, SCALE, colour);
                }
            }
        }
    }

    /// Fills a rectangle, clipped to the screen.
    fn fill_rect(&mut self, x: usize, y: usize, width: usize, height: usize, colour: Rgb) {
        let pixel = (u32::from(colour.red) << self.layout.red_shift)
            | (u32::from(colour.green) << self.layout.green_shift)
            | (u32::from(colour.blue) << self.layout.blue_shift);
        let right = x.saturating_add(width).min(self.layout.width);
        let bottom = y.saturating_add(height).min(self.layout.height);
        for line in y..bottom {
            for column in x..right {
                // SAFETY: `line < height` and `column < width`, and `new` checked that
                // `width * 4 <= pitch` and that pixels are 4-byte aligned, so the write
                // is aligned and inside the `pitch * height` bytes the constructor's
                // caller vouched for.
                unsafe {
                    self.base
                        .add(line * self.words_per_line + column)
                        .write_volatile(pixel);
                }
            }
        }
    }
}

/// The y coordinate of the top of text row `row`.
const fn row_top(row: TextRow) -> usize {
    MARGIN.saturating_add(row.0.saturating_mul(CELL_HEIGHT))
}

/// Writes characters left to right on one row.
struct Cursor<'a> {
    framebuffer: &'a mut Framebuffer,
    x: usize,
    y: usize,
    colour: Rgb,
}

impl fmt::Write for Cursor<'_> {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        for character in text.bytes() {
            self.framebuffer
                .draw_glyph(self.x, self.y, character, self.colour);
            self.x = self.x.saturating_add(CELL_WIDTH);
        }
        Ok(())
    }
}

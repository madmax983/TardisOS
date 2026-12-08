//! COM1, the test oracle.
//!
//! 115200 baud, 8 data bits, no parity, one stop bit, polled. The writer holds no state
//! and takes no lock, so the panic and exception paths can always print. Use
//! [`serial_println!`](crate::serial_println): it formats a whole line and the `\n`
//! terminator.
//!
//! The line protocol read by the harness is fixed (see the crate README): `TICK`,
//! `COMMIT`, `RESUME`, `NO VALID CHECKPOINT`, `HALT`, and diagnostics that start with
//! `# `.
use core::fmt;

use crate::arch::port::{inb, outb, Port};

const COM1: Port = Port(0x3f8);

const DATA: u16 = 0;
const INTERRUPT_ENABLE: u16 = 1;
const FIFO_CONTROL: u16 = 2;
const LINE_CONTROL: u16 = 3;
const MODEM_CONTROL: u16 = 4;
const LINE_STATUS: u16 = 5;

const LINE_STATUS_TRANSMIT_EMPTY: u8 = 1 << 5;
const LINE_STATUS_TRANSMITTER_IDLE: u8 = 1 << 6;

/// Polls of the line status register [`wait_until_sent`] makes before it gives up.
const SENT_POLL_LIMIT: u32 = 1 << 24;

/// Programs COM1 for 115200 8N1 with interrupts off.
pub fn init() {
    // SAFETY: the standard 16550 set-up sequence on COM1's own ports; this module is the
    // only user of them.
    unsafe {
        outb(COM1.offset(INTERRUPT_ENABLE), 0x00);
        outb(COM1.offset(LINE_CONTROL), 0x80); // divisor latch on
        outb(COM1.offset(DATA), 0x01); // divisor 1: 115200 baud
        outb(COM1.offset(INTERRUPT_ENABLE), 0x00);
        outb(COM1.offset(LINE_CONTROL), 0x03); // 8N1, divisor latch off
        outb(COM1.offset(FIFO_CONTROL), 0xc7); // FIFOs on and cleared
        outb(COM1.offset(MODEM_CONTROL), 0x03); // DTR and RTS
    }
}

fn write_byte(byte: u8) {
    // SAFETY: polls the line status register and writes the data register of COM1.
    unsafe {
        while inb(COM1.offset(LINE_STATUS)) & LINE_STATUS_TRANSMIT_EMPTY == 0 {
            core::hint::spin_loop();
        }
        outb(COM1.offset(DATA), byte);
    }
}

/// Waits until the transmitter has sent every byte written so far.
///
/// Nothing is then lost when the machine stops right after its last line. Gives up
/// after a bounded number of polls: a stuck serial port must not keep the machine from
/// stopping.
pub fn wait_until_sent() {
    for _ in 0..SENT_POLL_LIMIT {
        // SAFETY: reads the line status register of COM1.
        if unsafe { inb(COM1.offset(LINE_STATUS)) } & LINE_STATUS_TRANSMITTER_IDLE != 0 {
            return;
        }
        core::hint::spin_loop();
    }
}

/// A `fmt::Write` sink on COM1.
#[derive(Clone, Copy, Debug, Default)]
pub struct SerialWriter;

impl fmt::Write for SerialWriter {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        text.bytes().for_each(write_byte);
        Ok(())
    }
}

/// Writes formatted text to COM1. Use the [`serial_println!`](crate::serial_println)
/// macro instead of calling this.
pub fn print(arguments: fmt::Arguments<'_>) {
    use fmt::Write as _;
    // `SerialWriter::write_str` never fails, so an error here can only come from a
    // `Display` implementation; there is nowhere else to report it.
    let _ = SerialWriter.write_fmt(arguments);
}

/// Prints one `\n`-terminated line on the serial port.
#[macro_export]
macro_rules! serial_println {
    () => {
        $crate::serial::print(format_args!("\n"))
    };
    ($($argument:tt)*) => {
        $crate::serial::print(format_args!("{}\n", format_args!($($argument)*)))
    };
}

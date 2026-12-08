//! Leaving QEMU through the `isa-debug-exit` device.
//!
//! The harness starts QEMU with `-device isa-debug-exit,iobase=0xf4,iosize=0x04`. A
//! write of `v` to that port ends the QEMU process with exit status `(v << 1) | 1`.
use crate::arch::cpu::halt_forever;
use crate::arch::port::{outl, Port};

const DEBUG_EXIT: Port = Port(0xf4);

/// The value written to the debug-exit port.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExitCode(u32);

impl ExitCode {
    /// A clean stop. QEMU exits with status 33.
    pub const SUCCESS: Self = Self(0x10);
    /// A panic, a CPU exception or an unexpected interrupt. QEMU exits with status 35.
    pub const FAILURE: Self = Self(0x11);
}

/// Ends the QEMU process with `code`, once the serial port has sent what was printed. On
/// a machine without the device it halts the CPU.
pub fn exit(code: ExitCode) -> ! {
    crate::serial::wait_until_sent();
    // SAFETY: the port belongs to the debug-exit device; without that device the write
    // goes to an unassigned port and is ignored.
    unsafe {
        outl(DEBUG_EXIT, code.0);
    }
    halt_forever()
}

//! Port-mapped I/O.
//!
//! The kernel runs in ring 0 with one address space, so every port is reachable. The
//! functions are `unsafe` because a write to the wrong port can reprogram a device behind
//! the back of its driver.
use core::arch::asm;

/// An I/O port number.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Port(pub u16);

impl Port {
    /// The port `offset` ports after this one.
    #[must_use]
    pub const fn offset(self, offset: u16) -> Self {
        Self(self.0.wrapping_add(offset))
    }
}

/// Reads one byte from `port`.
///
/// # Safety
///
/// Reading the port must have no effect the caller does not intend.
#[must_use]
pub unsafe fn inb(port: Port) -> u8 {
    let value: u8;
    // SAFETY: `in` touches no memory; the caller vouches for the device effect.
    unsafe {
        asm!("in al, dx", out("al") value, in("dx") port.0, options(nomem, nostack, preserves_flags));
    }
    value
}

/// Writes one byte to `port`.
///
/// # Safety
///
/// The write must be one the device at that port expects from its driver.
pub unsafe fn outb(port: Port, value: u8) {
    // SAFETY: `out` touches no memory; the caller vouches for the device effect.
    unsafe {
        asm!("out dx, al", in("dx") port.0, in("al") value, options(nomem, nostack, preserves_flags));
    }
}

/// Reads a 16-bit word from `port`.
///
/// # Safety
///
/// As for [`inb`].
#[must_use]
pub unsafe fn inw(port: Port) -> u16 {
    let value: u16;
    // SAFETY: as for `inb`.
    unsafe {
        asm!("in ax, dx", out("ax") value, in("dx") port.0, options(nomem, nostack, preserves_flags));
    }
    value
}

/// Writes a 16-bit word to `port`.
///
/// # Safety
///
/// As for [`outb`].
pub unsafe fn outw(port: Port, value: u16) {
    // SAFETY: as for `outb`.
    unsafe {
        asm!("out dx, ax", in("dx") port.0, in("ax") value, options(nomem, nostack, preserves_flags));
    }
}

/// Reads a 32-bit word from `port`.
///
/// # Safety
///
/// As for [`inb`].
#[must_use]
pub unsafe fn inl(port: Port) -> u32 {
    let value: u32;
    // SAFETY: as for `inb`.
    unsafe {
        asm!("in eax, dx", out("eax") value, in("dx") port.0, options(nomem, nostack, preserves_flags));
    }
    value
}

/// Writes a 32-bit word to `port`.
///
/// # Safety
///
/// As for [`outb`].
pub unsafe fn outl(port: Port, value: u32) {
    // SAFETY: as for `outb`.
    unsafe {
        asm!("out dx, eax", in("dx") port.0, in("eax") value, options(nomem, nostack, preserves_flags));
    }
}

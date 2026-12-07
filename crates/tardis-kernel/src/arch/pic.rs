//! The two legacy 8259 interrupt controllers.
//!
//! The kernel takes no interrupt through them. They are remapped away from the exception
//! vectors and fully masked, so that the only maskable interrupt source is the local APIC
//! timer.
use super::port::{outb, Port};

const MASTER_COMMAND: Port = Port(0x20);
const MASTER_DATA: Port = Port(0x21);
const SLAVE_COMMAND: Port = Port(0xa0);
const SLAVE_DATA: Port = Port(0xa1);

/// First vector of the master controller after remapping.
pub const MASTER_VECTOR_BASE: u8 = 0x20;
/// First vector of the slave controller after remapping.
pub const SLAVE_VECTOR_BASE: u8 = 0x28;

/// Remaps both controllers to vectors `0x20..0x30` and masks all sixteen lines.
pub fn remap_and_mask() {
    // SAFETY: the standard 8259 initialisation sequence on its own ports; nothing else
    // in the kernel drives these controllers.
    unsafe {
        outb(MASTER_COMMAND, 0x11); // ICW1: initialise, expect ICW4
        outb(SLAVE_COMMAND, 0x11);
        outb(MASTER_DATA, MASTER_VECTOR_BASE); // ICW2: vector base
        outb(SLAVE_DATA, SLAVE_VECTOR_BASE);
        outb(MASTER_DATA, 0x04); // ICW3: slave on line 2
        outb(SLAVE_DATA, 0x02);
        outb(MASTER_DATA, 0x01); // ICW4: 8086 mode
        outb(SLAVE_DATA, 0x01);
        outb(MASTER_DATA, 0xff); // mask every line
        outb(SLAVE_DATA, 0xff);
    }
}

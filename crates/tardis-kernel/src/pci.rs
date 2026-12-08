//! PCI configuration space through the legacy `0xcf8`/`0xcfc` mechanism.
//!
//! Enough to find one device by vendor and device id, read its first base address
//! register and switch on I/O decoding and bus mastering.
use core::fmt;

use crate::arch::port::{inl, outl, Port};

const CONFIG_ADDRESS: Port = Port(0xcf8);
const CONFIG_DATA: Port = Port(0xcfc);

const OFFSET_IDS: u8 = 0x00;
const OFFSET_COMMAND: u8 = 0x04;
const OFFSET_HEADER_TYPE: u8 = 0x0c;
const OFFSET_BAR0: u8 = 0x10;

const COMMAND_IO_SPACE: u32 = 1 << 0;
const COMMAND_BUS_MASTER: u32 = 1 << 2;
const COMMAND_INTERRUPT_DISABLE: u32 = 1 << 10;

/// A PCI vendor id.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VendorId(pub u16);

/// A PCI device id.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DeviceId(pub u16);

/// The bus, device and function numbers of a PCI function.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PciAddress {
    bus: u8,
    device: u8,
    function: u8,
}

impl fmt::Display for PciAddress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:02x}:{:02x}.{}", self.bus, self.device, self.function)
    }
}

impl PciAddress {
    fn read(self, offset: u8) -> u32 {
        // SAFETY: configuration mechanism #1: the address register selects a function
        // and a register, the data register reads it. Only this module uses the ports.
        unsafe {
            outl(CONFIG_ADDRESS, self.config_address(offset));
            inl(CONFIG_DATA)
        }
    }

    fn write(self, offset: u8, value: u32) {
        // SAFETY: as for `read`; the callers write the command register only.
        unsafe {
            outl(CONFIG_ADDRESS, self.config_address(offset));
            outl(CONFIG_DATA, value);
        }
    }

    fn config_address(self, offset: u8) -> u32 {
        0x8000_0000
            | (u32::from(self.bus) << 16)
            | (u32::from(self.device) << 11)
            | (u32::from(self.function) << 8)
            | u32::from(offset & 0xfc)
    }

    fn ids(self) -> (VendorId, DeviceId) {
        let value = self.read(OFFSET_IDS);
        // The register holds the vendor id in its low half and the device id above.
        #[allow(clippy::cast_possible_truncation)]
        (VendorId(value as u16), DeviceId((value >> 16) as u16))
    }

    /// The I/O port range in base address register 0, or `None` when that register
    /// describes memory.
    #[must_use]
    pub fn io_bar0(self) -> Option<Port> {
        let bar = self.read(OFFSET_BAR0);
        if bar & 1 == 0 {
            return None;
        }
        u16::try_from(bar & 0xffff_fffc).ok().map(Port)
    }

    /// Enables I/O decoding and bus mastering and masks the legacy interrupt line; the
    /// kernel polls its devices.
    pub fn enable_io_and_bus_master(self) {
        let command = self.read(OFFSET_COMMAND) & 0xffff;
        self.write(
            OFFSET_COMMAND,
            command | COMMAND_IO_SPACE | COMMAND_BUS_MASTER | COMMAND_INTERRUPT_DISABLE,
        );
    }
}

/// Scans every bus for the first function with the given ids.
#[must_use]
pub fn find_device(vendor: VendorId, device: DeviceId) -> Option<PciAddress> {
    for bus in 0..=u8::MAX {
        for slot in 0..32 {
            let first = PciAddress {
                bus,
                device: slot,
                function: 0,
            };
            if first.ids().0 == VendorId(0xffff) {
                continue;
            }
            let multifunction = first.read(OFFSET_HEADER_TYPE) & 0x0080_0000 != 0;
            let functions = if multifunction { 8 } else { 1 };
            for function in 0..functions {
                let address = PciAddress {
                    bus,
                    device: slot,
                    function,
                };
                if address.ids() == (vendor, device) {
                    return Some(address);
                }
            }
        }
    }
    None
}

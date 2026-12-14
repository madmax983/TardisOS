//! A polling virtio-blk driver on the legacy I/O-port transport.
//!
//! QEMU's `virtio-blk-pci` is a transitional device (`1af4:1001`) with a legacy I/O BAR
//! (ADR 0001, decision 3). The driver uses one virtqueue, one request at a time, and
//! waits for each request by polling the used ring; the device's interrupt line stays
//! masked.
//!
//! It negotiates `VIRTIO_BLK_F_FLUSH` and nothing else. In particular it leaves
//! `VIRTIO_BLK_F_CONFIG_WCE` alone, which makes QEMU run the device with its write cache
//! on: a write reaches the host file when it completes, and is synced to the host disk
//! by the driver's flush requests. That is the behaviour the commit protocol assumes.
//!
//! [`VirtioBlk`] implements [`tardis_slot::BlockDevice`]:
//!
//! - `read_sector` returns what the device holds now, unflushed writes included, and
//!   changes nothing.
//! - `write_sector` returns `Ok` only when the device reported success for the whole
//!   sector; the write is then visible to reads and pending until a flush.
//! - `flush` returns `Ok` only when the device reported success for a
//!   `VIRTIO_BLK_T_FLUSH` request, which QEMU turns into `fdatasync` on a raw image.
//! - A request the device fails, or does not answer within [`POLL_LIMIT`] polls, is
//!   `DevError::Io`. After a missing answer the device is reset and every later request
//!   fails: the driver no longer knows what the device will do with its buffers.
//!
//! The time a request takes is host time, so the number of polls is not deterministic.
//! Nothing here may feed into checkpoint bytes.
use alloc::alloc::{alloc_zeroed, Layout};
use core::fmt;
use core::ptr::NonNull;
use core::sync::atomic::{fence, Ordering};

use tardis_slot::codec::SECTOR_SIZE;
use tardis_slot::{BlockDevice, DevError, Geometry, Lba};

use crate::arch::port::{inb, inl, inw, outb, outl, outw, Port};
use crate::config::SLOT_SECTORS;
use crate::mem::{kernel_virt_to_phys, PhysAddr, VirtAddr};
use crate::pci::{self, DeviceId, PciAddress, VendorId};

const VIRTIO_VENDOR: VendorId = VendorId(0x1af4);
const VIRTIO_BLK_TRANSITIONAL: DeviceId = DeviceId(0x1001);

// Legacy virtio header, as offsets into the I/O BAR.
const REG_HOST_FEATURES: u16 = 0x00;
const REG_GUEST_FEATURES: u16 = 0x04;
const REG_QUEUE_ADDRESS: u16 = 0x08;
const REG_QUEUE_SIZE: u16 = 0x0c;
const REG_QUEUE_SELECT: u16 = 0x0e;
const REG_QUEUE_NOTIFY: u16 = 0x10;
const REG_STATUS: u16 = 0x12;
/// Device configuration starts here while MSI-X is off; `capacity` is its first field.
const REG_CONFIG_CAPACITY: u16 = 0x14;

const STATUS_ACKNOWLEDGE: u8 = 1;
const STATUS_DRIVER: u8 = 2;
const STATUS_DRIVER_OK: u8 = 4;
const STATUS_FAILED: u8 = 0x80;

/// `VIRTIO_BLK_F_FLUSH`: the device accepts `VIRTIO_BLK_T_FLUSH`.
const FEATURE_FLUSH: u32 = 1 << 9;

const REQUEST_IN: u32 = 0;
const REQUEST_OUT: u32 = 1;
const REQUEST_FLUSH: u32 = 4;

const DESCRIPTOR_NEXT: u16 = 1;
const DESCRIPTOR_DEVICE_WRITES: u16 = 2;
/// `VRING_AVAIL_F_NO_INTERRUPT`: the driver polls.
const AVAILABLE_NO_INTERRUPT: u16 = 1;

const PAGE_SIZE: usize = 4096;
const DESCRIPTOR_SIZE: usize = 16;
const HEADER_SIZE: u32 = 16;
/// `SECTOR_SIZE` (512) as the descriptor length field wants it.
#[allow(clippy::cast_possible_truncation)]
const SECTOR_LENGTH: u32 = SECTOR_SIZE as u32;
/// Descriptors in the longest request: header, data, status.
const CHAIN_LENGTH: u16 = 3;
/// Largest queue the driver accepts; QEMU's default is 256.
const MAX_QUEUE_SIZE: u16 = 1024;

// Layout of the request page.
const REQUEST_HEADER_OFFSET: usize = 0;
const REQUEST_STATUS_OFFSET: usize = 16;
const REQUEST_DATA_OFFSET: usize = SECTOR_SIZE;

/// Value the status byte holds until the device writes it.
const STATUS_UNWRITTEN: u8 = 0xff;
const STATUS_OK: u8 = 0;

/// Polls of the used ring before a request counts as unanswered. A poll is a handful of
/// instructions, so this is minutes of host time under TCG; a healthy device answers in
/// well under a second.
pub const POLL_LIMIT: u64 = 1 << 34;

/// The feature bits a device offers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FeatureBits(pub u32);

impl fmt::Display for FeatureBits {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:#010x}", self.0)
    }
}

/// The number of entries of a virtqueue.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct QueueSize(pub u16);

impl fmt::Display for QueueSize {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// A number of 512-byte sectors.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SectorCount(pub u64);

impl fmt::Display for SectorCount {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// Why the device could not be brought up.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum VirtioBlkError {
    /// No transitional virtio-blk function on any PCI bus.
    #[error("no virtio-blk device (1af4:1001) on the PCI bus")]
    NotFound,
    /// Base address register 0 is not the legacy I/O range.
    #[error("virtio-blk at {0} has no legacy I/O port range in BAR0")]
    NoIoBar(PciAddress),
    /// The device does not offer `VIRTIO_BLK_F_FLUSH`, without which no commit is durable.
    #[error("virtio-blk offers features {0}, without VIRTIO_BLK_F_FLUSH")]
    FlushNotOffered(FeatureBits),
    /// The request queue does not exist.
    #[error("virtio-blk has no request queue")]
    QueueMissing,
    /// The request queue cannot hold one request.
    #[error("virtio-blk request queue has {0} entries, fewer than one request needs")]
    QueueTooSmall(QueueSize),
    /// The request queue is larger than the driver supports.
    #[error("virtio-blk request queue has {0} entries, more than the driver supports")]
    QueueTooLarge(QueueSize),
    /// The kernel heap could not provide the ring or the request page.
    #[error("out of memory for the virtio-blk ring")]
    OutOfMemory,
    /// The ring lies above the 16 TiB a legacy device can address.
    #[error("virtio-blk ring at {0} is beyond the reach of a legacy device")]
    RingOutOfReach(PhysAddr),
    /// The device is shorter than the two slots of the build's geometry.
    #[error("virtio-blk has {0} sectors, fewer than two slots of {slot} sectors", slot = SLOT_SECTORS)]
    ShorterThanSlots(SectorCount),
}

/// What travels in the data descriptor of a request.
#[derive(Clone, Copy, PartialEq, Eq)]
enum DataPhase {
    /// No data descriptor (flush).
    None,
    /// The device fills the sector buffer (read).
    DeviceWrites,
    /// The device reads the sector buffer (write).
    DeviceReads,
}

/// The virtio-blk device that holds the two checkpoint slots.
#[derive(Debug)]
pub struct VirtioBlk {
    address: PciAddress,
    io: Port,
    features: FeatureBits,
    capacity: SectorCount,
    queue_size: u16,
    /// The virtqueue: descriptor table, available ring and used ring.
    ring: NonNull<u8>,
    /// Byte offset of the used ring inside `ring`.
    used_offset: usize,
    /// One page: request header, status byte and sector buffer.
    request: NonNull<u8>,
    request_phys: PhysAddr,
    /// The next value of the available ring's index.
    available_index: u16,
    /// The used ring's index after the last request this driver consumed.
    used_index: u16,
    /// Set when a request went unanswered; every later request fails.
    failed: bool,
}

impl VirtioBlk {
    /// Finds the device, negotiates features, sets up the request queue and reads the
    /// capacity.
    ///
    /// # Errors
    ///
    /// [`VirtioBlkError`] for each way the device can be missing or unusable. The device
    /// is left in the `FAILED` state when it was found but could not be used.
    pub fn init() -> Result<Self, VirtioBlkError> {
        let address = pci::find_device(VIRTIO_VENDOR, VIRTIO_BLK_TRANSITIONAL)
            .ok_or(VirtioBlkError::NotFound)?;
        let io = address.io_bar0().ok_or(VirtioBlkError::NoIoBar(address))?;
        address.enable_io_and_bus_master();
        Self::bring_up(address, io).inspect_err(|_| {
            // SAFETY: the status register of the device this driver owns.
            unsafe { outb(io.offset(REG_STATUS), STATUS_FAILED) };
        })
    }

    fn bring_up(address: PciAddress, io: Port) -> Result<Self, VirtioBlkError> {
        // SAFETY: `io` is the legacy register block of a virtio device found on the PCI
        // bus; the sequence below is the legacy initialisation the device expects. The
        // ring handed to the device is zeroed heap memory that is never freed.
        unsafe {
            outb(io.offset(REG_STATUS), 0); // reset
            outb(io.offset(REG_STATUS), STATUS_ACKNOWLEDGE);
            outb(io.offset(REG_STATUS), STATUS_ACKNOWLEDGE | STATUS_DRIVER);

            let features = FeatureBits(inl(io.offset(REG_HOST_FEATURES)));
            if features.0 & FEATURE_FLUSH == 0 {
                return Err(VirtioBlkError::FlushNotOffered(features));
            }
            outl(io.offset(REG_GUEST_FEATURES), FEATURE_FLUSH);

            outw(io.offset(REG_QUEUE_SELECT), 0);
            let queue_size = inw(io.offset(REG_QUEUE_SIZE));
            if queue_size == 0 {
                return Err(VirtioBlkError::QueueMissing);
            }
            if queue_size < CHAIN_LENGTH {
                return Err(VirtioBlkError::QueueTooSmall(QueueSize(queue_size)));
            }
            if queue_size > MAX_QUEUE_SIZE {
                return Err(VirtioBlkError::QueueTooLarge(QueueSize(queue_size)));
            }

            // Legacy layout: descriptors, then the available ring, then the used ring
            // on the next page boundary.
            let entries = usize::from(queue_size);
            let used_offset =
                (DESCRIPTOR_SIZE * entries + 6 + 2 * entries).next_multiple_of(PAGE_SIZE);
            let ring_size = used_offset + (6 + 8 * entries).next_multiple_of(PAGE_SIZE);
            let ring = allocate_pages(ring_size)?;
            let request = allocate_pages(PAGE_SIZE)?;

            let ring_phys = kernel_virt_to_phys(VirtAddr(ring.as_ptr() as u64));
            let frame = u32::try_from(ring_phys.0 >> 12)
                .map_err(|_| VirtioBlkError::RingOutOfReach(ring_phys))?;
            // The driver polls: ask the device not to raise interrupts.
            store(
                ring.as_ptr(),
                DESCRIPTOR_SIZE * entries,
                AVAILABLE_NO_INTERRUPT,
            );
            outl(io.offset(REG_QUEUE_ADDRESS), frame);

            outb(
                io.offset(REG_STATUS),
                STATUS_ACKNOWLEDGE | STATUS_DRIVER | STATUS_DRIVER_OK,
            );

            let low = u64::from(inl(io.offset(REG_CONFIG_CAPACITY)));
            let high = u64::from(inl(io.offset(REG_CONFIG_CAPACITY + 4)));
            let capacity = SectorCount((high << 32) | low);
            if capacity.0 < SLOT_SECTORS.saturating_mul(2) {
                return Err(VirtioBlkError::ShorterThanSlots(capacity));
            }

            Ok(Self {
                address,
                io,
                features,
                capacity,
                queue_size,
                ring,
                used_offset,
                request,
                request_phys: kernel_virt_to_phys(VirtAddr(request.as_ptr() as u64)),
                available_index: 0,
                used_index: 0,
                failed: false,
            })
        }
    }

    /// Where the device sits on the PCI bus.
    #[must_use]
    pub const fn pci_address(&self) -> PciAddress {
        self.address
    }

    /// The first port of the legacy register block.
    #[must_use]
    pub const fn io_base(&self) -> Port {
        self.io
    }

    /// The feature bits the device offered.
    #[must_use]
    pub const fn offered_features(&self) -> FeatureBits {
        self.features
    }

    /// The size of the device in sectors: two slots and the arena.
    #[must_use]
    pub const fn capacity(&self) -> SectorCount {
        self.capacity
    }

    /// Whether a request went unanswered and the device was shut down.
    #[must_use]
    pub const fn has_failed(&self) -> bool {
        self.failed
    }

    /// Runs one request to completion.
    fn submit(&mut self, request_type: u32, sector: u64, data: DataPhase) -> Result<(), DevError> {
        if self.failed {
            return Err(DevError::Io);
        }
        let entries = usize::from(self.queue_size);
        let ring = self.ring.as_ptr();
        let request = self.request.as_ptr();
        let header_phys = self.request_phys.0 + REQUEST_HEADER_OFFSET as u64;
        let status_phys = self.request_phys.0 + REQUEST_STATUS_OFFSET as u64;
        let data_phys = self.request_phys.0 + REQUEST_DATA_OFFSET as u64;

        // SAFETY: `ring` and `request` are live, page-aligned heap allocations of the
        // sizes computed in `bring_up`, owned by this driver. Every offset below is
        // inside them and a multiple of the size of the value stored or loaded:
        // descriptors 0 to 2 (`queue_size >= CHAIN_LENGTH`), the available ring after
        // the descriptor table, the used ring at `used_offset`, and the three parts of
        // the request page. No request is in flight when this function starts, so the
        // device does not touch the memory until the available index is published.
        unsafe {
            store(request, REQUEST_HEADER_OFFSET, request_type);
            store(request, REQUEST_HEADER_OFFSET + 4, 0u32);
            store(request, REQUEST_HEADER_OFFSET + 8, sector);
            store(request, REQUEST_STATUS_OFFSET, STATUS_UNWRITTEN);

            let (data_flags, header_next) = match data {
                DataPhase::None => (DESCRIPTOR_NEXT, 2),
                DataPhase::DeviceWrites => (DESCRIPTOR_NEXT | DESCRIPTOR_DEVICE_WRITES, 1),
                DataPhase::DeviceReads => (DESCRIPTOR_NEXT, 1),
            };
            let header = Descriptor {
                address: header_phys,
                length: HEADER_SIZE,
                flags: DESCRIPTOR_NEXT,
                next: header_next,
            };
            let sector_buffer = Descriptor {
                address: data_phys,
                length: SECTOR_LENGTH,
                flags: data_flags,
                next: 2,
            };
            let status = Descriptor {
                address: status_phys,
                length: 1,
                flags: DESCRIPTOR_DEVICE_WRITES,
                next: 0,
            };
            store(ring, 0, header);
            store(ring, DESCRIPTOR_SIZE, sector_buffer);
            store(ring, 2 * DESCRIPTOR_SIZE, status);

            // Publish descriptor chain 0 in the next slot of the available ring, whose
            // layout is: flags, index, then one 16-bit entry per slot.
            let available = DESCRIPTOR_SIZE * entries;
            let slot = usize::from(self.available_index) % entries;
            store(ring, available + 4 + 2 * slot, 0u16);
            fence(Ordering::SeqCst);
            self.available_index = self.available_index.wrapping_add(1);
            store(ring, available + 2, self.available_index);
            fence(Ordering::SeqCst);
            outw(self.io.offset(REG_QUEUE_NOTIFY), 0);

            // Wait for the device to move the used index past this request. The used
            // ring is: flags, index, then one (chain id, length) pair per element.
            let expected = self.used_index.wrapping_add(1);
            let mut polls = 0u64;
            while load::<u16>(ring, self.used_offset + 2) != expected {
                polls += 1;
                if polls > POLL_LIMIT {
                    self.shut_down();
                    return Err(DevError::Io);
                }
                core::hint::spin_loop();
            }
            fence(Ordering::SeqCst);
            let element = usize::from(self.used_index) % entries;
            let chain = load::<u32>(ring, self.used_offset + 4 + 8 * element);
            self.used_index = expected;
            if chain != 0 {
                // The device answered for a chain that was never submitted.
                self.shut_down();
                return Err(DevError::Io);
            }
            if load::<u8>(request, REQUEST_STATUS_OFFSET) == STATUS_OK {
                Ok(())
            } else {
                Err(DevError::Io)
            }
        }
    }

    /// Resets the device so that it stops using the driver's memory, and fails every
    /// later request.
    fn shut_down(&mut self) {
        self.failed = true;
        // SAFETY: the status register of the device this driver owns; writing zero
        // resets it.
        unsafe { outb(self.io.offset(REG_STATUS), 0) };
        // SAFETY: as above; reading the status back completes the reset.
        let _ = unsafe { inb(self.io.offset(REG_STATUS)) };
    }

    const fn check_range(&self, lba: Lba) -> Result<(), DevError> {
        if lba.0 < self.capacity.0 {
            Ok(())
        } else {
            Err(DevError::OutOfRange(lba))
        }
    }
}

impl BlockDevice for VirtioBlk {
    fn geometry(&self) -> Geometry {
        geometry_of(self.capacity)
    }

    fn read_sector(&mut self, lba: Lba) -> Result<[u8; SECTOR_SIZE], DevError> {
        self.check_range(lba)?;
        self.submit(REQUEST_IN, lba.0, DataPhase::DeviceWrites)?;
        let mut sector = [0u8; SECTOR_SIZE];
        // SAFETY: the sector buffer is the 512 bytes at `REQUEST_DATA_OFFSET` of the
        // request page, the request has completed, so the device no longer writes it,
        // and `sector` is a distinct local array.
        unsafe {
            self.request
                .as_ptr()
                .add(REQUEST_DATA_OFFSET)
                .copy_to_nonoverlapping(sector.as_mut_ptr(), SECTOR_SIZE);
        }
        Ok(sector)
    }

    fn write_sector(&mut self, lba: Lba, data: &[u8; SECTOR_SIZE]) -> Result<(), DevError> {
        self.check_range(lba)?;
        if self.failed {
            return Err(DevError::Io);
        }
        // SAFETY: as in `read_sector`; no request is in flight, and `data` cannot alias
        // the request page, which only this driver holds.
        unsafe {
            self.request
                .as_ptr()
                .add(REQUEST_DATA_OFFSET)
                .copy_from_nonoverlapping(data.as_ptr(), SECTOR_SIZE);
        }
        self.submit(REQUEST_OUT, lba.0, DataPhase::DeviceReads)
    }

    fn flush(&mut self) -> Result<(), DevError> {
        self.submit(REQUEST_FLUSH, 0, DataPhase::None)
    }
}

/// The geometry of a device of `capacity` sectors.
///
/// Two slots of the build's size ([`SLOT_SECTORS`], from `slot-sectors.txt`), and every
/// sector after them as the arena. A device shorter than two slots is refused by
/// [`VirtioBlk::init`]; here it gets an empty arena.
#[must_use]
pub const fn geometry_of(capacity: SectorCount) -> Geometry {
    Geometry {
        slot_sectors: SLOT_SECTORS,
        arena_sectors: capacity.0.saturating_sub(SLOT_SECTORS.saturating_mul(2)),
    }
}

/// Zeroed, page-aligned memory from the kernel heap that is never freed.
fn allocate_pages(size: usize) -> Result<NonNull<u8>, VirtioBlkError> {
    let layout =
        Layout::from_size_align(size, PAGE_SIZE).map_err(|_| VirtioBlkError::OutOfMemory)?;
    // SAFETY: `size` is not zero at either call site.
    NonNull::new(unsafe { alloc_zeroed(layout) }).ok_or(VirtioBlkError::OutOfMemory)
}

/// One entry of the descriptor table, in the layout the device reads.
#[derive(Clone, Copy)]
#[repr(C)]
struct Descriptor {
    address: u64,
    length: u32,
    flags: u16,
    next: u16,
}

/// Stores `value` at byte `offset` of a buffer shared with the device.
///
/// # Safety
///
/// `base` must be page aligned, `offset` a multiple of the alignment of `T`, and
/// `offset + size_of::<T>()` inside the buffer; the device must not be using the bytes.
unsafe fn store<T: Copy>(base: *mut u8, offset: usize, value: T) {
    // SAFETY: the caller guarantees bounds and exclusivity. A page-aligned base plus a
    // multiple of the alignment of `T` is aligned for `T`, which is what the lint
    // cannot see.
    #[allow(clippy::cast_ptr_alignment)]
    unsafe {
        base.add(offset).cast::<T>().write_volatile(value);
    }
}

/// Loads a `T` from byte `offset` of a buffer shared with the device.
///
/// # Safety
///
/// As for [`store`]; `T` must be valid for any bit pattern, since the device wrote it.
unsafe fn load<T: Copy>(base: *mut u8, offset: usize) -> T {
    // SAFETY: as in `store`.
    #[allow(clippy::cast_ptr_alignment)]
    unsafe {
        base.add(offset).cast::<T>().read_volatile()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_arena_is_every_sector_after_the_two_slots() {
        let two_slots = SLOT_SECTORS * 2;
        assert_eq!(
            geometry_of(SectorCount(two_slots + 2664)),
            Geometry {
                slot_sectors: SLOT_SECTORS,
                arena_sectors: 2664,
            }
        );
        assert_eq!(geometry_of(SectorCount(two_slots)).arena_sectors, 0);
        // An odd arena is fine: sectors past the last whole block are never used.
        assert_eq!(geometry_of(SectorCount(two_slots + 9)).arena_sectors, 9);
        assert_eq!(geometry_of(SectorCount(1)).arena_sectors, 0);
    }
}

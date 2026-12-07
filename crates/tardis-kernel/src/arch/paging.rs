//! Adding 4 KiB mappings to the kernel's address space.
//!
//! Limine's page tables stay in use. From base revision 3 on, the higher-half direct map
//! covers RAM and the framebuffer only, so memory-mapped devices such as the local APIC
//! need a mapping of their own ([`map_device_page`]). The task's region must sit at
//! virtual addresses that no build of the kernel moves, so its pages are mapped too
//! ([`map_memory_page`]). Both add pages to the live tables, taking any missing
//! intermediate table from a small static pool.
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicUsize, Ordering};

use super::cpu::{invlpg, read_cr3};
use crate::mem::{self, PhysAddr, VirtAddr};

const ENTRIES: usize = 512;
const PRESENT: u64 = 1 << 0;
const WRITABLE: u64 = 1 << 1;
const WRITE_THROUGH: u64 = 1 << 3;
const CACHE_DISABLE: u64 = 1 << 4;
const HUGE: u64 = 1 << 7;
const ADDRESS_MASK: u64 = 0x000f_ffff_ffff_f000;

/// Intermediate tables the kernel may add. One page in an empty region needs three; the
/// local APIC page and the task's region use three between them, the rest is head room.
const POOL_TABLES: usize = 8;

#[repr(C, align(4096))]
struct Table(UnsafeCell<[u64; ENTRIES]>);

// SAFETY: a table is written only through the active page tables by `map_device_page`,
// which runs on the one CPU with interrupt handlers that never map memory.
unsafe impl Sync for Table {}

static POOL: [Table; POOL_TABLES] = [const { Table(UnsafeCell::new([0; ENTRIES])) }; POOL_TABLES];
static POOL_USED: AtomicUsize = AtomicUsize::new(0);

/// Why a page could not be mapped.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum MapError {
    /// The virtual address is not page aligned.
    #[error("virtual address {0} is not page aligned")]
    Unaligned(VirtAddr),
    /// The virtual address lies under a huge-page mapping.
    #[error("virtual address {0} is covered by a huge page")]
    HugePage(VirtAddr),
    /// The virtual address is mapped already.
    #[error("virtual address {0} is already mapped")]
    AlreadyMapped(VirtAddr),
    /// The static pool of page tables is used up.
    #[error("out of page tables while mapping {0}")]
    OutOfTables(VirtAddr),
}

/// Maps the 4 KiB page at `virt` to the device page at `phys`: writable, uncached.
///
/// # Errors
///
/// [`MapError`] when the address is unaligned, already mapped, under a huge page, or the
/// table pool is exhausted. Nothing is unmapped on failure; intermediate tables added on
/// the way stay in place and are empty.
///
/// # Safety
///
/// `phys` must be the page of a memory-mapped device (or otherwise memory the caller may
/// alias), and `virt` must be an address the kernel uses for nothing else. Interrupts
/// may be enabled, but no handler may map memory.
pub unsafe fn map_device_page(phys: PhysAddr, virt: VirtAddr) -> Result<(), MapError> {
    // SAFETY: the caller's contract is the one `map_page` asks for.
    unsafe { map_page(phys, virt, WRITE_THROUGH | CACHE_DISABLE) }
}

/// Maps the 4 KiB page at `virt` to the page of RAM at `phys`: writable, executable,
/// cached.
///
/// # Errors
///
/// As for [`map_device_page`].
///
/// # Safety
///
/// `phys` must be a page of RAM that the caller owns and reaches through no other
/// mapping while this one is in use, and `virt` must be an address the kernel uses for
/// nothing else. Interrupts may be enabled, but no handler may map memory.
pub unsafe fn map_memory_page(phys: PhysAddr, virt: VirtAddr) -> Result<(), MapError> {
    // SAFETY: the caller's contract is the one `map_page` asks for.
    unsafe { map_page(phys, virt, 0) }
}

/// Maps `virt` to `phys`, present and writable, with the extra entry bits `attributes`.
///
/// # Safety
///
/// The contract of [`map_device_page`] or of [`map_memory_page`].
unsafe fn map_page(phys: PhysAddr, virt: VirtAddr, attributes: u64) -> Result<(), MapError> {
    if virt.0 & 0xfff != 0 {
        return Err(MapError::Unaligned(virt));
    }
    let mut table = PhysAddr(read_cr3() & ADDRESS_MASK);
    for level in [3u32, 2, 1] {
        let entry = entry_pointer(table, virt, level);
        // SAFETY: `entry` points into a live page table reached through the direct map.
        let value = unsafe { entry.read_volatile() };
        if value & PRESENT == 0 {
            let fresh = allocate_table().ok_or(MapError::OutOfTables(virt))?;
            // SAFETY: as above; the new table is zeroed and owned by the page tables
            // from here on.
            unsafe { entry.write_volatile(fresh.0 | PRESENT | WRITABLE) };
            table = fresh;
        } else if value & HUGE != 0 {
            return Err(MapError::HugePage(virt));
        } else {
            table = PhysAddr(value & ADDRESS_MASK);
        }
    }
    let entry = entry_pointer(table, virt, 0);
    // SAFETY: `entry` points into a live page table reached through the direct map.
    unsafe {
        if entry.read_volatile() & PRESENT != 0 {
            return Err(MapError::AlreadyMapped(virt));
        }
        entry.write_volatile((phys.0 & ADDRESS_MASK) | PRESENT | WRITABLE | attributes);
    }
    invlpg(virt.0);
    Ok(())
}

/// Pointer to the entry for `virt` in the table at `table`, at paging level `level`
/// (3 = top level, 0 = page table).
fn entry_pointer(table: PhysAddr, virt: VirtAddr, level: u32) -> *mut u64 {
    // The mask keeps nine bits, so the index fits any `usize`.
    #[allow(clippy::cast_possible_truncation)]
    let index = ((virt.0 >> (12 + 9 * level)) & 0x1ff) as usize;
    let base = mem::phys_to_virt(table).0 as *mut u64;
    // SAFETY: `index` is below 512, so the pointer stays inside the 4 KiB table.
    unsafe { base.add(index) }
}

/// Takes a zeroed table from the pool and returns its physical address.
fn allocate_table() -> Option<PhysAddr> {
    let index = POOL_USED.fetch_add(1, Ordering::SeqCst);
    let table = POOL.get(index)?;
    Some(mem::kernel_virt_to_phys(VirtAddr(table.0.get() as u64)))
}

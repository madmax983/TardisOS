//! Address types and the two translations the kernel needs.
//!
//! - Physical to virtual through Limine's higher-half direct map (RAM and framebuffer).
//! - Kernel-image virtual to physical. Limine loads the image into one contiguous
//!   physical range, so this is a constant offset. The heap and every other static live
//!   in the image, which is how drivers obtain physical addresses for device rings.
use core::fmt;
use core::sync::atomic::{AtomicU64, Ordering};

/// A physical memory address.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct PhysAddr(pub u64);

/// A virtual memory address.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct VirtAddr(pub u64);

impl fmt::Display for PhysAddr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:#x}", self.0)
    }
}

impl fmt::Display for VirtAddr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:#x}", self.0)
    }
}

/// Where the bootloader put things.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Layout {
    /// Virtual address at which physical address 0 is mapped.
    pub direct_map_base: VirtAddr,
    /// Physical address of the start of the kernel image.
    pub kernel_phys_base: PhysAddr,
    /// Virtual address of the start of the kernel image.
    pub kernel_virt_base: VirtAddr,
}

static DIRECT_MAP_BASE: AtomicU64 = AtomicU64::new(0);
static KERNEL_PHYS_BASE: AtomicU64 = AtomicU64::new(0);
static KERNEL_VIRT_BASE: AtomicU64 = AtomicU64::new(0);

/// Records the layout reported by the bootloader. Call once, before any translation.
pub fn init(layout: Layout) {
    DIRECT_MAP_BASE.store(layout.direct_map_base.0, Ordering::SeqCst);
    KERNEL_PHYS_BASE.store(layout.kernel_phys_base.0, Ordering::SeqCst);
    KERNEL_VIRT_BASE.store(layout.kernel_virt_base.0, Ordering::SeqCst);
}

/// The direct-map address of physical address `phys`.
///
/// Only RAM and the framebuffer are behind the direct map; device memory is not.
#[must_use]
pub fn phys_to_virt(phys: PhysAddr) -> VirtAddr {
    VirtAddr(DIRECT_MAP_BASE.load(Ordering::SeqCst).wrapping_add(phys.0))
}

/// The physical address behind `virt`, which must point into the kernel image (code,
/// statics or the heap).
#[must_use]
pub fn kernel_virt_to_phys(virt: VirtAddr) -> PhysAddr {
    PhysAddr(
        virt.0
            .wrapping_sub(KERNEL_VIRT_BASE.load(Ordering::SeqCst))
            .wrapping_add(KERNEL_PHYS_BASE.load(Ordering::SeqCst)),
    )
}

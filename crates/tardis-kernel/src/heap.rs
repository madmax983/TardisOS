//! The kernel heap: a free-list allocator over a static region.
//!
//! `tardis-slot` uses `alloc` (`Vec`), and the virtio driver takes its ring and request
//! buffers from here. The region is part of the kernel image, so
//! [`kernel_virt_to_phys`](crate::mem::kernel_virt_to_phys) translates heap pointers.
//!
//! The heap holds kernel state only. It never enters a checkpoint, so the order of
//! allocations has no bearing on checkpoint bytes.
use core::cell::UnsafeCell;

use linked_list_allocator::LockedHeap;

/// Size of the heap in bytes.
pub const HEAP_SIZE: usize = 4 * 1024 * 1024;

#[repr(C, align(4096))]
struct Region(UnsafeCell<[u8; HEAP_SIZE]>);

// SAFETY: the region is handed to the allocator once, in `init`, and only the allocator
// touches it afterwards.
unsafe impl Sync for Region {}

static REGION: Region = Region(UnsafeCell::new([0; HEAP_SIZE]));

#[cfg_attr(not(test), global_allocator)]
static ALLOCATOR: LockedHeap = LockedHeap::empty();

/// Gives the static region to the allocator.
///
/// # Safety
///
/// Must be called exactly once, before the first allocation.
pub unsafe fn init() {
    // SAFETY: the region is a static of `HEAP_SIZE` bytes used for nothing else, and the
    // caller guarantees this runs once.
    unsafe {
        ALLOCATOR
            .lock()
            .init(REGION.0.get().cast::<u8>(), HEAP_SIZE);
    }
}

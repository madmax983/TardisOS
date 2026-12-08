//! The Limine boot protocol: what the kernel asks of the bootloader and what it got.
use limine::request::{
    ExecutableAddressRequest, FramebufferRequest, HhdmRequest, RequestsEndMarker,
    RequestsStartMarker, StackSizeRequest,
};
use limine::BaseRevision;

use tardis_kernel::framebuffer::{Framebuffer, PixelLayout};
use tardis_kernel::mem::{Layout, PhysAddr, VirtAddr};

/// Bytes of kernel stack requested from the bootloader. Hashing and encoding a checkpoint
/// run on this stack, so it is larger than Limine's 64 KiB default.
const STACK_SIZE: u64 = 256 * 1024;

#[used]
#[link_section = ".requests_start_marker"]
static REQUESTS_START: RequestsStartMarker = RequestsStartMarker::new();

/// Base revision 3: the direct map covers RAM and the framebuffer, not device memory.
#[used]
#[link_section = ".requests"]
static BASE_REVISION: BaseRevision = BaseRevision::with_revision(3);

#[used]
#[link_section = ".requests"]
static STACK_SIZE_REQUEST: StackSizeRequest = StackSizeRequest::new().with_size(STACK_SIZE);

#[used]
#[link_section = ".requests"]
static HHDM_REQUEST: HhdmRequest = HhdmRequest::new();

#[used]
#[link_section = ".requests"]
static EXECUTABLE_ADDRESS_REQUEST: ExecutableAddressRequest = ExecutableAddressRequest::new();

#[used]
#[link_section = ".requests"]
static FRAMEBUFFER_REQUEST: FramebufferRequest = FramebufferRequest::new();

#[used]
#[link_section = ".requests_end_marker"]
static REQUESTS_END: RequestsEndMarker = RequestsEndMarker::new();

/// Whether the bootloader speaks the base revision the kernel was built for.
#[must_use]
pub fn base_revision_supported() -> bool {
    BASE_REVISION.is_supported()
}

/// The memory layout reported by the bootloader, or `None` if it answered neither the
/// direct-map nor the executable-address request.
#[must_use]
pub fn memory_layout() -> Option<Layout> {
    let direct_map = HHDM_REQUEST.get_response()?;
    let executable = EXECUTABLE_ADDRESS_REQUEST.get_response()?;
    Some(Layout {
        direct_map_base: VirtAddr(direct_map.offset()),
        kernel_phys_base: PhysAddr(executable.physical_base()),
        kernel_virt_base: VirtAddr(executable.virtual_base()),
    })
}

/// The first framebuffer the bootloader set up, if it has a 32-bit pixel format the
/// renderer supports.
#[must_use]
pub fn framebuffer() -> Option<Framebuffer> {
    let response = FRAMEBUFFER_REQUEST.get_response()?;
    let first = response.framebuffers().next()?;
    if first.bpp() != 32 {
        return None;
    }
    let layout = PixelLayout {
        width: usize::try_from(first.width()).ok()?,
        height: usize::try_from(first.height()).ok()?,
        pitch: usize::try_from(first.pitch()).ok()?,
        red_shift: first.red_mask_shift(),
        green_shift: first.green_mask_shift(),
        blue_shift: first.blue_mask_shift(),
    };
    // SAFETY: Limine reports a mapped linear framebuffer of `pitch * height` bytes that
    // stays valid for the life of the kernel, and nothing else in the kernel writes it.
    unsafe { Framebuffer::new(first.addr(), layout) }
}

//! A cell for statics that are written during single-threaded boot.
use core::cell::UnsafeCell;

/// Interior mutability for a `static` that the boot path initialises before interrupts
/// are enabled and that is read-only, or owned by one driver, afterwards.
///
/// The kernel has one CPU and one address space. The cell hands out a raw pointer and
/// leaves every access `unsafe`, so each use states why nothing else touches the value
/// at that moment.
#[repr(transparent)]
pub struct BootCell<T>(UnsafeCell<T>);

// SAFETY: the kernel runs on one CPU. Every access goes through the raw pointer in an
// `unsafe` block whose comment argues exclusivity with respect to interrupt handlers.
unsafe impl<T> Sync for BootCell<T> {}

impl<T> BootCell<T> {
    /// A cell holding `value`.
    pub const fn new(value: T) -> Self {
        Self(UnsafeCell::new(value))
    }

    /// A raw pointer to the value.
    pub const fn as_ptr(&self) -> *mut T {
        self.0.get()
    }
}

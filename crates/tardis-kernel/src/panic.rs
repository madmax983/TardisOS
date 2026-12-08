//! The panic handler.
//!
//! A panic means the kernel cannot go on: a boot step failed, or an invariant broke. It
//! prints one `# PANIC` line with the location and message and leaves QEMU with the
//! failure exit code. It never returns into kernel code and never touches the disk.
use core::panic::PanicInfo;

use crate::arch::cpu::disable_interrupts;
use crate::debug_exit::{self, ExitCode};
use crate::serial_println;

#[panic_handler]
fn panic(info: &PanicInfo<'_>) -> ! {
    disable_interrupts();
    // The panicking code may have been in the middle of a line.
    serial_println!();
    match info.location() {
        Some(location) => serial_println!(
            "# PANIC at {}:{}: {}",
            location.file(),
            location.line(),
            info.message()
        ),
        None => serial_println!("# PANIC: {}", info.message()),
    }
    debug_exit::exit(ExitCode::FAILURE)
}

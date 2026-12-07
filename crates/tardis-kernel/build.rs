//! Build script of the kernel.
//!
//! It does four things:
//!
//! - passes the link script and a static, non-relocatable link to the linker;
//! - reads the checkpoint interval `TARDIS_N` (machine steps between commits) from the
//!   environment and compiles it in;
//! - reads `crates/tardis-harness/slot-sectors.txt`, the single source of truth for the
//!   slot size of a blank checkpoint image (`scripts/make-disk.sh` and the harness read
//!   the same file), and compiles it in;
//! - generates the 256 interrupt entry stubs.
use std::env;
use std::fmt::Write as _;
use std::fs;
use std::path::PathBuf;

/// Default checkpoint interval in machine steps. See the README for how it was chosen.
const DEFAULT_N: u64 = 10_000_000;

/// The local APIC timer counts in a 32-bit register and fires `count + 1` instructions
/// after it is armed. The kernel arms it with `N - 1 + 16`, sixteen being the
/// instructions of the resume path between the arming store and the task
/// (`task::RESUME_PATH`), so that value must fit the register. The kernel checks the
/// same thing again at boot with the real path length.
const MIN_N: u64 = 2;
const MAX_N: u64 = (1 << 32) - 16;

/// Vectors for which the CPU pushes an error code.
const HAS_ERROR_CODE: [u32; 10] = [8, 10, 11, 12, 13, 14, 17, 21, 29, 30];

fn main() -> Result<(), String> {
    let manifest_dir = PathBuf::from(var("CARGO_MANIFEST_DIR")?);
    let out_dir = PathBuf::from(var("OUT_DIR")?);

    let script = manifest_dir.join("linker.ld");
    println!("cargo:rerun-if-changed={}", script.display());
    println!("cargo:rustc-link-arg-bins=-T{}", script.display());
    println!("cargo:rustc-link-arg-bins=--no-pie");
    println!("cargo:rustc-link-arg-bins=-zmax-page-size=0x1000");

    println!("cargo:rerun-if-env-changed=TARDIS_N");
    let n = match env::var("TARDIS_N") {
        Ok(text) => text
            .trim()
            .parse::<u64>()
            .map_err(|e| format!("TARDIS_N={text:?} is not a decimal integer: {e}"))?,
        Err(env::VarError::NotPresent) => DEFAULT_N,
        Err(e) => return Err(format!("TARDIS_N: {e}")),
    };
    if !(MIN_N..=MAX_N).contains(&n) {
        return Err(format!("TARDIS_N={n} is outside {MIN_N}..={MAX_N}"));
    }
    println!("cargo:rustc-env=TARDIS_N={n}");

    let geometry = manifest_dir.join("../tardis-harness/slot-sectors.txt");
    println!("cargo:rerun-if-changed={}", geometry.display());
    let text = fs::read_to_string(&geometry).map_err(|e| format!("{}: {e}", geometry.display()))?;
    let slot_sectors = text
        .trim()
        .parse::<u64>()
        .map_err(|e| format!("{}: not a decimal integer: {e}", geometry.display()))?;
    if slot_sectors < 2 {
        return Err(format!(
            "{}: {slot_sectors} sectors; a slot needs a header and a payload sector",
            geometry.display()
        ));
    }
    println!("cargo:rustc-env=TARDIS_SLOT_SECTORS={slot_sectors}");

    let stubs = out_dir.join("isr_stubs.s");
    fs::write(&stubs, isr_stubs()).map_err(|e| format!("{}: {e}", stubs.display()))?;
    println!("cargo:rerun-if-changed=build.rs");
    Ok(())
}

fn var(name: &str) -> Result<String, String> {
    env::var(name).map_err(|e| format!("{name}: {e}"))
}

/// One entry stub per vector, and a table of their addresses.
///
/// Every stub leaves the same frame for `isr_common` (in `src/arch/idt.rs`): an error
/// code, pushed by the CPU or a zero pushed here, and then the vector number.
fn isr_stubs() -> String {
    let mut text = String::from(".section .text.isr_stubs, \"ax\"\n");
    for vector in 0..256u32 {
        let _ = writeln!(text, "isr_stub_{vector}:");
        if !HAS_ERROR_CODE.contains(&vector) {
            text.push_str("    push 0\n");
        }
        let _ = writeln!(text, "    push {vector}\n    jmp isr_common");
    }
    text.push_str(".section .rodata.isr_stub_table, \"a\"\n.balign 8\n");
    text.push_str(".global isr_stub_table\nisr_stub_table:\n");
    for vector in 0..256u32 {
        let _ = writeln!(text, "    .quad isr_stub_{vector}");
    }
    text
}

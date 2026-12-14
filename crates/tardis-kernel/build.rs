//! Build script of the kernel.
//!
//! It does five things:
//!
//! - passes the link script and a static, non-relocatable link to the linker;
//! - reads the checkpoint interval `TARDIS_N` (machine steps between commits) from the
//!   environment and compiles it in;
//! - reads the retention `TARDIS_K` (epochs a root keeps) from the environment and
//!   compiles it in;
//! - reads `crates/tardis-harness/slot-sectors.txt` and `arena-sectors.txt`, the single
//!   source of truth for the geometry of a blank checkpoint image (`scripts/make-disk.sh`
//!   and the harness read the same files), checks them against what
//!   `tardis_epoch::Layout` requires for K and the task's cells (`src/region.rs`), and
//!   compiles them in. The arena file must hold exactly what the default K needs, so a
//!   change to the task's cells fails the build until the file is written again;
//! - generates the 256 interrupt entry stubs.
use std::env;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use tardis_epoch::Layout;

/// The task's page layout, shared with the kernel.
#[allow(dead_code)]
mod region {
    include!("src/region.rs");
}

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

    println!("cargo:rerun-if-env-changed=TARDIS_K");
    let k = match env::var("TARDIS_K") {
        Ok(text) => text
            .trim()
            .parse::<u64>()
            .map_err(|e| format!("TARDIS_K={text:?} is not a decimal integer: {e}"))?,
        Err(env::VarError::NotPresent) => region::DEFAULT_RETENTION,
        Err(e) => return Err(format!("TARDIS_K: {e}")),
    };
    if k == 0 {
        return Err("TARDIS_K=0: a root must retain at least one epoch".to_owned());
    }
    println!("cargo:rustc-env=TARDIS_K={k}");

    let cells = region::TASK_CELLS as u64;
    let slot_file = manifest_dir.join("../tardis-harness/slot-sectors.txt");
    let slot_sectors = read_sectors(&slot_file)?;
    let slot_needed = Layout::required_slot_sectors(k, cells)
        .ok_or_else(|| format!("a root of {k} entries of {cells} cells cannot be addressed"))?;
    if slot_sectors < slot_needed {
        return Err(format!(
            "{}: {slot_sectors} sectors per slot; a root of K={k} epochs of {cells} cells \
             needs {slot_needed}",
            slot_file.display()
        ));
    }
    println!("cargo:rustc-env=TARDIS_SLOT_SECTORS={slot_sectors}");

    let arena_file = manifest_dir.join("../tardis-harness/arena-sectors.txt");
    let arena_sectors = read_sectors(&arena_file)?;
    let arena_for = |k: u64| {
        Layout::required_arena_sectors(k, cells)
            .ok_or_else(|| format!("an arena for K={k} and {cells} cells cannot be addressed"))
    };
    let default_arena = arena_for(region::DEFAULT_RETENTION)?;
    if arena_sectors != default_arena {
        return Err(format!(
            "{}: {arena_sectors} sectors, but the default K={} and the task's {cells} cells \
             need exactly {default_arena}; write that number into the file",
            arena_file.display(),
            region::DEFAULT_RETENTION
        ));
    }
    let arena_needed = arena_for(k)?;
    if arena_sectors < arena_needed {
        return Err(format!(
            "{}: {arena_sectors} sectors; K={k} needs an arena of {arena_needed}. Build this \
             variant with images made for it",
            arena_file.display()
        ));
    }
    println!("cargo:rustc-env=TARDIS_ARENA_SECTORS={arena_sectors}");

    let stubs = out_dir.join("isr_stubs.s");
    fs::write(&stubs, isr_stubs()).map_err(|e| format!("{}: {e}", stubs.display()))?;
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=src/region.rs");
    Ok(())
}

/// Reads a file that holds one positive decimal number of sectors.
fn read_sectors(path: &Path) -> Result<u64, String> {
    println!("cargo:rerun-if-changed={}", path.display());
    let text = fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let sectors = text
        .trim()
        .parse::<u64>()
        .map_err(|e| format!("{}: not a decimal integer: {e}", path.display()))?;
    if sectors == 0 {
        return Err(format!("{}: zero sectors", path.display()));
    }
    Ok(sectors)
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

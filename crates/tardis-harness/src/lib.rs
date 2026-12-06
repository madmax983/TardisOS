//! Host-side test harness for TardisOS.
//!
//! The harness boots the kernel under QEMU, kills the virtual machine at chosen moments,
//! reads the kernel's serial output and damages disk images on purpose. Its tests are the
//! observable half of the Milestone 0 boundary: what the proofs in `tardis-slot` cannot
//! reach is checked here against a running kernel.
//!
//! The QEMU flags the harness must use, and the reasons for each, are recorded in
//! `docs/adr/0001-milestone-0-decisions.md`.

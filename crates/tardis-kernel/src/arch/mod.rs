//! `x86_64` specifics: port I/O, descriptor tables, interrupts, paging and the timer.
pub mod cpu;
pub mod gdt;
pub mod idt;
pub mod lapic;
pub mod paging;
pub mod pic;
pub mod port;

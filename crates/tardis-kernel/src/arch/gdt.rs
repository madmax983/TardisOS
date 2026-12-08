//! The global descriptor table and the task state segment.
//!
//! Limine hands over its own GDT, which the protocol allows the bootloader to reclaim.
//! The kernel loads one of its own: a kernel code segment, a kernel data segment and a
//! TSS whose first interrupt stack is used for double faults and NMIs, so that those are
//! reported even when the kernel stack is the thing that broke. The second interrupt
//! stack is for the checkpoint trigger, which must not touch the stack of the task it
//! interrupts.
use core::arch::asm;
use core::mem::size_of;

use crate::cell::BootCell;

/// Selector of the kernel code segment.
pub const KERNEL_CODE: u16 = 0x08;
/// Selector of the kernel data segment.
pub const KERNEL_DATA: u16 = 0x10;
/// Selector of the task state segment.
const TSS_SELECTOR: u16 = 0x18;

/// The index of an interrupt stack in the task state segment, 1-based as an IDT gate
/// encodes it. Only the stacks [`init`] sets up have an index.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IstIndex(u8);

impl IstIndex {
    /// The value in the IST field of an IDT gate.
    #[must_use]
    pub const fn gate_field(self) -> u8 {
        self.0
    }

    /// The position of the stack in the `ist` array of the task state segment.
    const fn tss_slot(self) -> usize {
        self.0 as usize - 1
    }
}

/// The interrupt stack for fatal exceptions.
pub const FATAL_IST: IstIndex = IstIndex(1);

/// The interrupt stack for the checkpoint trigger.
///
/// The trigger interrupts the task. Without a stack of its own the CPU would push the
/// interrupt frame, and the kernel would run the whole commit, on the task's stack, and
/// kernel bytes would end up in pages that are checkpointed.
pub const TRIGGER_IST: IstIndex = IstIndex(2);

const FATAL_STACK_SIZE: usize = 16 * 1024;
/// Encoding and hashing a checkpoint run on this stack.
const TRIGGER_STACK_SIZE: usize = 128 * 1024;

#[repr(C, packed)]
struct Tss {
    reserved0: u32,
    rsp: [u64; 3],
    reserved1: u64,
    ist: [u64; 7],
    reserved2: u64,
    reserved3: u16,
    iomap_base: u16,
}

#[repr(C, align(16))]
struct FatalStack([u8; FATAL_STACK_SIZE]);

#[repr(C, align(16))]
struct TriggerStack([u8; TRIGGER_STACK_SIZE]);

#[repr(C, packed)]
struct TablePointer {
    limit: u16,
    base: u64,
}

static TSS: BootCell<Tss> = BootCell::new(Tss {
    reserved0: 0,
    rsp: [0; 3],
    reserved1: 0,
    ist: [0; 7],
    reserved2: 0,
    reserved3: 0,
    // No I/O permission bitmap: the base points past the end of the segment.
    iomap_base: 104,
});

static FATAL_STACK: BootCell<FatalStack> = BootCell::new(FatalStack([0; FATAL_STACK_SIZE]));
static TRIGGER_STACK: BootCell<TriggerStack> = BootCell::new(TriggerStack([0; TRIGGER_STACK_SIZE]));

/// Null, kernel code (long mode), kernel data, and the two-entry TSS descriptor.
static GDT: BootCell<[u64; 5]> =
    BootCell::new([0, 0x00af_9b00_0000_ffff, 0x00cf_9300_0000_ffff, 0, 0]);

/// Size of the table minus one, as `lgdt` wants it. Five entries: 39.
#[allow(clippy::cast_possible_truncation)]
const GDT_LIMIT: u16 = (size_of::<[u64; 5]>() - 1) as u16;

/// Builds and loads the GDT and the TSS.
///
/// # Safety
///
/// Must be called once, on the boot CPU, with interrupts disabled, before anything else
/// uses the tables.
pub unsafe fn init() {
    let tss = TSS.as_ptr();
    let stack_top = FATAL_STACK.as_ptr() as u64 + FATAL_STACK_SIZE as u64;
    let trigger_stack_top = TRIGGER_STACK.as_ptr() as u64 + TRIGGER_STACK_SIZE as u64;
    let tss_base = tss as u64;
    let tss_limit = (size_of::<Tss>() - 1) as u64;
    let gdt = GDT.as_ptr();
    // SAFETY: single-threaded boot with interrupts off (the caller's contract), so
    // nothing else reads or writes the statics. The selectors loaded below name the
    // descriptors just written, and the far return lands on the next instruction.
    unsafe {
        (*tss).ist[FATAL_IST.tss_slot()] = stack_top;
        (*tss).ist[TRIGGER_IST.tss_slot()] = trigger_stack_top;
        // Available 64-bit TSS: type 0x9, present.
        (*gdt)[3] = (tss_limit & 0xffff)
            | ((tss_base & 0x00ff_ffff) << 16)
            | (0x89 << 40)
            | ((tss_limit & 0xf_0000) << 32)
            | ((tss_base & 0xff00_0000) << 32);
        (*gdt)[4] = tss_base >> 32;

        let pointer = TablePointer {
            limit: GDT_LIMIT,
            base: gdt as u64,
        };
        asm!(
            "lgdt [{pointer}]",
            "push {code}",
            "lea {tmp}, [rip + 2f]",
            "push {tmp}",
            "retfq",
            "2:",
            "mov ds, {data:x}",
            "mov es, {data:x}",
            "mov ss, {data:x}",
            "mov fs, {data:x}",
            "mov gs, {data:x}",
            "ltr {tss:x}",
            pointer = in(reg) &raw const pointer,
            code = in(reg) u64::from(KERNEL_CODE),
            data = in(reg) u64::from(KERNEL_DATA),
            tss = in(reg) u64::from(TSS_SELECTOR),
            tmp = out(reg) _,
            options(preserves_flags),
        );
    }
}

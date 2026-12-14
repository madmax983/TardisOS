//! The counter task: its memory region, its code, its register context, and the one
//! path that runs it.
//!
//! The task is the machine's durable computation. Everything it is made of lives in a
//! region of its own at virtual addresses no build of the kernel moves, and that region
//! plus the saved registers is exactly what a checkpoint holds. The page numbers are in
//! [`crate::region`]:
//!
//! | Page | Address | Contents | Checkpointed |
//! |---|---|---|---|
//! | 0 | `0xffff_ffff_d000_0000` | The task's code, copied from the kernel image at a fresh start | yes |
//! | 1 | `0xffff_ffff_d000_1000` | State: the counter (offset 0) and the work value (offset 8) | yes |
//! | 2 to 33 | `0xffff_ffff_d000_2000` | The table of past values: the last 16,384 numbers the task printed | yes, one cell per page |
//! | 34 | `0xffff_ffff_d002_2000` | Not mapped: a stack overflow faults | no |
//! | 35, 36 | `0xffff_ffff_d002_3000` | Stack; the first `RSP` is `0xffff_ffff_d002_5000` | yes |
//!
//! Every cell is one page (`tardis_epoch` stores one cell in one 4 KiB block): the
//! registers are the first 144 bytes of a page of their own, the rest of it zero.
//!
//! # What the task does
//!
//! It is written in assembly ([`task_image`](self#the-code)), so that its instructions,
//! and with them the bytes of every checkpoint, do not depend on the compiler:
//!
//! 1. Run 150 000 rounds of a multiply-add-xorshift over the work value. This is the
//!    work between two counts and sets the tick rate.
//! 2. Print the next number: store it in the table at index `counter % 16384`, then
//!    store it in the counter cell. That second store is one instruction. It publishes
//!    the line and counts it at once, so a checkpoint holds a counter value if and only
//!    if it also holds the line that announces it.
//! 3. Repeat.
//!
//! The table spans 32 pages. One checkpoint interval prints about ten numbers, which
//! land in one page of the table (two at a page boundary), so a commit changes the
//! context, the state page and one or two table pages, and leaves the other cells as
//! they were: that is what makes Milestone 1's commits incremental.
//!
//! The task has no access to the serial port. The kernel prints `TICK <value>` for every
//! published line each time it stops the task (see `machine`), before it commits. Serial
//! output takes a number of instructions that depends on the host, and the task's steps
//! are what the checkpoint trigger counts, so the two are kept apart: while the task
//! runs, only the task runs.
//!
//! # The context
//!
//! [`TaskContext`] is the fifteen general-purpose registers, `RIP`, `RSP` and `RFLAGS`.
//! Segment registers are not part of it: the task runs in the kernel's flat ring-0
//! segments, which every boot sets up the same way. The task uses no floating-point or
//! vector state.
//!
//! # Running the task
//!
//! [`enter`] is the only way into the task: first start, resumption after a commit and
//! resumption after recovery all go through the same seventeen instructions, of which
//! the first is the store that arms the checkpoint trigger. [`RESUME_PATH`] is the
//! number of instructions between that store and the task's first instruction.
use alloc::vec::Vec;
use core::arch::global_asm;
use core::cell::UnsafeCell;
use core::fmt;

use tardis_slot::CellId;

use crate::arch::gdt::{KERNEL_CODE, KERNEL_DATA};
use crate::arch::idt::TrapFrame;
use crate::arch::paging::{self, MapError};
use crate::mem::{self, VirtAddr};
pub use crate::region::PAGE_SIZE;
use crate::region::{
    CODE_PAGE, FIRST_STACK_PAGE, GUARD_PAGE, MAPPED_PAGE_COUNT, REGION_PAGES, STATE_PAGE,
    TABLE_PAGE, TABLE_PAGES, TASK_CELLS,
};
use crate::trigger::{Arming, ResumePath};

/// Where the task's region starts. The gigabyte above `0xffff_ffff_c000_0000` is used by
/// neither Limine nor the kernel image; the local APIC page is its first page.
pub const REGION_BASE: VirtAddr = VirtAddr(0xffff_ffff_d000_0000);

/// The pages that exist, in ascending order: every page of the region but the guard.
const MAPPED_PAGES: [usize; MAPPED_PAGE_COUNT] = mapped_pages();

const fn mapped_pages() -> [usize; MAPPED_PAGE_COUNT] {
    let mut pages = [0; MAPPED_PAGE_COUNT];
    let mut index = 0;
    while index < MAPPED_PAGE_COUNT {
        pages[index] = if index < GUARD_PAGE { index } else { index + 1 };
        index += 1;
    }
    pages
}

const CODE_BASE: u64 = REGION_BASE.0;
const STATE_BASE: u64 = REGION_BASE.0 + (STATE_PAGE * PAGE_SIZE) as u64;
const TABLE_BASE: u64 = REGION_BASE.0 + (TABLE_PAGE * PAGE_SIZE) as u64;
const STACK_BASE: u64 = REGION_BASE.0 + (FIRST_STACK_PAGE * PAGE_SIZE) as u64;
const STACK_TOP: u64 = REGION_BASE.0 + (REGION_PAGES * PAGE_SIZE) as u64;

/// Offset of the counter in the state page.
const COUNTER_OFFSET: usize = 0;
/// Offset of the work value in the state page.
const WORK_OFFSET: usize = 8;
/// Lines the table of past values holds.
const TABLE_LINES: u64 = (TABLE_PAGES * PAGE_SIZE / 8) as u64;
/// Rounds of work between two counts: about 1.05 million instructions.
const WORK_ROUNDS: u32 = 150_000;

/// Instructions between the arming store in [`enter`] and the task's first instruction:
/// fifteen `pop`s and the `iretq`.
pub const RESUME_PATH: ResumePath = ResumePath(16);

/// Cell id of the register context.
pub const CONTEXT_CELL: CellId = CellId(0);

/// Cell id of the state page, which holds the counter at offset 0.
pub const STATE_CELL: CellId = page_cell(STATE_PAGE);

/// `RFLAGS` of a task that has not run yet: interrupts on, and the bit that is always 1.
const INITIAL_RFLAGS: u64 = 0x202;
const RFLAGS_ALWAYS_ONE: u64 = 1 << 1;
const RFLAGS_INTERRUPTS: u64 = 1 << 9;
/// The arithmetic flags and the direction flag: all a task may have set besides the two
/// bits above.
const RFLAGS_TASK_OWNED: u64 = 0x0cd5;

/// Bytes of the registers in an encoded [`TaskContext`]: eighteen little-endian 64-bit
/// registers. The cell is a whole page; the bytes after these are zero.
const CONTEXT_BYTES: usize = 18 * 8;

// The task's code. It is assembled into the kernel image and copied to the code page;
// every jump and call in it is relative and every address it uses is absolute, so it
// runs at the address it is copied to.
//
// Register use: RBX = state page, R12 = counter value read at the top of the loop.
// The loop is 20 + 7 * WORK_ROUNDS instructions long, and the store that counts is its
// third instruction from the end. After the one instruction before the loop, the store
// of round i is therefore instruction i * (20 + 7 * WORK_ROUNDS) - 1 of the task.
global_asm!(
    ".section .text.task_image, \"ax\"",
    ".global tardis_task_image_start",
    ".global tardis_task_image_end",
    "tardis_task_image_start:",
    "    movabs rbx, {state}",
    ".Ltardis_task_loop:",
    "    mov r12, qword ptr [rbx + {counter}]",
    "    mov rdi, qword ptr [rbx + {work}]",
    "    mov esi, {rounds}",
    "    call .Ltardis_task_work",
    "    mov qword ptr [rbx + {work}], rax",
    "    lea rdi, [r12 + 1]",
    "    call .Ltardis_task_print",
    "    jmp .Ltardis_task_loop",
    // RAX = the work value RDI after ESI rounds.
    ".Ltardis_task_work:",
    "    push rbp",
    "    mov rbp, rsp",
    "    mov rax, rdi",
    "    movabs rcx, 6364136223846793005",
    "    movabs rdx, 1442695040888963407",
    ".Ltardis_task_round:",
    "    imul rax, rcx",
    "    add rax, rdx",
    "    mov r8, rax",
    "    shr r8, 29",
    "    xor rax, r8",
    "    dec esi",
    "    jnz .Ltardis_task_round",
    "    pop rbp",
    "    ret",
    // Prints the number RDI as line RDI - 1 and counts it.
    ".Ltardis_task_print:",
    "    lea rcx, [rdi - 1]",
    "    and ecx, {table_mask}",
    "    mov qword ptr [rbx + rcx * 8 + {table}], rdi",
    "    mov qword ptr [rbx + {counter}], rdi",
    "    ret",
    "tardis_task_image_end:",
    // The cast reinterprets the address as the signed immediate the assembler prints.
    state = const STATE_BASE.cast_signed(),
    counter = const COUNTER_OFFSET,
    work = const WORK_OFFSET,
    rounds = const WORK_ROUNDS,
    table_mask = const TABLE_LINES - 1,
    table = const (TABLE_PAGE - STATE_PAGE) * PAGE_SIZE,
);

// The resume path. RDI = the frame to load, RSI = the trigger's arming register, EDX =
// the value to store there. After the arming store come exactly `RESUME_PATH`
// instructions, and then the task's.
global_asm!(
    ".section .text.task_enter, \"ax\"",
    ".global tardis_task_enter",
    "tardis_task_enter:",
    "    mov rsp, rdi",
    "    mov dword ptr [rsi], edx",
    "    pop rax",
    "    pop rbx",
    "    pop rcx",
    "    pop rdx",
    "    pop rsi",
    "    pop rdi",
    "    pop rbp",
    "    pop r8",
    "    pop r9",
    "    pop r10",
    "    pop r11",
    "    pop r12",
    "    pop r13",
    "    pop r14",
    "    pop r15",
    "    iretq",
);

extern "C" {
    static tardis_task_image_start: u8;
    static tardis_task_image_end: u8;
    fn tardis_task_enter(frame: *const ResumeFrame, register: *mut u32, value: u32) -> !;
}

/// What `tardis_task_enter` pops: the registers, then the frame `iretq` takes.
#[repr(C)]
struct ResumeFrame {
    registers: [u64; 15],
    rip: u64,
    cs: u64,
    rflags: u64,
    rsp: u64,
    ss: u64,
}

/// The physical memory behind the region's mapped pages.
#[repr(C, align(4096))]
struct Frames(UnsafeCell<[u8; MAPPED_PAGES.len() * PAGE_SIZE]>);

// SAFETY: the frames are reached only through the mapping at `REGION_BASE`, by the task
// and by the functions of this module, which never run at the same time on the one CPU.
unsafe impl Sync for Frames {}

static FRAMES: Frames = Frames(UnsafeCell::new([0; MAPPED_PAGES.len() * PAGE_SIZE]));

/// The value of the task's counter.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Counter(pub u64);

impl fmt::Display for Counter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// The index of a line the task has printed, counted from 0 since the task first
/// started. Line `i` is published when the counter cell goes from `i` to `i + 1`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct LineIndex(pub u64);

/// The saved registers of the stopped task.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TaskContext {
    /// `RAX`, `RBX`, `RCX`, `RDX`, `RSI`, `RDI`, `RBP`, `R8` to `R15`, in that order.
    pub registers: [u64; 15],
    /// Address of the next instruction.
    pub rip: u64,
    /// The stack pointer.
    pub rsp: u64,
    /// The flags.
    pub rflags: u64,
}

/// Why a register context cannot be the task's.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ContextError {
    /// `RIP` is not in the task's code page.
    #[error("rip {0:#x} is outside the task's code page")]
    Rip(u64),
    /// `RSP` is not in the task's stack, or not 8-byte aligned.
    #[error("rsp {0:#x} is outside the task's stack or misaligned")]
    Rsp(u64),
    /// `RFLAGS` has interrupts off, or a bit set that a task never has.
    #[error("rflags {0:#x} is not a task's")]
    Rflags(u64),
    /// The interrupted code did not run in the kernel's segments.
    #[error("segments cs={cs:#x} ss={ss:#x} are not the kernel's")]
    Segments {
        /// The code segment selector found.
        cs: u64,
        /// The stack segment selector found.
        ss: u64,
    },
}

/// Why the cells of a checkpoint cannot be loaded as the task.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum RestoreError {
    /// The checkpoint does not have one context cell and one cell per page.
    #[error("{found} cells, expected {expected}")]
    CellCount {
        /// Cells in the checkpoint.
        found: usize,
        /// Cells this kernel's task has.
        expected: usize,
    },
    /// A cell has another id or length than this kernel's layout gives it.
    #[error("cell {index} is {found_id:?} with {found_len} bytes, expected {expected_id:?} with {expected_len} bytes")]
    Cell {
        /// Position of the cell in the checkpoint.
        index: usize,
        /// The id found.
        found_id: CellId,
        /// The length found.
        found_len: usize,
        /// The id expected at this position.
        expected_id: CellId,
        /// The length expected.
        expected_len: usize,
    },
    /// The page of the saved registers has bytes after the registers that are not zero.
    #[error("the context page holds bytes after the registers")]
    ContextPadding,
    /// The saved registers are not a task's.
    #[error("saved context: {0}")]
    Context(#[from] ContextError),
}

/// Why the task's code cannot be loaded.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum LoadError {
    /// The assembled task does not fit its one code page.
    #[error("the task's code is {0} bytes, more than one page")]
    CodeTooLarge(usize),
}

impl TaskContext {
    /// The context of a task that has not run: every register zero, the first
    /// instruction of the code page, an empty stack.
    #[must_use]
    pub const fn initial() -> Self {
        Self {
            registers: [0; 15],
            rip: CODE_BASE,
            rsp: STACK_TOP,
            rflags: INITIAL_RFLAGS,
        }
    }

    /// The context of the task that an interrupt stopped.
    ///
    /// # Errors
    ///
    /// [`ContextError`] when `frame` is not the frame of the interrupted task: the
    /// interrupt arrived somewhere else, which the caller must treat as a kernel bug.
    pub fn from_trap(frame: &TrapFrame) -> Result<Self, ContextError> {
        if frame.cs != u64::from(KERNEL_CODE) || frame.ss != u64::from(KERNEL_DATA) {
            return Err(ContextError::Segments {
                cs: frame.cs,
                ss: frame.ss,
            });
        }
        let context = Self {
            registers: [
                frame.rax, frame.rbx, frame.rcx, frame.rdx, frame.rsi, frame.rdi, frame.rbp,
                frame.r8, frame.r9, frame.r10, frame.r11, frame.r12, frame.r13, frame.r14,
                frame.r15,
            ],
            rip: frame.rip,
            rsp: frame.rsp,
            rflags: frame.rflags,
        };
        context.validate()?;
        Ok(context)
    }

    /// Checks that the context can be resumed without leaving the task's region.
    fn validate(&self) -> Result<(), ContextError> {
        if !(CODE_BASE..CODE_BASE + PAGE_SIZE as u64).contains(&self.rip) {
            return Err(ContextError::Rip(self.rip));
        }
        if !(STACK_BASE..=STACK_TOP).contains(&self.rsp) || !self.rsp.is_multiple_of(8) {
            return Err(ContextError::Rsp(self.rsp));
        }
        let required = RFLAGS_ALWAYS_ONE | RFLAGS_INTERRUPTS;
        if self.rflags & required != required || self.rflags & !(required | RFLAGS_TASK_OWNED) != 0
        {
            return Err(ContextError::Rflags(self.rflags));
        }
        Ok(())
    }

    /// The canonical encoding, one page: the registers in the order of the fields, each
    /// as eight little-endian bytes, then zeros to the end of the page.
    fn encode(&self) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(PAGE_SIZE);
        for value in self
            .registers
            .iter()
            .chain([&self.rip, &self.rsp, &self.rflags])
        {
            bytes.extend_from_slice(&value.to_le_bytes());
        }
        bytes.resize(PAGE_SIZE, 0);
        bytes
    }

    /// Inverse of [`encode`](Self::encode); `None` for any other length, and for a page
    /// whose bytes after the registers are not all zero.
    fn decode(page: &[u8]) -> Option<Self> {
        if page.len() != PAGE_SIZE {
            return None;
        }
        let (bytes, padding) = page.split_at(CONTEXT_BYTES);
        if padding.iter().any(|&byte| byte != 0) {
            return None;
        }
        let mut words = [0_u64; 18];
        for (word, chunk) in words.iter_mut().zip(bytes.chunks_exact(8)) {
            *word = u64::from_le_bytes(chunk.try_into().ok()?);
        }
        let mut registers = [0_u64; 15];
        registers.copy_from_slice(&words[..15]);
        Some(Self {
            registers,
            rip: words[15],
            rsp: words[16],
            rflags: words[17],
        })
    }
}

/// The cell id of region page `page`: its virtual page number. Page cells therefore
/// sort after the context cell and among themselves by address.
const fn page_cell(page: usize) -> CellId {
    CellId((REGION_BASE.0 >> 12) + page as u64)
}

const fn page_address(page: usize) -> *mut u8 {
    (REGION_BASE.0 + (page * PAGE_SIZE) as u64) as *mut u8
}

/// Maps the region's pages.
///
/// # Errors
///
/// [`MapError`] when a page cannot be mapped.
///
/// # Safety
///
/// Call once, after [`mem::init`], before any other function of this module.
pub unsafe fn map_region() -> Result<(), MapError> {
    let frames = FRAMES.0.get().cast::<u8>();
    for (slot, page) in MAPPED_PAGES.iter().enumerate() {
        let frame = frames.wrapping_add(slot * PAGE_SIZE);
        let phys = mem::kernel_virt_to_phys(VirtAddr(frame as u64));
        // SAFETY: `frame` is a page of `FRAMES`, which is used through this mapping
        // only, and the region's addresses are reserved for it.
        unsafe { paging::map_memory_page(phys, VirtAddr(page_address(*page) as u64))? };
    }
    Ok(())
}

/// Makes the region that of a task that has never run: every page zero, then the code.
/// Returns the context to start it with.
///
/// # Errors
///
/// [`LoadError`] when the assembled task does not fit the code page.
///
/// # Safety
///
/// [`map_region`] must have returned `Ok`, and the task must not be running.
pub unsafe fn load_fresh() -> Result<TaskContext, LoadError> {
    let start = &raw const tardis_task_image_start;
    let end = &raw const tardis_task_image_end;
    let length = (end as usize).wrapping_sub(start as usize);
    if length > PAGE_SIZE {
        return Err(LoadError::CodeTooLarge(length));
    }
    // SAFETY: the pages are mapped and the task is stopped (the caller's contract). The
    // image symbols delimit `length` bytes of kernel text, which do not overlap the
    // region.
    unsafe {
        for page in MAPPED_PAGES {
            page_address(page).write_bytes(0, PAGE_SIZE);
        }
        core::ptr::copy_nonoverlapping(start, page_address(CODE_PAGE), length);
    }
    Ok(TaskContext::initial())
}

/// The cells of a checkpoint of the stopped task: the context, then every page, in
/// ascending cell id order.
///
/// # Safety
///
/// [`map_region`] must have returned `Ok`, and the task must not be running.
#[must_use]
pub unsafe fn capture(context: &TaskContext) -> Vec<(CellId, Vec<u8>)> {
    let mut cells = Vec::with_capacity(TASK_CELLS);
    cells.push((CONTEXT_CELL, context.encode()));
    for page in MAPPED_PAGES {
        let mut bytes = alloc::vec![0_u8; PAGE_SIZE];
        // SAFETY: the page is mapped and nothing writes it while the task is stopped
        // (the caller's contract); the destination is a fresh allocation.
        unsafe {
            core::ptr::copy_nonoverlapping(page_address(page), bytes.as_mut_ptr(), PAGE_SIZE);
        }
        cells.push((page_cell(page), bytes));
    }
    cells
}

/// Loads the cells of a recovered checkpoint into the region and returns the context to
/// resume. The region is written only when every cell has been checked.
///
/// # Errors
///
/// [`RestoreError`] when the cells are not those of a task of this kernel's layout. The
/// region is then untouched.
///
/// # Safety
///
/// [`map_region`] must have returned `Ok`, and the task must not be running.
pub unsafe fn restore(cells: &[(CellId, Vec<u8>)]) -> Result<TaskContext, RestoreError> {
    let expected = TASK_CELLS;
    if cells.len() != expected {
        return Err(RestoreError::CellCount {
            found: cells.len(),
            expected,
        });
    }
    for (index, ((id, bytes), expected_id)) in cells.iter().zip(cell_ids()).enumerate() {
        let expected_len = PAGE_SIZE;
        if *id != expected_id || bytes.len() != expected_len {
            return Err(RestoreError::Cell {
                index,
                found_id: *id,
                found_len: bytes.len(),
                expected_id,
                expected_len,
            });
        }
    }
    let Some(((_, context_bytes), pages)) = cells.split_first() else {
        return Err(RestoreError::CellCount { found: 0, expected });
    };
    // The length was checked above, so the decoder refuses only a page whose bytes
    // after the registers are not zero.
    let context = TaskContext::decode(context_bytes).ok_or(RestoreError::ContextPadding)?;
    context.validate()?;
    for (page, (_, bytes)) in MAPPED_PAGES.iter().zip(pages) {
        // SAFETY: the page is mapped and the task is stopped (the caller's contract);
        // `bytes` is `PAGE_SIZE` long (checked above) and lives on the heap.
        unsafe {
            core::ptr::copy_nonoverlapping(bytes.as_ptr(), page_address(*page), PAGE_SIZE);
        }
    }
    Ok(context)
}

/// The ids of the cells of a checkpoint of the task, strictly ascending: the context,
/// then every mapped page.
#[must_use]
pub fn cell_ids() -> Vec<CellId> {
    core::iter::once(CONTEXT_CELL)
        .chain(MAPPED_PAGES.iter().map(|page| page_cell(*page)))
        .collect()
}

/// The counter a state page holds: its first eight bytes, little-endian. `None` for a
/// value shorter than that.
#[must_use]
pub fn counter_in_state_page(page: &[u8]) -> Option<Counter> {
    let bytes = page.get(COUNTER_OFFSET..COUNTER_OFFSET + 8)?;
    Some(Counter(u64::from_le_bytes(bytes.try_into().ok()?)))
}

/// The counter the cells of a checkpoint hold: the one in the state cell. `None` when
/// there is no state cell or it is too short.
#[must_use]
pub fn counter_of(cells: &[(CellId, Vec<u8>)]) -> Option<Counter> {
    cells
        .iter()
        .find(|(id, _)| *id == STATE_CELL)
        .and_then(|(_, page)| counter_in_state_page(page))
}

/// The task's counter, which is also the number of lines it has printed.
///
/// # Safety
///
/// [`map_region`] must have returned `Ok`, and the task must not be running.
#[must_use]
pub unsafe fn counter() -> Counter {
    let cell = (STATE_BASE as *const u64).wrapping_byte_add(COUNTER_OFFSET);
    // SAFETY: the state page is mapped and the cell is 8-byte aligned inside it.
    Counter(unsafe { cell.read_volatile() })
}

/// The first line that is still in the table when `printed` lines have been printed in
/// all: older lines have been overwritten.
#[must_use]
pub const fn oldest_line(printed: Counter) -> LineIndex {
    LineIndex(printed.0.saturating_sub(TABLE_LINES))
}

/// The number the task printed as line `line`. Meaningful for the lines from
/// [`oldest_line`] up to, not including, the counter.
///
/// # Safety
///
/// [`map_region`] must have returned `Ok`, and the task must not be running.
#[must_use]
pub unsafe fn line(line: LineIndex) -> Counter {
    // The remainder is below the table's 16384 lines.
    #[allow(clippy::cast_possible_truncation)]
    let slot = (line.0 % TABLE_LINES) as usize;
    let cell = (TABLE_BASE as *const u64).wrapping_add(slot);
    // SAFETY: the table's pages are mapped, contiguous, and `slot` is inside them.
    Counter(unsafe { cell.read_volatile() })
}

/// Runs the task from `context`, arming the checkpoint trigger on the way.
///
/// Does not return: the kernel is next entered through the trigger's interrupt, on that
/// interrupt's own stack, and the stack this is called on is abandoned.
///
/// # Safety
///
/// - Interrupts must be disabled, and the handler of the trigger's vector must be in
///   place on an interrupt stack of its own.
/// - `context` must come from [`load_fresh`], [`restore`] or
///   [`TaskContext::from_trap`], and the region must be in the state that goes with it.
/// - `arming` must come from the trigger, computed for [`RESUME_PATH`].
pub unsafe fn enter(context: &TaskContext, arming: Arming) -> ! {
    let frame = ResumeFrame {
        registers: context.registers,
        rip: context.rip,
        cs: u64::from(KERNEL_CODE),
        rflags: context.rflags,
        rsp: context.rsp,
        ss: u64::from(KERNEL_DATA),
    };
    // SAFETY: the frame holds a validated task context (the caller's contract) and the
    // kernel's segments, so `iretq` lands in the task's code on the task's stack. The
    // routine only reads the frame, and with interrupts off nothing can push onto the
    // stack pointer while it points at the frame.
    unsafe { tardis_task_enter(&raw const frame, arming.register, arming.value) }
}

#[cfg(test)]
mod tests {
    use alloc::vec;

    use super::*;

    /// A context a running task could have.
    fn running() -> TaskContext {
        let mut registers = [0; 15];
        for (index, register) in (1_u64..).zip(registers.iter_mut()) {
            *register = index * 0x0101_0101_0101_0101;
        }
        TaskContext {
            registers,
            rip: CODE_BASE + 0x40,
            rsp: STACK_TOP - 16,
            rflags: INITIAL_RFLAGS | 0x44,
        }
    }

    fn frame_of(context: &TaskContext) -> TrapFrame {
        let r = context.registers;
        TrapFrame {
            rax: r[0],
            rbx: r[1],
            rcx: r[2],
            rdx: r[3],
            rsi: r[4],
            rdi: r[5],
            rbp: r[6],
            r8: r[7],
            r9: r[8],
            r10: r[9],
            r11: r[10],
            r12: r[11],
            r13: r[12],
            r14: r[13],
            r15: r[14],
            vector: 0x40,
            error_code: 0,
            rip: context.rip,
            cs: u64::from(KERNEL_CODE),
            rflags: context.rflags,
            rsp: context.rsp,
            ss: u64::from(KERNEL_DATA),
        }
    }

    /// The cells of a checkpoint of this kernel's task with `context`.
    fn cells_of(context: &TaskContext) -> Vec<(CellId, Vec<u8>)> {
        let mut cells = vec![(CONTEXT_CELL, context.encode())];
        cells.extend(
            MAPPED_PAGES
                .iter()
                .map(|page| (page_cell(*page), vec![0; PAGE_SIZE])),
        );
        cells
    }

    #[test]
    fn the_encoding_is_eighteen_little_endian_registers_in_field_order() {
        let context = running();
        let bytes = context.encode();
        assert_eq!(bytes.len(), PAGE_SIZE);
        assert!(bytes[CONTEXT_BYTES..].iter().all(|&byte| byte == 0));
        assert_eq!(bytes[..8], context.registers[0].to_le_bytes());
        assert_eq!(bytes[14 * 8..15 * 8], context.registers[14].to_le_bytes());
        assert_eq!(bytes[15 * 8..16 * 8], context.rip.to_le_bytes());
        assert_eq!(bytes[16 * 8..17 * 8], context.rsp.to_le_bytes());
        assert_eq!(bytes[17 * 8..CONTEXT_BYTES], context.rflags.to_le_bytes());
        assert_eq!(TaskContext::decode(&bytes), Some(context));
        assert_eq!(
            TaskContext::decode(&TaskContext::initial().encode()),
            Some(TaskContext::initial())
        );
    }

    #[test]
    fn only_the_exact_length_decodes() {
        let bytes = running().encode();
        assert_eq!(TaskContext::decode(&bytes[..PAGE_SIZE - 1]), None);
        assert_eq!(TaskContext::decode(&bytes[..CONTEXT_BYTES]), None);
        assert_eq!(TaskContext::decode(&[]), None);
        let mut longer = bytes;
        longer.push(0);
        assert_eq!(TaskContext::decode(&longer), None);
    }

    #[test]
    fn a_context_page_with_bytes_after_the_registers_does_not_decode() {
        for offset in [CONTEXT_BYTES, PAGE_SIZE - 1] {
            let mut page = running().encode();
            page[offset] = 1;
            assert_eq!(TaskContext::decode(&page), None, "byte {offset}");
        }
    }

    #[test]
    fn the_initial_and_a_running_context_are_valid() {
        assert_eq!(TaskContext::initial().validate(), Ok(()));
        assert_eq!(running().validate(), Ok(()));
        // The stack may be empty or full.
        for rsp in [STACK_TOP, STACK_BASE] {
            assert_eq!(TaskContext { rsp, ..running() }.validate(), Ok(()));
        }
    }

    #[test]
    fn a_context_that_leaves_the_region_is_refused() {
        for rip in [CODE_BASE - 1, CODE_BASE + PAGE_SIZE as u64, 0, STATE_BASE] {
            let context = TaskContext { rip, ..running() };
            assert_eq!(context.validate(), Err(ContextError::Rip(rip)));
        }
        for rsp in [STACK_BASE - 8, STACK_TOP + 8, STACK_TOP - 4, 0, CODE_BASE] {
            let context = TaskContext { rsp, ..running() };
            assert_eq!(context.validate(), Err(ContextError::Rsp(rsp)));
        }
        for rflags in [
            // Interrupts off: the trigger could never stop the task again.
            INITIAL_RFLAGS & !RFLAGS_INTERRUPTS,
            // The bit that is always one is missing.
            RFLAGS_INTERRUPTS,
            // The trap flag, I/O privilege level 3, and a reserved bit.
            INITIAL_RFLAGS | 1 << 8,
            INITIAL_RFLAGS | 3 << 12,
            INITIAL_RFLAGS | 1 << 3,
            0,
        ] {
            let context = TaskContext {
                rflags,
                ..running()
            };
            assert_eq!(context.validate(), Err(ContextError::Rflags(rflags)));
        }
    }

    #[test]
    fn the_context_of_an_interrupted_task_is_taken_from_the_frame() {
        let context = running();
        assert_eq!(TaskContext::from_trap(&frame_of(&context)), Ok(context));
    }

    #[test]
    fn a_frame_that_is_not_the_task_is_refused() {
        let frame = frame_of(&running());
        let (cs, ss) = (frame.cs, frame.ss);
        assert_eq!(
            TaskContext::from_trap(&TrapFrame { cs: 0x33, ..frame }),
            Err(ContextError::Segments { cs: 0x33, ss })
        );
        assert_eq!(
            TaskContext::from_trap(&TrapFrame { ss: 0, ..frame }),
            Err(ContextError::Segments { cs, ss: 0 })
        );
        // The kernel's own code, interrupted in its segments.
        let kernel = TrapFrame {
            rip: 0xffff_ffff_8000_1000,
            ..frame
        };
        assert_eq!(
            TaskContext::from_trap(&kernel),
            Err(ContextError::Rip(0xffff_ffff_8000_1000))
        );
    }

    /// `restore` checks every cell before it writes a page, so a refused checkpoint is
    /// refused without touching the region, which does not exist in a host test.
    #[test]
    fn a_checkpoint_of_another_layout_is_refused_before_anything_is_written() {
        let good = cells_of(&running());
        let expected = good.len();
        // SAFETY: every call below is refused before the region is accessed.
        let restore = |cells: &[(CellId, Vec<u8>)]| unsafe { restore(cells) };

        assert_eq!(
            restore(&good[..expected - 1]),
            Err(RestoreError::CellCount {
                found: expected - 1,
                expected
            })
        );
        assert_eq!(
            restore(&[]),
            Err(RestoreError::CellCount { found: 0, expected })
        );

        let mut wrong_id = good.clone();
        wrong_id[2].0 = CellId(7);
        assert!(matches!(
            restore(&wrong_id),
            Err(RestoreError::Cell {
                index: 2,
                found_id: CellId(7),
                ..
            })
        ));
        let mut short_page = good.clone();
        short_page[1].1.pop();
        assert!(matches!(
            restore(&short_page),
            Err(RestoreError::Cell {
                index: 1,
                found_len,
                expected_len: PAGE_SIZE,
                ..
            }) if found_len == PAGE_SIZE - 1
        ));
        let mut short_context = good.clone();
        short_context[0].1.truncate(CONTEXT_BYTES);
        assert!(matches!(
            restore(&short_context),
            Err(RestoreError::Cell {
                index: 0,
                found_len: CONTEXT_BYTES,
                expected_len: PAGE_SIZE,
                ..
            })
        ));
        let mut padded = good;
        padded[0].1[PAGE_SIZE - 1] = 0xff;
        assert_eq!(restore(&padded), Err(RestoreError::ContextPadding));

        // A context that points outside the region, in an otherwise fitting checkpoint.
        let outside = TaskContext {
            rip: 0x1000,
            ..running()
        };
        assert_eq!(
            restore(&cells_of(&outside)),
            Err(RestoreError::Context(ContextError::Rip(0x1000)))
        );
        let masked = TaskContext {
            rflags: 0x2,
            ..running()
        };
        assert_eq!(
            restore(&cells_of(&masked)),
            Err(RestoreError::Context(ContextError::Rflags(0x2)))
        );
    }

    #[test]
    fn page_cells_sort_after_the_context_cell_and_by_address() {
        let ids: Vec<CellId> = core::iter::once(CONTEXT_CELL)
            .chain(MAPPED_PAGES.iter().map(|page| page_cell(*page)))
            .collect();
        assert!(ids.windows(2).all(|pair| pair[0] < pair[1]), "{ids:?}");
        assert_eq!(page_cell(0), CellId(REGION_BASE.0 >> 12));
    }

    #[test]
    fn the_cells_are_the_context_and_every_mapped_page() {
        let ids = cell_ids();
        assert_eq!(ids.len(), TASK_CELLS);
        assert_eq!(ids.len(), 37);
        assert_eq!(ids[0], CONTEXT_CELL);
        assert!(ids.windows(2).all(|pair| pair[0] < pair[1]), "{ids:?}");
        assert!(!ids.contains(&page_cell(GUARD_PAGE)));
        assert!(ids.contains(&STATE_CELL));
        assert_eq!(MAPPED_PAGES[..3], [CODE_PAGE, STATE_PAGE, TABLE_PAGE]);
        assert_eq!(MAPPED_PAGES[GUARD_PAGE], FIRST_STACK_PAGE);
        assert_eq!(MAPPED_PAGES[MAPPED_PAGE_COUNT - 1], REGION_PAGES - 1);
        assert_eq!(STACK_TOP - STACK_BASE, 2 * PAGE_SIZE as u64);
    }

    #[test]
    fn the_counter_is_the_first_word_of_the_state_page() {
        let mut page = vec![0_u8; PAGE_SIZE];
        page[..8].copy_from_slice(&1234_u64.to_le_bytes());
        assert_eq!(counter_in_state_page(&page), Some(Counter(1234)));
        assert_eq!(counter_in_state_page(&page[..7]), None);
        let mut cells = cells_of(&running());
        assert_eq!(counter_of(&cells), Some(Counter(0)));
        let state = cells.iter_mut().find(|(id, _)| *id == STATE_CELL).unwrap();
        state.1 = page;
        assert_eq!(counter_of(&cells), Some(Counter(1234)));
        assert_eq!(counter_of(&cells[..1]), None);
    }

    #[test]
    fn the_table_keeps_the_last_lines() {
        assert_eq!(oldest_line(Counter(0)), LineIndex(0));
        assert_eq!(oldest_line(Counter(TABLE_LINES)), LineIndex(0));
        assert_eq!(oldest_line(Counter(TABLE_LINES + 3)), LineIndex(3));
    }
}

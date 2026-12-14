// The page layout of the task's region, as plain constants.
//
// This file has no imports and no inner attributes because `build.rs` includes it with
// `include!` to size the checkpoint disk from the task's cell count. The module
// documentation is on its declaration in `src/lib.rs`.

/// Bytes in a page, and in every cell of a checkpoint.
pub const PAGE_SIZE: usize = 4096;

/// The page that holds the task's code.
pub const CODE_PAGE: usize = 0;

/// The page that holds the counter and the work value.
pub const STATE_PAGE: usize = 1;

/// The first page of the table of past values: every number the task printed, at index
/// `line % TABLE_LINES`.
pub const TABLE_PAGE: usize = 2;

/// Pages of the table of past values.
///
/// A checkpoint interval prints about ten numbers, which land in one page of the table,
/// or two at a page boundary; the other pages stay as they were, so a commit writes only
/// a few of the task's cells.
pub const TABLE_PAGES: usize = 32;

/// The page that is never mapped, so that a stack overflow faults.
pub const GUARD_PAGE: usize = TABLE_PAGE + TABLE_PAGES;

/// The first page of the stack.
pub const FIRST_STACK_PAGE: usize = GUARD_PAGE + 1;

/// Pages of the stack.
pub const STACK_PAGES: usize = 2;

/// Pages of the region, the guard page included.
pub const REGION_PAGES: usize = FIRST_STACK_PAGE + STACK_PAGES;

/// Pages of the region that are mapped: all but the guard page.
pub const MAPPED_PAGE_COUNT: usize = REGION_PAGES - 1;

/// Cells of a checkpoint of the task: the register context, then one per mapped page.
pub const TASK_CELLS: usize = 1 + MAPPED_PAGE_COUNT;

/// Epochs a root retains when `TARDIS_K` is not set.
pub const DEFAULT_RETENTION: u64 = 8;

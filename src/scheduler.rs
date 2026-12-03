use core::arch::{asm, global_asm};
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, AtomicPtr, AtomicU8, AtomicUsize, Ordering};

const MAX_TASKS: usize = 16;
const TASK_STACK_SIZE: usize = 16 * 1024;

global_asm!(include_str!("context_switch.S"));

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TaskId(usize);

impl TaskId {
    pub const fn index(self) -> usize {
        self.0
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
enum TaskState {
    Empty = 0,
    Building = 1,
    Ready = 2,
    Running = 3,
    Finished = 4,
}

impl TaskState {
    fn from_raw(value: u8) -> Option<Self> {
        match value {
            0 => Some(Self::Empty),
            1 => Some(Self::Building),
            2 => Some(Self::Ready),
            3 => Some(Self::Running),
            4 => Some(Self::Finished),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SchedulerError {
    InterruptsEnabled,
    AlreadyRunning,
    NotRunning,
    NoTaskSlots,
    InvalidTaskState,
}

#[repr(C)]
struct TaskContext {
    stack_pointer: u64,
}

impl TaskContext {
    const fn empty() -> Self {
        Self { stack_pointer: 0 }
    }
}

#[repr(align(16))]
struct TaskStack([u8; TASK_STACK_SIZE]);

struct TaskSlot {
    state: AtomicU8,
    context: UnsafeCell<TaskContext>,
    stack: UnsafeCell<TaskStack>,
    entry: UnsafeCell<Option<fn()>>,
}

impl TaskSlot {
    const fn new() -> Self {
        Self {
            state: AtomicU8::new(TaskState::Empty as u8),
            context: UnsafeCell::new(TaskContext::empty()),
            stack: UnsafeCell::new(TaskStack([0; TASK_STACK_SIZE])),
            entry: UnsafeCell::new(None),
        }
    }
}

// SAFETY: The initial scheduler is BSP-only. Slot contents are published by
// the state atomic before execution and are not accessed concurrently by APs.
unsafe impl Sync for TaskSlot {}

static TASKS: [TaskSlot; MAX_TASKS] = [const { TaskSlot::new() }; MAX_TASKS];
static CURRENT_TASK: AtomicUsize = AtomicUsize::new(0);
static SCHEDULER_CONTEXT: AtomicPtr<TaskContext> = AtomicPtr::new(core::ptr::null_mut());
static RUNNING: AtomicBool = AtomicBool::new(false);

unsafe extern "C" {
    fn wesikernel_context_switch(old_context: *mut TaskContext, new_context: *const TaskContext);
}

fn interrupts_disabled() -> bool {
    let flags: u64;
    // SAFETY: PUSHFQ reads the current RFLAGS without changing CPU state.
    unsafe {
        asm!("pushfq", "pop {}", out(reg) flags, options(nomem, preserves_flags));
    }
    flags & (1 << 9) == 0
}

/// Creates a kernel thread with a private, statically allocated stack.
///
/// Tasks are cooperative in this first scheduler stage. They yield explicitly;
/// timer-driven preemption and AP-local run queues are added in later stages.
pub fn spawn(entry: fn()) -> Result<TaskId, SchedulerError> {
    if RUNNING.load(Ordering::Acquire) {
        return Err(SchedulerError::AlreadyRunning);
    }

    for index in 1..MAX_TASKS {
        if TASKS[index]
            .state
            .compare_exchange(
                TaskState::Empty as u8,
                TaskState::Building as u8,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_err()
        {
            continue;
        }

        // SAFETY: The Building state gives this BSP-only caller exclusive access
        // to the selected task slot before it is published as Ready.
        let stack = unsafe { &mut *TASKS[index].stack.get() };
        let stack_end = stack.0.as_mut_ptr() as usize + TASK_STACK_SIZE;
        let aligned_top = stack_end & !0x0f;
        let initial_stack_top = match aligned_top.checked_sub(8) {
            Some(value) => value,
            None => {
                TASKS[index]
                    .state
                    .store(TaskState::Empty as u8, Ordering::Release);
                return Err(SchedulerError::NoTaskSlots);
            }
        };
        let frame_address = match initial_stack_top.checked_sub(7 * size_of::<u64>()) {
            Some(value) => value,
            None => {
                TASKS[index]
                    .state
                    .store(TaskState::Empty as u8, Ordering::Release);
                return Err(SchedulerError::NoTaskSlots);
            }
        };
        let frame = frame_address as *mut u64;

        // context_switch pops six callee-saved registers and RETs into bootstrap.
        // The resulting RSP is 8 mod 16, as required by the x86-64 SysV ABI.
        unsafe {
            for register in 0..6 {
                frame.add(register).write(0);
            }
            frame.add(6).write(task_bootstrap as usize as u64);
            (*TASKS[index].context.get()).stack_pointer = frame_address as u64;
            *TASKS[index].entry.get() = Some(entry);
        }

        TASKS[index]
            .state
            .store(TaskState::Ready as u8, Ordering::Release);
        return Ok(TaskId(index));
    }

    Err(SchedulerError::NoTaskSlots)
}

/// Runs ready tasks in round-robin order until all tasks have returned.
///
/// The caller must keep interrupts disabled. This initial implementation runs
/// on the bootstrap processor only and returns the number of completed tasks.
pub fn run() -> Result<usize, SchedulerError> {
    if !interrupts_disabled() {
        return Err(SchedulerError::InterruptsEnabled);
    }
    if RUNNING
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return Err(SchedulerError::AlreadyRunning);
    }

    let mut scheduler_context = TaskContext::empty();
    SCHEDULER_CONTEXT.store(&mut scheduler_context, Ordering::Release);

    let mut last_task = 0_usize;
    let mut completed = 0_usize;

    while let Some(next_task) = next_ready_task(last_task) {
        last_task = next_task;
        CURRENT_TASK.store(next_task, Ordering::Release);

        // SAFETY: The selected task's context was fully initialized before its
        // Ready state was published. scheduler_context remains live until run returns.
        unsafe {
            wesikernel_context_switch(
                &mut scheduler_context,
                TASKS[next_task].context.get().cast_const(),
            );
        }

        if TaskState::from_raw(TASKS[next_task].state.load(Ordering::Acquire))
            == Some(TaskState::Finished)
        {
            completed += 1;
        }
    }

    CURRENT_TASK.store(0, Ordering::Release);
    SCHEDULER_CONTEXT.store(core::ptr::null_mut(), Ordering::Release);
    RUNNING.store(false, Ordering::Release);
    Ok(completed)
}

fn next_ready_task(after: usize) -> Option<usize> {
    for offset in 1..MAX_TASKS {
        let candidate = (after + offset) % MAX_TASKS;
        if candidate == 0 {
            continue;
        }

        if TASKS[candidate]
            .state
            .compare_exchange(
                TaskState::Ready as u8,
                TaskState::Running as u8,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok()
        {
            return Some(candidate);
        }
    }

    None
}

/// Yields the current task to the scheduler and resumes when selected again.
pub fn yield_now() -> Result<(), SchedulerError> {
    if !RUNNING.load(Ordering::Acquire) {
        return Err(SchedulerError::NotRunning);
    }

    let task_id = CURRENT_TASK.load(Ordering::Acquire);
    if task_id == 0 || task_id >= MAX_TASKS {
        return Err(SchedulerError::InvalidTaskState);
    }
    if TASKS[task_id].state.load(Ordering::Acquire) != TaskState::Running as u8 {
        return Err(SchedulerError::InvalidTaskState);
    }

    let scheduler_context = SCHEDULER_CONTEXT.load(Ordering::Acquire);
    if scheduler_context.is_null() {
        return Err(SchedulerError::NotRunning);
    }

    TASKS[task_id]
        .state
        .store(TaskState::Ready as u8, Ordering::Release);

    // SAFETY: The task context and scheduler context remain valid for the entire
    // run() call. This function resumes here when the scheduler selects this task.
    unsafe {
        wesikernel_context_switch(
            TASKS[task_id].context.get(),
            scheduler_context.cast_const(),
        );
    }

    Ok(())
}

extern "C" fn task_bootstrap() -> ! {
    let task_id = CURRENT_TASK.load(Ordering::Acquire);
    if task_id == 0 || task_id >= MAX_TASKS {
        halt_current();
    }

    // SAFETY: The scheduler selected this task after publishing its entry pointer.
    let entry = unsafe { (*TASKS[task_id].entry.get()).unwrap_or_else(|| halt_current()) };
    entry();

    TASKS[task_id]
        .state
        .store(TaskState::Finished as u8, Ordering::Release);

    let scheduler_context = SCHEDULER_CONTEXT.load(Ordering::Acquire);
    if scheduler_context.is_null() {
        halt_current();
    }

    // SAFETY: The task context is no longer needed after Finished is published.
    unsafe {
        wesikernel_context_switch(
            TASKS[task_id].context.get(),
            scheduler_context.cast_const(),
        );
    }

    halt_current()
}

pub fn halt_current() -> ! {
    loop {
        // SAFETY: A task that cannot return to its scheduler must halt safely.
        unsafe {
            asm!("cli", "hlt", options(nomem, nostack));
        }
    }
}

use core::mem::size_of;

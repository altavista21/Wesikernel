use core::arch::{asm, global_asm};
use core::cell::UnsafeCell;
use core::fmt::Write;
use core::sync::atomic::{AtomicBool, AtomicPtr, AtomicU8, AtomicU64, AtomicUsize, Ordering};

use crate::acpi::MAX_LOCAL_APIC_CPUS;

const MAX_TASKS: usize = 16;
const TASK_STACK_SIZE: usize = 16 * 1024;

global_asm!(include_str!("context_switch.S"));

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TaskId {
    index: usize,
    generation: u64,
}

impl TaskId {
    pub const fn index(self) -> usize {
        self.index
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
pub struct TaskStatistics {
    pub dispatches: u64,
    pub voluntary_yields: u64,
    pub timer_interrupts: u64,
    pub completed: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SchedulerError {
    InterruptsEnabled,
    AlreadyRunning,
    NotRunning,
    NoTaskSlots,
    InvalidTaskState,
    RunQueueFull,
    RunQueueCapacityCheckFailed,
    RunQueueOrderCheckFailed,
    TaskStillReferenced,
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
    generation: AtomicU64,
    context: UnsafeCell<TaskContext>,
    stack: UnsafeCell<TaskStack>,
    entry: UnsafeCell<Option<fn()>>,
    interrupt_frame: AtomicPtr<crate::idt::InterruptFrame>,
    dispatch_count: AtomicU64,
    yield_count: AtomicU64,
    timer_interrupt_count: AtomicU64,
}

impl TaskSlot {
    const fn new() -> Self {
        Self {
            state: AtomicU8::new(TaskState::Empty as u8),
            generation: AtomicU64::new(0),
            context: UnsafeCell::new(TaskContext::empty()),
            stack: UnsafeCell::new(TaskStack([0; TASK_STACK_SIZE])),
            entry: UnsafeCell::new(None),
            interrupt_frame: AtomicPtr::new(core::ptr::null_mut()),
            dispatch_count: AtomicU64::new(0),
            yield_count: AtomicU64::new(0),
            timer_interrupt_count: AtomicU64::new(0),
        }
    }
}

// SAFETY: The initial scheduler is BSP-only. Slot contents are published by
// the state atomic before execution and are not accessed concurrently by APs.
unsafe impl Sync for TaskSlot {}

static TASKS: [TaskSlot; MAX_TASKS] = [const { TaskSlot::new() }; MAX_TASKS];
struct CpuSchedulerState {
    current_task: AtomicUsize,
    scheduler_context: AtomicPtr<TaskContext>,
    running: AtomicBool,
    completed_tasks: AtomicUsize,
}

impl CpuSchedulerState {
    const fn new() -> Self {
        Self {
            current_task: AtomicUsize::new(0),
            scheduler_context: AtomicPtr::new(core::ptr::null_mut()),
            running: AtomicBool::new(false),
            completed_tasks: AtomicUsize::new(0),
        }
    }
}

static CPU_SCHEDULERS: [CpuSchedulerState; MAX_LOCAL_APIC_CPUS] =
    [const { CpuSchedulerState::new() }; MAX_LOCAL_APIC_CPUS];
static SCHEDULER_SHUTDOWN: AtomicBool = AtomicBool::new(false);

struct RunQueueInner {
    entries: [usize; MAX_TASKS],
    head: usize,
    tail: usize,
    length: usize,
}

impl RunQueueInner {
    const fn new() -> Self {
        Self {
            entries: [0; MAX_TASKS],
            head: 0,
            tail: 0,
            length: 0,
        }
    }
}

struct RunQueue {
    locked: AtomicBool,
    inner: UnsafeCell<RunQueueInner>,
}

// SAFETY: Every access to inner is protected by the queue's atomic spin lock.
unsafe impl Sync for RunQueue {}

impl RunQueue {
    const fn new() -> Self {
        Self {
            locked: AtomicBool::new(false),
            inner: UnsafeCell::new(RunQueueInner::new()),
        }
    }

    fn lock(&self) -> RunQueueGuard<'_> {
        while self
            .locked
            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            core::hint::spin_loop();
        }
        RunQueueGuard { queue: self }
    }

    fn push(&self, task_id: usize) -> Result<(), SchedulerError> {
        let _guard = self.lock();
        // SAFETY: The queue lock grants exclusive access to the ring buffer.
        let inner = unsafe { &mut *self.inner.get() };
        if inner.length == MAX_TASKS {
            return Err(SchedulerError::RunQueueFull);
        }

        inner.entries[inner.tail] = task_id;
        inner.tail = (inner.tail + 1) % MAX_TASKS;
        inner.length += 1;
        Ok(())
    }

    fn pop(&self) -> Option<usize> {
        let _guard = self.lock();
        // SAFETY: The queue lock grants exclusive access to the ring buffer.
        let inner = unsafe { &mut *self.inner.get() };
        if inner.length == 0 {
            return None;
        }

        let task_id = inner.entries[inner.head];
        inner.entries[inner.head] = 0;
        inner.head = (inner.head + 1) % MAX_TASKS;
        inner.length -= 1;
        Some(task_id)
    }

    fn is_empty(&self) -> bool {
        let _guard = self.lock();
        // SAFETY: The queue lock grants exclusive access to the ring buffer.
        unsafe { (*self.inner.get()).length == 0 }
    }
}

struct RunQueueGuard<'a> {
    queue: &'a RunQueue,
}

impl Drop for RunQueueGuard<'_> {
    fn drop(&mut self) {
        self.queue.locked.store(false, Ordering::Release);
    }
}

static RUN_QUEUES: [RunQueue; MAX_LOCAL_APIC_CPUS] =
    [const { RunQueue::new() }; MAX_LOCAL_APIC_CPUS];

/// Exercises each discovered CPU's independent run queue without scheduling tasks.
pub fn runqueue_self_check() -> Result<usize, SchedulerError> {
    if !interrupts_disabled() {
        return Err(SchedulerError::InterruptsEnabled);
    }

    let cpu_count = crate::smp::cpu_count().map_err(|_| SchedulerError::InvalidTaskState)?;
    if cpu_count == 0 || cpu_count > RUN_QUEUES.len() {
        return Err(SchedulerError::InvalidTaskState);
    }

    for queue in RUN_QUEUES.iter().take(cpu_count) {
        if !queue.is_empty() {
            return Err(SchedulerError::InvalidTaskState);
        }

        for task_id in 0..MAX_TASKS {
            queue.push(task_id)?;
        }

        if queue.push(MAX_TASKS + 1).is_ok() {
            return Err(SchedulerError::RunQueueCapacityCheckFailed);
        }

        for expected in 0..MAX_TASKS {
            if queue.pop() != Some(expected) {
                return Err(SchedulerError::RunQueueOrderCheckFailed);
            }
        }

        if queue.pop().is_some() || !queue.is_empty() {
            return Err(SchedulerError::RunQueueOrderCheckFailed);
        }
    }

    Ok(cpu_count)
}

unsafe extern "C" {
    fn wesikernel_context_switch(old_context: *mut TaskContext, new_context: *const TaskContext);
    fn wesikernel_switch_to_interrupt_frame(
        old_context: *mut TaskContext,
        new_frame: *const crate::idt::InterruptFrame,
    );
    fn wesikernel_yield_to_scheduler(
        old_context: *mut TaskContext,
        new_context: *const TaskContext,
        frame_out: *mut *mut crate::idt::InterruptFrame,
    );
}

fn interrupts_disabled() -> bool {
    let flags: u64;
    // SAFETY: PUSHFQ reads the current RFLAGS without changing CPU state.
    unsafe {
        asm!("pushfq", "pop {}", out(reg) flags, options(nomem, preserves_flags));
    }
    flags & (1 << 9) == 0
}

/// Preempts the current task from a LAPIC timer interrupt when another task is ready.
///
/// Interrupt gates clear IF, so this path cannot be interrupted while it holds
/// a per-CPU run-queue lock.
pub fn preempt_from_timer(
    frame: *mut crate::idt::InterruptFrame,
) -> *mut crate::idt::InterruptFrame {
    if frame.is_null() {
        return frame;
    }

    let cpu_id = match crate::smp::current_logical_id() {
        Ok(value) => value,
        Err(_) => return frame,
    };
    let cpu = match CPU_SCHEDULERS.get(cpu_id) {
        Some(value) if value.running.load(Ordering::Acquire) => value,
        _ => return frame,
    };
    let current_id = cpu.current_task.load(Ordering::Acquire);
    if current_id == 0 || current_id >= MAX_TASKS {
        return frame;
    }

    let current = &TASKS[current_id];
    if current.state.load(Ordering::Acquire) != TaskState::Running as u8 {
        return frame;
    }

    // SAFETY: Each task owns a fixed static stack allocation.
    let stack = unsafe { &*current.stack.get() };
    let stack_start = stack.0.as_ptr() as usize;
    let Some(stack_end) = stack_start.checked_add(TASK_STACK_SIZE) else {
        return frame;
    };
    let frame_start = frame as usize;
    let Some(frame_end) = frame_start.checked_add(size_of::<crate::idt::InterruptFrame>()) else {
        return frame;
    };
    if frame_start < stack_start
        || frame_end > stack_end
        || frame_start & (core::mem::align_of::<u64>() - 1) != 0
    {
        return frame;
    }

    // SAFETY: The frame was verified to reside inside the running task's stack.
    if !unsafe { &*frame }.is_kernel_timer_interrupt() {
        return frame;
    }

    current.interrupt_frame.store(frame, Ordering::Release);
    current
        .timer_interrupt_count
        .fetch_add(1, Ordering::Relaxed);

    let Some(next_id) = next_ready_task(cpu_id) else {
        return frame;
    };
    let next_frame = TASKS[next_id].interrupt_frame.load(Ordering::Acquire);
    if next_frame.is_null() {
        TASKS[next_id]
            .state
            .store(TaskState::Ready as u8, Ordering::Release);
        let _ = RUN_QUEUES[cpu_id].push(next_id);
        return frame;
    }

    if current
        .state
        .compare_exchange(
            TaskState::Running as u8,
            TaskState::Ready as u8,
            Ordering::AcqRel,
            Ordering::Acquire,
        )
        .is_err()
    {
        TASKS[next_id]
            .state
            .store(TaskState::Ready as u8, Ordering::Release);
        let _ = RUN_QUEUES[cpu_id].push(next_id);
        return frame;
    }

    if RUN_QUEUES[cpu_id].push(current_id).is_err() {
        current
            .state
            .store(TaskState::Running as u8, Ordering::Release);
        TASKS[next_id]
            .state
            .store(TaskState::Ready as u8, Ordering::Release);
        let _ = RUN_QUEUES[cpu_id].push(next_id);
        return frame;
    }

    TASKS[next_id]
        .dispatch_count
        .fetch_add(1, Ordering::Relaxed);
    cpu.current_task.store(next_id, Ordering::Release);
    next_frame
}

/// Returns a stable snapshot of a task's scheduler accounting counters.
/// Empty and currently-building slots are not observable as valid tasks.
pub fn task_statistics(task_id: TaskId) -> Option<TaskStatistics> {
    let task = TASKS.get(task_id.index)?;
    if task.generation.load(Ordering::Acquire) != task_id.generation {
        return None;
    }
    let state = TaskState::from_raw(task.state.load(Ordering::Acquire))?;
    if matches!(state, TaskState::Empty | TaskState::Building) {
        return None;
    }

    Some(TaskStatistics {
        dispatches: task.dispatch_count.load(Ordering::Acquire),
        voluntary_yields: task.yield_count.load(Ordering::Acquire),
        timer_interrupts: task.timer_interrupt_count.load(Ordering::Acquire),
        completed: state == TaskState::Finished,
    })
}

/// Releases a completed task slot after every CPU has stopped referencing it.
///
/// The task must be Finished and absent from all per-CPU current-task pointers.
/// Its saved context, entry point, stack contents, and counters are cleared
/// before the slot becomes available to spawn() again.
pub fn reap_finished(task_id: TaskId) -> Result<(), SchedulerError> {
    let task = TASKS
        .get(task_id.index)
        .filter(|_| task_id.index != 0)
        .ok_or(SchedulerError::InvalidTaskState)?;

    if task.generation.load(Ordering::Acquire) != task_id.generation
        || task.state.load(Ordering::Acquire) != TaskState::Finished as u8
    {
        return Err(SchedulerError::InvalidTaskState);
    }

    if CPU_SCHEDULERS
        .iter()
        .any(|cpu| cpu.current_task.load(Ordering::Acquire) == task_id.index)
    {
        return Err(SchedulerError::TaskStillReferenced);
    }

    task.state
        .compare_exchange(
            TaskState::Finished as u8,
            TaskState::Building as u8,
            Ordering::AcqRel,
            Ordering::Acquire,
        )
        .map_err(|_| SchedulerError::InvalidTaskState)?;

    // SAFETY: Building exclusively reserves this finished slot, and no CPU's
    // current-task pointer references it, so its context and stack are inactive.
    unsafe {
        *task.context.get() = TaskContext::empty();
        *task.entry.get() = None;
        (&mut *task.stack.get()).0.fill(0);
    }
    task.interrupt_frame
        .store(core::ptr::null_mut(), Ordering::Relaxed);
    task.dispatch_count.store(0, Ordering::Relaxed);
    task.yield_count.store(0, Ordering::Relaxed);
    task.timer_interrupt_count.store(0, Ordering::Relaxed);
    task.state.store(TaskState::Empty as u8, Ordering::Release);
    Ok(())
}

/// Verifies that the reserved idle task slot can never be reclaimed.
pub fn idle_task_reclamation_self_check() -> bool {
    let idle_task_id = TaskId {
        index: 0,
        generation: TASKS[0].generation.load(Ordering::Acquire),
    };
    reap_finished(idle_task_id) == Err(SchedulerError::InvalidTaskState)
}

/// Creates a kernel thread on the bootstrap processor.
pub fn spawn(entry: fn()) -> Result<TaskId, SchedulerError> {
    spawn_on(0, entry)
}

/// Creates a kernel thread and places it on the selected logical CPU's queue.
///
/// The target CPU must already be online. Task slots are claimed atomically so
/// the BSP may publish work while application processors are polling queues.
pub fn spawn_on(cpu_id: usize, entry: fn()) -> Result<TaskId, SchedulerError> {
    if !interrupts_disabled() {
        return Err(SchedulerError::InterruptsEnabled);
    }
    let cpu = CPU_SCHEDULERS
        .get(cpu_id)
        .ok_or(SchedulerError::InvalidTaskState)?;
    if crate::smp::cpu_info(cpu_id)
        .map_err(|_| SchedulerError::InvalidTaskState)?
        .state
        != crate::smp::CpuState::Online
    {
        return Err(SchedulerError::InvalidTaskState);
    }
    if cpu_id == 0 && cpu.running.load(Ordering::Acquire) {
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
        let generation = TASKS[index]
            .generation
            .fetch_add(1, Ordering::AcqRel)
            .wrapping_add(1);
        TASKS[index]
            .interrupt_frame
            .store(core::ptr::null_mut(), Ordering::Relaxed);
        TASKS[index].dispatch_count.store(0, Ordering::Relaxed);
        TASKS[index].yield_count.store(0, Ordering::Relaxed);
        TASKS[index]
            .timer_interrupt_count
            .store(0, Ordering::Relaxed);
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
        let frame_address =
            match initial_stack_top.checked_sub(size_of::<crate::idt::InterruptFrame>()) {
                Some(value) => value,
                None => {
                    TASKS[index]
                        .state
                        .store(TaskState::Empty as u8, Ordering::Release);
                    return Err(SchedulerError::NoTaskSlots);
                }
            };
        let frame = frame_address as *mut crate::idt::InterruptFrame;

        // iretq enters the bootstrap trampoline with the SysV function-entry
        // stack alignment (RSP = 8 mod 16) and interrupts initially disabled.
        unsafe {
            frame.write(crate::idt::InterruptFrame {
                r15: 0,
                r14: 0,
                r13: 0,
                r12: 0,
                r11: 0,
                r10: 0,
                r9: 0,
                r8: 0,
                rbp: 0,
                rdi: 0,
                rsi: 0,
                rdx: 0,
                rcx: 0,
                rbx: 0,
                rax: 0,
                vector: 0,
                error_code: 0,
                instruction_pointer: task_bootstrap as usize as u64,
                code_segment: 0x08,
                rflags: 0x02,
            });
            (*TASKS[index].context.get()) = TaskContext::empty();
            *TASKS[index].entry.get() = Some(entry);
        }
        TASKS[index].interrupt_frame.store(frame, Ordering::Release);

        TASKS[index]
            .state
            .store(TaskState::Ready as u8, Ordering::Release);
        if let Err(error) = RUN_QUEUES[cpu_id].push(index) {
            TASKS[index]
                .state
                .store(TaskState::Empty as u8, Ordering::Release);
            return Err(error);
        }
        return Ok(TaskId { index, generation });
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
    let cpu_id = crate::smp::current_logical_id().map_err(|_| SchedulerError::InvalidTaskState)?;
    let cpu = CPU_SCHEDULERS
        .get(cpu_id)
        .ok_or(SchedulerError::InvalidTaskState)?;
    if cpu
        .running
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return Err(SchedulerError::AlreadyRunning);
    }

    let mut scheduler_context = TaskContext::empty();
    cpu.scheduler_context
        .store(&mut scheduler_context, Ordering::Release);

    cpu.completed_tasks.store(0, Ordering::Release);

    while let Some(next_task) = next_ready_task(cpu_id) {
        TASKS[next_task]
            .dispatch_count
            .fetch_add(1, Ordering::Relaxed);
        cpu.current_task.store(next_task, Ordering::Release);
        let _ = writeln!(
            crate::serial::SerialWriter,
            "[TEST] scheduler dispatch task {} on CPU {}",
            next_task,
            cpu_id
        );

        // SAFETY: The selected task's context was fully initialized before its
        // Ready state was published. scheduler_context remains live until run returns.
        let next_frame = TASKS[next_task].interrupt_frame.load(Ordering::Acquire);
        if next_frame.is_null() {
            return Err(SchedulerError::InvalidTaskState);
        }
        // SAFETY: Every Ready task owns a complete, stack-resident iret frame.
        let frame = unsafe { &*next_frame };
        let _ = writeln!(
            crate::serial::SerialWriter,
            "[TEST] task frame {}: ptr={:#x} rip={:#x} cs={:#x} flags={:#x}",
            next_task,
            next_frame as usize,
            frame.instruction_pointer,
            frame.code_segment,
            frame.rflags
        );
        if !frame.originated_in_kernel() || frame.rflags & 0x02 == 0 {
            return Err(SchedulerError::InvalidTaskState);
        }
        unsafe {
            wesikernel_switch_to_interrupt_frame(&mut scheduler_context, next_frame);
        }
    }

    let completed = cpu.completed_tasks.load(Ordering::Acquire);
    cpu.current_task.store(0, Ordering::Release);
    cpu.scheduler_context
        .store(core::ptr::null_mut(), Ordering::Release);
    cpu.running.store(false, Ordering::Release);

    Ok(completed)
}

/// Signals AP schedulers to stop after their published queues have drained.
///
/// The BSP calls this only after all AP task work has completed.
pub fn shutdown_application_processors() -> Result<(), SchedulerError> {
    if !interrupts_disabled() {
        return Err(SchedulerError::InterruptsEnabled);
    }
    if crate::smp::current_logical_id().map_err(|_| SchedulerError::InvalidTaskState)? != 0 {
        return Err(SchedulerError::InvalidTaskState);
    }
    SCHEDULER_SHUTDOWN.store(true, Ordering::Release);
    Ok(())
}

/// Runs the application-processor scheduler until the BSP signals shutdown.
///
/// APs poll their private queues with interrupts disabled. They check the queue
/// before the shutdown flag so already-published tasks cannot be abandoned.
pub fn run_application_processor() -> Result<(), SchedulerError> {
    if !interrupts_disabled() {
        return Err(SchedulerError::InterruptsEnabled);
    }

    let cpu_id = crate::smp::current_logical_id().map_err(|_| SchedulerError::InvalidTaskState)?;
    if cpu_id == 0 {
        return Err(SchedulerError::InvalidTaskState);
    }

    let cpu = CPU_SCHEDULERS
        .get(cpu_id)
        .ok_or(SchedulerError::InvalidTaskState)?;
    if cpu
        .running
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return Err(SchedulerError::AlreadyRunning);
    }

    let mut scheduler_context = TaskContext::empty();
    cpu.scheduler_context
        .store(&mut scheduler_context, Ordering::Release);

    loop {
        if let Some(next_task) = next_ready_task(cpu_id) {
            TASKS[next_task]
                .dispatch_count
                .fetch_add(1, Ordering::Relaxed);
            cpu.current_task.store(next_task, Ordering::Release);
            // SAFETY: The selected task owns this CPU until it switches back.
            let next_frame = TASKS[next_task].interrupt_frame.load(Ordering::Acquire);
            if next_frame.is_null() {
                return Err(SchedulerError::InvalidTaskState);
            }
            // SAFETY: The Ready task's initial or saved frame belongs to its stack.
            unsafe {
                wesikernel_switch_to_interrupt_frame(&mut scheduler_context, next_frame);
            }
            continue;
        }

        if SCHEDULER_SHUTDOWN.load(Ordering::Acquire) {
            break;
        }
        // Avoid hammering the shared run-queue lock while the BSP publishes work.
        for _ in 0..256 {
            core::hint::spin_loop();
        }
    }

    cpu.current_task.store(0, Ordering::Release);
    cpu.scheduler_context
        .store(core::ptr::null_mut(), Ordering::Release);
    cpu.running.store(false, Ordering::Release);
    Ok(())
}

fn next_ready_task(cpu_id: usize) -> Option<usize> {
    while let Some(candidate) = RUN_QUEUES.get(cpu_id)?.pop() {
        if candidate == 0 || candidate >= MAX_TASKS {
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
/// Yields the current task to the scheduler and resumes when selected again.
///
/// If called with interrupts enabled, the task's interrupt state is restored
/// after it is scheduled again. Queue and task-state changes always run with
/// maskable interrupts disabled.
pub fn yield_now() -> Result<(), SchedulerError> {
    let restore_interrupts = !interrupts_disabled();

    let cpu_id = crate::smp::current_logical_id().map_err(|_| SchedulerError::InvalidTaskState)?;
    let cpu = CPU_SCHEDULERS
        .get(cpu_id)
        .ok_or(SchedulerError::InvalidTaskState)?;
    if !cpu.running.load(Ordering::Acquire) {
        return Err(SchedulerError::NotRunning);
    }

    let task_id = cpu.current_task.load(Ordering::Acquire);
    if task_id == 0 || task_id >= MAX_TASKS {
        return Err(SchedulerError::InvalidTaskState);
    }
    if TASKS[task_id].state.load(Ordering::Acquire) != TaskState::Running as u8 {
        return Err(SchedulerError::InvalidTaskState);
    }

    let scheduler_context = cpu.scheduler_context.load(Ordering::Acquire);
    if scheduler_context.is_null() {
        return Err(SchedulerError::NotRunning);
    }

    if restore_interrupts {
        // SAFETY: The task is about to update scheduler state and enqueue itself.
        unsafe {
            asm!("cli", options(nomem, nostack));
        }
    }

    TASKS[task_id]
        .interrupt_frame
        .store(core::ptr::null_mut(), Ordering::Release);
    if TASKS[task_id]
        .state
        .compare_exchange(
            TaskState::Running as u8,
            TaskState::Ready as u8,
            Ordering::AcqRel,
            Ordering::Acquire,
        )
        .is_err()
    {
        if restore_interrupts {
            // SAFETY: Restore the caller's original interrupt-enabled state.
            unsafe {
                asm!("sti", options(nomem, nostack));
            }
        }
        return Err(SchedulerError::InvalidTaskState);
    }

    if let Err(error) = RUN_QUEUES[cpu_id].push(task_id) {
        // The task was never published to the queue, so restore its running
        // state before returning control to the still-active task context.
        if TASKS[task_id]
            .state
            .compare_exchange(
                TaskState::Ready as u8,
                TaskState::Running as u8,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_err()
        {
            return Err(SchedulerError::InvalidTaskState);
        }
        if restore_interrupts {
            // SAFETY: Restore the caller's original interrupt-enabled state.
            unsafe {
                asm!("sti", options(nomem, nostack));
            }
        }
        return Err(error);
    }
    TASKS[task_id].yield_count.fetch_add(1, Ordering::Relaxed);

    // SAFETY: The assembly helper stores a complete iret frame on this task's
    // stack before switching to the scheduler's saved context.
    unsafe {
        wesikernel_yield_to_scheduler(
            TASKS[task_id].context.get(),
            scheduler_context.cast_const(),
            TASKS[task_id].interrupt_frame.as_ptr(),
        );
    }

    if restore_interrupts {
        // SAFETY: This task has been selected again and may resume its prior IF state.
        unsafe {
            asm!("sti", options(nomem, nostack));
        }
    }

    Ok(())
}

extern "C" fn task_bootstrap() -> ! {
    let _ = crate::serial::write_line("[TEST] task bootstrap entry");
    let cpu_id = match crate::smp::current_logical_id() {
        Ok(value) => value,
        Err(_) => halt_current(),
    };
    let cpu = match CPU_SCHEDULERS.get(cpu_id) {
        Some(value) => value,
        None => halt_current(),
    };
    let task_id = cpu.current_task.load(Ordering::Acquire);
    if task_id == 0 || task_id >= MAX_TASKS {
        halt_current();
    }
    let _ = writeln!(
        crate::serial::SerialWriter,
        "[TEST] task {} bootstrap on CPU {}",
        task_id,
        cpu_id
    );

    // SAFETY: The scheduler selected this task after publishing its entry pointer.
    let entry = unsafe { (*TASKS[task_id].entry.get()).unwrap_or_else(|| halt_current()) };
    // New task contexts are created with interrupts disabled. Enable them only
    // after the scheduler has published this task as the current owner.
    // SAFETY: The IDT, APIC routing, and timer handler are initialized.
    unsafe {
        asm!("sti", options(nomem, nostack));
    }
    entry();
    let _ = writeln!(
        crate::serial::SerialWriter,
        "[TEST] task {} entry returned on CPU {}",
        task_id,
        cpu_id
    );

    // A completed task must return to the scheduler with interrupts disabled.
    // SAFETY: The scheduler context is entered with maskable interrupts closed.
    unsafe {
        asm!("cli", options(nomem, nostack));
    }

    TASKS[task_id]
        .interrupt_frame
        .store(core::ptr::null_mut(), Ordering::Release);
    TASKS[task_id]
        .state
        .store(TaskState::Finished as u8, Ordering::Release);
    cpu.completed_tasks.fetch_add(1, Ordering::AcqRel);

    let scheduler_context = cpu.scheduler_context.load(Ordering::Acquire);
    if scheduler_context.is_null() {
        halt_current();
    }

    // SAFETY: The task context is no longer needed after Finished is published.
    unsafe {
        wesikernel_context_switch(TASKS[task_id].context.get(), scheduler_context.cast_const());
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

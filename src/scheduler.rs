use core::arch::{asm, global_asm};
use core::cell::UnsafeCell;
use core::fmt::Write;
use core::hint::spin_loop;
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

    /// Returns a compact identity that distinguishes reused task slots.
    pub const fn as_u64(self) -> u64 {
        (self.generation << 8) | self.index as u64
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
    Blocked = 5,
}

impl TaskState {
    fn from_raw(value: u8) -> Option<Self> {
        match value {
            0 => Some(Self::Empty),
            1 => Some(Self::Building),
            2 => Some(Self::Ready),
            3 => Some(Self::Running),
            4 => Some(Self::Finished),
            5 => Some(Self::Blocked),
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
pub struct DriverProcessDescriptor {
    pub task: TaskId,
    pub endpoint: crate::ipc::EndpointId,
    pub endpoint_capability: crate::capability::CapabilityHandle,
    pub address_space_root: u64,
    pub entry: u64,
    pub user_stack: u64,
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
    JoinSelf,
    AddressSpaceFailure,
    ApplicationProcessorShutdownTimeout,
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
    entry_stack: UnsafeCell<TaskStack>,
    entry: UnsafeCell<Option<fn()>>,
    interrupt_frame: AtomicPtr<crate::idt::InterruptFrame>,
    owner_cpu: AtomicUsize,
    address_space_root: AtomicU64,
    user_entry: AtomicU64,
    user_stack: AtomicU64,
    user_mode: AtomicBool,
    driver_endpoint: AtomicU64,
    driver_endpoint_capability: AtomicU64,
    driver_process: AtomicBool,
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
            entry_stack: UnsafeCell::new(TaskStack([0; TASK_STACK_SIZE])),
            entry: UnsafeCell::new(None),
            interrupt_frame: AtomicPtr::new(core::ptr::null_mut()),
            owner_cpu: AtomicUsize::new(0),
            address_space_root: AtomicU64::new(0),
            user_entry: AtomicU64::new(0),
            user_stack: AtomicU64::new(0),
            user_mode: AtomicBool::new(false),
            driver_endpoint: AtomicU64::new(0),
            driver_endpoint_capability: AtomicU64::new(0),
            driver_process: AtomicBool::new(false),
            dispatch_count: AtomicU64::new(0),
            yield_count: AtomicU64::new(0),
            timer_interrupt_count: AtomicU64::new(0),
        }
    }
}

// SAFETY: Slot construction and reset are exclusive while state is Building. The
// Ready release-store publishes initialized fields to a CPU that claims Ready with
// an acquire operation. Running task context and stacks are accessed only by the
// owning CPU; reaping requires Finished and no CPU current-task reference.
unsafe impl Sync for TaskSlot {}

static TASKS: [TaskSlot; MAX_TASKS] = [const { TaskSlot::new() }; MAX_TASKS];

fn revoke_task_capabilities(task_index: usize) {
    if let Some(task) = TASKS.get(task_index) {
        let owner = TaskId {
            index: task_index,
            generation: task.generation.load(Ordering::Acquire),
        };
        crate::ipc::close_task_endpoints(owner);
        let _ = crate::capability::revoke_all(owner);
    }
}
struct CpuSchedulerState {
    current_task: AtomicUsize,
    scheduler_context: AtomicPtr<TaskContext>,
    running: AtomicBool,
}

impl CpuSchedulerState {
    const fn new() -> Self {
        Self {
            current_task: AtomicUsize::new(0),
            scheduler_context: AtomicPtr::new(core::ptr::null_mut()),
            running: AtomicBool::new(false),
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
}

fn interrupts_disabled() -> bool {
    let flags: u64;
    // SAFETY: PUSHFQ reads the current RFLAGS without changing CPU state.
    unsafe {
        asm!("pushfq", "pop {}", out(reg) flags, options(nomem, preserves_flags));
    }
    flags & (1 << 9) == 0
}

/// Preempts a Ring 3 task from its timer interrupt and resumes it through its
/// saved privilege-transition frame. The interrupt handler has already sent
/// APIC EOI and entered with maskable interrupts disabled.
pub fn preempt_current_user_interrupt(
    frame: *mut crate::idt::InterruptFrame,
) -> *mut crate::idt::InterruptFrame {
    if frame.is_null() || !interrupts_disabled() {
        return core::ptr::null_mut();
    }

    let cpu_id = match crate::smp::current_logical_id() {
        Ok(value) => value,
        Err(_) => return core::ptr::null_mut(),
    };
    let cpu = match CPU_SCHEDULERS.get(cpu_id) {
        Some(value) => value,
        None => return core::ptr::null_mut(),
    };
    if !cpu.running.load(Ordering::Acquire) {
        return frame;
    }

    let task_id = cpu.current_task.load(Ordering::Acquire);
    if task_id == 0 || task_id >= MAX_TASKS {
        return core::ptr::null_mut();
    }
    let task = &TASKS[task_id];
    if task.state.load(Ordering::Acquire) != TaskState::Running as u8
        || !task.user_mode.load(Ordering::Acquire)
    {
        return core::ptr::null_mut();
    }

    let entry_stack = unsafe { &*task.entry_stack.get() };
    let stack_start = entry_stack.0.as_ptr() as usize;
    let stack_end = match stack_start.checked_add(TASK_STACK_SIZE) {
        Some(value) => value,
        None => return core::ptr::null_mut(),
    };
    let frame_start = frame as usize;
    let frame_end = match frame_start.checked_add(size_of::<crate::idt::UserExceptionFrame>()) {
        Some(value) => value,
        None => return core::ptr::null_mut(),
    };
    if frame_start < stack_start
        || frame_end > stack_end
        || frame_start & (core::mem::align_of::<u64>() - 1) != 0
    {
        return core::ptr::null_mut();
    }

    let user_frame = unsafe { &*frame.cast::<crate::idt::UserExceptionFrame>() };
    let common = &user_frame.common;
    let user_limit = match crate::vmm::user_address_limit() {
        Ok(value) => value,
        Err(_) => return core::ptr::null_mut(),
    };
    if common.vector != u64::from(crate::timer::LAPIC_TIMER_VECTOR)
        || common.error_code != 0
        || common.code_segment != u64::from(crate::gdt::USER_CODE_SELECTOR)
        || user_frame.user_stack_segment != u64::from(crate::gdt::USER_DATA_SELECTOR)
        || common.instruction_pointer < 4096
        || common.instruction_pointer >= user_limit
        || user_frame.user_stack_pointer < 4096
        || user_frame.user_stack_pointer >= user_limit
        || common.rflags & (1 << 9) == 0
    {
        return core::ptr::null_mut();
    }

    let root = task.address_space_root.load(Ordering::Acquire);
    let address_space = match crate::vmm::AddressSpace::from_root(root) {
        Some(value) => value,
        None => return core::ptr::null_mut(),
    };
    let stack_byte = match user_frame.user_stack_pointer.checked_sub(1) {
        Some(value) => value,
        None => return core::ptr::null_mut(),
    };
    if address_space
        .validate_user_page(common.instruction_pointer, false, true)
        .is_err()
        || address_space
            .validate_user_page(stack_byte, true, false)
            .is_err()
    {
        return core::ptr::null_mut();
    }

    let scheduler_context = cpu.scheduler_context.load(Ordering::Acquire);
    if scheduler_context.is_null() {
        return core::ptr::null_mut();
    }

    task.interrupt_frame.store(frame, Ordering::Release);
    task.timer_interrupt_count.fetch_add(1, Ordering::Relaxed);
    if task
        .state
        .compare_exchange(
            TaskState::Running as u8,
            TaskState::Ready as u8,
            Ordering::AcqRel,
            Ordering::Acquire,
        )
        .is_err()
    {
        task.interrupt_frame
            .store(core::ptr::null_mut(), Ordering::Release);
        return core::ptr::null_mut();
    }

    if RUN_QUEUES[cpu_id].push(task_id).is_err() {
        let restored = task
            .state
            .compare_exchange(
                TaskState::Ready as u8,
                TaskState::Running as u8,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok();
        if restored {
            task.interrupt_frame
                .store(core::ptr::null_mut(), Ordering::Release);
            return frame;
        }
        return core::ptr::null_mut();
    }

    // The task context now saves this interrupt-handler continuation on the
    // task's dedicated entry stack. The scheduler selects another ready task;
    // when this task is selected again, execution resumes here and returns its
    // validated frame to the assembly IRETQ path.
    unsafe {
        wesikernel_context_switch(task.context.get(), scheduler_context.cast_const());
    }

    if cpu.current_task.load(Ordering::Acquire) != task_id
        || task.state.load(Ordering::Acquire) != TaskState::Running as u8
    {
        return core::ptr::null_mut();
    }
    let saved = task.interrupt_frame.load(Ordering::Acquire);
    if saved.is_null() {
        core::ptr::null_mut()
    } else {
        saved
    }
}

/// Records the current task's normalized kernel interrupt frame.
///
/// The frame must reside entirely inside the task-owned stack. This only
/// records ownership; it does not switch tasks or alter the interrupt return.
pub fn record_current_interrupt_frame(frame: *mut crate::idt::InterruptFrame) -> bool {
    if frame.is_null() {
        return false;
    }

    let cpu_id = match crate::smp::current_logical_id() {
        Ok(value) => value,
        Err(_) => return false,
    };
    let cpu = match CPU_SCHEDULERS.get(cpu_id) {
        Some(value) => value,
        None => return false,
    };
    let task_id = cpu.current_task.load(Ordering::Acquire);
    if task_id == 0 || task_id >= MAX_TASKS {
        return false;
    }

    let task = &TASKS[task_id];
    if task.state.load(Ordering::Acquire) != TaskState::Running as u8 {
        return false;
    }

    // Kernel execution and privilege-transition entry use separate stacks.
    // Timer interrupts can arrive on the former; Ring 3 syscalls use the latter.
    let kernel_stack = unsafe { &*task.stack.get() };
    let entry_stack = unsafe { &*task.entry_stack.get() };
    let kernel_start = kernel_stack.0.as_ptr() as usize;
    let entry_start = entry_stack.0.as_ptr() as usize;
    let kernel_end = match kernel_start.checked_add(TASK_STACK_SIZE) {
        Some(value) => value,
        None => return false,
    };
    let entry_end = match entry_start.checked_add(TASK_STACK_SIZE) {
        Some(value) => value,
        None => return false,
    };
    let frame_start = frame as usize;
    let frame_end = match frame_start.checked_add(size_of::<crate::idt::InterruptFrame>()) {
        Some(value) => value,
        None => return false,
    };
    let in_kernel_stack = frame_start >= kernel_start && frame_end <= kernel_end;
    let in_entry_stack = frame_start >= entry_start && frame_end <= entry_end;
    if (!in_kernel_stack && !in_entry_stack)
        || frame_start & (core::mem::align_of::<u64>() - 1) != 0
    {
        return false;
    }

    // SAFETY: The frame address was checked against this task's live stack.
    let saved = unsafe { &*frame };
    if !saved.originated_in_kernel() {
        return false;
    }

    task.interrupt_frame.store(frame, Ordering::Release);
    task.timer_interrupt_count.fetch_add(1, Ordering::Relaxed);
    true
}

/// Returns the generation-checked identity of the task running on this CPU.
pub fn current_task_id() -> Option<TaskId> {
    let cpu_id = crate::smp::current_logical_id().ok()?;
    let cpu = CPU_SCHEDULERS.get(cpu_id)?;
    let index = cpu.current_task.load(Ordering::Acquire);
    if index == 0 || index >= MAX_TASKS {
        return None;
    }

    let task = &TASKS[index];
    if task.state.load(Ordering::Acquire) != TaskState::Running as u8 {
        return None;
    }

    Some(TaskId {
        index,
        generation: task.generation.load(Ordering::Acquire),
    })
}

/// Returns whether the task currently executing on this CPU is a Ring 3 task.
pub(crate) fn current_task_is_user_mode() -> bool {
    current_task_id()
        .is_some_and(|task_id| TASKS[task_id.index].user_mode.load(Ordering::Acquire))
}

/// Returns a temporary handle to the current task's address space.
/// The task must remain running while the handle is used.
pub(crate) fn current_task_address_space() -> Option<crate::vmm::AddressSpace> {
    let cpu_id = crate::smp::current_logical_id().ok()?;
    let cpu = CPU_SCHEDULERS.get(cpu_id)?;
    let index = cpu.current_task.load(Ordering::Acquire);
    if index == 0 || index >= MAX_TASKS {
        return None;
    }

    let task = &TASKS[index];
    if task.state.load(Ordering::Acquire) != TaskState::Running as u8 {
        return None;
    }
    let root = task.address_space_root.load(Ordering::Acquire);
    crate::vmm::AddressSpace::from_root(root)
}

/// Returns the current task's last captured interrupt frame, if any.
pub fn current_saved_interrupt_frame() -> Option<*mut crate::idt::InterruptFrame> {
    let cpu_id = crate::smp::current_logical_id().ok()?;
    let cpu = CPU_SCHEDULERS.get(cpu_id)?;
    let task_id = cpu.current_task.load(Ordering::Acquire);
    if task_id == 0 || task_id >= MAX_TASKS {
        return None;
    }

    let task = &TASKS[task_id];
    if task.state.load(Ordering::Acquire) != TaskState::Running as u8 {
        return None;
    }

    let frame = task.interrupt_frame.load(Ordering::Acquire);
    if frame.is_null() { None } else { Some(frame) }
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

/// Waits cooperatively until another task has completed.
///
/// The caller must be a running task. Waiting yields the CPU so other ready
/// tasks can run; a task cannot join itself or a stale/reclaimed handle.
pub fn join(task_id: TaskId) -> Result<(), SchedulerError> {
    if task_id.index == 0 || task_id.index >= MAX_TASKS {
        return Err(SchedulerError::InvalidTaskState);
    }

    loop {
        let task = &TASKS[task_id.index];
        if task.generation.load(Ordering::Acquire) != task_id.generation {
            return Err(SchedulerError::InvalidTaskState);
        }

        match TaskState::from_raw(task.state.load(Ordering::Acquire)) {
            Some(TaskState::Finished) => return Ok(()),
            Some(TaskState::Ready | TaskState::Running | TaskState::Blocked) => {}
            _ => return Err(SchedulerError::InvalidTaskState),
        }

        let cpu_id =
            crate::smp::current_logical_id().map_err(|_| SchedulerError::InvalidTaskState)?;
        let cpu = CPU_SCHEDULERS
            .get(cpu_id)
            .ok_or(SchedulerError::InvalidTaskState)?;
        if !cpu.running.load(Ordering::Acquire) {
            return Err(SchedulerError::NotRunning);
        }
        if cpu.current_task.load(Ordering::Acquire) == task_id.index {
            return Err(SchedulerError::JoinSelf);
        }

        yield_now()?;
    }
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

    revoke_task_capabilities(task_id.index);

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
        (&mut *task.entry_stack.get()).0.fill(0);
    }
    task.interrupt_frame
        .store(core::ptr::null_mut(), Ordering::Relaxed);
    task.owner_cpu.store(0, Ordering::Relaxed);
    task.address_space_root.store(0, Ordering::Relaxed);
    task.user_entry.store(0, Ordering::Relaxed);
    task.user_stack.store(0, Ordering::Relaxed);
    task.user_mode.store(false, Ordering::Relaxed);
    task.driver_endpoint.store(0, Ordering::Relaxed);
    task.driver_endpoint_capability.store(0, Ordering::Relaxed);
    task.driver_process.store(false, Ordering::Relaxed);
    task.dispatch_count.store(0, Ordering::Relaxed);
    task.yield_count.store(0, Ordering::Relaxed);
    task.timer_interrupt_count.store(0, Ordering::Relaxed);
    task.state.store(TaskState::Empty as u8, Ordering::Release);
    Ok(())
}

/// Attaches an owned IPC endpoint to a live Ring 3 task and grants its endpoint capability.
pub fn attach_driver_endpoint(
    task_id: TaskId,
    endpoint: crate::ipc::EndpointId,
) -> Result<DriverProcessDescriptor, SchedulerError> {
    let task = TASKS
        .get(task_id.index)
        .filter(|_| task_id.index != 0)
        .ok_or(SchedulerError::InvalidTaskState)?;
    if task.generation.load(Ordering::Acquire) != task_id.generation
        || task.state.load(Ordering::Acquire) != TaskState::Ready as u8
        || !task.user_mode.load(Ordering::Acquire)
        || task.driver_process.load(Ordering::Acquire)
        || !crate::ipc::endpoint_owned_by(endpoint, task_id)
    {
        return Err(SchedulerError::InvalidTaskState);
    }

    let address_space_root = task.address_space_root.load(Ordering::Acquire);
    let entry = task.user_entry.load(Ordering::Acquire);
    let user_stack = task.user_stack.load(Ordering::Acquire);
    if address_space_root == 0 || entry == 0 || user_stack == 0 {
        return Err(SchedulerError::AddressSpaceFailure);
    }

    let capability = crate::capability::grant(
        task_id,
        endpoint.as_u64(),
        crate::capability::CapabilityObjectKind::IpcEndpoint,
        crate::capability::CapabilityRights::from_bits(
            crate::capability::CapabilityRights::READ.bits()
                | crate::capability::CapabilityRights::WRITE.bits(),
        )
        .ok_or(SchedulerError::InvalidTaskState)?,
    )
    .map_err(|_| SchedulerError::InvalidTaskState)?;

    task.driver_endpoint
        .store(endpoint.as_u64(), Ordering::Relaxed);
    task.driver_endpoint_capability
        .store(capability.as_raw(), Ordering::Relaxed);
    task.driver_process.store(true, Ordering::Release);

    Ok(DriverProcessDescriptor {
        task: task_id,
        endpoint,
        endpoint_capability: capability,
        address_space_root,
        entry,
        user_stack,
    })
}

/// Returns the immutable driver-process launch descriptor for a published Ring 3 task.
pub fn driver_process_descriptor(task_id: TaskId) -> Option<DriverProcessDescriptor> {
    let task = TASKS.get(task_id.index)?;
    let state = TaskState::from_raw(task.state.load(Ordering::Acquire))?;
    if task.generation.load(Ordering::Acquire) != task_id.generation
        || !matches!(state, TaskState::Ready | TaskState::Running)
        || !task.driver_process.load(Ordering::Acquire)
    {
        return None;
    }
    Some(DriverProcessDescriptor {
        task: task_id,
        endpoint: crate::ipc::EndpointId::from_raw(task.driver_endpoint.load(Ordering::Acquire))?,
        endpoint_capability: crate::capability::CapabilityHandle::from_raw(
            task.driver_endpoint_capability.load(Ordering::Acquire),
        )?,
        address_space_root: task.address_space_root.load(Ordering::Acquire),
        entry: task.user_entry.load(Ordering::Acquire),
        user_stack: task.user_stack.load(Ordering::Acquire),
    })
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
    spawn_on_root(cpu_id, Some(entry), 0, None)
}

/// Creates a task that executes with the supplied address space.
///
/// # Safety
/// The address space must remain allocated until the task is reaped. Its kernel
/// mappings must remain valid on the target CPU for the task's entire lifetime.
pub unsafe fn spawn_in_address_space(
    entry: fn(),
    address_space: &crate::vmm::AddressSpace,
) -> Result<TaskId, SchedulerError> {
    let root = address_space.root_physical();
    if root == 0 {
        return Err(SchedulerError::AddressSpaceFailure);
    }
    spawn_on_root(0, Some(entry), root, None)
}

/// Creates a task on a selected CPU with its own address space.
///
/// # Safety
/// The address space must remain allocated until the task is reaped. Its kernel
/// mappings must remain valid on the target CPU for the task's entire lifetime.
pub unsafe fn spawn_on_in_address_space(
    cpu_id: usize,
    entry: fn(),
    address_space: &crate::vmm::AddressSpace,
) -> Result<TaskId, SchedulerError> {
    let root = address_space.root_physical();
    if root == 0 {
        return Err(SchedulerError::AddressSpaceFailure);
    }
    spawn_on_root(cpu_id, Some(entry), root, None)
}

fn spawn_on_root(
    cpu_id: usize,
    entry: Option<fn()>,
    address_space_root: u64,
    user: Option<(u64, u64)>,
) -> Result<TaskId, SchedulerError> {
    if entry.is_none() != user.is_some() {
        return Err(SchedulerError::InvalidTaskState);
    }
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
        TASKS[index].owner_cpu.store(cpu_id, Ordering::Relaxed);
        TASKS[index]
            .address_space_root
            .store(address_space_root, Ordering::Relaxed);
        TASKS[index]
            .user_entry
            .store(user.map_or(0, |value| value.0), Ordering::Relaxed);
        TASKS[index]
            .user_stack
            .store(user.map_or(0, |value| value.1), Ordering::Relaxed);
        TASKS[index]
            .user_mode
            .store(user.is_some(), Ordering::Relaxed);
        TASKS[index].driver_endpoint.store(0, Ordering::Relaxed);
        TASKS[index]
            .driver_endpoint_capability
            .store(0, Ordering::Relaxed);
        TASKS[index].driver_process.store(false, Ordering::Relaxed);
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
                TASKS[index].owner_cpu.store(0, Ordering::Relaxed);
                TASKS[index].address_space_root.store(0, Ordering::Relaxed);
                TASKS[index]
                    .interrupt_frame
                    .store(core::ptr::null_mut(), Ordering::Relaxed);
                TASKS[index].dispatch_count.store(0, Ordering::Relaxed);
                TASKS[index].yield_count.store(0, Ordering::Relaxed);
                TASKS[index]
                    .timer_interrupt_count
                    .store(0, Ordering::Relaxed);
                unsafe {
                    *TASKS[index].context.get() = TaskContext::empty();
                    *TASKS[index].entry.get() = None;
                }
                TASKS[index]
                    .state
                    .store(TaskState::Empty as u8, Ordering::Release);
                return Err(SchedulerError::NoTaskSlots);
            }
        };
        let frame_address = match initial_stack_top.checked_sub(7 * size_of::<u64>()) {
            Some(value) => value,
            None => {
                TASKS[index].owner_cpu.store(0, Ordering::Relaxed);
                TASKS[index].address_space_root.store(0, Ordering::Relaxed);
                TASKS[index]
                    .interrupt_frame
                    .store(core::ptr::null_mut(), Ordering::Relaxed);
                TASKS[index].dispatch_count.store(0, Ordering::Relaxed);
                TASKS[index].yield_count.store(0, Ordering::Relaxed);
                TASKS[index]
                    .timer_interrupt_count
                    .store(0, Ordering::Relaxed);
                unsafe {
                    *TASKS[index].context.get() = TaskContext::empty();
                    *TASKS[index].entry.get() = None;
                }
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
            frame
                .add(6)
                .write(task_bootstrap as *const () as usize as u64);
            (*TASKS[index].context.get()).stack_pointer = frame_address as u64;
            *TASKS[index].entry.get() = entry;
        }

        TASKS[index]
            .state
            .store(TaskState::Ready as u8, Ordering::Release);
        if let Err(error) = RUN_QUEUES[cpu_id].push(index) {
            TASKS[index].owner_cpu.store(0, Ordering::Relaxed);
            TASKS[index].address_space_root.store(0, Ordering::Relaxed);
            TASKS[index]
                .interrupt_frame
                .store(core::ptr::null_mut(), Ordering::Relaxed);
            unsafe {
                *TASKS[index].context.get() = TaskContext::empty();
                *TASKS[index].entry.get() = None;
            }
            TASKS[index]
                .state
                .store(TaskState::Empty as u8, Ordering::Release);
            return Err(error);
        }
        return Ok(TaskId { index, generation });
    }

    Err(SchedulerError::NoTaskSlots)
}

/// Creates a Ring 3 task on the bootstrap processor.
///
/// # Safety
/// The address space, user code, user stack, and shared kernel mappings must
/// remain valid until the task is reaped. User code must use the documented
/// syscall ABI and must not rely on maskable interrupts being enabled.
pub unsafe fn spawn_user_in_address_space(
    entry: u64,
    stack: u64,
    address_space: &crate::vmm::AddressSpace,
) -> Result<TaskId, SchedulerError> {
    unsafe { spawn_user_on_in_address_space(0, entry, stack, address_space) }
}

/// Creates a Ring 3 task on a selected online CPU.
///
/// # Safety
/// The address space, user code, user stack, and shared kernel mappings must
/// remain valid until the task is reaped. User code must tolerate IF=0.
pub unsafe fn spawn_user_on_in_address_space(
    cpu_id: usize,
    entry: u64,
    stack: u64,
    address_space: &crate::vmm::AddressSpace,
) -> Result<TaskId, SchedulerError> {
    if !interrupts_disabled() {
        return Err(SchedulerError::InterruptsEnabled);
    }
    crate::usermode::validate(entry, stack).map_err(|_| SchedulerError::AddressSpaceFailure)?;
    address_space
        .validate_user_page(entry, false, true)
        .map_err(|_| SchedulerError::AddressSpaceFailure)?;
    let stack_byte = stack
        .checked_sub(1)
        .ok_or(SchedulerError::AddressSpaceFailure)?;
    address_space
        .validate_user_page(stack_byte, true, false)
        .map_err(|_| SchedulerError::AddressSpaceFailure)?;
    let root = address_space.root_physical();
    if root == 0 {
        return Err(SchedulerError::AddressSpaceFailure);
    }
    spawn_on_root(cpu_id, None, root, Some((entry, stack)))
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

    let mut completed = 0_usize;

    while let Some(next_task) = next_ready_task(cpu_id) {
        TASKS[next_task]
            .dispatch_count
            .fetch_add(1, Ordering::Relaxed);
        cpu.current_task.store(next_task, Ordering::Release);
        if activate_task_address_space(next_task).is_err() {
            TASKS[next_task]
                .state
                .store(TaskState::Ready as u8, Ordering::Release);
            let _ = RUN_QUEUES[cpu_id].push(next_task);
            cpu.current_task.store(0, Ordering::Release);
            cpu.scheduler_context
                .store(core::ptr::null_mut(), Ordering::Release);
            cpu.running.store(false, Ordering::Release);
            return Err(SchedulerError::AddressSpaceFailure);
        }
        if crate::gdt::set_kernel_stack_top(cpu_id, task_kernel_stack_top(next_task)).is_err() {
            halt_current();
        }

        // SAFETY: The selected task's context was fully initialized before its
        // Ready state was published. scheduler_context remains live until run returns.
        unsafe {
            wesikernel_context_switch(
                &mut scheduler_context,
                TASKS[next_task].context.get().cast_const(),
            );
        }
        if crate::gdt::set_kernel_stack_top(
            cpu_id,
            crate::gdt::boot_stack_top(cpu_id).unwrap_or_else(|_| halt_current()),
        )
        .is_err()
        {
            halt_current();
        }
        if crate::vmm::activate_kernel_address_space().is_err() {
            halt_current();
        }

        if TaskState::from_raw(TASKS[next_task].state.load(Ordering::Acquire))
            == Some(TaskState::Finished)
        {
            completed += 1;
        }
    }

    cpu.current_task.store(0, Ordering::Release);
    cpu.scheduler_context
        .store(core::ptr::null_mut(), Ordering::Release);
    cpu.running.store(false, Ordering::Release);

    Ok(completed)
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
            if activate_task_address_space(next_task).is_err() {
                TASKS[next_task]
                    .state
                    .store(TaskState::Ready as u8, Ordering::Release);
                let _ = RUN_QUEUES[cpu_id].push(next_task);
                cpu.current_task.store(0, Ordering::Release);
                cpu.scheduler_context
                    .store(core::ptr::null_mut(), Ordering::Release);
                cpu.running.store(false, Ordering::Release);
                return Err(SchedulerError::AddressSpaceFailure);
            }
            if crate::gdt::set_kernel_stack_top(cpu_id, task_kernel_stack_top(next_task)).is_err() {
                halt_current();
            }
            // SAFETY: The selected task owns this CPU until it switches back.
            unsafe {
                wesikernel_context_switch(
                    &mut scheduler_context,
                    TASKS[next_task].context.get().cast_const(),
                );
            }
            if crate::gdt::set_kernel_stack_top(
                cpu_id,
                crate::gdt::boot_stack_top(cpu_id).unwrap_or_else(|_| halt_current()),
            )
            .is_err()
            {
                halt_current();
            }
            if crate::vmm::activate_kernel_address_space().is_err() {
                halt_current();
            }
            cpu.current_task.store(0, Ordering::Release);
            continue;
        }

        if SCHEDULER_SHUTDOWN.load(Ordering::Acquire) {
            break;
        }

        // APs must accept shootdown and other fixed IPIs while their private
        // run queues are empty. Keep polling because task publication does not
        // currently send a scheduler wake IPI.
        unsafe {
            asm!("sti", options(nomem, nostack));
        }
        for _ in 0..256 {
            spin_loop();
        }
        unsafe {
            asm!("cli", options(nomem, nostack));
        }
    }

    cpu.current_task.store(0, Ordering::Release);
    cpu.scheduler_context
        .store(core::ptr::null_mut(), Ordering::Release);
    cpu.running.store(false, Ordering::Release);
    Ok(())
}

/// Stops AP scheduler workers after all published work has completed.
/// The caller must ensure no further tasks will be queued to AP run queues.
pub fn shutdown_application_processors() -> Result<(), SchedulerError> {
    if !interrupts_disabled() {
        return Err(SchedulerError::InterruptsEnabled);
    }
    SCHEDULER_SHUTDOWN.store(true, Ordering::Release);
    for _ in 0..10_000_000 {
        if CPU_SCHEDULERS
            .iter()
            .skip(1)
            .all(|cpu| !cpu.running.load(Ordering::Acquire))
        {
            return Ok(());
        }
        spin_loop();
    }
    Err(SchedulerError::ApplicationProcessorShutdownTimeout)
}

fn task_kernel_stack_top(task_id: usize) -> u64 {
    // SAFETY: Task stacks are fixed-size static allocations in their task slots.
    let stack = unsafe { &*TASKS[task_id].entry_stack.get() };
    // SAFETY: The stack pointer is valid for TASK_STACK_SIZE bytes.
    unsafe { stack.0.as_ptr().add(TASK_STACK_SIZE) as u64 }
}

fn activate_task_address_space(task_id: usize) -> Result<(), SchedulerError> {
    let root = TASKS
        .get(task_id)
        .ok_or(SchedulerError::InvalidTaskState)?
        .address_space_root
        .load(Ordering::Acquire);
    if root == 0 {
        return Ok(());
    }
    // SAFETY: spawn_in_address_space documents the required root lifetime.
    unsafe { crate::vmm::activate_address_space_root(root) }
        .map_err(|_| SchedulerError::AddressSpaceFailure)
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

/// Terminates a Ring 3 task after validating its privilege-transition exception frame.
/// The exception frame must be wholly contained in this task's dedicated TSS entry stack.
pub fn terminate_current_user_exception(
    frame: *const crate::idt::UserExceptionFrame,
    vector: u64,
    error_code: u64,
) -> ! {
    unsafe {
        asm!("cli", options(nomem, nostack));
    }

    let cpu_id = crate::smp::current_logical_id().unwrap_or_else(|_| halt_current());
    let cpu = CPU_SCHEDULERS.get(cpu_id).unwrap_or_else(|| halt_current());
    let task_id = cpu.current_task.load(Ordering::Acquire);
    if task_id == 0 || task_id >= MAX_TASKS || !cpu.running.load(Ordering::Acquire) {
        halt_current();
    }

    let task = &TASKS[task_id];
    if task.state.load(Ordering::Acquire) != TaskState::Running as u8
        || !task.user_mode.load(Ordering::Acquire)
        || frame.is_null()
        || vector >= 32
    {
        halt_current();
    }

    let entry_stack = unsafe { &*task.entry_stack.get() };
    let stack_start = entry_stack.0.as_ptr() as usize;
    let stack_end = match stack_start.checked_add(TASK_STACK_SIZE) {
        Some(value) => value,
        None => halt_current(),
    };
    let frame_start = frame as usize;
    let frame_end = match frame_start.checked_add(size_of::<crate::idt::UserExceptionFrame>()) {
        Some(value) => value,
        None => halt_current(),
    };
    if frame_start < stack_start
        || frame_end > stack_end
        || frame_start & (core::mem::align_of::<u64>() - 1) != 0
    {
        halt_current();
    }

    // SAFETY: The complete CPL3 exception frame was validated inside the
    // current task's dedicated entry stack before reading its CPU-saved fields.
    let saved = unsafe { &*frame };
    let user_limit = crate::vmm::user_address_limit().unwrap_or_else(|_| halt_current());
    if saved.common.vector != vector
        || saved.common.error_code != error_code
        || saved.common.code_segment != u64::from(crate::gdt::USER_CODE_SELECTOR)
        || saved.user_stack_segment != u64::from(crate::gdt::USER_DATA_SELECTOR)
        || saved.common.instruction_pointer == 0
        || saved.common.instruction_pointer >= user_limit
        || saved.user_stack_pointer == 0
        || saved.user_stack_pointer >= user_limit
    {
        halt_current();
    }

    let mut writer = crate::serial::EmergencyWriter;
    let _ = writeln!(
        writer,
        "USER TASK FAULT: vector={} error={:#018x} rip={:#018x} rsp={:#018x}",
        vector, error_code, saved.common.instruction_pointer, saved.user_stack_pointer
    );
    if vector == 14 {
        let fault_address: u64;
        // SAFETY: This handler runs in ring 0 after validating the task exception frame.
        unsafe {
            asm!("mov {}, cr2", out(reg) fault_address, options(nomem, nostack, preserves_flags));
        }
        let _ = writeln!(writer, "USER PAGE FAULT ADDRESS: {:#018x}", fault_address);
    }

    let scheduler_context = cpu.scheduler_context.load(Ordering::Acquire);
    if scheduler_context.is_null() {
        halt_current();
    }
    if task
        .state
        .compare_exchange(
            TaskState::Running as u8,
            TaskState::Finished as u8,
            Ordering::AcqRel,
            Ordering::Acquire,
        )
        .is_err()
    {
        halt_current();
    }
    revoke_task_capabilities(task_id);
    task.interrupt_frame
        .store(core::ptr::null_mut(), Ordering::Release);

    // The faulting user context is discarded. Its entry stack remains allocated
    // until the normal finished-task reaper safely clears the slot.
    unsafe {
        wesikernel_context_switch(task.context.get(), scheduler_context.cast_const());
    }
    halt_current()
}

/// Terminates the currently running task and transfers control to its scheduler.
///
/// This is the non-returning completion path used by user-mode exit syscalls.
/// The task is marked Finished before switching away, and its stack remains
/// intact until reap_finished() confirms that no CPU references the slot.
pub fn exit_current() -> ! {
    // A task must never be allowed to return to user mode after requesting exit.
    unsafe {
        asm!("cli", options(nomem, nostack));
    }

    let cpu_id = match crate::smp::current_logical_id() {
        Ok(value) => value,
        Err(_) => halt_current(),
    };
    let cpu = match CPU_SCHEDULERS.get(cpu_id) {
        Some(value) => value,
        None => halt_current(),
    };
    let task_id = cpu.current_task.load(Ordering::Acquire);
    if task_id == 0 || task_id >= MAX_TASKS || !cpu.running.load(Ordering::Acquire) {
        halt_current();
    }

    let scheduler_context = cpu.scheduler_context.load(Ordering::Acquire);
    if scheduler_context.is_null() {
        halt_current();
    }

    let task = &TASKS[task_id];
    if task
        .state
        .compare_exchange(
            TaskState::Running as u8,
            TaskState::Finished as u8,
            Ordering::AcqRel,
            Ordering::Acquire,
        )
        .is_err()
    {
        halt_current();
    }
    revoke_task_capabilities(task_id);
    task.interrupt_frame
        .store(core::ptr::null_mut(), Ordering::Release);

    // SAFETY: The scheduler context remains live for the active run() call.
    // This task is Finished and is never enqueued again, so this call cannot
    // legitimately resume. The task stack is retained until explicit reaping.
    unsafe {
        wesikernel_context_switch(task.context.get(), scheduler_context.cast_const());
    }

    halt_current()
}

/// Parks the current task until another task calls wake() with its handle.
///
/// The task is removed from the run queue while blocked and resumes at this
/// call site after a successful wake. This primitive is cooperative: callers
/// must not hold scheduler-internal locks while blocking.
pub fn block_current() -> Result<(), SchedulerError> {
    block_current_with(|| {})
}

/// Blocks the current task, releases an external guard after publishing the
/// Blocked state, and only then switches to the scheduler. This closes the
/// check-to-sleep race for wait queues protected by that guard.
pub(crate) fn block_current_with(release: impl FnOnce()) -> Result<(), SchedulerError> {
    let restore_interrupts = !interrupts_disabled();
    if restore_interrupts {
        // SAFETY: Prevent a local interrupt from observing a half-published block.
        unsafe {
            asm!("cli", options(nomem, nostack));
        }
    }

    let result = (|| {
        let cpu_id =
            crate::smp::current_logical_id().map_err(|_| SchedulerError::InvalidTaskState)?;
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
        let scheduler_context = cpu.scheduler_context.load(Ordering::Acquire);
        if scheduler_context.is_null() {
            return Err(SchedulerError::NotRunning);
        }
        TASKS[task_id]
            .interrupt_frame
            .store(core::ptr::null_mut(), Ordering::Release);
        TASKS[task_id]
            .state
            .compare_exchange(
                TaskState::Running as u8,
                TaskState::Blocked as u8,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .map_err(|_| SchedulerError::InvalidTaskState)?;

        release();

        // SAFETY: The scheduler context remains live for the duration of run().
        unsafe {
            wesikernel_context_switch(TASKS[task_id].context.get(), scheduler_context.cast_const());
        }
        Ok(())
    })();

    if restore_interrupts {
        // SAFETY: Restore the caller's interrupt-enabled state after resumption.
        unsafe {
            asm!("sti", options(nomem, nostack));
        }
    }
    result
}

/// Makes a blocked task runnable on the CPU that owns its execution context.
///
/// A stale handle, a task that is not blocked, or a queue insertion failure is
/// rejected without leaving the task published as Ready.
pub fn wake(task_id: TaskId) -> Result<(), SchedulerError> {
    let restore_interrupts = !interrupts_disabled();
    if restore_interrupts {
        // SAFETY: Serialize the state transition with local interrupt activity.
        unsafe {
            asm!("cli", options(nomem, nostack));
        }
    }

    let result = (|| {
        let task = TASKS
            .get(task_id.index)
            .filter(|_| task_id.index != 0)
            .ok_or(SchedulerError::InvalidTaskState)?;
        if task.generation.load(Ordering::Acquire) != task_id.generation {
            return Err(SchedulerError::InvalidTaskState);
        }
        let cpu_id = task.owner_cpu.load(Ordering::Acquire);
        let queue = RUN_QUEUES
            .get(cpu_id)
            .ok_or(SchedulerError::InvalidTaskState)?;
        task.state
            .compare_exchange(
                TaskState::Blocked as u8,
                TaskState::Ready as u8,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .map_err(|_| SchedulerError::InvalidTaskState)?;
        if let Err(error) = queue.push(task_id.index) {
            task.state
                .compare_exchange(
                    TaskState::Ready as u8,
                    TaskState::Blocked as u8,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                )
                .map_err(|_| SchedulerError::InvalidTaskState)?;
            return Err(error);
        }
        Ok(())
    })();

    if restore_interrupts {
        // SAFETY: Restore the caller's original interrupt-enabled state.
        unsafe {
            asm!("sti", options(nomem, nostack));
        }
    }
    result
}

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

    // SAFETY: The task and scheduler contexts remain valid for the run() call.
    // The scheduler always executes with interrupts disabled.
    unsafe {
        wesikernel_context_switch(TASKS[task_id].context.get(), scheduler_context.cast_const());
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

    if TASKS[task_id].user_mode.load(Ordering::Acquire) {
        let entry = TASKS[task_id].user_entry.load(Ordering::Acquire);
        let stack = TASKS[task_id].user_stack.load(Ordering::Acquire);
        let root = TASKS[task_id].address_space_root.load(Ordering::Acquire);
        let address_space =
            crate::vmm::AddressSpace::from_root(root).unwrap_or_else(|| halt_current());

        // Keep interrupts masked while preparing the privilege transition.
        // IRETQ restores IF from the user frame (0x202), allowing the LAPIC
        // timer to preempt this task onto its dedicated TSS.RSP0 entry stack.
        unsafe {
            asm!("cli", options(nomem, nostack));
            match crate::usermode::enter_in_address_space(&address_space, entry, stack) {
                Ok(never) => match never {},
                Err(_) => halt_current(),
            }
        }
    }

    // SAFETY: Kernel tasks publish an entry pointer before becoming Ready.
    let entry = unsafe { (*TASKS[task_id].entry.get()).unwrap_or_else(|| halt_current()) };
    // New task contexts are created with interrupts disabled. Enable them only
    // after the scheduler has published this task as the current owner.
    // SAFETY: The IDT, APIC routing, and timer handler are initialized.
    unsafe {
        asm!("sti", options(nomem, nostack));
    }
    entry();

    // A completed task must return to the scheduler with interrupts disabled.
    // SAFETY: The scheduler context is entered with maskable interrupts closed.
    unsafe {
        asm!("cli", options(nomem, nostack));
    }

    revoke_task_capabilities(task_id);
    TASKS[task_id]
        .interrupt_frame
        .store(core::ptr::null_mut(), Ordering::Release);
    TASKS[task_id]
        .state
        .store(TaskState::Finished as u8, Ordering::Release);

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

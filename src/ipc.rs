use core::arch::asm;
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, Ordering};

pub const CHANNEL_COUNT: usize = 8;
pub const QUEUE_CAPACITY: usize = 16;

pub const MAX_MESSAGE_SIZE: usize = 64;
pub const DRIVER_ENDPOINT_COUNT: usize = 16;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct EndpointId(u64);

impl EndpointId {
    const SLOT_BITS: u32 = 8;

    pub const fn as_u64(self) -> u64 {
        self.0
    }

    pub const fn from_raw(raw: u64) -> Option<Self> {
        if raw == 0
            || raw >> Self::SLOT_BITS == 0
            || (raw as usize & ((1 << Self::SLOT_BITS) - 1)) >= DRIVER_ENDPOINT_COUNT
        {
            None
        } else {
            Some(Self(raw))
        }
    }

    const fn slot(self) -> usize {
        (self.0 as usize) & ((1 << Self::SLOT_BITS) - 1)
    }

    const fn generation(self) -> u64 {
        self.0 >> Self::SLOT_BITS
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct EndpointPair {
    pub first: EndpointId,
    pub second: EndpointId,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ChannelId(usize);

impl ChannelId {
    pub const fn index(self) -> usize {
        self.0
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Message {
    pub sender: u64,
    pub length: usize,
    pub payload: [u8; MAX_MESSAGE_SIZE],
}

impl Message {
    fn from_bytes(sender: u64, bytes: &[u8]) -> Result<Self, IpcError> {
        if bytes.len() > MAX_MESSAGE_SIZE {
            return Err(IpcError::MessageTooLarge);
        }

        let mut payload = [0; MAX_MESSAGE_SIZE];
        payload[..bytes.len()].copy_from_slice(bytes);
        Ok(Self {
            sender,
            length: bytes.len(),
            payload,
        })
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.payload[..self.length.min(MAX_MESSAGE_SIZE)]
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum IpcError {
    InvalidChannel,
    MessageTooLarge,
    QueueFull,
    BufferTooSmall,
    DeliveryFailed,
    NoCurrentTask,
    WaiterBusy,
    WakeFailed,
    EndpointClosed,
    EndpointOwnerMismatch,
    NoEndpointSlots,
    EndpointGenerationExhausted,
    SelfCheckStaleEndpoint,
    SelfCheckEndpointGeneration,
    SelfCheckQueueInvariant,
}

struct Queue {
    messages: [Option<Message>; QUEUE_CAPACITY],
    head: usize,
    tail: usize,
    length: usize,
    waiter: Option<crate::scheduler::TaskId>,
}

impl Queue {
    const fn new() -> Self {
        Self {
            messages: [None; QUEUE_CAPACITY],
            head: 0,
            tail: 0,
            length: 0,
            waiter: None,
        }
    }

    fn push(&mut self, message: Message) -> Result<(), IpcError> {
        if self.length == QUEUE_CAPACITY {
            return Err(IpcError::QueueFull);
        }

        self.messages[self.tail] = Some(message);
        self.tail = (self.tail + 1) % QUEUE_CAPACITY;
        self.length += 1;
        Ok(())
    }

    fn pop(&mut self) -> Option<Message> {
        if self.length == 0 {
            return None;
        }

        let message = self.messages[self.head].take();
        self.head = (self.head + 1) % QUEUE_CAPACITY;
        self.length -= 1;
        message
    }

    fn pop_if_fits(&mut self, maximum_length: usize) -> Result<Option<Message>, IpcError> {
        if self.length == 0 {
            return Ok(None);
        }

        let message = self.messages[self.head]
            .as_ref()
            .ok_or(IpcError::InvalidChannel)?;
        if message.length > maximum_length {
            return Err(IpcError::BufferTooSmall);
        }

        Ok(self.pop())
    }
}

struct Channel {
    locked: AtomicBool,
    queue: UnsafeCell<Queue>,
}

// SAFETY: Queue access is serialized by the channel's spin lock.
unsafe impl Sync for Channel {}

impl Channel {
    const fn new() -> Self {
        Self {
            locked: AtomicBool::new(false),
            queue: UnsafeCell::new(Queue::new()),
        }
    }

    fn lock(&self) -> ChannelGuard<'_> {
        let interrupt_flags: u64;
        // SAFETY: Save the current interrupt-enable state and disable local
        // maskable interrupts before attempting the spin lock. This prevents
        // an interrupt handler on this CPU from recursively deadlocking here.
        unsafe {
            asm!("pushfq", "pop {}", "cli", out(reg) interrupt_flags);
        }

        while self
            .locked
            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            core::hint::spin_loop();
        }
        ChannelGuard {
            channel: self,
            restore_interrupts: interrupt_flags & (1 << 9) != 0,
        }
    }

    fn send(&self, message: Message) -> Result<(), IpcError> {
        let waiter = {
            let _guard = self.lock();
            // SAFETY: The guard provides exclusive access to the queue.
            let queue = unsafe { &mut *self.queue.get() };
            queue.push(message)?;
            queue.waiter.take()
        };

        if let Some(task_id) = waiter {
            crate::scheduler::wake(task_id).map_err(|_| IpcError::WakeFailed)?;
        }
        Ok(())
    }

    fn receive(&self) -> Option<Message> {
        let _guard = self.lock();
        // SAFETY: The guard provides exclusive access to the queue.
        unsafe { (&mut *self.queue.get()).pop() }
    }

    fn receive_limited(&self, maximum_length: usize) -> Result<Option<Message>, IpcError> {
        let _guard = self.lock();
        // SAFETY: The guard provides exclusive access to the queue.
        unsafe { (&mut *self.queue.get()).pop_if_fits(maximum_length) }
    }

    fn receive_with(
        &self,
        maximum_length: usize,
        deliver: impl FnOnce(&Message) -> bool,
    ) -> Result<Option<Message>, IpcError> {
        let _guard = self.lock();
        // SAFETY: The guard provides exclusive access to the queue. Delivery
        // runs before dequeue, so a failed user copy leaves the message queued.
        let queue = unsafe { &mut *self.queue.get() };
        if queue.length == 0 {
            return Ok(None);
        }
        let message = queue.messages[queue.head]
            .as_ref()
            .ok_or(IpcError::InvalidChannel)?;
        if message.length > maximum_length {
            return Err(IpcError::BufferTooSmall);
        }
        if !deliver(message) {
            return Err(IpcError::DeliveryFailed);
        }
        Ok(queue.pop())
    }
}

struct ChannelGuard<'a> {
    channel: &'a Channel,
    restore_interrupts: bool,
}

impl Drop for ChannelGuard<'_> {
    fn drop(&mut self) {
        self.channel.locked.store(false, Ordering::Release);
        if self.restore_interrupts {
            // SAFETY: Restore the caller's prior IF state only after releasing
            // the lock, so an interrupt cannot observe a lock held by this CPU.
            unsafe {
                asm!("sti", options(nomem, nostack));
            }
        }
    }
}

static CHANNELS: [Channel; CHANNEL_COUNT] = [const { Channel::new() }; CHANNEL_COUNT];

struct DriverEndpoint {
    active: AtomicBool,
    generation: core::sync::atomic::AtomicU64,
    owner_index: core::sync::atomic::AtomicUsize,
    owner_generation: core::sync::atomic::AtomicU64,
    peer_raw: core::sync::atomic::AtomicU64,
    peer_closed: AtomicBool,
    channel: Channel,
}

impl DriverEndpoint {
    const fn new() -> Self {
        Self {
            active: AtomicBool::new(false),
            generation: core::sync::atomic::AtomicU64::new(0),
            owner_index: core::sync::atomic::AtomicUsize::new(0),
            owner_generation: core::sync::atomic::AtomicU64::new(0),
            peer_raw: core::sync::atomic::AtomicU64::new(0),
            peer_closed: AtomicBool::new(false),
            channel: Channel::new(),
        }
    }

    fn owner_matches(&self, owner: crate::scheduler::TaskId) -> bool {
        self.active.load(Ordering::Acquire)
            && self.owner_index.load(Ordering::Acquire) == owner.index()
            && self.owner_generation.load(Ordering::Acquire) == owner.as_u64() >> 8
    }

    fn reset_queue(&self) {
        let _guard = self.channel.lock();
        // SAFETY: The channel guard serializes access to its queue.
        unsafe {
            *self.channel.queue.get() = Queue::new();
        }
    }
}

static DRIVER_ENDPOINTS: [DriverEndpoint; DRIVER_ENDPOINT_COUNT] =
    [const { DriverEndpoint::new() }; DRIVER_ENDPOINT_COUNT];

const MAX_ENDPOINT_GENERATION: u64 = u64::MAX >> EndpointId::SLOT_BITS;

fn next_endpoint_generation(current: u64) -> Result<u64, IpcError> {
    current
        .checked_add(1)
        .filter(|generation| *generation <= MAX_ENDPOINT_GENERATION)
        .ok_or(IpcError::EndpointGenerationExhausted)
}
static ENDPOINT_REGISTRY_LOCK: AtomicBool = AtomicBool::new(false);

struct EndpointRegistryGuard {
    restore_interrupts: bool,
}

impl EndpointRegistryGuard {
    fn acquire() -> Self {
        let flags: u64;
        // SAFETY: Save IF and disable local interrupts before taking the registry lock.
        unsafe {
            asm!("pushfq", "pop {}", "cli", out(reg) flags);
        }
        while ENDPOINT_REGISTRY_LOCK
            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            core::hint::spin_loop();
        }
        Self {
            restore_interrupts: flags & (1 << 9) != 0,
        }
    }
}

impl Drop for EndpointRegistryGuard {
    fn drop(&mut self) {
        ENDPOINT_REGISTRY_LOCK.store(false, Ordering::Release);
        if self.restore_interrupts {
            // SAFETY: Restore IF only after releasing the registry lock.
            unsafe {
                asm!("sti", options(nomem, nostack));
            }
        }
    }
}

/// Creates a private endpoint pair. Each endpoint is owned by exactly one task.
pub fn create_endpoint_pair(
    first_owner: crate::scheduler::TaskId,
    second_owner: crate::scheduler::TaskId,
) -> Result<EndpointPair, IpcError> {
    if first_owner == second_owner
        || crate::scheduler::task_statistics(first_owner).is_none()
        || crate::scheduler::task_statistics(second_owner).is_none()
    {
        return Err(IpcError::EndpointOwnerMismatch);
    }

    let _guard = EndpointRegistryGuard::acquire();
    let mut free = [usize::MAX; 2];
    let mut found = 0;
    for (index, endpoint) in DRIVER_ENDPOINTS.iter().enumerate() {
        if !endpoint.active.load(Ordering::Acquire) {
            if found == free.len() {
                break;
            }
            free[found] = index;
            found += 1;
        }
    }
    if found != 2 {
        return Err(IpcError::NoEndpointSlots);
    }

    let first_slot = &DRIVER_ENDPOINTS[free[0]];
    let second_slot = &DRIVER_ENDPOINTS[free[1]];
    let first_generation = next_endpoint_generation(first_slot.generation.load(Ordering::Relaxed))?;
    let second_generation =
        next_endpoint_generation(second_slot.generation.load(Ordering::Relaxed))?;
    let first = EndpointId((first_generation << EndpointId::SLOT_BITS) | free[0] as u64);
    let second = EndpointId((second_generation << EndpointId::SLOT_BITS) | free[1] as u64);
    first_slot
        .generation
        .store(first_generation, Ordering::Relaxed);
    second_slot
        .generation
        .store(second_generation, Ordering::Relaxed);
    first_slot.reset_queue();
    second_slot.reset_queue();
    first_slot
        .owner_index
        .store(first_owner.index(), Ordering::Relaxed);
    first_slot
        .owner_generation
        .store(first_owner.as_u64() >> 8, Ordering::Relaxed);
    first_slot
        .peer_raw
        .store(second.as_u64(), Ordering::Relaxed);
    first_slot.peer_closed.store(false, Ordering::Relaxed);
    second_slot
        .owner_index
        .store(second_owner.index(), Ordering::Relaxed);
    second_slot
        .owner_generation
        .store(second_owner.as_u64() >> 8, Ordering::Relaxed);
    second_slot
        .peer_raw
        .store(first.as_u64(), Ordering::Relaxed);
    second_slot.peer_closed.store(false, Ordering::Relaxed);
    first_slot.active.store(true, Ordering::Release);
    second_slot.active.store(true, Ordering::Release);
    Ok(EndpointPair { first, second })
}

fn endpoint_slot(id: EndpointId) -> Result<&'static DriverEndpoint, IpcError> {
    let endpoint = DRIVER_ENDPOINTS
        .get(id.slot())
        .ok_or(IpcError::EndpointClosed)?;
    if !endpoint.active.load(Ordering::Acquire)
        || endpoint.generation.load(Ordering::Acquire) != id.generation()
    {
        return Err(IpcError::EndpointClosed);
    }
    Ok(endpoint)
}

/// Sends through the caller's endpoint to its paired owner's receive queue.
pub fn send_endpoint(
    sender: crate::scheduler::TaskId,
    endpoint_id: EndpointId,
    bytes: &[u8],
) -> Result<(), IpcError> {
    let _guard = EndpointRegistryGuard::acquire();
    let endpoint = endpoint_slot(endpoint_id)?;
    if !endpoint.owner_matches(sender) {
        return Err(IpcError::EndpointOwnerMismatch);
    }
    let peer_id = EndpointId::from_raw(endpoint.peer_raw.load(Ordering::Acquire))
        .ok_or(IpcError::EndpointClosed)?;
    let peer = endpoint_slot(peer_id)?;
    if peer.peer_closed.load(Ordering::Acquire) {
        return Err(IpcError::EndpointClosed);
    }
    peer.channel
        .send(Message::from_bytes(sender.as_u64(), bytes)?)
}

/// Receives only from the endpoint owned by the calling task.
pub fn receive_endpoint(
    receiver: crate::scheduler::TaskId,
    endpoint_id: EndpointId,
) -> Result<Option<Message>, IpcError> {
    let _guard = EndpointRegistryGuard::acquire();
    let endpoint = endpoint_slot(endpoint_id)?;
    if !endpoint.owner_matches(receiver) {
        return Err(IpcError::EndpointOwnerMismatch);
    }
    match endpoint.channel.receive() {
        Some(message) => Ok(Some(message)),
        None if endpoint.peer_closed.load(Ordering::Acquire) => Err(IpcError::EndpointClosed),
        None => Ok(None),
    }
}

/// Delivers a message before removing it from the queue. A failed user copy
/// leaves the message available for a later receive attempt.
pub fn receive_endpoint_with(
    receiver: crate::scheduler::TaskId,
    endpoint_id: EndpointId,
    maximum_length: usize,
    deliver: impl FnOnce(&Message) -> bool,
) -> Result<Option<Message>, IpcError> {
    let _guard = EndpointRegistryGuard::acquire();
    let endpoint = endpoint_slot(endpoint_id)?;
    if !endpoint.owner_matches(receiver) {
        return Err(IpcError::EndpointOwnerMismatch);
    }
    let result = endpoint.channel.receive_with(maximum_length, deliver)?;
    if result.is_none() && endpoint.peer_closed.load(Ordering::Acquire) {
        return Err(IpcError::EndpointClosed);
    }
    Ok(result)
}

/// Closes all endpoints owned by a task and notifies each surviving peer.
pub fn close_task_endpoints(owner: crate::scheduler::TaskId) {
    let _guard = EndpointRegistryGuard::acquire();
    for endpoint in DRIVER_ENDPOINTS.iter() {
        if !endpoint.owner_matches(owner) {
            continue;
        }
        let peer_raw = endpoint.peer_raw.load(Ordering::Acquire);
        if let Some(peer_id) = EndpointId::from_raw(peer_raw) {
            if let Ok(peer) = endpoint_slot(peer_id) {
                peer.peer_closed.store(true, Ordering::Release);
                peer.peer_raw.store(0, Ordering::Release);
            }
        }
        endpoint.active.store(false, Ordering::Release);
        endpoint.peer_raw.store(0, Ordering::Relaxed);
        endpoint.reset_queue();
    }
}

/// Confirms that an endpoint belongs to the supplied task.
pub fn endpoint_owned_by(endpoint_id: EndpointId, owner: crate::scheduler::TaskId) -> bool {
    let _guard = EndpointRegistryGuard::acquire();
    endpoint_slot(endpoint_id)
        .map(|endpoint| endpoint.owner_matches(owner))
        .unwrap_or(false)
}

/// Returns a handle for one of the kernel's fixed IPC message channels.
pub fn channel(index: usize) -> Result<ChannelId, IpcError> {
    if index >= CHANNEL_COUNT {
        return Err(IpcError::InvalidChannel);
    }
    Ok(ChannelId(index))
}

/// Enqueues one bounded message. The operation never blocks.
pub fn send(channel_id: ChannelId, sender: u64, bytes: &[u8]) -> Result<(), IpcError> {
    let channel = CHANNELS.get(channel_id.0).ok_or(IpcError::InvalidChannel)?;
    channel.send(Message::from_bytes(sender, bytes)?)
}

/// Receives the oldest queued message, or returns None when the channel is empty.
pub fn receive(channel_id: ChannelId) -> Result<Option<Message>, IpcError> {
    let channel = CHANNELS.get(channel_id.0).ok_or(IpcError::InvalidChannel)?;
    Ok(channel.receive())
}

/// Receives a message only when it fits the caller's buffer limit.
/// Oversized messages remain queued so callers can retry with a larger buffer.
pub fn receive_limited(
    channel_id: ChannelId,
    maximum_length: usize,
) -> Result<Option<Message>, IpcError> {
    if maximum_length > MAX_MESSAGE_SIZE {
        return Err(IpcError::MessageTooLarge);
    }
    let channel = CHANNELS.get(channel_id.0).ok_or(IpcError::InvalidChannel)?;
    channel.receive_limited(maximum_length)
}

/// Waits for a message without losing a wakeup between checking the queue
/// and blocking. Only one blocked receiver per channel is supported.
pub fn receive_blocking_with(
    channel_id: ChannelId,
    maximum_length: usize,
    mut deliver: impl FnMut(&Message) -> bool,
) -> Result<Message, IpcError> {
    if maximum_length > MAX_MESSAGE_SIZE {
        return Err(IpcError::MessageTooLarge);
    }
    let channel = CHANNELS.get(channel_id.0).ok_or(IpcError::InvalidChannel)?;

    loop {
        let guard = channel.lock();
        // SAFETY: The guard provides exclusive access to the queue.
        let queue = unsafe { &mut *channel.queue.get() };
        if queue.length != 0 {
            let message = queue.messages[queue.head]
                .as_ref()
                .ok_or(IpcError::InvalidChannel)?;
            if message.length > maximum_length {
                return Err(IpcError::BufferTooSmall);
            }
            if !deliver(message) {
                return Err(IpcError::DeliveryFailed);
            }
            return queue.pop().ok_or(IpcError::InvalidChannel);
        }

        let task_id = crate::scheduler::current_task_id().ok_or(IpcError::NoCurrentTask)?;
        if queue.waiter.is_some() {
            return Err(IpcError::WaiterBusy);
        }
        queue.waiter = Some(task_id);

        if crate::scheduler::block_current_with(|| drop(guard)).is_err() {
            let _guard = channel.lock();
            // SAFETY: The guard provides exclusive access to the queue.
            let queue = unsafe { &mut *channel.queue.get() };
            if queue.waiter == Some(task_id) {
                queue.waiter = None;
            }
            return Err(IpcError::NoCurrentTask);
        }
    }
}

/// Delivers the oldest message before dequeueing it. Failed delivery preserves the message.
pub fn receive_with(
    channel_id: ChannelId,
    maximum_length: usize,
    deliver: impl FnOnce(&Message) -> bool,
) -> Result<Option<Message>, IpcError> {
    if maximum_length > MAX_MESSAGE_SIZE {
        return Err(IpcError::MessageTooLarge);
    }
    let channel = CHANNELS.get(channel_id.0).ok_or(IpcError::InvalidChannel)?;
    channel.receive_with(maximum_length, deliver)
}


/// Verifies queue capacity, FIFO order, wraparound, and failed-delivery retention.
pub fn queue_boundary_self_check() -> Result<(), IpcError> {
    let channel = Channel::new();
    let maximum = [0xA5_u8; MAX_MESSAGE_SIZE];
    channel.send(Message::from_bytes(1, &maximum)?)?;
    if Message::from_bytes(2, &[0x5A; MAX_MESSAGE_SIZE + 1]).is_ok() {
        return Err(IpcError::SelfCheckQueueInvariant);
    }
    match channel.receive_limited(MAX_MESSAGE_SIZE - 1) {
        Err(IpcError::BufferTooSmall) => {}
        _ => return Err(IpcError::SelfCheckQueueInvariant),
    }
    match channel.receive_with(MAX_MESSAGE_SIZE, |_| false) {
        Err(IpcError::DeliveryFailed) => {}
        _ => return Err(IpcError::SelfCheckQueueInvariant),
    }
    match channel.receive() {
        Some(message) if message.sender == 1 && message.as_bytes() == maximum => {}
        _ => return Err(IpcError::SelfCheckQueueInvariant),
    }

    for value in 0..QUEUE_CAPACITY {
        channel.send(Message::from_bytes(value as u64, &[value as u8])?)?;
    }
    if channel.send(Message::from_bytes(99, b"overflow")?) != Err(IpcError::QueueFull) {
        return Err(IpcError::SelfCheckQueueInvariant);
    }
    for expected in 0..(QUEUE_CAPACITY / 2) {
        match channel.receive() {
            Some(message)
                if message.sender == expected as u64
                    && message.as_bytes() == [expected as u8] => {}
            _ => return Err(IpcError::SelfCheckQueueInvariant),
        }
    }
    for value in QUEUE_CAPACITY..(QUEUE_CAPACITY + QUEUE_CAPACITY / 2) {
        channel.send(Message::from_bytes(value as u64, &[value as u8])?)?;
    }
    for expected in (QUEUE_CAPACITY / 2)..(QUEUE_CAPACITY + QUEUE_CAPACITY / 2) {
        match channel.receive() {
            Some(message)
                if message.sender == expected as u64
                    && message.as_bytes() == [expected as u8] => {}
            _ => return Err(IpcError::SelfCheckQueueInvariant),
        }
    }
    if channel.receive().is_some() {
        return Err(IpcError::SelfCheckQueueInvariant);
    }
    Ok(())
}

/// Stress-tests endpoint generation reuse, stale IDs, ownership, and close behavior.
pub fn adversarial_endpoint_self_check(
    first_owner: crate::scheduler::TaskId,
    second_owner: crate::scheduler::TaskId,
) -> Result<(), IpcError> {
    if first_owner == second_owner
        || EndpointId::from_raw(0).is_some()
        || EndpointId::from_raw(1).is_some()
        || next_endpoint_generation(MAX_ENDPOINT_GENERATION).is_ok()
        || next_endpoint_generation(MAX_ENDPOINT_GENERATION - 1) != Ok(MAX_ENDPOINT_GENERATION)
    {
        return Err(IpcError::SelfCheckEndpointGeneration);
    }

    let mut previous: Option<EndpointPair> = None;
    for _ in 0..32 {
        let pair = create_endpoint_pair(first_owner, second_owner)?;
        for generation_mask in 1..=8_u64 {
            let forged_raw = pair.first.as_u64() ^ (generation_mask << EndpointId::SLOT_BITS);
            if let Some(forged) = EndpointId::from_raw(forged_raw) {
                if send_endpoint(first_owner, forged, b"forged") != Err(IpcError::EndpointClosed) {
                    close_task_endpoints(first_owner);
                    close_task_endpoints(second_owner);
                    return Err(IpcError::SelfCheckStaleEndpoint);
                }
            }
        }
        if let Some(stale) = previous {
            if pair.first == stale.first
                || pair.second == stale.second
                || send_endpoint(first_owner, stale.first, b"stale")
                    != Err(IpcError::EndpointClosed)
                || receive_endpoint(second_owner, stale.second) != Err(IpcError::EndpointClosed)
            {
                close_task_endpoints(first_owner);
                close_task_endpoints(second_owner);
                return Err(IpcError::SelfCheckStaleEndpoint);
            }
        }

        if send_endpoint(second_owner, pair.first, b"forbidden")
            != Err(IpcError::EndpointOwnerMismatch)
            || send_endpoint(first_owner, pair.first, b"probe").is_err()
        {
            close_task_endpoints(first_owner);
            close_task_endpoints(second_owner);
            return Err(IpcError::EndpointOwnerMismatch);
        }
        match receive_endpoint(second_owner, pair.second) {
            Ok(Some(message)) if message.as_bytes() == b"probe" => {}
            _ => {
                close_task_endpoints(first_owner);
                close_task_endpoints(second_owner);
                return Err(IpcError::SelfCheckStaleEndpoint);
            }
        }

        close_task_endpoints(first_owner);
        if send_endpoint(first_owner, pair.first, b"closed") != Err(IpcError::EndpointClosed)
            || receive_endpoint(second_owner, pair.second) != Err(IpcError::EndpointClosed)
        {
            close_task_endpoints(second_owner);
            return Err(IpcError::SelfCheckStaleEndpoint);
        }
        close_task_endpoints(second_owner);
        previous = Some(pair);
    }

    Ok(())
}

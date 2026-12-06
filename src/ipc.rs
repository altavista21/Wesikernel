use core::arch::asm;
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, Ordering};

pub const CHANNEL_COUNT: usize = 8;
pub const QUEUE_CAPACITY: usize = 16;
pub const MAX_MESSAGE_SIZE: usize = 64;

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

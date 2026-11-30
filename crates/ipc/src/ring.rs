//! A queue of fixed-size records.

use core::marker::PhantomData;
use core::sync::atomic::{AtomicU32, Ordering, fence};

use crate::{Closed, Waker};

/// Shared state at the start of the queue's memory.
#[repr(C)]
struct Header {
    /// Records written so far; the producer's position. Wraps.
    head: AtomicU32,
    /// Records read so far; the consumer's position. Wraps.
    tail: AtomicU32,
    /// Set while the consumer sleeps or is about to.
    consumer_waiting: AtomicU32,
    /// Set while the producer sleeps or is about to.
    producer_waiting: AtomicU32,
    /// Set once either side has closed its end.
    closed: AtomicU32,
}

/// One side's view of a queue of `T` records in shared memory.
///
/// `T` must be plain data that any bit pattern makes valid, because the
/// other side writes it.
pub struct Ring<'a, T: Copy> {
    header: &'a Header,
    slots: *mut T,
    /// Number of slots minus one; the number is a power of two.
    mask: u32,
    _memory: PhantomData<&'a [T]>,
}

// SAFETY: all shared state is accessed through atomics or, for the slots,
// handed over by them.
unsafe impl<T: Copy + Send> Send for Ring<'_, T> {}

impl<'a, T: Copy> Ring<'a, T> {
    /// How many records fit in `bytes` of memory.
    pub const fn capacity_for(bytes: usize) -> u32 {
        let slots = bytes.saturating_sub(size_of::<Header>().next_multiple_of(align_of::<T>()))
            / size_of::<T>();
        if slots == 0 {
            0
        } else {
            let slots = if slots > 1 << 31 {
                1 << 31
            } else {
                slots as u32
            };
            1 << (31 - slots.leading_zeros())
        }
    }

    /// Sets up an empty queue in `memory`, for whoever creates it.
    ///
    /// # Safety
    /// As for [`attach`](Self::attach).
    pub unsafe fn create(memory: *mut u8, bytes: usize) -> Option<Self> {
        // SAFETY: forwarded to the caller.
        let ring = unsafe { Self::attach(memory, bytes)? };
        for word in [&ring.header.head, &ring.header.tail, &ring.header.closed] {
            word.store(0, Ordering::Relaxed);
        }
        ring.header.consumer_waiting.store(0, Ordering::Relaxed);
        ring.header.producer_waiting.store(0, Ordering::Release);
        Some(ring)
    }

    /// Views a queue someone has set up in `memory`. `None` if the memory
    /// is too small for one record or misaligned.
    ///
    /// # Safety
    /// `memory` must be valid for reads and writes of `bytes` for `'a`,
    /// and accessed by nothing but `Ring`s of the same `T`.
    pub unsafe fn attach(memory: *mut u8, bytes: usize) -> Option<Self> {
        let capacity = Self::capacity_for(bytes);
        let aligned = (memory as usize).is_multiple_of(align_of::<Header>().max(align_of::<T>()));
        if capacity == 0 || !aligned {
            return None;
        }
        let slots_offset = size_of::<Header>().next_multiple_of(align_of::<T>());
        // SAFETY: the header fits and is aligned; the slots follow it.
        unsafe {
            Some(Self {
                header: &*(memory as *const Header),
                slots: memory.add(slots_offset).cast(),
                mask: capacity - 1,
                _memory: PhantomData,
            })
        }
    }

    pub fn capacity(&self) -> u32 {
        self.mask + 1
    }

    /// Records waiting to be read.
    pub fn len(&self) -> u32 {
        let head = self.header.head.load(Ordering::Acquire);
        let tail = self.header.tail.load(Ordering::Acquire);
        // A garbled index from a misbehaving peer cannot claim more than
        // the queue holds.
        head.wrapping_sub(tail).min(self.capacity())
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn is_closed(&self) -> bool {
        self.header.closed.load(Ordering::Acquire) != 0
    }

    /// Marks the queue closed and wakes whoever sleeps on it.
    pub fn close(&self, waker: &impl Waker) {
        self.header.closed.store(1, Ordering::Release);
        waker.wake(&self.header.head);
        waker.wake(&self.header.tail);
    }

    // ---- producer ----

    /// Appends `record`, or returns it if the queue is full.
    pub fn try_push(&self, record: T) -> Result<(), T> {
        let head = self.header.head.load(Ordering::Relaxed);
        let tail = self.header.tail.load(Ordering::Acquire);
        if head.wrapping_sub(tail) >= self.capacity() {
            return Err(record);
        }
        // SAFETY: the masked index is within the slots, and the consumer
        // does not read this slot until `head` moves past it.
        unsafe {
            self.slots
                .add((head & self.mask) as usize)
                .write_volatile(record)
        };
        self.header
            .head
            .store(head.wrapping_add(1), Ordering::Release);
        Ok(())
    }

    /// Whether the consumer said it is going to sleep, and so needs waking
    /// after a push. Clears the flag.
    pub fn take_consumer_waiting(&self) -> bool {
        // Orders the push before reading the flag, against the consumer
        // setting the flag before checking for records.
        fence(Ordering::SeqCst);
        self.header.consumer_waiting.swap(0, Ordering::AcqRel) != 0
    }

    /// Appends `record`, sleeping while the queue is full, and wakes the
    /// consumer if it sleeps.
    pub fn push(&self, record: T, waker: &impl Waker) -> Result<(), Closed> {
        let mut record = record;
        loop {
            if self.is_closed() {
                return Err(Closed);
            }
            match self.try_push(record) {
                Ok(()) => {
                    if self.take_consumer_waiting() {
                        waker.wake(&self.header.head);
                    }
                    return Ok(());
                }
                Err(back) => record = back,
            }
            let tail = self.header.tail.load(Ordering::Acquire);
            self.header.producer_waiting.store(1, Ordering::Relaxed);
            fence(Ordering::SeqCst);
            let head = self.header.head.load(Ordering::Relaxed);
            if head.wrapping_sub(self.header.tail.load(Ordering::Acquire)) >= self.capacity()
                && !self.is_closed()
            {
                waker.wait(&self.header.tail, tail);
            }
            self.header.producer_waiting.store(0, Ordering::Relaxed);
        }
    }

    // ---- consumer ----

    /// Takes the oldest record, if there is one.
    pub fn try_pop(&self) -> Option<T> {
        let tail = self.header.tail.load(Ordering::Relaxed);
        let head = self.header.head.load(Ordering::Acquire);
        if head == tail {
            return None;
        }
        // SAFETY: the masked index is within the slots, and the producer
        // does not overwrite this slot until `tail` moves past it.
        let record = unsafe { self.slots.add((tail & self.mask) as usize).read_volatile() };
        self.header
            .tail
            .store(tail.wrapping_add(1), Ordering::Release);
        Some(record)
    }

    /// Tells the producer to wake this side after its next push. Returns
    /// whether records arrived meanwhile, in which case the consumer must
    /// not sleep.
    pub fn prepare_to_wait(&self) -> bool {
        self.header.consumer_waiting.store(1, Ordering::Relaxed);
        fence(Ordering::SeqCst);
        !self.is_empty() || self.is_closed()
    }

    /// Takes the oldest record, sleeping until there is one. Wakes a
    /// producer that sleeps because the queue was full.
    pub fn pop(&self, waker: &impl Waker) -> Result<T, Closed> {
        loop {
            if let Some(record) = self.try_pop() {
                fence(Ordering::SeqCst);
                if self.header.producer_waiting.load(Ordering::Relaxed) != 0 {
                    waker.wake(&self.header.tail);
                }
                return Ok(record);
            }
            if self.is_closed() {
                return Err(Closed);
            }
            let head = self.header.head.load(Ordering::Acquire);
            if !self.prepare_to_wait() {
                waker.wait(&self.header.head, head);
            }
            self.header.consumer_waiting.store(0, Ordering::Relaxed);
        }
    }

    /// The word the consumer sleeps on, for wakers that need to know.
    pub fn head_word(&self) -> &AtomicU32 {
        &self.header.head
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::boxed::Box;
    use std::thread;
    use std::vec;
    use std::vec::Vec;

    /// Sleeps by yielding; good enough to exercise the protocol.
    struct Yield;

    impl Waker for Yield {
        fn wait(&self, word: &AtomicU32, value: u32) {
            if word.load(Ordering::Acquire) == value {
                thread::yield_now();
            }
        }
        fn wake(&self, _word: &AtomicU32) {}
    }

    fn memory(bytes: usize) -> &'static mut [u64] {
        Box::leak(vec![0u64; bytes / 8].into_boxed_slice())
    }

    #[test]
    fn capacity_is_a_power_of_two_that_fits() {
        assert_eq!(Ring::<u64>::capacity_for(0), 0);
        assert_eq!(Ring::<u64>::capacity_for(4096), 256);
        assert_eq!(Ring::<[u64; 4]>::capacity_for(4096), 64);
        assert_eq!(Ring::<u64>::capacity_for(size_of::<Header>() + 3 * 8), 2);
    }

    #[test]
    fn fifo_until_full() {
        let memory = memory(4096);
        let ring = unsafe { Ring::<u64>::create(memory.as_mut_ptr().cast(), 4096) }.unwrap();
        for n in 0..256 {
            ring.try_push(n).unwrap();
        }
        assert_eq!(ring.try_push(999), Err(999));
        assert_eq!(ring.len(), 256);
        for n in 0..256 {
            assert_eq!(ring.try_pop(), Some(n));
        }
        assert_eq!(ring.try_pop(), None);
    }

    #[test]
    fn rejects_unusable_memory() {
        let memory = memory(4096);
        let base: *mut u8 = memory.as_mut_ptr().cast();
        assert!(unsafe { Ring::<u64>::attach(base, 8) }.is_none());
        assert!(unsafe { Ring::<u64>::attach(base.add(1), 4000) }.is_none());
    }

    #[test]
    fn garbled_indices_stay_inside_the_queue() {
        let memory = memory(4096);
        let ring = unsafe { Ring::<u64>::create(memory.as_mut_ptr().cast(), 4096) }.unwrap();
        // A peer writes nonsense into the shared header.
        ring.header.head.store(u32::MAX - 3, Ordering::Relaxed);
        ring.header.tail.store(12345, Ordering::Relaxed);
        assert!(ring.len() <= ring.capacity());
        for _ in 0..1000 {
            let _ = ring.try_pop();
            let _ = ring.try_push(1);
        }
    }

    #[test]
    fn two_threads_pass_every_record_in_order() {
        let memory = memory(1024);
        let base = memory.as_mut_ptr() as usize;
        let ring = unsafe { Ring::<u64>::create(base as *mut u8, 1024) }.unwrap();
        let producer = thread::spawn(move || {
            let ring = unsafe { Ring::<u64>::attach(base as *mut u8, 1024) }.unwrap();
            for n in 0..100_000 {
                ring.push(n, &Yield).unwrap();
            }
            ring.close(&Yield);
        });
        let mut received = Vec::new();
        while let Ok(n) = ring.pop(&Yield) {
            received.push(n);
        }
        producer.join().unwrap();
        assert!(received.iter().copied().eq(0..100_000));
    }

    #[test]
    fn closing_stops_both_sides() {
        let memory = memory(1024);
        let ring = unsafe { Ring::<u64>::create(memory.as_mut_ptr().cast(), 1024) }.unwrap();
        ring.try_push(7).unwrap();
        ring.close(&Yield);
        // What was sent before closing is still delivered.
        assert_eq!(ring.pop(&Yield), Ok(7));
        assert_eq!(ring.pop(&Yield), Err(Closed));
        assert_eq!(ring.push(8, &Yield), Err(Closed));
    }
}

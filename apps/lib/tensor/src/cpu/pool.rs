//! The CPU backend's threads.
//!
//! A model runs hundreds of operations per token, each split across the
//! threads, so what matters is the cost of starting and joining a split.
//! The workers stay alive and spin for a while after each job, so a split
//! that follows soon after the last costs no wake-up; only workers that
//! went to sleep are woken, through a condition variable.

use std::cell::UnsafeCell;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

/// How long a worker spins for the next job before it sleeps.
const SPIN: Duration = Duration::from_micros(200);

/// Threads used by default: the processors there are, at most 16. More
/// rarely pay off: writing a token reads every weight once, so memory
/// bandwidth caps it early.
pub(super) fn default_threads() -> usize {
    thread::available_parallelism()
        .map_or(1, |n| n.get())
        .min(16)
}

/// A job: called once with each thread's index, `0..threads`.
type Job = dyn Fn(usize) + Sync;

struct Shared {
    /// Raised for every job.
    generation: AtomicU64,
    /// The job of the current generation. Written only by the caller,
    /// while no worker runs a job.
    job: UnsafeCell<Option<*const Job>>,
    /// Workers yet to finish the current job.
    remaining: AtomicUsize,
    /// Workers asleep, waiting on `wake`.
    sleeping: AtomicUsize,
    lock: Mutex<()>,
    wake: Condvar,
}

// SAFETY: `job` is written by the caller only while no worker reads it
// (between jobs), and read by workers only after the generation that
// announces it, which the caller raises after writing (release/acquire).
unsafe impl Sync for Shared {}
// SAFETY: as above; the pointer is only followed during the job's run,
// while the caller keeps the job alive.
unsafe impl Send for Shared {}

pub(super) struct Pool {
    shared: Arc<Shared>,
    threads: usize,
    /// One split at a time.
    busy: Mutex<()>,
}

impl Pool {
    /// A pool of `threads` threads in all: the caller and `threads - 1`
    /// workers.
    pub(super) fn new(threads: usize) -> Self {
        let shared = Arc::new(Shared {
            generation: AtomicU64::new(0),
            job: UnsafeCell::new(None),
            remaining: AtomicUsize::new(0),
            sleeping: AtomicUsize::new(0),
            lock: Mutex::new(()),
            wake: Condvar::new(),
        });
        for index in 1..threads {
            let shared = shared.clone();
            thread::Builder::new()
                .name(format!("tensor-{index}"))
                .spawn(move || work(&shared, index))
                .expect("a thread for the CPU backend");
        }
        Self {
            shared,
            threads,
            busy: Mutex::new(()),
        }
    }

    pub(super) fn threads(&self) -> usize {
        self.threads
    }

    /// Calls `job` with every thread index, on all threads at once, and
    /// returns when every call has.
    pub(super) fn run(&self, job: &(dyn Fn(usize) + Sync + '_)) {
        if self.threads == 1 {
            job(0);
            return;
        }
        let _one_at_a_time = self.busy.lock().expect("pool");
        let shared = &*self.shared;
        // SAFETY: no worker reads the job now: the last one finished.
        // The pointer is cleared before `job` goes out of scope.
        unsafe {
            *shared.job.get() = Some(std::mem::transmute::<
                *const (dyn Fn(usize) + Sync + '_),
                *const Job,
            >(job))
        };
        shared.remaining.store(self.threads - 1, Ordering::Relaxed);
        shared.generation.fetch_add(1, Ordering::SeqCst);
        // SeqCst with the workers' going to sleep: either this sees one
        // asleep, or it sees the new generation before it waits.
        if shared.sleeping.load(Ordering::SeqCst) > 0 {
            let _guard = shared.lock.lock().expect("pool");
            shared.wake.notify_all();
        }
        job(0);
        while shared.remaining.load(Ordering::Acquire) > 0 {
            std::hint::spin_loop();
        }
        // SAFETY: every worker has finished with the job.
        unsafe { *shared.job.get() = None };
    }

    /// Splits `0..items` into one contiguous range per thread and calls
    /// `job` with each, on all threads at once.
    pub(super) fn split(&self, items: usize, job: impl Fn(std::ops::Range<usize>) + Sync) {
        let threads = self.threads.min(items.max(1));
        let per = items.div_ceil(threads);
        self.run(&|index| {
            let start = (index * per).min(items);
            let end = ((index + 1) * per).min(items);
            if start < end {
                job(start..end);
            }
        });
    }
}

fn work(shared: &Shared, index: usize) {
    let mut seen = 0;
    loop {
        // Spin for a while, then sleep until the next job.
        let started = Instant::now();
        while shared.generation.load(Ordering::Acquire) == seen {
            if started.elapsed() > SPIN {
                let mut guard = shared.lock.lock().expect("pool");
                shared.sleeping.fetch_add(1, Ordering::SeqCst);
                while shared.generation.load(Ordering::SeqCst) == seen {
                    guard = shared.wake.wait(guard).expect("pool");
                }
                shared.sleeping.fetch_sub(1, Ordering::AcqRel);
                break;
            }
            std::hint::spin_loop();
        }
        seen = shared.generation.load(Ordering::Acquire);
        // SAFETY: the job was written before the generation was raised,
        // and stays alive until every worker has decremented `remaining`.
        let job = unsafe { (*shared.job.get()).expect("a job with the generation") };
        // SAFETY: as above.
        unsafe { (*job)(index) };
        shared.remaining.fetch_sub(1, Ordering::AcqRel);
    }
}

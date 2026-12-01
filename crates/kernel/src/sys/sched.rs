//! Which thread runs where, and everything needed to switch between them.
//!
//! The scheduler is shared by all processors without a lock of its own.
//! Its parts lock separately, so processors that block, wake and switch
//! threads at the same time rarely wait for each other:
//!
//! - each thread's run record (registers, vector state, address space,
//!   whether it may run);
//! - each processor's state (its current thread, the address space it has
//!   loaded) and its run queue;
//! - the futex wait lists, spread over buckets by key;
//! - the table from thread ids to records, for the system's lookups.
//!
//! Locks are taken in this order only: the system lock, the table, a futex
//! bucket, a run record, then a processor's state or its queue. (Taking a
//! thread from a queue locks its record while holding the queue; that is
//! safe because whoever holds a queued thread's record takes no queue
//! lock: only threads that are not queued are put on one.) Every lock
//! is taken with [`acquire`], which answers the requests of the processor
//! that may be waiting on this one meanwhile (see `arch::shoot_down`).
//!
//! Records are reference counted, so a queue or a bucket may still hold a
//! thread that has ended: it is marked dead, and skipped where found.
//!
//! Why a blocked thread waits (a message, a process, an interrupt) is the
//! system's business; the scheduler only knows that it does, except for
//! futexes and sleeping, which it handles itself.

use alloc::boxed::Box;
use alloc::collections::{BTreeMap, VecDeque};
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

use jarvis_abi::info::SystemInfo;
use jarvis_abi::syscall::{OK, SysError};
use jarvis_kcore::sync::{SpinGuard, SpinLock};

use super::{Pid, Tid};
use crate::arch::paging::AddressSpace;
use crate::arch::{self, Context, FpuState, MAX_CPUS};
use crate::mm;

/// Takes `lock`, answering other processors' requests while waiting.
pub fn acquire<T>(lock: &SpinLock<T>) -> SpinGuard<'_, T> {
    loop {
        if let Some(guard) = lock.try_lock() {
            return guard;
        }
        arch::poll_requests();
        core::hint::spin_loop();
    }
}

/// Whether a thread may run, and if not, what the scheduler knows of why.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Status {
    /// Running or waiting for a processor.
    Ready,
    /// Waiting for something the system tracks (see `super::State`).
    Blocked,
    /// Waiting on the futex with this key (a physical address).
    Futex(u64),
    /// Sleeping until its deadline.
    Sleep,
}

pub struct Run {
    tid: Tid,
    pid: Pid,
    /// Root of the process's address space.
    root: u64,
    pub context: Context,
    fpu: Box<FpuState>,
    pub thread_pointer: u64,
    status: Status,
    /// When a timed wait ends, in ticks.
    deadline: Option<u64>,
    /// The processor running the thread right now.
    cpu: Option<usize>,
    /// The processor that ran it last, whose registers may still hold its
    /// vector state.
    last_cpu: Option<usize>,
    /// In a run queue.
    queued: bool,
    /// Removed: queues and buckets that still hold it skip it.
    dead: bool,
}

pub type Thread = Arc<SpinLock<Run>>;

/// What a processor runs, under its own lock.
struct CpuState {
    current: Option<Thread>,
    /// The thread whose vector state is in its registers.
    fpu_owner: Option<Tid>,
    /// The process whose address space it has loaded.
    space: Option<Pid>,
    /// Its translations of that space may be out of date: set instead of
    /// interrupting it while it idles (see `Scheduler::flush`).
    stale: bool,
    /// The thread whose vector state it loads once it has let go of the
    /// locks (`Scheduler::leaving`).
    restore: Option<Thread>,
}

struct PerCpu {
    state: SpinLock<CpuState>,
    queue: SpinLock<VecDeque<Thread>>,
    /// Runs no thread.
    idle: AtomicBool,
    /// Woken to look for work, and not yet looked.
    woken: AtomicBool,
    /// Processors this one is to wake once it has let go of the locks.
    to_wake: AtomicU64,
}

const BUCKETS: usize = 64;

pub struct Scheduler {
    table: SpinLock<BTreeMap<Tid, Thread>>,
    cpus: [PerCpu; MAX_CPUS],
    /// Threads waiting on futexes, with the key, oldest first, in the
    /// bucket of their key.
    buckets: [SpinLock<Vec<(u64, Thread)>>; BUCKETS],
    count: AtomicUsize,
    /// Threads in run queues.
    queued: AtomicUsize,
    pub preemptions: AtomicU64,
    pub idle_waits: AtomicU64,
    /// The frame behind the information page.
    info_frame: AtomicU64,
}

pub static SCHEDULER: Scheduler = Scheduler::new();

/// Whether a thread waits for a processor: a yield then has someone to
/// give way to. Kept in step with the information page's `unserved`.
pub fn anyone_waiting() -> bool {
    SCHEDULER.queued.load(Ordering::Relaxed) != 0
}

impl Scheduler {
    const fn new() -> Self {
        Self {
            table: SpinLock::new(BTreeMap::new()),
            cpus: [const {
                PerCpu {
                    state: SpinLock::new(CpuState {
                        current: None,
                        fpu_owner: None,
                        space: None,
                        stale: false,
                        restore: None,
                    }),
                    queue: SpinLock::new(VecDeque::new()),
                    // Until it has entered the scheduler.
                    idle: AtomicBool::new(false),
                    woken: AtomicBool::new(false),
                    to_wake: AtomicU64::new(0),
                }
            }; MAX_CPUS],
            buckets: [const { SpinLock::new(Vec::new()) }; BUCKETS],
            count: AtomicUsize::new(1),
            queued: AtomicUsize::new(0),
            preemptions: AtomicU64::new(0),
            idle_waits: AtomicU64::new(0),
            info_frame: AtomicU64::new(0),
        }
    }

    pub fn init(&self, cpus: usize, info_frame: u64) {
        self.count.store(cpus.min(MAX_CPUS), Ordering::Relaxed);
        self.info_frame.store(info_frame, Ordering::Relaxed);
    }

    pub fn cpu_count(&self) -> usize {
        self.count.load(Ordering::Relaxed)
    }

    fn me(&self) -> &PerCpu {
        &self.cpus[arch::cpu_index()]
    }

    fn bucket(&self, key: u64) -> &SpinLock<Vec<(u64, Thread)>> {
        // Futex words are 4-aligned; mix the address a little.
        let hash = (key >> 2) ^ (key >> 12);
        &self.buckets[hash as usize % BUCKETS]
    }

    fn lookup(&self, tid: Tid) -> Option<Thread> {
        acquire(&self.table).get(&tid).cloned()
    }

    fn thread(&self, tid: Tid) -> Thread {
        self.lookup(tid).expect("live thread")
    }

    // ---- threads, for the system ----

    /// Adds a new thread of `pid`, whose address space has root `root`,
    /// ready to run.
    pub fn add(&self, tid: Tid, pid: Pid, root: u64, context: Context) {
        let thread = Arc::new(SpinLock::new(Run {
            tid,
            pid,
            root,
            context,
            fpu: Box::new(FpuState::default()),
            thread_pointer: 0,
            status: Status::Ready,
            deadline: None,
            cpu: None,
            last_cpu: None,
            queued: false,
            dead: false,
        }));
        acquire(&self.table).insert(tid, thread.clone());
        let mut run = acquire(&thread);
        self.enqueue(&thread, &mut run);
    }

    /// Takes a thread out, wherever it waits. Another processor runs it
    /// only if its process ends, and [`evict`](Self::evict) took care of
    /// that first.
    pub fn remove(&self, tid: Tid) {
        let Some(thread) = acquire(&self.table).remove(&tid) else {
            return;
        };
        let status = acquire(&thread).status;
        if let Status::Futex(key) = status {
            acquire(self.bucket(key)).retain(|(_, t)| !Arc::ptr_eq(t, &thread));
        }
        {
            let mut run = acquire(&thread);
            run.dead = true;
            run.status = Status::Blocked;
        }
        // A queue still holding it skips it; this processor forgets it.
        let mut state = acquire(&self.me().state);
        if state
            .current
            .as_ref()
            .is_some_and(|t| Arc::ptr_eq(t, &thread))
        {
            state.current = None;
        }
        if state.fpu_owner == Some(tid) {
            state.fpu_owner = None;
        }
    }

    /// Sets what `tid` sees as the result of the system call it is in.
    pub fn set_result(&self, tid: Tid, status: u64, values: [u64; 6]) {
        acquire(&self.thread(tid))
            .context
            .set_result(status, values);
    }

    pub fn set_thread_pointer(&self, tid: Tid, address: u64) {
        acquire(&self.thread(tid)).thread_pointer = address;
    }

    /// Ends a wait for a message or a reply: `tid` sees `status` and
    /// `values` as the result of the system call it is in, and becomes
    /// runnable, on this processor. The thread that sent the message
    /// usually waits for an answer next, so the receiver runs here at once,
    /// with no interrupt (as L4 kernels switch directly); if this processor
    /// carries on instead, an idle one takes the thread over.
    pub fn wake(&self, tid: Tid, status: u64, values: [u64; 6]) {
        if let Some(thread) = self.lookup(tid) {
            self.wake_thread(&thread, status, values, true);
        }
    }

    /// Makes `tid` wait until something wakes it.
    pub fn block(&self, tid: Tid) {
        acquire(&self.thread(tid)).status = Status::Blocked;
    }

    /// Makes `tid` sleep until tick `deadline`.
    pub fn sleep(&self, tid: Tid, deadline: u64) {
        let thread = self.thread(tid);
        let mut run = acquire(&thread);
        run.status = Status::Sleep;
        run.deadline = Some(deadline);
    }

    /// The thread this processor runs, unless its process has ended
    /// meanwhile (see [`evict`](Self::evict)).
    pub fn current(&self) -> Option<Tid> {
        let thread = self.current_thread()?;
        let run = acquire(&thread);
        (!run.dead).then_some(run.tid)
    }

    fn current_thread(&self) -> Option<Thread> {
        acquire(&self.me().state).current.clone()
    }

    // ---- waking ----

    /// Wakes a thread, onto this processor's queue if `here`, else onto an
    /// idle processor's (see [`enqueue`](Self::enqueue)).
    fn wake_thread(&self, thread: &Thread, status: u64, values: [u64; 6], here: bool) {
        let mut run = acquire(thread);
        if run.dead {
            return;
        }
        run.context.set_result(status, values);
        run.status = Status::Ready;
        run.deadline = None;
        if here {
            self.enqueue_on(thread, &mut run, arch::cpu_index());
        } else {
            self.enqueue(thread, &mut run);
        }
    }

    /// Puts a ready thread on a processor's run queue (see
    /// [`enqueue_on`](Self::enqueue_on)). An idle processor is preferred,
    /// the one it ran on last if it is.
    fn enqueue(&self, thread: &Thread, run: &mut Run) {
        let count = self.cpu_count();
        let idle = |cpu: usize| self.cpus[cpu].idle.load(Ordering::Relaxed);
        let target = run
            .last_cpu
            .filter(|&cpu| idle(cpu))
            .or_else(|| {
                (0..count).find(|&cpu| idle(cpu) && !self.cpus[cpu].woken.load(Ordering::Relaxed))
            })
            .or(run.last_cpu)
            .unwrap_or_else(arch::cpu_index);
        self.enqueue_on(thread, run, target);
    }

    /// Puts a ready thread on processor `target`'s run queue, unless a
    /// processor runs it (and continues it) or it is queued already, and
    /// wakes that processor if it idles.
    fn enqueue_on(&self, thread: &Thread, run: &mut Run, target: usize) {
        if run.cpu.is_some() || run.queued || run.dead {
            return;
        }
        run.queued = true;
        let idle = |cpu: usize| self.cpus[cpu].idle.load(Ordering::Relaxed);
        acquire(&self.cpus[target].queue).push_back(thread.clone());
        if self.queued.fetch_add(1, Ordering::Relaxed) == 0 {
            self.publish_waiting(1);
        }
        if target != arch::cpu_index()
            && idle(target)
            && !self.cpus[target].woken.swap(true, Ordering::Relaxed)
        {
            self.me().to_wake.fetch_or(1 << target, Ordering::Relaxed);
        }
    }

    /// Tells programs, through the information page, whether any thread
    /// waits for a processor (see [`anyone_waiting`]).
    fn publish_waiting(&self, waiting: u64) {
        let page = mm::phys_to_virt(self.info_frame.load(Ordering::Relaxed)).cast::<SystemInfo>();
        // SAFETY: the frame belongs to the kernel and is in the direct map;
        // user code can only read it. One field, written whole.
        unsafe { (&raw mut (*page).unserved).write_volatile(waiting) };
    }

    /// Takes the next live thread from processor `cpu`'s queue; with
    /// `try_only`, gives up if the queue is busy (when stealing).
    fn pop(&self, cpu: usize, try_only: bool) -> Option<Thread> {
        let mut queue = if try_only {
            self.cpus[cpu].queue.try_lock()?
        } else {
            acquire(&self.cpus[cpu].queue)
        };
        while let Some(thread) = queue.pop_front() {
            if self.queued.fetch_sub(1, Ordering::Relaxed) == 1 {
                self.publish_waiting(0);
            }
            let mut run = acquire(&thread);
            run.queued = false;
            if !run.dead && run.status == Status::Ready && run.cpu.is_none() {
                // This processor's now: nothing may queue it meanwhile.
                run.cpu = Some(arch::cpu_index());
                drop(run);
                return Some(thread);
            }
        }
        None
    }

    /// The next thread for this processor: from its own queue, or else
    /// taken from another's.
    fn next_ready(&self) -> Option<Thread> {
        let me = arch::cpu_index();
        if let Some(thread) = self.pop(me, false) {
            return Some(thread);
        }
        if self.queued.load(Ordering::Relaxed) == 0 {
            return None;
        }
        (1..self.cpu_count())
            .map(|offset| (me + offset) % self.cpu_count())
            .find_map(|cpu| self.pop(cpu, true))
    }

    // ---- futexes ----

    /// Makes `tid` wait on the futex `key`, until tick `deadline` if
    /// given, if `check` (which reads the futex word) allows it. The check
    /// and the wait happen under the bucket's lock, which a wake takes
    /// too: no wake-up is lost in between.
    pub fn futex_wait(
        &self,
        thread: &Thread,
        key: u64,
        deadline: Option<u64>,
        check: impl FnOnce() -> Result<(), SysError>,
    ) -> Result<(), SysError> {
        let mut bucket = acquire(self.bucket(key));
        check()?;
        let mut run = acquire(thread);
        run.status = Status::Futex(key);
        run.deadline = deadline;
        bucket.push((key, thread.clone()));
        Ok(())
    }

    /// Wakes up to `count` threads waiting on the futex `key`.
    pub fn futex_wake(&self, key: u64, count: u64) -> u64 {
        let mut bucket = acquire(self.bucket(key));
        let mut woken = 0;
        while woken < count {
            let Some(position) = bucket.iter().position(|&(k, _)| k == key) else {
                break;
            };
            let (_, thread) = bucket.remove(position);
            // The waker carries on, usually: onto an idle processor.
            self.wake_thread(&thread, OK, [0; 6], false);
            woken += 1;
        }
        woken
    }

    /// Whether `tid` could make a system call: it waits for nothing the
    /// scheduler knows of.
    #[cfg(test)]
    pub fn is_ready(&self, tid: Tid) -> bool {
        self.lookup(tid)
            .is_some_and(|thread| acquire(&thread).status == Status::Ready)
    }

    /// The registers of `tid`, as a test last left or the system last
    /// set them.
    #[cfg(test)]
    pub fn context(&self, tid: Tid) -> Option<Context> {
        self.lookup(tid).map(|thread| acquire(&thread).context)
    }

    /// The thread record of `tid`, for a futex wait by the system.
    pub fn record(&self, tid: Tid) -> Thread {
        self.thread(tid)
    }

    /// Ends the timed waits whose deadline has come.
    pub fn expire(&self, now: u64) {
        let due: Vec<(Thread, Status)> = acquire(&self.table)
            .values()
            .filter_map(|thread| {
                let run = acquire(thread);
                run.deadline
                    .is_some_and(|d| d <= now)
                    .then(|| (thread.clone(), run.status))
            })
            .collect();
        for (thread, status) in due {
            match status {
                Status::Sleep => {
                    let still = acquire(&thread).status == Status::Sleep;
                    if still {
                        self.wake_thread(&thread, OK, [0; 6], false);
                    }
                }
                Status::Futex(key) => {
                    let mut bucket = acquire(self.bucket(key));
                    let position = bucket.iter().position(|(_, t)| Arc::ptr_eq(t, &thread));
                    if let Some(position) = position {
                        bucket.remove(position);
                        self.wake_thread(&thread, SysError::TimedOut as u64, [0; 6], false);
                    }
                }
                _ => acquire(&thread).deadline = None,
            }
        }
    }

    /// Whether any thread waits with a deadline (which a tick may end).
    pub fn any_deadline(&self) -> bool {
        acquire(&self.table)
            .values()
            .any(|thread| acquire(thread).deadline.is_some())
    }

    /// Whether every processor is idle with nothing waiting to run.
    pub fn all_idle(&self) -> bool {
        self.queued.load(Ordering::Relaxed) == 0
            && (0..self.cpu_count()).all(|cpu| self.cpus[cpu].idle.load(Ordering::Relaxed))
    }

    // ---- address spaces ----

    /// Has the other processors with `pid`'s address space loaded drop
    /// their translations of it. Needed after unmapping, before the frames
    /// can be reused. An idle one only has to before it runs the process
    /// again: it is marked, and [`resume`](Self::resume) reloads the space.
    /// The others are interrupted, and waited for.
    pub fn flush(&self, pid: Pid) {
        let me = arch::cpu_index();
        let mut running = 0;
        for cpu in (0..self.cpu_count()).filter(|&cpu| cpu != me) {
            let mut state = acquire(&self.cpus[cpu].state);
            if state.space != Some(pid) {
                continue;
            }
            if state.current.is_none() {
                state.stale = true;
            } else {
                running |= 1 << cpu;
            }
        }
        if running != 0 {
            arch::shoot_down(running, None);
        }
    }

    /// Before `pid`'s address space is freed: its threads stop for good,
    /// and every processor that has the space loaded leaves it. A
    /// processor that ran one of the threads drops it by itself at its
    /// next switch, as it is dead.
    pub fn evict(&self, pid: Pid, root: u64, kernel_space: &AddressSpace) {
        // Dead first, so no processor takes one of them up again.
        for thread in acquire(&self.table).values() {
            let mut run = acquire(thread);
            if run.pid == pid {
                run.dead = true;
            }
        }
        let me = arch::cpu_index();
        let mut others = 0;
        for (cpu, per_cpu) in self.cpus.iter().enumerate().take(self.cpu_count()) {
            let mut state = acquire(&per_cpu.state);
            if state.space != Some(pid) {
                continue;
            }
            if cpu == me {
                kernel_space.activate();
                state.space = None;
            } else {
                others |= 1 << cpu;
            }
        }
        if others == 0 {
            return;
        }
        arch::shoot_down(others, Some(root));
        for cpu in (0..self.cpu_count()).filter(|cpu| others & 1 << cpu != 0) {
            let mut state = acquire(&self.cpus[cpu].state);
            // It may have moved on to another process already.
            if state.space == Some(pid) {
                state.space = None;
            }
        }
    }

    // ---- switching ----

    pub fn save(&self, context: &Context) {
        if let Some(thread) = self.current_thread() {
            acquire(&thread).context = *context;
        }
    }

    /// Chooses what this processor runs next and loads its state into
    /// `context`. The current thread continues unless it cannot, or
    /// `rotate` asks for the next one in line.
    pub fn resume(&self, context: &mut Context, rotate: bool) {
        let me = arch::cpu_index();
        let cpu = self.me();
        cpu.woken.store(false, Ordering::Relaxed);
        let previous = self.current_thread();
        let continuing = previous.clone().filter(|thread| {
            let run = acquire(thread);
            !run.dead && run.status == Status::Ready
        });
        let next = match continuing.clone() {
            Some(thread) if !rotate => Some(thread),
            _ => self.next_ready().or(continuing),
        };

        if let Some(left) = previous.as_ref()
            && !next.as_ref().is_some_and(|n| Arc::ptr_eq(n, left))
        {
            let mut run = acquire(left);
            // It may continue on another processor, which needs its
            // registers in memory.
            if !run.dead && acquire(&cpu.state).fpu_owner == Some(run.tid) {
                run.fpu.save();
            }
            run.cpu = None;
            if run.status == Status::Ready {
                self.enqueue(left, &mut run);
            }
        }

        let mut next = next;
        loop {
            let Some(thread) = next.take() else {
                let mut state = acquire(&cpu.state);
                state.current = None;
                cpu.idle.store(true, Ordering::Relaxed);
                drop(state);
                self.idle_waits.fetch_add(1, Ordering::Relaxed);
                // The address space stays loaded (see `CpuState::stale`).
                *context = Context::idle();
                return;
            };
            // Its process may have ended since it was chosen. Whoever
            // ends a process marks its threads dead under this lock, and
            // only then looks for processors with its address space
            // loaded, to make them leave before freeing it. So the check
            // and the loading below happen under one hold of the lock:
            // either the thread is seen dead here, or this processor is
            // seen with the space loaded. (Found by the model in
            // `kcore/tests/smp_protocol.rs`.)
            let mut run = acquire(&thread);
            if run.dead {
                run.cpu = None;
                drop(run);
                next = self.next_ready();
                continue;
            }
            run.cpu = Some(me);
            let mut state = acquire(&cpu.state);
            // The registers still hold its state if it was the last to use
            // them here and has not run anywhere else since.
            if state.fpu_owner != Some(run.tid) || run.last_cpu != Some(me) {
                state.restore = Some(thread.clone());
                state.fpu_owner = Some(run.tid);
            }
            run.last_cpu = Some(me);
            // SAFETY: the root is the live address space of the thread's
            // process: a process's threads stop before its space goes.
            let space = unsafe { AddressSpace::from_root(run.root) };
            if state.space == Some(run.pid) && !state.stale {
                space.activate();
            } else {
                // It may hold stale translations from when it last ran here.
                space.activate_flushing();
            }
            state.space = Some(run.pid);
            state.stale = false;
            arch::set_thread_pointer(run.thread_pointer);
            *context = run.context;
            state.current = Some(thread.clone());
            cpu.idle.store(false, Ordering::Relaxed);
            drop(state);
            drop(run);
            self.share_queue();
            return;
        }
    }

    /// While this processor runs a thread, idle processors take over the
    /// threads left on its queue, one each.
    fn share_queue(&self) {
        let waiting = acquire(&self.me().queue).len();
        let mut woken = 0;
        for cpu in 0..self.cpu_count() {
            if woken == waiting {
                break;
            }
            let other = &self.cpus[cpu];
            if other.idle.load(Ordering::Relaxed) && !other.woken.swap(true, Ordering::Relaxed) {
                self.me().to_wake.fetch_or(1 << cpu, Ordering::Relaxed);
                woken += 1;
            }
        }
    }

    /// What this processor does once it has let go of every lock: load
    /// the vector state of the thread it is about to run, and wake the
    /// processors it gave work to.
    pub fn leaving(&self) {
        let cpu = self.me();
        let restore = acquire(&cpu.state).restore.take();
        if let Some(thread) = restore {
            // The thread runs here now: no other processor touches its
            // vector state until it leaves this one.
            acquire(&thread).fpu.restore();
        }
        let to_wake = cpu.to_wake.swap(0, Ordering::Relaxed);
        if to_wake != 0 {
            arch::wake_cpus(to_wake);
        }
    }

    /// The futex key (physical address) and value of the 4-aligned word at
    /// `address` of `thread`, if the page is there and readable. Only a
    /// futex call made without the system lock asks; it falls back to the
    /// system's way, which fills in missing pages.
    pub fn peek_user_u32(&self, thread: &Thread, address: u64) -> Option<(u64, u32)> {
        if !address.is_multiple_of(4) {
            return None;
        }
        // Held throughout: ending the process marks the thread dead under
        // this lock before anything of its address space is freed, so the
        // tables and the frame stay while it is held. (This processor
        // answers requests while it waits for a lock, so being the one
        // that runs the thread is not enough.)
        let run = acquire(thread);
        if run.dead {
            return None;
        }
        // SAFETY: see above.
        let space = unsafe { AddressSpace::from_root(run.root) };
        let phys = space.translate_user(address, false)?;
        // SAFETY: a user page, so allocated RAM in the direct map; aligned
        // and within one page.
        let value = unsafe { mm::phys_to_virt(phys).cast::<u32>().read_volatile() };
        Some((phys, value))
    }

    /// The thread this processor runs, as a record.
    pub fn running(&self) -> Option<Thread> {
        self.current_thread()
    }
}

//! What must hold of the system whenever the kernel is not in the middle
//! of changing it, checked in debug builds.
//!
//! The rest of the kernel relies on these rules without looking; a change
//! that breaks one usually shows much later, somewhere else. Checking
//! them at the end of a trap shows it at once. A check looks at
//! everything, so it runs on one trap in [`EVERY`] and after every
//! process that ends, not on each.
//!
//! The scheduler's side (which thread runs where) is not covered: other
//! processors change it while this one holds the system lock.

use alloc::collections::BTreeMap;
use alloc::vec::Vec;

use jarvis_abi::{ObjectId, Rights};

use super::{
    CLOSED_PER_FRAME, Object, PAGE_SIZE, Pid, SMALL_PER_FRAME, State, System, THREADS_PER_PROCESS,
    Tid, thread_frames,
};

/// Traps between two checks.
const EVERY: u64 = 1024;

/// Panics with the rule that does not hold.
macro_rules! rule {
    ($holds:expr, $($message:tt)+) => {
        if !$holds {
            panic!("invariant broken: {}", format_args!($($message)+));
        }
    };
}

impl System {
    /// Checks the invariants on one trap in [`EVERY`].
    pub(super) fn check_now_and_then(&mut self) {
        self.traps += 1;
        if self.traps.is_multiple_of(EVERY) {
            self.check_invariants();
        }
    }

    pub(super) fn check_invariants(&self) {
        // Before init runs, nothing is in circulation yet.
        if self.init.is_none() {
            return;
        }
        self.check_budgets();
        self.check_processes();
        self.check_memory();
        self.check_objects();
        self.check_waits();
        self.check_timed_waits();
    }

    /// Budgets are conserved: what processes may still spend and what is
    /// charged to them add up to what init was given.
    fn check_budgets(&self) {
        // Records charged to each process: its mappings, and the objects
        // it pays for.
        let mut small: BTreeMap<Pid, u64> = BTreeMap::new();
        let mut charged = 0;
        for (id, object) in &self.objects {
            let (payer, frames) = match object {
                Object::Memory(memory) => (memory.charged_to, memory.frames.len() as u64),
                Object::Endpoint(endpoint) => (
                    endpoint.charged_to,
                    endpoint.closed.len().div_ceil(CLOSED_PER_FRAME) as u64,
                ),
                Object::Notification(notification) => (notification.charged_to, 0),
                _ => continue,
            };
            let Some(pid) = payer else { continue };
            rule!(
                self.processes.get(&pid).is_some_and(|p| p.exit.is_none()),
                "object {id} is charged to process {pid}, which is not running"
            );
            *small.entry(pid).or_default() += 1;
            charged += frames;
        }
        let mut total = charged;
        for (&pid, process) in &self.processes {
            let records = process.mappings.len() as u64 + small.get(&pid).copied().unwrap_or(0);
            rule!(
                process.small == records,
                "process {pid} is charged {} small records but has {records}",
                process.small
            );
            total += process.budget
                + process.tables
                + process.threads as u64 * thread_frames()
                + process.small.div_ceil(SMALL_PER_FRAME);
        }
        rule!(
            total == self.issued + self.unpaid,
            "budgets and charges add up to {total} frames, not the {} issued (+{} unpaid)",
            self.issued,
            self.unpaid
        );
    }

    fn check_processes(&self) {
        let mut threads: BTreeMap<Pid, u32> = BTreeMap::new();
        for (tid, thread) in &self.threads {
            rule!(
                self.processes
                    .get(&thread.process)
                    .is_some_and(|p| p.exit.is_none()),
                "thread {tid} belongs to process {}, which is not running",
                thread.process
            );
            *threads.entry(thread.process).or_default() += 1;
        }
        for (&pid, process) in &self.processes {
            let counted = threads.get(&pid).copied().unwrap_or(0);
            rule!(
                process.threads == counted && counted <= THREADS_PER_PROCESS,
                "process {pid} counts {} threads but has {counted}",
                process.threads
            );
            rule!(
                matches!(self.objects.get(&process.object.0), Some(Object::Process(p)) if *p == pid),
                "process {pid} has no object of its own"
            );
            if process.exit.is_some() {
                // Only its record is left, for whoever still holds a
                // capability to learn how it ended.
                rule!(
                    process.space.is_none()
                        && process.mappings.is_empty()
                        && process.budget == 0
                        && process.tables == 0
                        && process.small == 0
                        && process.waiters.is_empty(),
                    "process {pid} has ended but still holds something"
                );
                rule!(
                    self.caps.refers_to(process.object),
                    "process {pid} has ended and nothing refers to it, yet its record is kept"
                );
                continue;
            }
            rule!(
                process.space.is_some(),
                "running process {pid} has no address space"
            );
            // A process not yet started has no thread, and is somebody's
            // to start; one that was started has a thread as long as it
            // runs.
            rule!(
                process.started == (process.threads > 0),
                "process {pid}: started is {}, with {} threads",
                process.started,
                process.threads
            );
            rule!(
                process.started || self.caps.refers_to(process.object),
                "nobody can start process {pid} any more, yet it is kept"
            );
            rule!(
                process.started || self.caps.count(pid) == 0,
                "process {pid} holds capabilities without having been started"
            );
            // What it leaves behind goes to its parent, which must be
            // there to take it. Only init has none.
            rule!(
                match process.parent {
                    Some(parent) => self
                        .processes
                        .get(&parent)
                        .is_some_and(|p| p.exit.is_none()),
                    None => self.init == Some(pid),
                },
                "the parent of running process {pid} is not running"
            );
            // Mappings lie in user memory and do not overlap.
            let mut ranges: Vec<(u64, u64)> = process
                .mappings
                .iter()
                .map(|m| (m.start, m.start + m.pages * PAGE_SIZE))
                .collect();
            ranges.sort_unstable();
            rule!(
                ranges.windows(2).all(|pair| pair[0].1 <= pair[1].0),
                "process {pid} has overlapping mappings"
            );
            for mapping in &process.mappings {
                rule!(
                    matches!(self.objects.get(&mapping.object.0), Some(Object::Memory(m)) if m.frames.len() as u64 == mapping.pages),
                    "process {pid} maps {:#x}, which is not all of a memory object",
                    mapping.start
                );
                // A mapping lives only as long as the capability it was
                // made with.
                if let Some(cap) = mapping.cap {
                    rule!(
                        self.caps
                            .get(pid, cap)
                            .is_ok_and(|held| held.object == mapping.object),
                        "process {pid} maps {:#x} through a capability it no longer holds",
                        mapping.start
                    );
                }
            }
        }
    }

    /// A memory object knows how many mappings keep it alive, and how
    /// many of them write and run it; it is never written through one
    /// mapping while run through another. No page is writable and
    /// executable at once.
    fn check_memory(&self) {
        // Per object: mappings, writers, runners, and whether one mapping
        // is both (the only way it may have both).
        let mut mapped: BTreeMap<u64, (u32, u32, u32, bool)> = BTreeMap::new();
        for process in self.processes.values() {
            for mapping in &process.mappings {
                let entry = mapped.entry(mapping.object.0).or_default();
                entry.0 += 1;
                entry.1 += mapping.writer as u32;
                entry.2 += mapping.runner as u32;
                entry.3 |= mapping.writer && mapping.runner;
                rule!(
                    mapping.writer == mapping.flags.writable,
                    "mapping at {:#x} is a writer {} but mapped writable {}",
                    mapping.start,
                    mapping.writer,
                    mapping.flags.writable
                );
                rule!(
                    mapping.protection.is_empty()
                        || mapping.protection.len() as u64 == mapping.pages,
                    "mapping at {:#x} protects {} of {} pages",
                    mapping.start,
                    mapping.protection.len(),
                    mapping.pages
                );
                for page in 0..mapping.pages {
                    let flags = mapping.page_flags(page);
                    rule!(
                        !(flags.writable && flags.executable),
                        "page {page} of the mapping at {:#x} is writable and executable",
                        mapping.start
                    );
                    rule!(
                        !flags.writable || mapping.writer,
                        "page {page} of the mapping at {:#x} is writable in a mapping that is not",
                        mapping.start
                    );
                    rule!(
                        !flags.executable || mapping.runner,
                        "page {page} of the mapping at {:#x} runs in a mapping not counted as running",
                        mapping.start
                    );
                }
            }
        }
        for (&id, object) in &self.objects {
            let Object::Memory(memory) = object else {
                continue;
            };
            let (counted, writers, runners, both) = mapped.get(&id).copied().unwrap_or_default();
            rule!(
                memory.mappings == counted,
                "memory object {id} counts {} mappings but has {counted}",
                memory.mappings
            );
            rule!(
                memory.writers == writers && memory.runners == runners,
                "memory object {id} counts {} writers and {} runners but has {writers} and {runners}",
                memory.writers,
                memory.runners
            );
            rule!(
                writers == 0 || runners == 0 || (both && writers == 1 && runners == 1),
                "memory object {id} is written by one mapping and run by another"
            );
        }
    }

    /// Nothing is kept that nobody can reach, and endpoints know whether
    /// anyone can still receive on them.
    fn check_objects(&self) {
        for (&id, object) in &self.objects {
            let referred = self.caps.refers_to(ObjectId(id));
            match object {
                Object::Memory(memory) => rule!(
                    referred || memory.mappings > 0,
                    "memory object {id} is neither held nor mapped"
                ),
                Object::Endpoint(endpoint) => {
                    rule!(referred, "nothing refers to endpoint {id}");
                    let receivable = self.caps.refers_with_rights(ObjectId(id), Rights::RECV);
                    rule!(
                        endpoint.orphaned != receivable,
                        "endpoint {id}: orphaned is {}, but a receiver {}",
                        endpoint.orphaned,
                        if receivable { "exists" } else { "does not" }
                    );
                    rule!(
                        !endpoint.orphaned || endpoint.senders.is_empty(),
                        "senders wait on endpoint {id}, which nobody can receive on"
                    );
                }
                Object::Notification(_)
                | Object::Irq(_)
                | Object::IoPorts { .. }
                | Object::Reply(_) => {
                    rule!(referred, "nothing refers to object {id}")
                }
                // The process's own rules are in `check_processes`; the
                // rest exist as long as the system.
                Object::Process(_)
                | Object::Console
                | Object::AuditStream
                | Object::IrqControl
                | Object::DeviceAuthority
                | Object::Clock => {}
            }
        }
    }

    /// The waits that end at a set time are exactly those listed to be
    /// ended then.
    fn check_timed_waits(&self) {
        let mut timed = alloc::collections::BTreeSet::new();
        for (&id, object) in &self.objects {
            if let Object::Notification(notification) = object
                && let Some(deadline) = notification.deadline
            {
                rule!(
                    notification.waiter.is_some(),
                    "notification {id} has a deadline but nobody waiting"
                );
                timed.insert((deadline, id));
            }
        }
        rule!(
            timed == self.timed_waits,
            "the list of timed waits is {:?}, but the notifications say {timed:?}",
            self.timed_waits
        );
    }

    /// Every waiting thread is where what it waits for will find it,
    /// once, and nothing waits for a thread that is not there.
    fn check_waits(&self) {
        // Where each thread is listed as waiting.
        let mut listed: BTreeMap<Tid, Vec<&'static str>> = BTreeMap::new();
        let mut list = |tid: Tid, place: &'static str| listed.entry(tid).or_default().push(place);
        for object in self.objects.values() {
            match object {
                Object::Endpoint(endpoint) => {
                    endpoint
                        .senders
                        .iter()
                        .for_each(|&tid| list(tid, "sending"));
                    endpoint
                        .receivers
                        .iter()
                        .for_each(|&tid| list(tid, "receiving"));
                }
                Object::Notification(notification) => notification
                    .waiter
                    .iter()
                    .for_each(|&tid| list(tid, "notification")),
                Object::Irq(irq) => irq.waiter.iter().for_each(|&tid| list(tid, "interrupt")),
                Object::Reply(caller) => caller.iter().for_each(|&tid| list(tid, "reply")),
                _ => {}
            }
        }
        for process in self.processes.values() {
            process.waiters.iter().for_each(|&tid| list(tid, "process"));
        }
        self.audit_reader.iter().for_each(|&tid| list(tid, "audit"));
        for thread in self.threads.values() {
            thread.reply_to.iter().for_each(|&tid| list(tid, "reply"));
        }

        for (tid, places) in &listed {
            rule!(
                self.threads.contains_key(tid),
                "thread {tid} is gone but still listed as waiting ({places:?})"
            );
        }
        for (tid, thread) in &self.threads {
            let expected: &[&str] = match &thread.state {
                State::Ready => &[],
                State::Sending { endpoint, .. } => {
                    rule!(
                        matches!(self.objects.get(&endpoint.0), Some(Object::Endpoint(e)) if e.senders.contains(tid)),
                        "thread {tid} sends on endpoint {}, which does not list it",
                        endpoint.0
                    );
                    &["sending"]
                }
                State::Receiving { endpoint } => {
                    rule!(
                        matches!(self.objects.get(&endpoint.0), Some(Object::Endpoint(e)) if e.receivers.contains(tid)),
                        "thread {tid} receives on endpoint {}, which does not list it",
                        endpoint.0
                    );
                    &["receiving"]
                }
                State::AwaitingReply => &["reply"],
                State::WaitProcess => &["process"],
                State::WaitIrq => &["interrupt"],
                State::WaitAudit => &["audit"],
                State::WaitNotification => &["notification"],
            };
            let found = listed.get(tid).map_or(&[][..], Vec::as_slice);
            rule!(
                found == expected,
                "thread {tid} should be listed as waiting in {expected:?} but is in {found:?}"
            );
        }
    }
}

//! The running system: processes, threads, kernel objects, scheduling and
//! system calls.
//!
//! The kernel is event-driven. It runs only in response to a trap, with
//! interrupts off, handles that one event to completion, and resumes a
//! thread. It never waits inside the kernel: a thread that cannot continue
//! is marked as waiting and another one is resumed instead.
//!
//! Several processors run threads at once, but only one at a time runs in
//! the kernel: each trap holds one lock over the whole system from start to
//! end (as in seL4). Kernel work is short, so the lock is rarely contended,
//! and the rest of this module can be written as if there were one
//! processor, with three exceptions:
//!
//! - Each processor has a current thread of its own ([`Cpu`]). A thread
//!   another processor is running is left alone by the scheduler.
//! - A processor keeps the last address space it ran in while idle, as
//!   switching costs its cached translations. Before an address space's
//!   mappings are removed, processors that have it loaded drop their
//!   translations; before the space is freed, they leave it
//!   ([`System::flush_process`], [`System::evict_process`]).
//! - A thread's vector registers are saved whenever it leaves a processor,
//!   as it may continue on another. They are loaded after the lock is
//!   released ([`with_system`]): it is the slowest part of a switch.
//!
//! Ownership rules that the rest of this module relies on:
//!
//! - Every frame mapped into a process belongs to a memory object. A
//!   mapping keeps its object alive; so does any capability to it.
//! - A mapping made through a capability lives only as long as that
//!   capability. Revoking or deleting it unmaps the memory.
//! - Every memory object is charged to a live process (or to nobody, for
//!   the kernel's own). When a process exits, its charges and its unused
//!   budget pass to its parent.
//! - What the kernel keeps for a process comes out of the same budget: its
//!   page tables, its threads, and the small records behind its mappings,
//!   memory objects, endpoints and notifications. A process can therefore
//!   make the kernel use only as much memory as it was given, and the
//!   kernel's heap grows into the frames so paid for.

mod calls;
#[cfg(debug_assertions)]
mod invariants;
mod load;
mod sched;
#[cfg(all(test, not(target_os = "none")))]
mod tests;

use sched::{SCHEDULER, Scheduler};

pub use load::InitialCap;

use alloc::collections::{BTreeMap, VecDeque};
use alloc::vec::Vec;

use jarvis_abi::info::{self, SystemInfo};
use jarvis_abi::syscall::{self as sc, EXITED, FAULTED, KILLED, NAME_MAX, OK, SysError};
use jarvis_abi::{AuditEvent, AuditKind, CapId, Capability, ObjectId, ObjectKind, Rights, TaskId};
use jarvis_kcore::audit::AuditRing;
use jarvis_kcore::cspace::{CapError, CapStore, Removed};
use jarvis_kcore::sync::SpinLock;

use crate::arch::paging::AddressSpace;
use crate::arch::{self, Context, Fault, PAGE_SIZE};
use crate::{kprintln, mm};

pub type Pid = u32;
pub type Tid = u32;

const AUDIT_EVENTS: usize = 512;
/// Capabilities in the whole system, and in any one process.
const CAPS_TOTAL: usize = 65000;
const CAPS_PER_PROCESS: usize = 8192;
const THREADS_PER_PROCESS: u32 = 32;
const MAPPINGS_PER_PROCESS: usize = 8192;
/// Small kernel records (a mapping, a memory object, an endpoint, a
/// notification) a process gets for each frame of its budget. They take
/// well under the 128 bytes this allows each.
const SMALL_PER_FRAME: u64 = 32;
/// Badges waiting to be reported as closed that an endpoint's owner gets
/// for each frame of its budget.
const CLOSED_PER_FRAME: usize = 512;

/// Frames a thread costs its process, for its registers, its vector
/// state and the kernel's records of it: one, or more where the vector
/// state is large.
fn thread_frames() -> u64 {
    (arch::FpuState::size() as u64 + 1024).div_ceil(PAGE_SIZE)
}

// Locked for the duration of each trap, by whichever processor took it.
// Taken only through `lock_system`.
static SYSTEM: SpinLock<Option<System>> = SpinLock::new(None);

#[derive(Clone, Copy, Debug)]
pub enum Exit {
    /// The process asked to exit, or its last thread did.
    Code(u64),
    /// The kernel stopped the process.
    Fault(Fault),
    /// Another process ended it, with this code.
    Killed(u64),
}

impl Exit {
    /// The values [`WAIT`](jarvis_abi::syscall::WAIT) returns for it.
    fn wait_result(self) -> [u64; 6] {
        match self {
            Exit::Code(code) => [EXITED, code, 0, 0, 0, 0],
            Exit::Fault(fault) => [FAULTED, fault.number, 0, 0, 0, 0],
            Exit::Killed(code) => [KILLED, code, 0, 0, 0, 0],
        }
    }
}

/// A process name, as shown in kernel messages.
#[derive(Clone, Copy)]
pub struct Name {
    bytes: [u8; NAME_MAX],
    len: usize,
}

impl Name {
    /// Cut to [`NAME_MAX`] bytes, at a character boundary.
    pub fn new(name: &str) -> Self {
        let mut len = name.len().min(NAME_MAX);
        while !name.is_char_boundary(len) {
            len -= 1;
        }
        let mut bytes = [0; NAME_MAX];
        bytes[..len].copy_from_slice(&name.as_bytes()[..len]);
        Self { bytes, len }
    }

    pub fn as_str(&self) -> &str {
        core::str::from_utf8(&self.bytes[..self.len]).unwrap_or("?")
    }
}

pub struct Process {
    pub name: Name,
    parent: Option<Pid>,
    /// The object that capabilities to this process name.
    object: ObjectId,
    /// `None` once the process has exited.
    space: Option<AddressSpace>,
    /// Frames the process may still have charged to it.
    budget: u64,
    /// Frames of page tables, charged to the budget; they come back when
    /// the address space goes.
    tables: u64,
    /// Small records charged to the budget, a frame for every
    /// [`SMALL_PER_FRAME`] or part of them.
    small: u64,
    mappings: Vec<Mapping>,
    threads: u32,
    /// Its first thread was started. Until then whoever holds the process
    /// may put memory into it; and nobody was told of it yet.
    started: bool,
    /// Being ended: its capabilities and mappings are going, and what
    /// that sets off must not end it a second time.
    ending: bool,
    pub exit: Option<Exit>,
    /// Threads waiting for this process to exit.
    waiters: Vec<Tid>,
    /// May make memory executable: map it so, or change it with
    /// `PROTECT` (`syscall::PROCESS_CODE`).
    code: bool,
}

impl Process {
    /// Whether one more small record would cost another frame.
    fn small_costs_frame(&self) -> bool {
        self.small.is_multiple_of(SMALL_PER_FRAME)
    }

    /// Charges one small record. False, with nothing charged, if it would
    /// cost a frame the budget does not have.
    fn charge_small(&mut self) -> bool {
        if self.small_costs_frame() {
            if self.budget == 0 {
                return false;
            }
            self.budget -= 1;
        }
        self.small += 1;
        true
    }

    fn refund_small(&mut self) {
        self.small -= 1;
        if self.small_costs_frame() {
            self.budget += 1;
        }
    }
}

struct Mapping {
    start: u64,
    pages: u64,
    object: ObjectId,
    /// What the pages were mapped with; pages filled in later get the
    /// same, unless `protection` says otherwise.
    flags: arch::MapFlags,
    /// What each page allows ([`PAGE_WRITE`], [`PAGE_EXECUTE`]) once
    /// `PROTECT` changed any of them; empty until then.
    protection: Vec<u8>,
    /// Counted among its memory's writers: mapped writable, so its pages
    /// may be written.
    writer: bool,
    /// Counted among its memory's runners: some of its pages are or were
    /// executable.
    runner: bool,
    /// The capability the mapping was made with. `None` for the program
    /// image and stack the kernel set up.
    cap: Option<CapId>,
}

/// [`Mapping::protection`]: the page may be written.
const PAGE_WRITE: u8 = 1;
/// [`Mapping::protection`]: the page may be executed.
const PAGE_EXECUTE: u8 = 2;

impl Mapping {
    /// What the mapping's page `index` is mapped with.
    fn page_flags(&self, index: u64) -> arch::MapFlags {
        match self.protection.get(index as usize) {
            None => self.flags,
            Some(&bits) => arch::MapFlags {
                writable: bits & PAGE_WRITE != 0,
                executable: bits & PAGE_EXECUTE != 0,
                ..self.flags
            },
        }
    }
}

struct Thread {
    process: Pid,
    /// What it waits for, as far as the system is concerned; how it runs
    /// (registers, whether it may run, futexes, sleeping) is the
    /// scheduler's (`sched::Run`).
    state: State,
    /// A caller waiting for this thread's reply.
    reply_to: Option<Tid>,
    /// Page-aligned address of the thread's message buffer, or 0.
    ipc_buffer: u64,
}

enum State {
    /// Waiting for nothing the system tracks: running, ready, or waiting
    /// on a futex or sleeping, which the scheduler handles.
    Ready,
    /// Queued on an endpoint until a receiver arrives.
    Sending {
        endpoint: ObjectId,
        message: Message,
        call: bool,
    },
    /// Queued on an endpoint until a sender arrives.
    Receiving { endpoint: ObjectId },
    /// Made a call that a receiver took; waiting for its reply.
    AwaitingReply,
    /// Waiting for a process to exit.
    WaitProcess,
    /// Waiting for an interrupt.
    WaitIrq,
    /// Waiting for the next audit event.
    WaitAudit,
    /// Waiting for a notification bit.
    WaitNotification,
}

/// A message on its way from a sender to a receiver.
struct Message {
    endpoint: ObjectId,
    /// Badge of the capability the sender used.
    badge: u64,
    words: [u64; 4],
    /// A capability in the sender's process to copy to the receiver, and
    /// the rights to copy it with. Checked when the message was sent; the
    /// copy is made on delivery.
    transfer: Option<(CapId, Rights)>,
    /// Bytes of data in the sender's message buffer. They stay there
    /// until the message is delivered, and are copied from buffer to
    /// buffer then: the kernel keeps no copy.
    length: usize,
}

enum Object {
    Console,
    AuditStream,
    Endpoint(Endpoint),
    Memory(Memory),
    Process(Pid),
    Irq(Irq),
    IrqControl,
    IoPorts {
        base: u16,
        count: u32,
    },
    Notification(Notification),
    /// A saved call: the caller waiting for the answer, until it comes or
    /// the caller goes.
    Reply(Option<Tid>),
    /// Authority over device memory and DMA.
    DeviceAuthority,
    /// The wall-clock time (`System::boot_time`).
    Clock,
}

impl Object {
    fn kind(&self) -> ObjectKind {
        match self {
            Object::Console => ObjectKind::Console,
            Object::AuditStream => ObjectKind::AuditStream,
            Object::Endpoint(_) => ObjectKind::Endpoint,
            Object::Memory(_) => ObjectKind::Memory,
            Object::Process(_) => ObjectKind::Task,
            Object::Irq(_) => ObjectKind::Irq,
            Object::IrqControl => ObjectKind::IrqControl,
            Object::Notification(_) => ObjectKind::Notification,
            Object::IoPorts { .. } => ObjectKind::IoPorts,
            Object::Reply(_) => ObjectKind::Reply,
            Object::DeviceAuthority => ObjectKind::DeviceAuthority,
            Object::Clock => ObjectKind::Clock,
        }
    }
}

/// A rendezvous point. A message passes directly from a sender to a
/// receiver; whichever arrives first waits here for the other.
#[derive(Default)]
struct Endpoint {
    senders: VecDeque<Tid>,
    receivers: VecDeque<Tid>,
    /// Whether receivers learn when a badge is no longer held.
    watch: bool,
    /// Badges whose last capability went while no receiver was waiting.
    closed: VecDeque<u64>,
    /// No capability that may receive on it is left, and none can be made
    /// again: sending fails.
    orphaned: bool,
    /// Who pays for its record and for the badges in `closed`: a frame
    /// for every [`CLOSED_PER_FRAME`] or part of them.
    charged_to: Option<Pid>,
}

/// A page of a memory object that has no frame yet: it gets one, zeroed,
/// when first used.
const ABSENT: u64 = u64::MAX;

struct Memory {
    /// [`ABSENT`] where nothing has used the page yet. The whole size is
    /// charged to the budget when the object is made, so a frame for every
    /// page is always available.
    frames: Vec<u64>,
    charged_to: Option<Pid>,
    mappings: u32,
    /// Its mappings that are writable ([`Mapping::writer`]) and that are
    /// executable ([`Mapping::runner`]). Memory is never writable through
    /// one mapping while executable through another.
    writers: u32,
    runners: u32,
    /// Device registers, not RAM: never freed, mapped uncached.
    device: bool,
}

#[derive(Default)]
struct Notification {
    bits: u64,
    waiter: Option<Tid>,
    /// When the waiter gives up, in ticks, if it set a time. Listed in
    /// `System::timed_waits` too.
    deadline: Option<u64>,
    /// Who pays for its record.
    charged_to: Option<Pid>,
}

struct Irq {
    line: u8,
    /// Fired while nobody was waiting.
    pending: bool,
    waiter: Option<Tid>,
}

pub struct System {
    processes: BTreeMap<Pid, Process>,
    threads: BTreeMap<Tid, Thread>,
    objects: BTreeMap<u64, Object>,
    caps: CapStore,
    audit: AuditRing,
    /// The thread waiting in `AUDIT_READ`, if any.
    audit_reader: Option<Tid>,
    /// The frame behind the information page, mapped into every process.
    info_frame: u64,
    /// The address space to run in while no process's own applies.
    kernel_space: AddressSpace,
    next_id: u64,
    /// The first process. When it ends, the system shuts down.
    init: Option<Pid>,
    /// Unix time at tick 0, or 0 if unknown.
    boot_time: u64,
    /// Waits for a notification that end at a set time: the tick, and the
    /// notification.
    timed_waits: alloc::collections::BTreeSet<(u64, u64)>,
    /// Frames of budget in circulation: what init was given. Budgets and
    /// what is charged to them always add up to this (plus `unpaid`).
    issued: u64,
    /// Frames an heir could not pay for records it inherited (see
    /// [`System::terminate`]).
    unpaid: u64,
    /// Traps handled under the system lock, to check the invariants now
    /// and then.
    #[cfg(debug_assertions)]
    traps: u64,
}

/// Converts a capability-store refusal into what the caller sees.
fn cap_error(error: CapError) -> SysError {
    match error {
        CapError::NoSlot => SysError::OutOfMemory,
        CapError::QuotaExceeded => SysError::CapSpaceFull,
        CapError::Stale => SysError::InvalidCap,
        CapError::MissingGrant | CapError::RightsEscalation | CapError::BadgeLocked => {
            SysError::Denied
        }
    }
}

impl System {
    /// Must be called in the address space the kernel booted in.
    pub fn new() -> Self {
        let info_frame = mm::alloc_zeroed_frame().expect("memory for the information page");
        let mut system = Self {
            processes: BTreeMap::new(),
            threads: BTreeMap::new(),
            objects: BTreeMap::new(),
            caps: CapStore::new(CAPS_TOTAL, CAPS_PER_PROCESS),
            audit: AuditRing::new(AUDIT_EVENTS),
            audit_reader: None,
            info_frame,
            kernel_space: AddressSpace::active(),
            // Id 0 is the kernel itself.
            next_id: 1,
            init: None,
            // Until whoever reads the hardware's clock says (`CLOCK_SET`).
            boot_time: 0,
            timed_waits: alloc::collections::BTreeSet::new(),
            issued: 0,
            unpaid: 0,
            #[cfg(debug_assertions)]
            traps: 0,
        };
        system.add_object(Object::Console);
        system.add_object(Object::AuditStream);
        SCHEDULER.init(arch::cpu_count(), info_frame);
        system
    }

    /// The scheduler, which locks its parts itself.
    fn sched(&self) -> &'static Scheduler {
        &SCHEDULER
    }

    /// Makes `tid` wait for what `state` says.
    fn block_on(&mut self, tid: Tid, state: State) {
        self.thread(tid).state = state;
        self.sched().block(tid);
    }

    /// Refreshes the information page. Done on every tick of the first
    /// processor, the rate at which its clock advances.
    fn update_info(&mut self) {
        use core::sync::atomic::Ordering::Relaxed;
        let sched = self.sched();
        let (preemptions, idle_waits, cpus) = (
            sched.preemptions.load(Relaxed),
            sched.idle_waits.load(Relaxed),
            sched.cpu_count(),
        );
        let page = mm::phys_to_virt(self.info_frame).cast::<SystemInfo>();
        let info = SystemInfo {
            layout: info::LAYOUT,
            tick_hz: crate::time::TICK_HZ,
            ticks: crate::time::ticks(),
            free_frames: mm::free_frames() as u64,
            preemptions,
            idle_waits,
            boot_time: self.boot_time,
            cpus: cpus as u64,
            unserved: sched::anyone_waiting() as u64,
        };
        // SAFETY: the frame belongs to the kernel and is in the direct map;
        // user code can only read it.
        unsafe { page.write_volatile(info) };
    }

    fn fresh_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    fn add_object(&mut self, object: Object) -> ObjectId {
        let id = self.fresh_id();
        self.objects.insert(id, object);
        ObjectId(id)
    }

    // ---- objects the kernel sets up at boot ----

    /// The console object, created with the system.
    pub fn console(&self) -> ObjectId {
        ObjectId(1)
    }

    /// The audit stream, created with the system.
    pub fn audit_stream(&self) -> ObjectId {
        ObjectId(2)
    }

    /// An endpoint whose record is charged to `pid`.
    fn create_endpoint(&mut self, pid: Pid, watch: bool) -> Result<ObjectId, SysError> {
        self.charge_small(pid)?;
        Ok(self.add_object(Object::Endpoint(Endpoint {
            watch,
            charged_to: Some(pid),
            ..Endpoint::default()
        })))
    }

    /// Charges `pid` for one small record.
    fn charge_small(&mut self, pid: Pid) -> Result<(), SysError> {
        let process = self.processes.get_mut(&pid).expect("live process");
        if process.charge_small() {
            Ok(())
        } else {
            Err(SysError::OutOfMemory)
        }
    }

    /// Returns what a small record cost to whoever paid for it.
    fn refund_small(&mut self, payer: Option<Pid>) {
        if let Some(process) = payer.and_then(|pid| self.processes.get_mut(&pid)) {
            process.refund_small();
        }
    }

    /// Returns `frames` to the budget of whoever paid them.
    fn refund(&mut self, payer: Option<Pid>, frames: u64) {
        if let Some(process) = payer.and_then(|pid| self.processes.get_mut(&pid)) {
            process.budget += frames;
        }
    }

    /// A memory object holding a copy of `bytes`, charged to nobody.
    pub fn create_memory_from(&mut self, bytes: &[u8]) -> Option<ObjectId> {
        let pages = (bytes.len() as u64).div_ceil(PAGE_SIZE).max(1);
        let frames = alloc_frames(pages)?;
        for (frame, chunk) in frames.iter().zip(bytes.chunks(PAGE_SIZE as usize)) {
            // SAFETY: the frame was just allocated; the chunk fits a page.
            unsafe {
                mm::phys_to_virt(*frame).copy_from_nonoverlapping(chunk.as_ptr(), chunk.len())
            };
        }
        Some(self.add_object(Object::Memory(Memory {
            frames,
            charged_to: None,
            mappings: 0,
            writers: 0,
            runners: 0,
            device: false,
        })))
    }

    /// Authority over device memory and DMA.
    pub fn create_device_authority(&mut self) -> ObjectId {
        self.add_object(Object::DeviceAuthority)
    }

    /// The wall-clock time, for whoever is to set it.
    pub fn create_clock(&mut self) -> ObjectId {
        self.add_object(Object::Clock)
    }

    /// Authority to create interrupt objects for single lines.
    pub fn create_irq_control(&mut self) -> ObjectId {
        self.add_object(Object::IrqControl)
    }

    pub fn create_io_ports(&mut self, base: u16, count: u32) -> ObjectId {
        self.add_object(Object::IoPorts { base, count })
    }

    /// A capability to `object` with `rights`, for [`spawn`](Self::spawn).
    pub fn capability(&self, object: ObjectId, rights: Rights, badge: u64) -> Capability {
        let kind = self.objects[&object.0].kind();
        Capability {
            object,
            kind,
            rights,
            badge,
        }
    }

    // ---- reports ----

    fn audit(&mut self, pid: Pid, kind: AuditKind, object: ObjectId, detail: u64) {
        self.audit.record(TaskId(pid), kind, object, detail);
        // Messages are too frequent to wake the reader for each: it takes
        // them on the next tick, with whatever else came meanwhile.
        if !matches!(kind, AuditKind::IpcSend | AuditKind::IpcRecv) {
            self.wake_audit_reader();
        }
    }

    /// Hands the oldest event to the thread waiting for one, if any.
    fn wake_audit_reader(&mut self) {
        if self.audit_reader.is_some()
            && let Some(event) = self.audit.pop()
        {
            let reader = self.audit_reader.take().expect("checked above");
            self.wake(reader, OK, audit_values(event));
        }
    }

    // ---- capabilities ----

    /// Resolves a handle from `pid` to a capability for an object of `kind`
    /// carrying `rights`. A refusal is recorded in the audit stream.
    fn lookup(
        &mut self,
        pid: Pid,
        handle: u64,
        kind: ObjectKind,
        rights: Rights,
    ) -> Result<Capability, SysError> {
        let found = CapId::from_raw(handle).and_then(|id| self.caps.get(pid, id).ok().copied());
        let result = match found {
            None => Err(SysError::InvalidCap),
            Some(cap) if cap.kind != kind => Err(SysError::WrongKind),
            Some(cap) if !cap.rights.contains(rights) => Err(SysError::Denied),
            Some(cap) => Ok(cap),
        };
        if result.is_err() {
            let object = found.map_or(ObjectId::NONE, |cap| cap.object);
            self.audit(pid, AuditKind::CapDenied, object, rights.bits() as u64);
        }
        result
    }

    /// Checks that `pid` may pass on the capability a transfer names.
    fn check_transfer(&mut self, pid: Pid, raw: u64) -> Result<(CapId, Rights), SysError> {
        let (id, rights) =
            jarvis_abi::syscall::unpack_transfer(raw).ok_or(SysError::InvalidArgument)?;
        let source = self.caps.get(pid, id).ok().copied();
        let result = match source {
            None => Err(SysError::InvalidCap),
            // Passing on needs the grant right, and can only narrow rights.
            Some(cap) if !cap.rights.contains(Rights::GRANT | rights) => Err(SysError::Denied),
            Some(_) => Ok((id, rights)),
        };
        if result.is_err() {
            let object = source.map_or(ObjectId::NONE, |cap| cap.object);
            self.audit(
                pid,
                AuditKind::CapDenied,
                object,
                (Rights::GRANT | rights).bits() as u64,
            );
        }
        result
    }

    /// Copies a capability from one process to another, as checked by
    /// [`check_transfer`](Self::check_transfer). Returns the new handle.
    fn grant(
        &mut self,
        from: Pid,
        (id, rights): (CapId, Rights),
        to: Pid,
    ) -> Result<CapId, SysError> {
        let object = self
            .caps
            .get(from, id)
            .map_or(ObjectId::NONE, |cap| cap.object);
        match self.caps.grant(from, id, rights, to) {
            Ok(handle) => {
                self.audit(from, AuditKind::CapDerive, object, rights.bits() as u64);
                Ok(handle)
            }
            Err(error) => {
                self.audit(from, AuditKind::CapDenied, object, rights.bits() as u64);
                Err(cap_error(error))
            }
        }
    }

    /// Installs a new capability to `object` in `pid`. If that fails, the
    /// object is collected again, so a failed creation leaves nothing.
    fn insert_root(
        &mut self,
        pid: Pid,
        object: ObjectId,
        rights: Rights,
    ) -> Result<CapId, SysError> {
        let cap = self.capability(object, rights, 0);
        self.caps.insert_root(pid, cap).map_err(|error| {
            self.collect(object);
            cap_error(error)
        })
    }

    /// Cleans up after capabilities were removed: unmaps what was mapped
    /// with them, tells receivers about badges nobody holds any more, and
    /// frees objects nothing refers to any more.
    fn after_removal(&mut self, removed: Vec<Removed>) {
        for Removed { cap, .. } in &removed {
            if cap.kind == ObjectKind::Endpoint && cap.badge != 0 {
                self.badge_released(cap.object, cap.badge);
            }
            if cap.kind == ObjectKind::Endpoint && cap.rights.contains(Rights::RECV) {
                self.receiver_released(cap.object);
            }
        }
        for Removed { space, id, .. } in &removed {
            while let Some(index) = self
                .processes
                .get(space)
                .and_then(|p| p.mappings.iter().position(|m| m.cap == Some(*id)))
            {
                self.unmap(*space, index);
            }
        }
        for Removed { cap, .. } in removed {
            self.collect(cap.object);
        }
    }

    /// If no capability carries `badge` for `endpoint` any more and the
    /// endpoint watches badges, tells a receiver, now or when one comes.
    fn badge_released(&mut self, endpoint: ObjectId, badge: u64) {
        if self.caps.refers_to_badge(endpoint, badge) {
            return;
        }
        let Some(Object::Endpoint(queues)) = self.objects.get_mut(&endpoint.0) else {
            return;
        };
        if !queues.watch || queues.closed.contains(&badge) {
            return;
        }
        if let Some(receiver) = queues.receivers.pop_front() {
            self.wake(receiver, OK, closed_values(badge));
            return;
        }
        // Nobody receives: the badge waits, at the expense of the
        // endpoint's owner. An owner that neither receives nor has budget
        // left for the list does not learn of this one.
        if queues.closed.len().is_multiple_of(CLOSED_PER_FRAME) {
            let payer = queues
                .charged_to
                .and_then(|pid| self.processes.get_mut(&pid));
            match payer {
                Some(process) if process.budget > 0 => process.budget -= 1,
                Some(_) => return,
                // The kernel's own.
                None => {}
            }
        }
        if queues.closed.try_reserve(1).is_ok() {
            queues.closed.push_back(badge);
        } else if queues.closed.len().is_multiple_of(CLOSED_PER_FRAME) {
            let payer = queues.charged_to;
            self.refund(payer, 1);
        }
    }

    /// Takes the next badge to report as closed from `endpoint`'s list.
    fn pop_closed(&mut self, endpoint: ObjectId) -> Option<u64> {
        let Some(Object::Endpoint(queues)) = self.objects.get_mut(&endpoint.0) else {
            return None;
        };
        let badge = queues.closed.pop_front()?;
        let payer = queues.charged_to;
        let frame_back = queues.closed.len().is_multiple_of(CLOSED_PER_FRAME);
        // A list that was long once does not keep its memory.
        if queues.closed.is_empty() {
            queues.closed = VecDeque::new();
        } else if queues.closed.len() * 4 < queues.closed.capacity() {
            queues.closed.shrink_to(queues.closed.len() * 2);
        }
        if frame_back {
            self.refund(payer, 1);
        }
        Some(badge)
    }

    /// If no capability that may receive on `endpoint` is left, nobody will
    /// ever take a message from it: waiting senders are released and
    /// later sends fail.
    fn receiver_released(&mut self, endpoint: ObjectId) {
        if self.caps.refers_with_rights(endpoint, Rights::RECV) {
            return;
        }
        let Some(Object::Endpoint(queues)) = self.objects.get_mut(&endpoint.0) else {
            return;
        };
        queues.orphaned = true;
        let senders: Vec<Tid> = queues.senders.drain(..).collect();
        for tid in senders {
            self.wake(tid, SysError::PeerGone as u64, [0; 6]);
        }
    }

    /// Frees `object` if nothing keeps it alive any more.
    fn collect(&mut self, id: ObjectId) {
        if self.caps.refers_to(id) {
            return;
        }
        match self.objects.get(&id.0) {
            Some(Object::Endpoint(_)) => {
                let Some(Object::Endpoint(endpoint)) = self.objects.remove(&id.0) else {
                    unreachable!()
                };
                self.refund_small(endpoint.charged_to);
                self.refund(
                    endpoint.charged_to,
                    endpoint.closed.len().div_ceil(CLOSED_PER_FRAME) as u64,
                );
                // Nobody can reach the endpoint any more, so whoever waits
                // on it would wait forever.
                for tid in endpoint.senders.into_iter().chain(endpoint.receivers) {
                    self.wake(tid, SysError::PeerGone as u64, [0; 6]);
                }
            }
            Some(Object::Memory(memory)) if memory.mappings == 0 => {
                let Some(Object::Memory(memory)) = self.objects.remove(&id.0) else {
                    unreachable!()
                };
                if memory.device {
                    return;
                }
                for &frame in memory.frames.iter().filter(|&&f| f != ABSENT) {
                    mm::free_frame(frame);
                }
                self.refund(memory.charged_to, memory.frames.len() as u64);
                self.refund_small(memory.charged_to);
            }
            Some(Object::Process(pid)) => {
                let pid = *pid;
                let process = &self.processes[&pid];
                if process.exit.is_some() {
                    self.objects.remove(&id.0);
                    self.processes.remove(&pid);
                } else if !process.started && !process.ending {
                    // Nobody can start it any more. Ending it returns what
                    // it was given and comes back here for the record.
                    self.terminate(pid, Exit::Killed(0), true);
                }
            }
            Some(Object::Irq(_)) => {
                let Some(Object::Irq(irq)) = self.objects.remove(&id.0) else {
                    unreachable!()
                };
                // Masked while nobody else listens on the line.
                let shared = self
                    .objects
                    .values()
                    .any(|object| matches!(object, Object::Irq(other) if other.line == irq.line));
                if !shared {
                    arch::irq_mask(irq.line);
                }
                if let Some(tid) = irq.waiter {
                    self.wake(tid, SysError::PeerGone as u64, [0; 6]);
                }
            }
            Some(Object::IoPorts { .. }) => {
                self.objects.remove(&id.0);
            }
            Some(Object::Reply(_)) => {
                let Some(Object::Reply(caller)) = self.objects.remove(&id.0) else {
                    unreachable!()
                };
                // Nobody can answer the call any more.
                if let Some(caller) = caller {
                    self.wake(caller, SysError::PeerGone as u64, [0; 6]);
                }
            }
            Some(Object::Notification(_)) => {
                let Some(Object::Notification(notification)) = self.objects.remove(&id.0) else {
                    unreachable!()
                };
                self.refund_small(notification.charged_to);
                if let Some(deadline) = notification.deadline {
                    self.timed_waits.remove(&(deadline, id.0));
                }
                if let Some(tid) = notification.waiter {
                    self.wake(tid, SysError::PeerGone as u64, [0; 6]);
                }
            }
            // The console, the audit stream and interrupt control exist as
            // long as the system.
            _ => {}
        }
    }

    // ---- memory ----

    /// Charges `pages` to `pid` and creates a zero-filled memory object.
    fn create_memory(&mut self, pid: Pid, pages: u64) -> Result<ObjectId, SysError> {
        let process = self.processes.get_mut(&pid).expect("live process");
        if pages == 0 {
            return Err(SysError::InvalidArgument);
        }
        // The pages, and the object's record.
        let record = process.small_costs_frame() as u64;
        if pages
            .checked_add(record)
            .is_none_or(|all| all > process.budget)
        {
            return Err(SysError::OutOfMemory);
        }
        let mut frames = Vec::new();
        frames
            .try_reserve_exact(pages as usize)
            .map_err(|_| SysError::OutOfMemory)?;
        frames.resize(pages as usize, ABSENT);
        process.budget -= pages;
        let charged = process.charge_small();
        debug_assert!(charged, "checked above");
        Ok(self.add_object(Object::Memory(Memory {
            frames,
            charged_to: Some(pid),
            mappings: 0,
            writers: 0,
            runners: 0,
            device: false,
        })))
    }

    fn memory(&self, id: ObjectId) -> &Memory {
        match &self.objects[&id.0] {
            Object::Memory(memory) => memory,
            _ => unreachable!("capability kind was checked against the object"),
        }
    }

    /// A copy of a memory object's frame list. Fails instead of
    /// panicking when the kernel heap cannot hold it: the list is as long
    /// as a program made the object.
    /// The object's frames, [`ABSENT`] for pages not used yet.
    fn frames_of(&self, id: ObjectId) -> Result<Vec<u64>, SysError> {
        let frames = &self.memory(id).frames;
        let mut copy = Vec::new();
        copy.try_reserve_exact(frames.len())
            .map_err(|_| SysError::OutOfMemory)?;
        copy.extend_from_slice(frames);
        Ok(copy)
    }

    /// The object's frames, every page given one.
    fn all_frames(&mut self, id: ObjectId) -> Result<Vec<u64>, SysError> {
        for page in 0..self.memory(id).frames.len() {
            self.populate(id, page)?;
        }
        self.frames_of(id)
    }

    /// The frame behind page `page` of a memory object, made (zeroed) if
    /// it has none yet.
    fn populate(&mut self, id: ObjectId, page: usize) -> Result<u64, SysError> {
        let frame = *self
            .memory(id)
            .frames
            .get(page)
            .ok_or(SysError::InvalidArgument)?;
        if frame != ABSENT {
            return Ok(frame);
        }
        let frame = mm::alloc_zeroed_frame().ok_or(SysError::OutOfMemory)?;
        self.memory_mut(id).frames[page] = frame;
        Ok(frame)
    }

    /// Pages are filled in this many at a time, around the one used: a
    /// program reading or writing through a large buffer then faults once
    /// per 64 KiB rather than per page.
    const FAULT_AROUND: u64 = 16;

    /// Fills in the page at `address` of `pid` if a mapping covers it and
    /// allows the access (`write` or not), along with its neighbours (see
    /// [`Self::FAULT_AROUND`]). Returns whether the page is there now.
    fn fault_in(&mut self, pid: Pid, address: u64, write: bool) -> bool {
        let found = self.processes[&pid]
            .mappings
            .iter()
            .find(|m| m.start <= address && address < m.start + m.pages * PAGE_SIZE);
        let Some(mapping) = found else {
            return false;
        };
        let (start, pages, object) = (mapping.start, mapping.pages, mapping.object);
        let page = (address - start) / PAGE_SIZE;
        if write && !mapping.page_flags(page).writable {
            return false;
        }
        let first = page - page % Self::FAULT_AROUND;
        let last = (first + Self::FAULT_AROUND).min(pages);
        let mut flags = [mapping.flags; Self::FAULT_AROUND as usize];
        for (slot, index) in flags.iter_mut().zip(first..last) {
            *slot = mapping.page_flags(index);
        }
        for index in first..last {
            let Ok(frame) = self.populate(object, index as usize) else {
                // Out of frames: the neighbours can wait.
                if index == page {
                    return false;
                }
                continue;
            };
            let space = self.processes[&pid]
                .space
                .as_ref()
                .expect("a process with mappings has an address space");
            // SAFETY: the frame belongs to the object the mapping maps, at
            // this offset. A page mapped already (by another thread's
            // fault) is left as it is.
            let flags = flags[(index - first) as usize];
            match unsafe { space.map_page(start + index * PAGE_SIZE, frame, flags) } {
                Ok(()) | Err(arch::MapError::AlreadyMapped) => {}
                Err(_) if index == page => return false,
                Err(_) => {}
            }
        }
        true
    }

    fn memory_mut(&mut self, id: ObjectId) -> &mut Memory {
        match self.objects.get_mut(&id.0) {
            Some(Object::Memory(memory)) => memory,
            _ => unreachable!("capability kind was checked against the object"),
        }
    }

    /// Maps all of a memory object at `start` in `pid`.
    fn map(
        &mut self,
        pid: Pid,
        object: ObjectId,
        start: u64,
        flags: arch::MapFlags,
        cap: Option<CapId>,
    ) -> Result<(), SysError> {
        let frames = self.frames_of(object)?;
        let memory = self.memory(object);
        let device = memory.device;
        // Never writable here while executable elsewhere: what one
        // mapping writes another would run. Device memory never runs.
        if (flags.writable && memory.runners > 0)
            || (flags.executable && (memory.writers > 0 || device))
        {
            return Err(SysError::Denied);
        }
        let flags = arch::MapFlags {
            device,
            write_combining: flags.write_combining && device,
            cached: flags.cached && device,
            ..flags
        };
        let pages = frames.len() as u64;
        let end = pages
            .checked_mul(PAGE_SIZE)
            .and_then(|size| start.checked_add(size))
            .ok_or(SysError::BadAddress)?;
        if !start.is_multiple_of(PAGE_SIZE) || start < PAGE_SIZE || end > arch::USER_END {
            return Err(SysError::BadAddress);
        }
        if start <= info::ADDRESS && info::ADDRESS < end {
            return Err(SysError::InvalidArgument);
        }
        let process = self.processes.get_mut(&pid).expect("live process");
        if process.mappings.len() >= MAPPINGS_PER_PROCESS {
            return Err(SysError::LimitReached);
        }
        if process
            .mappings
            .iter()
            .any(|m| start < m.start + m.pages * PAGE_SIZE && m.start < end)
        {
            return Err(SysError::InvalidArgument);
        }
        let space = process
            .space
            .as_ref()
            .expect("live process has an address space");
        // The mapping's record and the page tables for the whole range
        // are paid for now, so that filling pages in later (on a fault)
        // needs nothing but the frames the object was charged for.
        let record = process.small.is_multiple_of(SMALL_PER_FRAME) as u64;
        if space.tables_missing(start, end) + record > process.budget
            || process.mappings.try_reserve(1).is_err()
        {
            return Err(SysError::OutOfMemory);
        }
        // SAFETY: only the system, which this processor has locked, edits
        // a process's page tables.
        let (created, tables) = unsafe { space.create_tables(start, end) };
        process.budget -= created;
        process.tables += created;
        if tables.is_err() {
            return Err(SysError::OutOfMemory);
        }
        let charged = process.charge_small();
        debug_assert!(charged, "checked above");
        let space = process
            .space
            .as_ref()
            .expect("live process has an address space");
        // Pages not used yet are filled in when the process touches them.
        for (index, frame) in frames.iter().enumerate().filter(|(_, f)| **f != ABSENT) {
            let virt = start + index as u64 * PAGE_SIZE;
            // SAFETY: user mappings cannot alias kernel memory, and the
            // range was checked to be free.
            if unsafe { space.map_page(virt, *frame, flags) }.is_err() {
                for done in 0..index as u64 {
                    // SAFETY: the memory object, not the process, owns
                    // the frames.
                    unsafe { space.unmap_page(start + done * PAGE_SIZE) };
                }
                process.refund_small();
                // Other threads of the process may have touched them.
                self.flush_process(pid);
                return Err(SysError::OutOfMemory);
            }
        }
        process.mappings.push(Mapping {
            start,
            pages,
            object,
            flags,
            protection: Vec::new(),
            writer: flags.writable,
            runner: flags.executable,
            cap,
        });
        let memory = self.memory_mut(object);
        memory.mappings += 1;
        memory.writers += flags.writable as u32;
        memory.runners += flags.executable as u32;
        Ok(())
    }

    /// Removes mapping `index` of `pid`.
    fn unmap(&mut self, pid: Pid, index: usize) {
        let process = self.processes.get_mut(&pid).expect("live process");
        let mapping = process.mappings.swap_remove(index);
        process.refund_small();
        if let Some(space) = &process.space {
            for page in 0..mapping.pages {
                // SAFETY: the memory object, not the process, owns the
                // frames; the process merely loses access.
                unsafe { space.unmap_page(mapping.start + page * PAGE_SIZE) };
            }
        }
        // Before the frames can be freed with the object.
        self.flush_process(pid);
        let memory = self.memory_mut(mapping.object);
        memory.mappings -= 1;
        memory.writers -= mapping.writer as u32;
        memory.runners -= mapping.runner as u32;
        self.collect(mapping.object);
    }

    /// The physical address behind a user address of `pid`, if the process
    /// could access it.
    fn user_phys(&mut self, pid: Pid, address: u64, writable: bool) -> Result<u64, SysError> {
        let translate = |system: &Self| {
            system.processes[&pid]
                .space
                .as_ref()
                .and_then(|space| space.translate_user(address, writable))
        };
        if let Some(phys) = translate(self) {
            return Ok(phys);
        }
        // A page the process has not used yet.
        if self.fault_in(pid, address, writable) {
            return translate(self).ok_or(SysError::BadAddress);
        }
        Err(SysError::BadAddress)
    }

    /// Copies from `pid`'s memory. The address is checked against the
    /// process's own page tables, so it can only name memory the process
    /// itself could read, and the copy goes through the kernel's mapping.
    fn read_user(&mut self, pid: Pid, address: u64, buffer: &mut [u8]) -> Result<(), SysError> {
        let mut copied = 0;
        while copied < buffer.len() {
            let virt = address
                .checked_add(copied as u64)
                .ok_or(SysError::BadAddress)?;
            let phys = self.user_phys(pid, virt, false)?;
            let chunk = ((PAGE_SIZE - virt % PAGE_SIZE) as usize).min(buffer.len() - copied);
            // SAFETY: the frame is mapped in the process, so it is allocated
            // RAM in the direct map; the chunk stays within that page and
            // within `buffer`.
            unsafe {
                mm::phys_to_virt(phys).copy_to_nonoverlapping(buffer[copied..].as_mut_ptr(), chunk)
            };
            copied += chunk;
        }
        Ok(())
    }

    /// Copies `length` bytes from one process's memory to another's (or
    /// to its own), without a copy in between. What was copied before a
    /// failure stays copied.
    fn copy_user(
        &mut self,
        from: (Pid, u64),
        to: (Pid, u64),
        length: usize,
    ) -> Result<(), SysError> {
        let mut copied = 0;
        while copied < length {
            let offset = copied as u64;
            let source = from.1.checked_add(offset).ok_or(SysError::BadAddress)?;
            let target = to.1.checked_add(offset).ok_or(SysError::BadAddress)?;
            let source_phys = self.user_phys(from.0, source, false)?;
            let target_phys = self.user_phys(to.0, target, true)?;
            // As much as lies in one page on both sides.
            let in_page = |address: u64| (PAGE_SIZE - address % PAGE_SIZE) as usize;
            let chunk = in_page(source).min(in_page(target)).min(length - copied);
            // SAFETY: both frames are mapped in their processes, so they
            // are allocated RAM in the direct map, and the chunk stays
            // within one page of each. They may be the same frame (memory
            // shared between the two), which `copy` allows.
            unsafe {
                mm::phys_to_virt(source_phys).copy_to(mm::phys_to_virt(target_phys), chunk);
            }
            copied += chunk;
        }
        Ok(())
    }

    /// Whether `pid` could read `length` bytes at `address`.
    fn readable(&mut self, pid: Pid, address: u64, length: usize) -> Result<(), SysError> {
        let end = address
            .checked_add(length as u64)
            .ok_or(SysError::BadAddress)?;
        let mut page = address - address % PAGE_SIZE;
        while page < end {
            self.user_phys(pid, page, false)?;
            page += PAGE_SIZE;
        }
        Ok(())
    }

    /// Reads or writes the 4-aligned `u32` at a user address. Returns the
    /// value before the write and the futex key (physical address).
    fn user_u32(
        &mut self,
        pid: Pid,
        address: u64,
        write: Option<u32>,
    ) -> Result<(u32, u64), SysError> {
        if !address.is_multiple_of(4) {
            return Err(SysError::BadAddress);
        }
        let phys = self.user_phys(pid, address, write.is_some())?;
        let pointer = mm::phys_to_virt(phys).cast::<u32>();
        // SAFETY: as in `read_user`; aligned and within one page.
        unsafe {
            let old = pointer.read_volatile();
            if let Some(value) = write {
                pointer.write_volatile(value);
            }
            Ok((old, phys))
        }
    }

    // ---- threads ----

    fn add_thread(&mut self, pid: Pid, context: Context) -> Result<Tid, SysError> {
        let process = self.processes.get_mut(&pid).expect("live process");
        if process.threads >= THREADS_PER_PROCESS {
            return Err(SysError::LimitReached);
        }
        if process.budget < thread_frames() {
            return Err(SysError::OutOfMemory);
        }
        process.budget -= thread_frames();
        process.threads += 1;
        let root = process
            .space
            .as_ref()
            .expect("a live process has an address space")
            .root();
        let tid = self.fresh_id() as Tid;
        self.threads.insert(
            tid,
            Thread {
                process: pid,
                state: State::Ready,
                reply_to: None,
                ipc_buffer: 0,
            },
        );
        self.sched().add(tid, pid, root, context);
        Ok(tid)
    }

    fn thread(&mut self, tid: Tid) -> &mut Thread {
        self.threads.get_mut(&tid).expect("live thread")
    }

    /// Ends a wait: `tid` sees `status` and `values` as the result of the
    /// system call it is in, and becomes runnable.
    fn wake(&mut self, tid: Tid, status: u64, values: [u64; 6]) {
        self.thread(tid).state = State::Ready;
        self.sched().wake(tid, status, values);
    }

    /// A thread is about to receive another message, so the call it has
    /// not answered never will be.
    fn drop_pending_reply(&mut self, tid: Tid) {
        if let Some(caller) = self.thread(tid).reply_to.take() {
            self.wake(caller, SysError::PeerGone as u64, [0; 6]);
        }
    }

    /// Takes a thread out of the system, wherever it waits.
    fn remove_thread(&mut self, tid: Tid) {
        let Some(thread) = self.threads.remove(&tid) else {
            return;
        };
        self.sched().remove(tid);
        match thread.state {
            State::Ready => {}
            State::Sending { endpoint, .. } | State::Receiving { endpoint } => {
                if let Some(Object::Endpoint(queues)) = self.objects.get_mut(&endpoint.0) {
                    queues.senders.retain(|&t| t != tid);
                    queues.receivers.retain(|&t| t != tid);
                }
            }
            State::AwaitingReply => {
                for server in self.threads.values_mut() {
                    if server.reply_to == Some(tid) {
                        server.reply_to = None;
                    }
                }
                for object in self.objects.values_mut() {
                    if let Object::Reply(caller) = object
                        && *caller == Some(tid)
                    {
                        *caller = None;
                    }
                }
            }
            State::WaitProcess => {
                for process in self.processes.values_mut() {
                    process.waiters.retain(|&t| t != tid);
                }
            }
            State::WaitAudit => self.audit_reader = None,
            State::WaitNotification => {
                for (&id, object) in self.objects.iter_mut() {
                    if let Object::Notification(notification) = object
                        && notification.waiter == Some(tid)
                    {
                        notification.waiter = None;
                        if let Some(deadline) = notification.deadline.take() {
                            self.timed_waits.remove(&(deadline, id));
                        }
                    }
                }
            }
            State::WaitIrq => {
                for object in self.objects.values_mut() {
                    if let Object::Irq(irq) = object
                        && irq.waiter == Some(tid)
                    {
                        irq.waiter = None;
                    }
                }
            }
        }
        if let Some(caller) = thread.reply_to {
            self.wake(caller, SysError::PeerGone as u64, [0; 6]);
        }
        if let Some(process) = self.processes.get_mut(&thread.process) {
            process.threads -= 1;
            process.budget += thread_frames();
        }
    }

    // ---- processes ----

    /// Ends a process: its threads, mappings and capabilities go, its
    /// charges and remaining budget pass to its parent, and whoever waits
    /// for it learns how it ended. With `quiet`, nothing is audited, for a
    /// process that never started.
    fn terminate(&mut self, pid: Pid, exit: Exit, quiet: bool) {
        // A process that never started was never announced either.
        let process = self.processes.get_mut(&pid).expect("live process");
        let quiet = quiet || !process.started;
        process.ending = true;
        self.evict_process(pid);
        let tids: Vec<Tid> = self
            .threads
            .iter()
            .filter(|(_, t)| t.process == pid)
            .map(|(&tid, _)| tid)
            .collect();
        for tid in tids {
            self.remove_thread(tid);
        }
        // `evict_process` made sure no processor has the space loaded.
        while !self.processes[&pid].mappings.is_empty() {
            self.unmap(pid, 0);
        }
        let process = self.processes.get_mut(&pid).expect("live process");
        if let Some(space) = process.space.take() {
            // SAFETY: no thread of the process is left to use it, it is not
            // active, and every mapping is gone.
            unsafe { space.destroy() };
            process.budget += core::mem::take(&mut process.tables);
        }
        let mut removed = Vec::new();
        self.caps.delete_space(pid, |r| removed.push(r));
        self.after_removal(removed);

        // Charges and budget pass to the nearest ancestor still running.
        let mut heir = self.processes[&pid].parent;
        while let Some(ancestor) = heir.and_then(|a| self.processes.get(&a)) {
            if ancestor.exit.is_none() {
                break;
            }
            heir = ancestor.parent;
        }
        // Its children are the heir's from here on: a process's parent is
        // always one that runs, so that what the child leaves behind has
        // somewhere to go even after this one's record is gone.
        for process in self.processes.values_mut() {
            if process.parent == Some(pid) {
                process.parent = heir;
            }
        }
        // What it made and others still use: the heir pays from here on.
        let mut inherited = 0;
        for object in self.objects.values_mut() {
            let payer = match object {
                Object::Memory(memory) => &mut memory.charged_to,
                Object::Endpoint(endpoint) => &mut endpoint.charged_to,
                Object::Notification(notification) => &mut notification.charged_to,
                _ => continue,
            };
            if *payer == Some(pid) {
                *payer = heir;
                inherited += 1;
            }
        }
        let process = self.processes.get_mut(&pid).expect("live process");
        // Its small records are these objects' now, and the frames they
        // cost go with its budget, for the heir to pay them from.
        debug_assert_eq!(process.small, inherited, "records of a process that ended");
        process.budget += core::mem::take(&mut process.small).div_ceil(SMALL_PER_FRAME);
        let budget = core::mem::take(&mut process.budget);
        process.exit = Some(exit);
        let waiters = core::mem::take(&mut process.waiters);
        let object = process.object;
        if let Some(heir) = heir.and_then(|h| self.processes.get_mut(&h)) {
            heir.budget += budget;
            for _ in 0..inherited {
                // Short by a frame at most, and only if the heir had no
                // budget at all: records round up to frames for each
                // process on its own.
                if heir.small_costs_frame() {
                    match heir.budget.checked_sub(1) {
                        Some(left) => heir.budget = left,
                        None => self.unpaid += 1,
                    }
                }
                heir.small += 1;
            }
        }
        for tid in waiters {
            self.wake(tid, OK, exit.wait_result());
        }
        if !quiet {
            match exit {
                Exit::Code(code) => self.audit(pid, AuditKind::TaskExit, ObjectId::NONE, code),
                Exit::Fault(fault) => {
                    self.audit(pid, AuditKind::TaskFault, ObjectId::NONE, fault.number)
                }
                Exit::Killed(code) => self.audit(pid, AuditKind::TaskExit, ObjectId::NONE, code),
            }
        }
        self.collect(object);
        // What it held is free now; whoever waits for it may look.
        self.update_info();
        if self.init == Some(pid) {
            match exit {
                Exit::Code(code) => kprintln!("init exited with code {code}"),
                Exit::Fault(fault) => kprintln!("init was stopped by fault {}", fault.number),
                Exit::Killed(code) => kprintln!("init was killed with code {code}"),
            }
            arch::shutdown(matches!(exit, Exit::Code(0)));
        }
    }

    // ---- processors ----

    /// The thread this processor runs.
    fn current(&mut self) -> Option<Tid> {
        self.sched().current()
    }

    /// See [`Scheduler::flush`].
    fn flush_process(&mut self, pid: Pid) {
        self.sched().flush(pid);
    }

    /// See [`Scheduler::evict`].
    fn evict_process(&mut self, pid: Pid) {
        let Some(root) = self.processes[&pid]
            .space
            .as_ref()
            .map(|space| space.root())
        else {
            return;
        };
        self.sched().evict(pid, root, &self.kernel_space);
    }
}

/// The values `AUDIT_READ` returns for an event.
fn audit_values(event: AuditEvent) -> [u64; 6] {
    [
        event.seq,
        event.subject.0 as u64,
        event.kind as u64,
        event.object.0,
        event.detail,
        0,
    ]
}

/// What a receiver sees when the last capability with `badge` is gone.
fn closed_values(badge: u64) -> [u64; 6] {
    [badge, 0, 0, 0, 0, sc::pack_received(None, sc::CLOSED, 0)]
}

/// Allocates `pages` zero-filled frames, or none at all.
fn alloc_frames(pages: u64) -> Option<Vec<u64>> {
    let mut frames = Vec::new();
    frames.try_reserve_exact(pages as usize).ok()?;
    for _ in 0..pages {
        match mm::alloc_zeroed_frame() {
            Some(frame) => frames.push(frame),
            None => {
                frames.into_iter().for_each(mm::free_frame);
                return None;
            }
        }
    }
    Some(frames)
}

/// Takes a spin lock. While another processor holds it, this one answers
/// the requests that processor may be waiting on (see `arch::shoot_down`).
fn lock<T>(lock: &'static SpinLock<T>) -> jarvis_kcore::sync::SpinGuard<'static, T> {
    loop {
        if let Some(guard) = lock.try_lock() {
            return guard;
        }
        arch::poll_requests();
        core::hint::spin_loop();
    }
}

fn lock_system() -> jarvis_kcore::sync::SpinGuard<'static, Option<System>> {
    lock(&SYSTEM)
}

/// Runs `f` on the system under its lock. Does nothing before the system
/// started.
fn with_system(f: impl FnOnce(&mut System)) {
    {
        let mut system = lock_system();
        let Some(system) = system.as_mut() else {
            return;
        };
        f(system);
        #[cfg(debug_assertions)]
        system.check_now_and_then();
    }
    SCHEDULER.leaving();
}

/// Runs `f` on the system while it is set up, before any processor runs a
/// thread.
pub fn boot<R>(system: &mut System, f: impl FnOnce(&mut System) -> R) -> R {
    let result = f(system);
    system.update_info();
    result
}

/// Hands the first processor to the first thread, and starts the others.
/// From here on the kernel only runs in response to traps.
pub fn start(system: System) -> ! {
    let mut context = Context::default();
    *lock_system() = Some(system);
    SCHEDULER.resume(&mut context, false);
    SCHEDULER.leaving();
    arch::start_other_cpus();
    arch::resume(&context)
}

/// Where every processor but the first joins, once set up.
pub fn enter_secondary() -> ! {
    let mut context = Context::default();
    SCHEDULER.resume(&mut context, false);
    SCHEDULER.leaving();
    arch::resume(&context)
}

/// A thread made a system call. `context` is its state at the call and, on
/// return, the state to resume.
pub fn on_syscall(context: &mut Context) {
    let (number, args) = context.syscall();
    match number {
        sc::YIELD if !sched::anyone_waiting() => {
            // Programs that read the information page do not even get here.
            arch::yield_pause();
            context.set_result(OK, [0; 6]);
            return;
        }
        // The calls parallel programs make most, without the system lock.
        sc::YIELD | sc::SLEEP | sc::FUTEX_WAIT | sc::FUTEX_WAKE
            if scheduler_call(context, number, args) =>
        {
            SCHEDULER.leaving();
            return;
        }
        _ => {}
    }
    with_system(|system| {
        // A thread whose process ended while this processor waited for the
        // lock is gone, and so is its call.
        let Some(caller) = system.current() else {
            system.sched().resume(context, false);
            return;
        };
        system.sched().save(context);
        let rotate = system.syscall(caller, number, args);
        system.sched().resume(context, rotate);
    });
}

/// A system call the scheduler handles alone. Returns false, having
/// changed nothing, if it needs the system: a futex word on a page the
/// process has not used yet.
fn scheduler_call(context: &mut Context, number: u64, args: [u64; 6]) -> bool {
    let sched = &SCHEDULER;
    let Some(caller) = sched.current() else {
        // Its process ended while this processor waited for a lock.
        sched.resume(context, false);
        return true;
    };
    let Some(thread) = sched.running() else {
        return false;
    };
    // Before anything makes the thread visible to other processors: a
    // futex wake there may set its result at once, which a later save
    // would overwrite.
    sched.save(context);
    let result: Result<bool, SysError> = match number {
        sc::YIELD => {
            sched.set_result(caller, OK, [0; 6]);
            sched.resume(context, true);
            return true;
        }
        sc::SLEEP if args[0] <= crate::time::ticks() => Ok(false),
        sc::SLEEP => {
            sched.sleep(caller, args[0]);
            Ok(true)
        }
        sc::FUTEX_WAIT => {
            let Some((key, _)) = sched.peek_user_u32(&thread, args[0]) else {
                return false;
            };
            let deadline = args[2];
            let expected = u32::try_from(args[1]);
            sched
                .futex_wait(&thread, key, (deadline != 0).then_some(deadline), || {
                    // Read again under the bucket's lock (see
                    // `Scheduler::futex_wait`).
                    let (_, value) = sched
                        .peek_user_u32(&thread, args[0])
                        .ok_or(SysError::BadAddress)?;
                    match expected {
                        Err(_) => Err(SysError::InvalidArgument),
                        Ok(expected) if expected != value => Err(SysError::TryAgain),
                        Ok(_) if deadline != 0 && deadline <= crate::time::ticks() => {
                            Err(SysError::TimedOut)
                        }
                        Ok(_) => Ok(()),
                    }
                })
                .map(|()| true)
        }
        sc::FUTEX_WAKE => {
            let Some((key, _)) = sched.peek_user_u32(&thread, args[0]) else {
                return false;
            };
            let woken = sched.futex_wake(key, args[1]);
            sched.set_result(caller, OK, [woken, 0, 0, 0, 0, 0]);
            sched.resume(context, false);
            return true;
        }
        _ => return false,
    };
    match result {
        // Waiting now.
        Ok(true) => {}
        Ok(false) => sched.set_result(caller, OK, [0; 6]),
        Err(error) => sched.set_result(caller, error as u64, [0; 6]),
    }
    sched.resume(context, false);
    true
}

/// This processor's timer fired: time for the next thread in line. The
/// first processor's also keeps the system's time: it ends timed waits,
/// refreshes the information page, and powers off a system where nothing
/// can happen any more.
pub fn on_timer(context: &mut Context) {
    let switch = |context: &mut Context| {
        let interrupted = SCHEDULER.current();
        SCHEDULER.resume(context, true);
        if interrupted.is_some() && SCHEDULER.current() != interrupted {
            SCHEDULER
                .preemptions
                .fetch_add(1, core::sync::atomic::Ordering::Relaxed);
        }
    };
    SCHEDULER.save(context);
    if arch::cpu_index() != 0 {
        switch(context);
        SCHEDULER.leaving();
        return;
    }
    with_system(|system| {
        SCHEDULER.expire(crate::time::ticks());
        system.expire_waits(crate::time::ticks());
        system.wake_audit_reader();
        system.update_info();
        system.check_progress();
        switch(context);
    });
}

/// Another processor made threads ready while this one was idle.
pub fn on_wakeup(context: &mut Context) {
    SCHEDULER.save(context);
    SCHEDULER.resume(context, false);
    SCHEDULER.leaving();
}

/// A device interrupt on `line`. A driver's line stays masked until the
/// driver waits for the next one.
pub fn on_irq(context: &mut Context, line: u8) {
    arch::irq_mask(line);
    with_system(|system| {
        system.sched().save(context);
        // Everyone listening on the line hears it (lines may be shared).
        let mut woken = alloc::vec::Vec::new();
        for object in system.objects.values_mut() {
            if let Object::Irq(irq) = object
                && irq.line == line
            {
                match irq.waiter.take() {
                    Some(tid) => woken.push(tid),
                    None => irq.pending = true,
                }
            }
        }
        for tid in woken {
            system.wake(tid, OK, [0; 6]);
        }
        system.sched().resume(context, false);
    });
}

/// The running thread did something the CPU does not allow. Its process is
/// stopped; the rest of the system carries on.
pub fn on_fault(context: &mut Context, fault: Fault) {
    with_system(|system| {
        // As in `on_syscall`: the thread may be gone already.
        let Some(tid) = system.current() else {
            system.sched().resume(context, false);
            return;
        };
        let pid = system.threads[&tid].process;
        // A page of a mapping not used before: fill it in and carry on.
        if let Some((address, write)) = arch::missing_page(&fault)
            && system.fault_in(pid, address, write)
        {
            system.sched().save(context);
            system.sched().resume(context, false);
            return;
        }
        kprintln!(
            "[{}:{pid}] stopped by the kernel: fault {} (error {:#x}) at instruction {:#x}, address {:x?}",
            system.processes[&pid].name.as_str(),
            fault.number,
            fault.error,
            fault.ip,
            fault.address
        );
        system.terminate(pid, Exit::Fault(fault), false);
        system.sched().resume(context, false);
    });
}

impl System {
    /// Ends the waits for a notification whose time has come: the waiter
    /// learns that it timed out, and the notification keeps its bits.
    fn expire_waits(&mut self, now: u64) {
        while let Some(&(deadline, id)) = self.timed_waits.first()
            && deadline <= now
        {
            self.timed_waits.remove(&(deadline, id));
            let Some(Object::Notification(notification)) = self.objects.get_mut(&id) else {
                continue;
            };
            notification.deadline = None;
            if let Some(waiter) = notification.waiter.take() {
                self.wake(waiter, SysError::TimedOut as u64, [0; 6]);
            }
        }
    }

    /// Powers off when no thread can run and nothing but a thread could
    /// change that: every processor idles, nothing is ready, no wait has a
    /// deadline, and no thread waits for an interrupt or input. The
    /// remaining threads wait on each other. (Suits the boot checks; a
    /// real system would rather keep going.)
    fn check_progress(&mut self) {
        let interrupt_may_help = self
            .threads
            .values()
            .any(|t| matches!(t.state, State::WaitIrq));
        let timed = !self.timed_waits.is_empty();
        let sched = self.sched();
        if sched.all_idle() && !sched.any_deadline() && !timed && !interrupt_may_help {
            kprintln!("no thread can continue; shutting down");
            arch::shutdown(false)
        }
    }
}

//! The running system: tasks, kernel objects, scheduling and system calls.
//!
//! The kernel is event-driven. It runs only in response to a trap, with
//! interrupts off, handles that one event to completion, and resumes a
//! task. It never waits inside the kernel: a task that cannot continue is
//! marked as waiting and another one is resumed instead.

use alloc::collections::VecDeque;
use alloc::vec::Vec;

use jarvis_abi::syscall::{self, NO_CAP, OK, SysError};
use jarvis_abi::{AuditEvent, AuditKind, CapId, Capability, ObjectId, ObjectKind, Rights, TaskId};
use jarvis_kcore::audit::AuditRing;
use jarvis_kcore::cspace::CSpace;
use jarvis_kcore::sync::SpinLock;

use crate::arch::paging::AddressSpace;
use crate::arch::{self, Context, Fault, PAGE_SIZE};
use crate::task::{self, Exit, Message, SpawnError, State, Task};
use crate::{kprintln, mm};

const AUDIT_EVENTS: usize = 256;

// Locked for the duration of each trap. Uncontended: one CPU, no nesting.
static SYSTEM: SpinLock<Option<System>> = SpinLock::new(None);

enum Object {
    Console,
    Endpoint(Endpoint),
}

/// A rendezvous point. A message passes directly from a sender to a
/// receiver; whichever arrives first waits here for the other.
#[derive(Default)]
struct Endpoint {
    senders: VecDeque<usize>,
    receivers: VecDeque<usize>,
}

/// What a system call leaves for the dispatcher to do.
enum Flow {
    /// Return these values to the caller with status [`OK`].
    Done([u64; 6]),
    /// As `Done` with no values, then let another task run.
    Yield,
    /// The caller's saved state is already up to date, or it is no longer
    /// runnable.
    Handled,
}

pub struct System {
    tasks: Vec<Task>,
    /// Index of the task that owns the CPU. `None` only before the first
    /// task starts.
    current: Option<usize>,
    objects: Vec<Object>,
    audit: AuditRing<AUDIT_EVENTS>,
    /// The address space to run in while a task's own is being torn down.
    kernel_space: AddressSpace,
    preemptions: u64,
    /// Called when no task can run any more. Decides the boot's outcome.
    on_finish: fn(&mut System) -> bool,
}

impl System {
    /// Must be called in the address space the kernel booted in.
    pub fn new(on_finish: fn(&mut System) -> bool) -> Self {
        Self {
            tasks: Vec::new(),
            current: None,
            objects: alloc::vec![Object::Console],
            audit: AuditRing::new(),
            kernel_space: AddressSpace::active(),
            preemptions: 0,
            on_finish,
        }
    }

    pub fn console(&self) -> ObjectId {
        ObjectId(0)
    }

    pub fn create_endpoint(&mut self) -> ObjectId {
        self.objects.push(Object::Endpoint(Endpoint::default()));
        ObjectId(self.objects.len() as u64 - 1)
    }

    /// Creates a task running the program in `image`. Its entry point is
    /// called with `arg` and the handles of the first two of `caps`.
    pub fn spawn(
        &mut self,
        name: &'static str,
        image: &[u8],
        arg: u64,
        caps: &[Capability],
    ) -> Result<TaskId, SpawnError> {
        let mut cspace = CSpace::new();
        let mut handles = [NO_CAP; 2];
        for (index, cap) in caps.iter().enumerate() {
            let id = cspace
                .insert_root(*cap)
                .map_err(|_| SpawnError::TooManyCaps)?;
            if let Some(handle) = handles.get_mut(index) {
                *handle = id.to_raw();
            }
        }
        let (space, entry) = task::load(image)?;
        // Task 0 is the kernel itself.
        let id = TaskId(self.tasks.len() as u32 + 1);
        self.tasks.push(Task {
            id,
            name,
            context: Context::user(entry, arch::USER_STACK_TOP, [arg, handles[0], handles[1]]),
            space: Some(space),
            cspace,
            state: State::Ready,
        });
        self.audit
            .record(id, AuditKind::TaskSpawn, ObjectId::NONE, 0);
        Ok(id)
    }

    /// Name and exit status of every task.
    pub fn exits(&self) -> impl Iterator<Item = (&'static str, Option<Exit>)> + '_ {
        self.tasks.iter().map(|task| {
            let exit = if let State::Exited(exit) = task.state {
                Some(exit)
            } else {
                None
            };
            (task.name, exit)
        })
    }

    /// Times the timer took the CPU from one task to give it to another.
    pub fn preemptions(&self) -> u64 {
        self.preemptions
    }

    pub fn next_audit_event(&mut self) -> Option<AuditEvent> {
        self.audit.pop()
    }

    // ---- scheduling ----

    fn save(&mut self, context: &Context) {
        if let Some(current) = self.current {
            self.tasks[current].context = *context;
        }
    }

    /// Chooses what runs next and loads its state into `context`. The
    /// current task continues unless it cannot, or `rotate` asks for the
    /// next one in line.
    fn resume(&mut self, context: &mut Context, rotate: bool) {
        let ready = |index: &usize| matches!(self.tasks[*index].state, State::Ready);
        let count = self.tasks.len();
        let after_current = self.current.map_or(0, |current| current + 1);
        let next = self
            .current
            .filter(|current| !rotate && ready(current))
            .or_else(|| {
                (0..count)
                    .map(|offset| (after_current + offset) % count)
                    .find(ready)
            });

        match next {
            Some(index) => {
                let task = &self.tasks[index];
                task.space
                    .as_ref()
                    .expect("a ready task has an address space")
                    .activate();
                *context = task.context;
                self.current = Some(index);
            }
            None => {
                // Nothing can run. Either every task has exited, or the
                // rest wait on each other: no interrupt wakes a task yet,
                // so waiting here could never end.
                let success = (self.on_finish)(self);
                arch::shutdown(success)
            }
        }
    }

    fn exit(&mut self, index: usize, exit: Exit) {
        // The task's address space is the active one and is about to go.
        self.kernel_space.activate();
        let task = &mut self.tasks[index];
        if let Some(space) = task.space.take() {
            // SAFETY: no longer active, and every user frame in it came from
            // the frame allocator in `task::load`.
            unsafe { space.destroy() };
        }
        task.state = State::Exited(exit);
        match exit {
            Exit::Code(code) => {
                self.audit
                    .record(task.id, AuditKind::TaskExit, ObjectId::NONE, code)
            }
            Exit::Fault(fault) => {
                self.audit
                    .record(task.id, AuditKind::TaskFault, ObjectId::NONE, fault.number)
            }
        }
    }

    // ---- system calls ----

    fn syscall(&mut self, caller: usize, number: u64, args: [u64; 6]) -> Result<Flow, SysError> {
        match number {
            syscall::DEBUG_WRITE => self.debug_write(caller, args[0], args[1], args[2]),
            syscall::YIELD => Ok(Flow::Yield),
            syscall::EXIT => {
                self.exit(caller, Exit::Code(args[0]));
                Ok(Flow::Handled)
            }
            syscall::SEND => self.send(caller, args),
            syscall::RECV => self.recv(caller, args[0]),
            _ => Err(SysError::InvalidSyscall),
        }
    }

    /// Resolves a handle from `task` to a capability for an object of
    /// `kind` carrying `rights`. A refusal is recorded in the audit stream.
    fn lookup(
        &mut self,
        task: usize,
        handle: u64,
        kind: ObjectKind,
        rights: Rights,
    ) -> Result<Capability, SysError> {
        let task = &self.tasks[task];
        let found = CapId::from_raw(handle).and_then(|id| task.cspace.get(id).ok().copied());
        let result = match found {
            None => Err(SysError::InvalidCap),
            Some(cap) if cap.kind != kind => Err(SysError::WrongKind),
            Some(cap) if !cap.rights.contains(rights) => Err(SysError::Denied),
            Some(cap) => Ok(cap),
        };
        if result.is_err() {
            let object = found.map_or(ObjectId::NONE, |cap| cap.object);
            self.audit
                .record(task.id, AuditKind::CapDenied, object, rights.bits() as u64);
        }
        result
    }

    fn debug_write(
        &mut self,
        caller: usize,
        console: u64,
        address: u64,
        length: u64,
    ) -> Result<Flow, SysError> {
        self.lookup(caller, console, ObjectKind::Console, Rights::WRITE)?;
        let mut buffer = [0; syscall::DEBUG_WRITE_MAX];
        let buffer = buffer
            .get_mut(..length as usize)
            .ok_or(SysError::InvalidArgument)?;
        self.read_user(caller, address, buffer)?;
        let text = core::str::from_utf8(buffer).map_err(|_| SysError::InvalidArgument)?;
        kprintln!(
            "[{}] {}",
            self.tasks[caller].name,
            text.trim_end_matches('\n')
        );
        Ok(Flow::Done([0; 6]))
    }

    /// Copies from `task`'s memory. The address is checked against the
    /// task's own page tables, so it can only name memory the task itself
    /// could read, and the copy goes through the kernel's mapping of it.
    fn read_user(&self, task: usize, address: u64, buffer: &mut [u8]) -> Result<(), SysError> {
        let space = self.tasks[task]
            .space
            .as_ref()
            .expect("a running task has an address space");
        let mut copied = 0;
        while copied < buffer.len() {
            let virt = address
                .checked_add(copied as u64)
                .ok_or(SysError::BadAddress)?;
            let phys = space.translate_user(virt).ok_or(SysError::BadAddress)?;
            let chunk = ((PAGE_SIZE - virt % PAGE_SIZE) as usize).min(buffer.len() - copied);
            // SAFETY: the frame is mapped in the task, so it is allocated
            // RAM in the direct map; the chunk stays within that page and
            // within `buffer`.
            unsafe {
                mm::phys_to_virt(phys).copy_to_nonoverlapping(buffer[copied..].as_mut_ptr(), chunk)
            };
            copied += chunk;
        }
        Ok(())
    }

    fn endpoint(&mut self, id: ObjectId) -> &mut Endpoint {
        match &mut self.objects[id.0 as usize] {
            Object::Endpoint(endpoint) => endpoint,
            Object::Console => unreachable!("capability kind was checked against the object"),
        }
    }

    fn send(&mut self, caller: usize, args: [u64; 6]) -> Result<Flow, SysError> {
        let via = self.lookup(caller, args[0], ObjectKind::Endpoint, Rights::SEND)?;
        let cap = match args[5] {
            NO_CAP => None,
            raw => Some(self.transfer(caller, raw)?),
        };
        let message = Message {
            endpoint: via.object,
            badge: via.badge,
            words: [args[1], args[2], args[3], args[4]],
            cap,
        };
        match self.endpoint(via.object).receivers.pop_front() {
            Some(receiver) => {
                self.deliver(caller, receiver, message);
                Ok(Flow::Done([0; 6]))
            }
            None => {
                self.endpoint(via.object).senders.push_back(caller);
                self.tasks[caller].state = State::Sending(message);
                Ok(Flow::Handled)
            }
        }
    }

    /// Checks that `task` may pass on the capability described by `raw` and
    /// returns what the receiver will get.
    fn transfer(&mut self, task: usize, raw: u64) -> Result<Capability, SysError> {
        let (id, rights) = syscall::unpack_transfer(raw).ok_or(SysError::InvalidArgument)?;
        let task = &self.tasks[task];
        let source = task.cspace.get(id).ok().copied();
        let result = match source {
            None => Err(SysError::InvalidCap),
            // Passing on needs the grant right, and can only narrow rights.
            Some(cap) if !cap.rights.contains(Rights::GRANT | rights) => Err(SysError::Denied),
            Some(cap) => Ok(Capability { rights, ..cap }),
        };
        if result.is_err() {
            let object = source.map_or(ObjectId::NONE, |cap| cap.object);
            self.audit.record(
                task.id,
                AuditKind::CapDenied,
                object,
                (Rights::GRANT | rights).bits() as u64,
            );
        }
        result
    }

    fn recv(&mut self, caller: usize, handle: u64) -> Result<Flow, SysError> {
        let via = self.lookup(caller, handle, ObjectKind::Endpoint, Rights::RECV)?;
        match self.endpoint(via.object).senders.pop_front() {
            Some(sender) => {
                let State::Sending(message) =
                    core::mem::replace(&mut self.tasks[sender].state, State::Ready)
                else {
                    unreachable!("only sending tasks queue as senders");
                };
                self.tasks[sender].context.set_result(OK, [0; 6]);
                self.deliver(sender, caller, message);
            }
            None => {
                self.endpoint(via.object).receivers.push_back(caller);
                self.tasks[caller].state = State::Receiving;
            }
        }
        // Either the message is already in the caller's saved state, or the
        // caller now waits.
        Ok(Flow::Handled)
    }

    /// Completes a rendezvous: writes the message into the receiver's saved
    /// state and makes it runnable.
    fn deliver(&mut self, sender: usize, receiver: usize, message: Message) {
        let sender_id = self.tasks[sender].id;
        let receiver = &mut self.tasks[receiver];
        let mut status = OK;
        let mut handle = NO_CAP;
        if let Some(cap) = message.cap {
            // The receiver's copy is independent of the sender's: revoking
            // the original does not yet reach it.
            match receiver.cspace.insert_root(cap) {
                Ok(id) => {
                    handle = id.to_raw();
                    self.audit.record(
                        sender_id,
                        AuditKind::CapDerive,
                        cap.object,
                        cap.rights.bits() as u64,
                    );
                }
                Err(_) => status = SysError::CapSpaceFull as u64,
            }
        }
        let [a, b, c, d] = message.words;
        receiver
            .context
            .set_result(status, [message.badge, a, b, c, d, handle]);
        receiver.state = State::Ready;
        self.audit.record(
            sender_id,
            AuditKind::IpcSend,
            message.endpoint,
            message.words[0],
        );
        self.audit.record(
            receiver.id,
            AuditKind::IpcRecv,
            message.endpoint,
            message.badge,
        );
    }
}

/// Hands the CPU to the first task. From here on the kernel only runs in
/// response to traps.
pub fn start(system: System) -> ! {
    let mut context = Context::default();
    SYSTEM.lock().insert(system).resume(&mut context, false);
    arch::resume(&context)
}

/// A task made a system call. `context` is its state at the call and, on
/// return, the state to resume.
pub fn on_syscall(context: &mut Context) {
    let mut guard = SYSTEM.lock();
    let system = guard
        .as_mut()
        .expect("system call before the system started");
    system.save(context);
    let caller = system.current.expect("system call without a running task");
    let (number, args) = context.syscall();
    let rotate = match system.syscall(caller, number, args) {
        Ok(Flow::Done(values)) => {
            system.tasks[caller].context.set_result(OK, values);
            false
        }
        Ok(Flow::Yield) => {
            system.tasks[caller].context.set_result(OK, [0; 6]);
            true
        }
        Ok(Flow::Handled) => false,
        Err(error) => {
            system.tasks[caller]
                .context
                .set_result(error as u64, [0; 6]);
            false
        }
    };
    system.resume(context, rotate);
}

/// The timer fired: time for the next task in line.
pub fn on_timer(context: &mut Context) {
    let mut guard = SYSTEM.lock();
    // The timer may tick before the first task starts.
    let Some(system) = guard.as_mut() else { return };
    let interrupted = system.current;
    system.save(context);
    system.resume(context, true);
    if interrupted.is_some() && system.current != interrupted {
        system.preemptions += 1;
    }
}

/// The running task did something the CPU does not allow. It is stopped;
/// the rest of the system carries on.
pub fn on_fault(context: &mut Context, fault: Fault) {
    let mut guard = SYSTEM.lock();
    let system = guard
        .as_mut()
        .expect("user fault before the system started");
    let task = system.current.expect("user fault without a running task");
    kprintln!(
        "[{}] stopped by the kernel: fault {} (error {:#x}) at instruction {:#x}, address {:x?}",
        system.tasks[task].name,
        fault.number,
        fault.error,
        fault.ip,
        fault.address
    );
    system.exit(task, Exit::Fault(fault));
    system.resume(context, false);
}

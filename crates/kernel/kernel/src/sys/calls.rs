//! System-call implementations.
//!
//! Every call checks all its arguments before changing anything, so a
//! refused call leaves the system as it was.

use alloc::vec;
use alloc::vec::Vec;

use jarvis_abi::syscall::{self as sc, NAME_MAX, NO_CAP, OK, SysError};
use jarvis_abi::{AuditKind, CapId, ObjectId, ObjectKind, Rights};

use super::{
    CAPS_PER_PROCESS, Endpoint, Exit, Irq, Message, Name, Notification, Object, Pid, State, System,
    Tid, cap_error,
};
use crate::arch::{self, Context, MapFlags, PAGE_SIZE};
use crate::{kprintln, mm};

/// What a system call leaves for the dispatcher to do.
enum Flow {
    /// Return these values to the caller with status [`OK`].
    Done([u64; 6]),
    /// As `Done` with no values, then let another thread run.
    Yield,
    /// The caller's saved state is already up to date, or it waits, or it
    /// is gone.
    Handled,
}

/// A message's capability transfer, checked, and the length of its data.
type Outgoing = (Option<(CapId, Rights)>, usize);

const DONE: Result<Flow, SysError> = Ok(Flow::Done([0; 6]));

fn return_done() -> Result<Flow, SysError> {
    DONE
}

fn done(value: u64) -> Result<Flow, SysError> {
    Ok(Flow::Done([value, 0, 0, 0, 0, 0]))
}

fn words(args: &[u64]) -> [u64; 4] {
    [args[0], args[1], args[2], args[3]]
}

impl System {
    /// Runs a system call for `tid`. Returns whether another thread should
    /// get the CPU next.
    pub(super) fn syscall(&mut self, tid: Tid, number: u64, args: [u64; 6]) -> bool {
        let pid = self.threads[&tid].process;
        let result = match number {
            sc::DEBUG_WRITE => self.debug_write(pid, args[0], args[1], args[2]),
            sc::YIELD => Ok(Flow::Yield),
            sc::EXIT => {
                self.last_word(pid, args[1], args[2]);
                let exit = if args[3] & sc::EXIT_KILLED != 0 {
                    Exit::Killed(args[0])
                } else {
                    Exit::Code(args[0])
                };
                self.terminate(pid, exit, false);
                Ok(Flow::Handled)
            }
            sc::SEND => self.send(tid, pid, args, false),
            sc::RECV => self.recv(tid, pid, args[0]),
            sc::CALL => self.send(tid, pid, args, true),
            sc::REPLY => self.reply(tid, pid, words(&args[0..4]), args[4]),
            sc::REPLY_RECV => {
                // The reply is best-effort: the caller may be gone.
                let _ = self.reply(tid, pid, words(&args[1..5]), args[5]);
                self.recv(tid, pid, args[0])
            }
            sc::SET_IPC_BUFFER => self.set_ipc_buffer(tid, args[0]),
            sc::REPLY_SAVE => self.reply_save(tid, pid),
            sc::REPLY_TO => self.reply_to(tid, pid, args[0], words(&args[1..5]), args[5]),
            sc::KILL => self.kill(pid, args[0], args[1]),
            sc::BUDGET_GIVE => self.budget_give(pid, args[0], args[1]),
            sc::DEVICE_MEMORY => self.device_memory(pid, args[0], args[1], args[2]),
            sc::MEMORY_PHYSICAL => self.memory_physical(pid, args[0], args[1], args[2]),
            sc::CAP_DERIVE => self.cap_derive(pid, args[0], args[1], args[2]),
            sc::CAP_REVOKE => self.cap_revoke(pid, args[0]),
            sc::CAP_DELETE => self.cap_delete(pid, args[0]),
            sc::ENDPOINT_CREATE => self.endpoint_create(pid, args[0]),
            sc::MEMORY_CREATE => self.memory_create(pid, args[0]),
            sc::MEMORY_SIZE => self.memory_size(pid, args[0]),
            sc::MAP => self.map_call(pid, args[0], args[1], args[2]),
            sc::UNMAP => self.unmap_call(pid, args[0]),
            sc::PROTECT => self.protect(pid, args[0], args[1], args[2]),
            sc::THREAD_CREATE => self.thread_create(pid, args[0], args[1], args[2]),
            sc::THREAD_EXIT => self.thread_exit(tid, pid, args[0]),
            sc::SET_TLS => self.set_tls(tid, args[0]),
            sc::FUTEX_WAIT => self.futex_wait(tid, pid, args[0], args[1], args[2]),
            sc::SLEEP => {
                if args[0] <= crate::time::ticks() {
                    return_done()
                } else {
                    self.sched().sleep(tid, args[0]);
                    Ok(Flow::Handled)
                }
            }
            sc::FUTEX_WAKE => self.futex_wake_call(pid, args[0], args[1]),
            sc::PROCESS_CREATE => self.process_create(pid, args[0], args[1]),
            sc::PROCESS_MEMORY => self.process_memory(pid, args[0], args[1]),
            sc::PROCESS_MAP => self.process_map(pid, args[0], args[1], args[2], args[3]),
            sc::PROCESS_START => self.process_start(pid, args),
            sc::CLOCK_SET => self.clock_set(pid, args[0], args[1]),
            sc::WAIT => self.wait(tid, pid, args[0], args[1] != 0),
            sc::SET_NAME => self.set_name(pid, args[0], args[1]),
            sc::AUDIT_READ => self.audit_read(tid, pid, args[0], args[1] != 0),
            sc::IRQ_CREATE => self.irq_create(pid, args[0], args[1], args[2]),
            sc::NOTIFICATION_CREATE => self.notification_create(pid),
            sc::SIGNAL => self.signal(pid, args[0]),
            sc::NOTIFICATION_WAIT => self.notification_wait(tid, pid, args[0], args[1]),
            sc::PORTS_CREATE => self.ports_create(pid, args[0], args[1], args[2]),
            sc::IRQ_WAIT => self.irq_wait(tid, pid, args[0]),
            sc::PORT_IN => self.port_in(pid, args[0], args[1], args[2]),
            sc::PORT_OUT => self.port_out(pid, args[0], args[1], args[2], args[3]),
            _ => Err(SysError::InvalidSyscall),
        };
        let (status, values, rotate) = match result {
            Ok(Flow::Done(values)) => (OK, values, false),
            Ok(Flow::Yield) => (OK, [0; 6], true),
            Ok(Flow::Handled) => return false,
            Err(error) => (error as u64, [0; 6], false),
        };
        self.sched().set_result(tid, status, values);
        rotate
    }

    // ---- console and names ----

    fn debug_write(
        &mut self,
        pid: Pid,
        console: u64,
        address: u64,
        length: u64,
    ) -> Result<Flow, SysError> {
        self.lookup(pid, console, ObjectKind::Console, Rights::WRITE)?;
        let mut buffer = [0; sc::DEBUG_WRITE_MAX];
        let buffer = buffer
            .get_mut(..length as usize)
            .ok_or(SysError::InvalidArgument)?;
        self.read_user(pid, address, buffer)?;
        let text = core::str::from_utf8(buffer).map_err(|_| SysError::InvalidArgument)?;
        kprintln!(
            "[{}:{pid}] {}",
            self.processes[&pid].name.as_str(),
            text.trim_end_matches('\n')
        );
        DONE
    }

    /// Prints what an ending process says last, if it can be read: no
    /// capability is needed, as it is one line, once per process.
    fn last_word(&mut self, pid: Pid, address: u64, length: u64) {
        let mut buffer = [0; sc::DEBUG_WRITE_MAX];
        let Some(buffer) = buffer.get_mut(..length as usize) else {
            return;
        };
        if buffer.is_empty() || self.read_user(pid, address, buffer).is_err() {
            return;
        }
        let text = match core::str::from_utf8(buffer) {
            Ok(text) => text,
            // Cut off in the middle of a character: what comes before it.
            Err(error) => core::str::from_utf8(&buffer[..error.valid_up_to()]).unwrap_or(""),
        };
        kprintln!(
            "[{}:{pid}] {}",
            self.processes[&pid].name.as_str(),
            text.trim_end_matches('\n')
        );
    }

    fn set_name(&mut self, pid: Pid, address: u64, length: u64) -> Result<Flow, SysError> {
        let mut buffer = [0; NAME_MAX];
        let buffer = buffer
            .get_mut(..length as usize)
            .ok_or(SysError::InvalidArgument)?;
        self.read_user(pid, address, buffer)?;
        let name = core::str::from_utf8(buffer).map_err(|_| SysError::InvalidArgument)?;
        self.processes.get_mut(&pid).expect("live process").name = Name::new(name);
        DONE
    }

    // ---- messages ----

    fn endpoint(&mut self, id: ObjectId) -> &mut Endpoint {
        match self.objects.get_mut(&id.0) {
            Some(Object::Endpoint(endpoint)) => endpoint,
            _ => unreachable!("capability kind was checked against the object"),
        }
    }

    fn send(&mut self, tid: Tid, pid: Pid, args: [u64; 6], call: bool) -> Result<Flow, SysError> {
        let via = self.lookup(pid, args[0], ObjectKind::Endpoint, Rights::SEND)?;
        if self.endpoint(via.object).orphaned {
            return Err(SysError::PeerGone);
        }
        let (transfer, length) = self.outgoing(tid, pid, args[5])?;
        let message = Message {
            endpoint: via.object,
            badge: via.badge,
            words: words(&args[1..5]),
            transfer,
            length,
        };
        match self.endpoint(via.object).receivers.pop_front() {
            Some(receiver) => {
                self.deliver(tid, receiver, message, call);
                if call { Ok(Flow::Handled) } else { DONE }
            }
            None => {
                self.endpoint(via.object).senders.push_back(tid);
                self.block_on(
                    tid,
                    State::Sending {
                        endpoint: via.object,
                        message,
                        call,
                    },
                );
                Ok(Flow::Handled)
            }
        }
    }

    fn recv(&mut self, tid: Tid, pid: Pid, handle: u64) -> Result<Flow, SysError> {
        let via = self.lookup(pid, handle, ObjectKind::Endpoint, Rights::RECV)?;
        self.drop_pending_reply(tid);
        let endpoint = self.endpoint(via.object);
        if endpoint.senders.is_empty()
            && let Some(badge) = self.pop_closed(via.object)
        {
            return Ok(Flow::Done(super::closed_values(badge)));
        }
        match self.endpoint(via.object).senders.pop_front() {
            Some(sender) => {
                let State::Sending { message, call, .. } =
                    core::mem::replace(&mut self.thread(sender).state, State::Ready)
                else {
                    unreachable!("only sending threads queue as senders");
                };
                if !call {
                    self.wake(sender, OK, [0; 6]);
                }
                self.deliver(sender, tid, message, call);
            }
            None => {
                self.endpoint(via.object).receivers.push_back(tid);
                self.block_on(
                    tid,
                    State::Receiving {
                        endpoint: via.object,
                    },
                );
            }
        }
        // Either the message is already in the caller's saved state, or the
        // caller now waits.
        Ok(Flow::Handled)
    }

    /// Completes a rendezvous: writes the message into the receiver's saved
    /// state and makes it runnable. A caller then waits for the reply.
    fn deliver(&mut self, sender: Tid, receiver: Tid, message: Message, call: bool) {
        let (from, to) = (
            self.threads[&sender].process,
            self.threads[&receiver].process,
        );
        // A capability that went away since the message was sent is not
        // delivered; the refusal is audited.
        let handle = message
            .transfer
            .and_then(|transfer| self.grant(from, transfer, to).ok());
        let info = self.pass_data(sender, receiver, handle, message.length);
        let [a, b, c, d] = message.words;
        self.wake(receiver, OK, [message.badge, a, b, c, d, info]);
        if call {
            self.thread(receiver).reply_to = Some(sender);
            self.block_on(sender, State::AwaitingReply);
        }
        self.audit(from, AuditKind::IpcSend, message.endpoint, a);
        self.audit(to, AuditKind::IpcRecv, message.endpoint, message.badge);
    }

    /// Checks a message description from `tid`: that the capability it
    /// names may be passed on, and that the data it names is there, in
    /// the thread's message buffer. The data stays in the buffer.
    fn outgoing(&mut self, tid: Tid, pid: Pid, description: u64) -> Result<Outgoing, SysError> {
        let (transfer, length) =
            sc::unpack_message(description).ok_or(SysError::InvalidArgument)?;
        let transfer = match transfer {
            Some((cap, rights)) => Some(self.check_transfer(pid, sc::pack_transfer(cap, rights))?),
            None => None,
        };
        if length > 0 {
            let buffer = self.threads[&tid].ipc_buffer;
            if buffer == 0 {
                return Err(SysError::BadAddress);
            }
            self.readable(pid, buffer, length)?;
        }
        Ok((transfer, length))
    }

    /// Copies `length` bytes of message data from `sender`'s buffer to
    /// `receiver`'s and returns the description of what arrived. The
    /// sender's buffer was checked when it sent; if either buffer is not
    /// there now, the receiver is told that data was lost.
    fn pass_data(&mut self, sender: Tid, receiver: Tid, cap: Option<CapId>, length: usize) -> u64 {
        let mut flags = 0;
        let mut arrived = 0;
        if length > 0 {
            let buffer = |thread: &super::Thread| (thread.process, thread.ipc_buffer);
            let (from, to) = (
                buffer(&self.threads[&sender]),
                buffer(&self.threads[&receiver]),
            );
            if from.1 != 0 && to.1 != 0 && self.copy_user(from, to, length).is_ok() {
                arrived = length;
            } else {
                flags |= sc::TRUNCATED;
            }
        }
        sc::pack_received(cap, flags, arrived)
    }

    /// Answers `caller` from thread `tid` of `pid`.
    fn answer(
        &mut self,
        (tid, pid): (Tid, Pid),
        caller: Tid,
        words: [u64; 4],
        transfer: Option<(CapId, Rights)>,
        length: usize,
    ) {
        let to = self.threads[&caller].process;
        let handle = transfer.and_then(|transfer| self.grant(pid, transfer, to).ok());
        let info = self.pass_data(tid, caller, handle, length);
        let [a, b, c, d] = words;
        self.wake(caller, OK, [0, a, b, c, d, info]);
        self.audit(pid, AuditKind::IpcSend, ObjectId::NONE, a);
        self.audit(to, AuditKind::IpcRecv, ObjectId::NONE, 0);
    }

    fn reply(
        &mut self,
        tid: Tid,
        pid: Pid,
        words: [u64; 4],
        description: u64,
    ) -> Result<Flow, SysError> {
        if self.thread(tid).reply_to.is_none() {
            return Err(SysError::InvalidArgument);
        }
        let (transfer, length) = self.outgoing(tid, pid, description)?;
        let caller = self.thread(tid).reply_to.take().expect("checked above");
        self.answer((tid, pid), caller, words, transfer, length);
        DONE
    }

    fn set_ipc_buffer(&mut self, tid: Tid, address: u64) -> Result<Flow, SysError> {
        if !address.is_multiple_of(arch::PAGE_SIZE) || address >= arch::USER_END {
            return Err(SysError::BadAddress);
        }
        self.thread(tid).ipc_buffer = address;
        DONE
    }

    fn reply_save(&mut self, tid: Tid, pid: Pid) -> Result<Flow, SysError> {
        let caller = self.thread(tid).reply_to.ok_or(SysError::InvalidArgument)?;
        let object = self.add_object(Object::Reply(Some(caller)));
        // On failure the reply object is collected, which releases the
        // caller: the call cannot be answered.
        self.thread(tid).reply_to = None;
        let handle = self.insert_root(pid, object, Rights::SEND | Rights::GRANT)?;
        done(handle.to_raw())
    }

    fn reply_to(
        &mut self,
        tid: Tid,
        pid: Pid,
        handle: u64,
        words: [u64; 4],
        description: u64,
    ) -> Result<Flow, SysError> {
        let cap = self.lookup(pid, handle, ObjectKind::Reply, Rights::SEND)?;
        let (transfer, length) = self.outgoing(tid, pid, description)?;
        let caller = match self.objects.get_mut(&cap.object.0) {
            Some(Object::Reply(caller)) => caller.take(),
            _ => unreachable!("capability kind was checked against the object"),
        };
        if let Some(caller) = caller {
            self.answer((tid, pid), caller, words, transfer, length);
        }
        let id = CapId::from_raw(handle).expect("looked up above");
        if let Ok(removed) = self.caps.delete(pid, id) {
            self.after_removal(vec![removed]);
        }
        if caller.is_some() {
            DONE
        } else {
            Err(SysError::PeerGone)
        }
    }

    fn clock_set(&mut self, pid: Pid, clock: u64, now: u64) -> Result<Flow, SysError> {
        self.lookup(pid, clock, ObjectKind::Clock, Rights::WRITE)?;
        // Kept as the time at tick 0: programs add the ticks themselves.
        let since_boot = crate::time::ticks() / crate::time::TICK_HZ as u64;
        self.boot_time = now.saturating_sub(since_boot);
        self.update_info();
        DONE
    }

    fn budget_give(&mut self, pid: Pid, handle: u64, frames: u64) -> Result<Flow, SysError> {
        let cap = self.lookup(pid, handle, ObjectKind::Task, Rights::WRITE)?;
        let Some(&Object::Process(target)) = self.objects.get(&cap.object.0) else {
            unreachable!("capability kind was checked against the object");
        };
        if self.processes[&target].exit.is_some() {
            return Err(SysError::PeerGone);
        }
        let giver = self.processes.get_mut(&pid).expect("live process");
        if giver.budget < frames {
            return Err(SysError::OutOfMemory);
        }
        giver.budget -= frames;
        self.processes
            .get_mut(&target)
            .expect("checked above")
            .budget += frames;
        DONE
    }

    fn kill(&mut self, pid: Pid, handle: u64, code: u64) -> Result<Flow, SysError> {
        let cap = self.lookup(pid, handle, ObjectKind::Task, Rights::WRITE)?;
        let Some(&Object::Process(target)) = self.objects.get(&cap.object.0) else {
            unreachable!("capability kind was checked against the object");
        };
        if self.processes[&target].exit.is_none() {
            self.terminate(target, super::Exit::Killed(code), false);
        }
        if target == pid {
            Ok(Flow::Handled)
        } else {
            DONE
        }
    }

    // ---- capabilities ----

    fn cap_derive(
        &mut self,
        pid: Pid,
        handle: u64,
        rights: u64,
        badge: u64,
    ) -> Result<Flow, SysError> {
        let id = CapId::from_raw(handle).ok_or(SysError::InvalidCap)?;
        let rights = u32::try_from(rights)
            .ok()
            .filter(|bits| Rights::from_bits_truncate(*bits).bits() == *bits)
            .map(Rights::from_bits_truncate)
            .ok_or(SysError::InvalidArgument)?;
        let object = self
            .caps
            .get(pid, id)
            .map_or(ObjectId::NONE, |cap| cap.object);
        match self.caps.derive(pid, id, rights, badge) {
            Ok(new) => {
                self.audit(pid, AuditKind::CapDerive, object, rights.bits() as u64);
                done(new.to_raw())
            }
            Err(error) => {
                self.audit(pid, AuditKind::CapDenied, object, rights.bits() as u64);
                Err(cap_error(error))
            }
        }
    }

    fn cap_revoke(&mut self, pid: Pid, handle: u64) -> Result<Flow, SysError> {
        let id = CapId::from_raw(handle).ok_or(SysError::InvalidCap)?;
        let mut removed = Vec::new();
        let count = self
            .caps
            .revoke(pid, id, |r| removed.push(r))
            .map_err(cap_error)?;
        let object = self
            .caps
            .get(pid, id)
            .map_or(ObjectId::NONE, |cap| cap.object);
        self.after_removal(removed);
        self.audit(pid, AuditKind::CapRevoke, object, count as u64);
        done(count as u64)
    }

    fn cap_delete(&mut self, pid: Pid, handle: u64) -> Result<Flow, SysError> {
        let id = CapId::from_raw(handle).ok_or(SysError::InvalidCap)?;
        let removed = self.caps.delete(pid, id).map_err(cap_error)?;
        self.after_removal(vec![removed]);
        DONE
    }

    // ---- objects ----

    fn endpoint_create(&mut self, pid: Pid, flags: u64) -> Result<Flow, SysError> {
        if flags & !sc::WATCH_BADGES != 0 {
            return Err(SysError::InvalidArgument);
        }
        let object = self.create_endpoint(pid, flags & sc::WATCH_BADGES != 0)?;
        let handle = self.insert_root(pid, object, Rights::SEND | Rights::RECV | Rights::GRANT)?;
        done(handle.to_raw())
    }

    fn memory_create(&mut self, pid: Pid, pages: u64) -> Result<Flow, SysError> {
        let object = self.create_memory(pid, pages)?;
        let handle = self.insert_root(pid, object, Rights::READ | Rights::WRITE | Rights::GRANT)?;
        done(handle.to_raw())
    }

    fn memory_size(&mut self, pid: Pid, handle: u64) -> Result<Flow, SysError> {
        let cap = self.lookup(pid, handle, ObjectKind::Memory, Rights::NONE)?;
        done(self.memory(cap.object).frames.len() as u64)
    }

    /// What a mapping call asks for, checked: the memory capability of
    /// `pid` with the rights the flags need, and the flags.
    fn mappable(
        &mut self,
        pid: Pid,
        handle: u64,
        flags: u64,
    ) -> Result<(jarvis_abi::Capability, MapFlags), SysError> {
        let writable = flags & sc::MAP_WRITE != 0;
        let executable = flags & sc::MAP_EXECUTE != 0;
        let known = sc::MAP_WRITE | sc::MAP_EXECUTE | sc::MAP_WRITE_COMBINE | sc::MAP_CACHED;
        let caching = flags & (sc::MAP_WRITE_COMBINE | sc::MAP_CACHED);
        if flags & !known != 0
            || (writable && executable)
            || caching == sc::MAP_WRITE_COMBINE | sc::MAP_CACHED
        {
            return Err(SysError::InvalidArgument);
        }
        let rights = if writable {
            Rights::READ | Rights::WRITE
        } else {
            Rights::READ
        };
        let cap = self.lookup(pid, handle, ObjectKind::Memory, rights)?;
        if executable && !self.processes[&pid].code {
            self.audit(pid, AuditKind::CapDenied, cap.object, sc::MAP_EXECUTE);
            return Err(SysError::Denied);
        }
        let flags = MapFlags {
            writable,
            executable,
            user: true,
            device: false,
            // Only counts for device memory (see `System::map`).
            write_combining: flags & sc::MAP_WRITE_COMBINE != 0,
            cached: flags & sc::MAP_CACHED != 0,
        };
        Ok((cap, flags))
    }

    fn map_call(
        &mut self,
        pid: Pid,
        handle: u64,
        address: u64,
        flags: u64,
    ) -> Result<Flow, SysError> {
        let (cap, flags) = self.mappable(pid, handle, flags)?;
        self.map(pid, cap.object, address, flags, CapId::from_raw(handle))?;
        DONE
    }

    /// Changes what `pages` pages at `address`, all in one mapping of
    /// `pid`, allow. See `syscall::PROTECT`.
    fn protect(
        &mut self,
        pid: Pid,
        address: u64,
        pages: u64,
        flags: u64,
    ) -> Result<Flow, SysError> {
        let writable = flags & sc::MAP_WRITE != 0;
        let executable = flags & sc::MAP_EXECUTE != 0;
        if flags & !(sc::MAP_WRITE | sc::MAP_EXECUTE) != 0
            || (writable && executable)
            || pages == 0
            || !address.is_multiple_of(PAGE_SIZE)
        {
            return Err(SysError::InvalidArgument);
        }
        let end = pages
            .checked_mul(PAGE_SIZE)
            .and_then(|length| address.checked_add(length))
            .ok_or(SysError::BadAddress)?;
        let process = &self.processes[&pid];
        let index = process
            .mappings
            .iter()
            .position(|m| m.start <= address && end <= m.start + m.pages * PAGE_SIZE)
            .ok_or(SysError::BadAddress)?;
        let mapping = &process.mappings[index];
        let object = mapping.object;
        if writable && !mapping.writer {
            self.audit(pid, AuditKind::CapDenied, object, sc::MAP_WRITE);
            return Err(SysError::Denied);
        }
        if executable {
            let memory = self.memory(object);
            // The permission, and no other mapping that could write what
            // this one runs.
            if !process.code || memory.device || memory.writers > mapping.writer as u32 {
                self.audit(pid, AuditKind::CapDenied, object, sc::MAP_EXECUTE);
                return Err(SysError::Denied);
            }
        }
        let made_code = executable && mapping.writer;
        let became_runner = executable && !mapping.runner;
        let first = (address - mapping.start) / PAGE_SIZE;
        let process = self.processes.get_mut(&pid).expect("live process");
        let mapping = &mut process.mappings[index];
        if mapping.protection.is_empty() {
            let mut protection = Vec::new();
            protection
                .try_reserve_exact(mapping.pages as usize)
                .map_err(|_| SysError::OutOfMemory)?;
            let bits = |flags: MapFlags| {
                (flags.writable as u8 * super::PAGE_WRITE)
                    | (flags.executable as u8 * super::PAGE_EXECUTE)
            };
            protection.resize(mapping.pages as usize, bits(mapping.flags));
            mapping.protection = protection;
        }
        let bits = (writable as u8 * super::PAGE_WRITE) | (executable as u8 * super::PAGE_EXECUTE);
        mapping.protection[first as usize..(first + pages) as usize].fill(bits);
        mapping.runner |= executable;
        let space = process
            .space
            .as_ref()
            .expect("live process has an address space");
        for page in 0..pages {
            // SAFETY: only the permissions of the process's own page change.
            unsafe { space.protect_page(address + page * PAGE_SIZE, writable, executable) };
        }
        if became_runner {
            self.memory_mut(object).runners += 1;
        }
        // No processor may keep writing or running with the old ones.
        self.flush_process(pid);
        if made_code {
            self.audit(pid, AuditKind::CodeMade, object, address);
        }
        DONE
    }

    fn unmap_call(&mut self, pid: Pid, address: u64) -> Result<Flow, SysError> {
        let index = self.processes[&pid]
            .mappings
            .iter()
            .position(|m| m.start == address)
            .ok_or(SysError::InvalidArgument)?;
        self.unmap(pid, index);
        DONE
    }

    // ---- threads ----

    fn thread_create(
        &mut self,
        pid: Pid,
        entry: u64,
        stack_top: u64,
        arg: u64,
    ) -> Result<Flow, SysError> {
        // A non-canonical address would make the return to user mode
        // itself fault, in the kernel.
        if entry >= arch::USER_END || !(16..=arch::USER_END).contains(&stack_top) {
            return Err(SysError::BadAddress);
        }
        let tid = self.add_thread(pid, Context::user(entry, stack_top, [arg, 0, 0, 0, 0]))?;
        done(tid as u64)
    }

    fn thread_exit(&mut self, tid: Tid, pid: Pid, clear: u64) -> Result<Flow, SysError> {
        self.remove_thread(tid);
        // Only now is the thread's stack no longer in use, so this is the
        // moment a joining thread may reuse it.
        if clear != 0
            && let Ok((_, key)) = self.user_u32(pid, clear, Some(0))
        {
            self.sched().futex_wake(key, u64::MAX);
        }
        if self.processes[&pid].threads == 0 {
            self.terminate(pid, Exit::Code(0), false);
        }
        Ok(Flow::Handled)
    }

    fn set_tls(&mut self, tid: Tid, address: u64) -> Result<Flow, SysError> {
        if address >= arch::USER_END {
            return Err(SysError::BadAddress);
        }
        self.sched().set_thread_pointer(tid, address);
        arch::set_thread_pointer(address);
        DONE
    }

    fn futex_wait(
        &mut self,
        tid: Tid,
        pid: Pid,
        address: u64,
        expected: u64,
        deadline: u64,
    ) -> Result<Flow, SysError> {
        let expected = u32::try_from(expected).map_err(|_| SysError::InvalidArgument)?;
        // Makes sure the page is there; the key is its physical address.
        let (_, key) = self.user_u32(pid, address, None)?;
        let thread = self.sched().record(tid);
        self.sched()
            .futex_wait(&thread, key, (deadline != 0).then_some(deadline), || {
                // Read again under the bucket's lock. The page stays: it is
                // only unmapped under the system lock, which this holds.
                // SAFETY: a user page, in the direct map; 4-aligned.
                let value = unsafe { mm::phys_to_virt(key).cast::<u32>().read_volatile() };
                if value != expected {
                    Err(SysError::TryAgain)
                } else if deadline != 0 && deadline <= crate::time::ticks() {
                    Err(SysError::TimedOut)
                } else {
                    Ok(())
                }
            })?;
        Ok(Flow::Handled)
    }

    fn futex_wake_call(&mut self, pid: Pid, address: u64, count: u64) -> Result<Flow, SysError> {
        let (_, key) = self.user_u32(pid, address, None)?;
        done(self.sched().futex_wake(key, count))
    }

    // ---- processes ----

    /// The process `handle` names for `pid`, if it runs and has not been
    /// started: the state in which its holder may still shape it.
    fn unstarted(&mut self, pid: Pid, handle: u64) -> Result<Pid, SysError> {
        let cap = self.lookup(pid, handle, ObjectKind::Task, Rights::WRITE)?;
        let Some(&Object::Process(target)) = self.objects.get(&cap.object.0) else {
            unreachable!("capability kind was checked against the object");
        };
        let process = &self.processes[&target];
        if process.exit.is_some() {
            return Err(SysError::PeerGone);
        }
        if process.started {
            return Err(SysError::InvalidArgument);
        }
        Ok(target)
    }

    fn process_create(&mut self, pid: Pid, budget: u64, flags: u64) -> Result<Flow, SysError> {
        if flags & !sc::PROCESS_CODE != 0 {
            return Err(SysError::InvalidArgument);
        }
        // Only a process that may make code can give the permission.
        let code = flags & sc::PROCESS_CODE != 0;
        if code && !self.processes[&pid].code {
            self.audit(pid, AuditKind::CapDenied, ObjectId::NONE, sc::PROCESS_CODE);
            return Err(SysError::Denied);
        }
        // Room for the handle the caller gets back.
        if self.caps.count(pid) >= CAPS_PER_PROCESS {
            return Err(SysError::CapSpaceFull);
        }
        let parent = self.processes.get_mut(&pid).expect("live process");
        if budget > parent.budget {
            return Err(SysError::OutOfMemory);
        }
        parent.budget -= budget;
        let child = match self.create_process(Name::new("child"), Some(pid), budget, code) {
            Ok(child) => child,
            Err(error) => {
                self.processes.get_mut(&pid).expect("live process").budget += budget;
                return Err(error);
            }
        };
        // If the handle cannot be made, the process is collected, which
        // ends it and returns its budget.
        let object = self.processes[&child].object;
        let handle = self.insert_root(pid, object, Rights::READ | Rights::WRITE | Rights::GRANT)?;
        done(handle.to_raw())
    }

    fn process_memory(&mut self, pid: Pid, process: u64, pages: u64) -> Result<Flow, SysError> {
        let target = self.unstarted(pid, process)?;
        if self.caps.count(pid) >= CAPS_PER_PROCESS {
            return Err(SysError::CapSpaceFull);
        }
        let object = self.create_memory(target, pages)?;
        let handle = self.insert_root(pid, object, Rights::READ | Rights::WRITE | Rights::GRANT)?;
        done(handle.to_raw())
    }

    fn process_map(
        &mut self,
        pid: Pid,
        process: u64,
        memory: u64,
        address: u64,
        flags: u64,
    ) -> Result<Flow, SysError> {
        let target = self.unstarted(pid, process)?;
        let (cap, flags) = self.mappable(pid, memory, flags)?;
        // Not tied to the caller's capability: the memory is the new
        // process's own from here on.
        self.map(target, cap.object, address, flags, None)?;
        DONE
    }

    fn process_start(&mut self, pid: Pid, args: [u64; 6]) -> Result<Flow, SysError> {
        let [process, entry, stack_top, arg, first, second] = args;
        let target = self.unstarted(pid, process)?;
        // As for any thread: see `thread_create`.
        if entry >= arch::USER_END || !(16..=arch::USER_END).contains(&stack_top) {
            return Err(SysError::BadAddress);
        }
        let mut transfers = [None; 2];
        for (slot, raw) in transfers.iter_mut().zip([first, second]) {
            if raw != NO_CAP {
                *slot = Some(self.check_transfer(pid, raw)?);
            }
        }
        // The process gets its capabilities and its thread, or nothing:
        // one left holding capabilities without ever running could keep
        // objects alive for good, itself among them.
        let mut handles = [NO_CAP; 2];
        let started = (|| {
            for (handle, transfer) in handles.iter_mut().zip(transfers) {
                if let Some(transfer) = transfer {
                    *handle = self.grant(pid, transfer, target)?.to_raw();
                }
            }
            let args = [arg, handles[0], handles[1], NO_CAP, NO_CAP];
            self.add_thread(target, Context::user(entry, stack_top, args))
        })();
        if let Err(error) = started {
            let removed: Vec<_> = handles
                .into_iter()
                .filter_map(CapId::from_raw)
                .filter_map(|id| self.caps.delete(target, id).ok())
                .collect();
            self.after_removal(removed);
            return Err(error);
        }
        self.processes
            .get_mut(&target)
            .expect("checked above")
            .started = true;
        self.audit(target, AuditKind::TaskSpawn, ObjectId::NONE, 0);
        DONE
    }

    fn wait(&mut self, tid: Tid, pid: Pid, handle: u64, poll: bool) -> Result<Flow, SysError> {
        let cap = self.lookup(pid, handle, ObjectKind::Task, Rights::READ)?;
        let Some(Object::Process(target)) = self.objects.get(&cap.object.0) else {
            unreachable!("capability kind was checked against the object");
        };
        let process = self
            .processes
            .get_mut(target)
            .expect("a process lives while capabilities name it");
        match process.exit {
            Some(exit) => Ok(Flow::Done(exit.wait_result())),
            None if poll => Err(SysError::TryAgain),
            None => {
                process.waiters.push(tid);
                self.block_on(tid, State::WaitProcess);
                Ok(Flow::Handled)
            }
        }
    }

    // ---- notifications ----

    fn notification_create(&mut self, pid: Pid) -> Result<Flow, SysError> {
        self.charge_small(pid)?;
        let object = self.add_object(Object::Notification(Notification {
            charged_to: Some(pid),
            ..Notification::default()
        }));
        let handle = self.insert_root(pid, object, Rights::SEND | Rights::RECV | Rights::GRANT)?;
        done(handle.to_raw())
    }

    fn notification(&mut self, id: ObjectId) -> &mut Notification {
        match self.objects.get_mut(&id.0) {
            Some(Object::Notification(notification)) => notification,
            _ => unreachable!("capability kind was checked against the object"),
        }
    }

    fn signal(&mut self, pid: Pid, handle: u64) -> Result<Flow, SysError> {
        let cap = self.lookup(pid, handle, ObjectKind::Notification, Rights::SEND)?;
        let bits = if cap.badge == 0 { 1 } else { cap.badge };
        let notification = self.notification(cap.object);
        match notification.waiter.take() {
            Some(waiter) => {
                let bits = core::mem::take(&mut notification.bits) | bits;
                if let Some(deadline) = notification.deadline.take() {
                    self.timed_waits.remove(&(deadline, cap.object.0));
                }
                self.wake(waiter, OK, [bits, 0, 0, 0, 0, 0]);
            }
            None => notification.bits |= bits,
        }
        DONE
    }

    fn notification_wait(
        &mut self,
        tid: Tid,
        pid: Pid,
        handle: u64,
        deadline: u64,
    ) -> Result<Flow, SysError> {
        let cap = self.lookup(pid, handle, ObjectKind::Notification, Rights::RECV)?;
        let notification = self.notification(cap.object);
        if notification.bits != 0 {
            return done(core::mem::take(&mut notification.bits));
        }
        if notification.waiter.is_some() {
            return Err(SysError::InvalidArgument);
        }
        if deadline != 0 {
            if deadline <= crate::time::ticks() {
                return Err(SysError::TimedOut);
            }
            notification.deadline = Some(deadline);
            self.timed_waits.insert((deadline, cap.object.0));
        }
        let notification = self.notification(cap.object);
        notification.waiter = Some(tid);
        self.block_on(tid, State::WaitNotification);
        Ok(Flow::Handled)
    }

    // ---- audit ----

    fn audit_read(
        &mut self,
        tid: Tid,
        pid: Pid,
        handle: u64,
        wait: bool,
    ) -> Result<Flow, SysError> {
        self.lookup(pid, handle, ObjectKind::AuditStream, Rights::OBSERVE)?;
        if let Some(event) = self.audit.pop() {
            return Ok(Flow::Done(super::audit_values(event)));
        }
        if !wait {
            return Err(SysError::TryAgain);
        }
        if self.audit_reader.is_some() {
            return Err(SysError::InvalidArgument);
        }
        self.audit_reader = Some(tid);
        self.block_on(tid, State::WaitAudit);
        Ok(Flow::Handled)
    }

    // ---- devices ----

    fn irq_create(
        &mut self,
        pid: Pid,
        control: u64,
        line: u64,
        flags: u64,
    ) -> Result<Flow, SysError> {
        let cap = self.lookup(pid, control, ObjectKind::IrqControl, Rights::GRANT)?;
        let line = u8::try_from(line)
            .ok()
            .filter(|&line| arch::irq_line_assignable(line))
            .ok_or(SysError::InvalidArgument)?;
        if flags & !sc::IRQ_LEVEL != 0 {
            return Err(SysError::InvalidArgument);
        }
        if flags & sc::IRQ_LEVEL != 0 {
            arch::irq_set_level(line);
        }
        // A line may be shared (PCI devices often are): each of its
        // interrupt objects sees every interrupt on it, and each driver
        // checks whether it was its device's.
        let object = self.add_object(Object::Irq(Irq {
            line,
            pending: false,
            waiter: None,
        }));
        self.carve(
            pid,
            control,
            cap.object,
            object,
            Rights::READ | Rights::GRANT,
        )
    }

    fn ports_create(
        &mut self,
        pid: Pid,
        handle: u64,
        first: u64,
        count: u64,
    ) -> Result<Flow, SysError> {
        let cap = self.lookup(pid, handle, ObjectKind::IoPorts, Rights::GRANT)?;
        let Some(&Object::IoPorts {
            base,
            count: available,
        }) = self.objects.get(&cap.object.0)
        else {
            unreachable!("capability kind was checked against the object");
        };
        let end = first.checked_add(count).ok_or(SysError::InvalidArgument)?;
        if count == 0 || first < base as u64 || end > base as u64 + available as u64 {
            return Err(SysError::InvalidArgument);
        }
        let object = self.add_object(Object::IoPorts {
            base: first as u16,
            count: count as u32,
        });
        self.carve(pid, handle, cap.object, object, cap.rights)
    }

    /// Gives `pid` a capability for `object`, which was carved out of the
    /// one `source` names and is revoked with it.
    fn carve(
        &mut self,
        pid: Pid,
        source: u64,
        from: ObjectId,
        object: ObjectId,
        rights: Rights,
    ) -> Result<Flow, SysError> {
        let source = CapId::from_raw(source).expect("looked up above");
        let kind = self.objects[&object.0].kind();
        match self.caps.derive_object(pid, source, object, kind, rights) {
            Ok(handle) => {
                self.audit(pid, AuditKind::CapDerive, from, rights.bits() as u64);
                done(handle.to_raw())
            }
            Err(error) => {
                self.objects.remove(&object.0);
                Err(cap_error(error))
            }
        }
    }

    fn device_memory(
        &mut self,
        pid: Pid,
        authority: u64,
        base: u64,
        pages: u64,
    ) -> Result<Flow, SysError> {
        self.lookup(pid, authority, ObjectKind::DeviceAuthority, Rights::WRITE)?;
        let length = pages
            .checked_mul(arch::PAGE_SIZE)
            .filter(|&length| length > 0 && pages <= 1 << 20)
            .ok_or(SysError::InvalidArgument)?;
        if !base.is_multiple_of(arch::PAGE_SIZE) || !arch::is_device_range(base, length) {
            self.audit(pid, AuditKind::CapDenied, ObjectId::NONE, base);
            return Err(SysError::Denied);
        }
        let mut frames = Vec::new();
        frames
            .try_reserve_exact(pages as usize)
            .map_err(|_| SysError::OutOfMemory)?;
        frames.extend((0..pages).map(|page| base + page * arch::PAGE_SIZE));
        let object = self.add_object(Object::Memory(super::Memory {
            frames,
            charged_to: None,
            mappings: 0,
            writers: 0,
            runners: 0,
            device: true,
        }));
        let handle = self.insert_root(pid, object, Rights::READ | Rights::WRITE | Rights::GRANT)?;
        done(handle.to_raw())
    }

    fn memory_physical(
        &mut self,
        pid: Pid,
        authority: u64,
        memory: u64,
        page: u64,
    ) -> Result<Flow, SysError> {
        self.lookup(pid, authority, ObjectKind::DeviceAuthority, Rights::READ)?;
        let cap = self.lookup(pid, memory, ObjectKind::Memory, Rights::READ)?;
        // A device reaches the page by its physical address: it needs one.
        let frame = self.populate(cap.object, page as usize)?;
        done(frame)
    }

    fn irq_wait(&mut self, tid: Tid, pid: Pid, handle: u64) -> Result<Flow, SysError> {
        let cap = self.lookup(pid, handle, ObjectKind::Irq, Rights::READ)?;
        let Some(Object::Irq(irq)) = self.objects.get_mut(&cap.object.0) else {
            unreachable!("capability kind was checked against the object");
        };
        if irq.waiter.is_some() {
            return Err(SysError::InvalidArgument);
        }
        if irq.pending {
            // The line stays masked while the driver handles this one.
            irq.pending = false;
            return DONE;
        }
        irq.waiter = Some(tid);
        arch::irq_unmask(irq.line);
        self.block_on(tid, State::WaitIrq);
        Ok(Flow::Handled)
    }

    /// Checks that `pid` may access `width` bytes at `port` with `rights`.
    fn port_access(
        &mut self,
        pid: Pid,
        handle: u64,
        port: u64,
        width: u64,
        rights: Rights,
    ) -> Result<(u16, u8), SysError> {
        let cap = self.lookup(pid, handle, ObjectKind::IoPorts, rights)?;
        let Some(&Object::IoPorts { base, count }) = self.objects.get(&cap.object.0) else {
            unreachable!("capability kind was checked against the object");
        };
        if !matches!(width, 1 | 2 | 4) {
            return Err(SysError::InvalidArgument);
        }
        let outside = port < base as u64 || port + width > base as u64 + count as u64;
        if outside || arch::port_reserved(port as u16, width as u8) {
            self.audit(pid, AuditKind::CapDenied, cap.object, port);
            return Err(SysError::Denied);
        }
        Ok((port as u16, width as u8))
    }

    fn port_in(&mut self, pid: Pid, handle: u64, port: u64, width: u64) -> Result<Flow, SysError> {
        let (port, width) = self.port_access(pid, handle, port, width, Rights::READ)?;
        // SAFETY: the process holds a capability for the port.
        let value = unsafe { arch::port_read(port, width) }.ok_or(SysError::InvalidArgument)?;
        done(value as u64)
    }

    fn port_out(
        &mut self,
        pid: Pid,
        handle: u64,
        port: u64,
        width: u64,
        value: u64,
    ) -> Result<Flow, SysError> {
        let (port, width) = self.port_access(pid, handle, port, width, Rights::WRITE)?;
        // SAFETY: the process holds a capability for the port.
        if unsafe { arch::port_write(port, width, value as u32) } {
            DONE
        } else {
            Err(SysError::InvalidArgument)
        }
    }
}

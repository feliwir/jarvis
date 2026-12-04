//! Runtime for native userspace programs.
//!
//! A program defines `_start`, which the kernel calls with an argument and
//! up to four capability handles, and uses the functions here to talk to
//! the kernel. See [`jarvis_abi::syscall`] for what each call does.
#![no_std]

pub mod file;
#[cfg(all(feature = "heap", target_os = "none"))]
pub mod heap;
mod loader;
pub mod process;
pub mod server;
pub mod shared;
pub mod watch;

pub use loader::{interpreter, spawn, spawn_linked, spawn_with_code};

use core::fmt;

pub use jarvis_abi::boot::{self, BootTable};
pub use jarvis_abi::info::{self, SystemInfo};
pub use jarvis_abi::syscall::{self, SysError};
use jarvis_abi::syscall::{MESSAGE_DATA_MAX, MESSAGE_WORDS, NO_CAP};
pub use jarvis_abi::{AuditEvent, AuditKind, CapId, ObjectId, ObjectKind, Rights, TaskId};

/// Makes a system call: number and six arguments in, status and six values
/// out.
#[cfg(target_arch = "x86_64")]
pub fn raw_syscall(number: u64, args: [u64; 6]) -> (u64, [u64; 6]) {
    let status;
    let mut values = args;
    // SAFETY: the kernel treats every argument as untrusted, touches only
    // these registers (and `rcx` and `r11`, which `syscall` itself uses),
    // and does not use the caller's stack.
    unsafe {
        core::arch::asm!(
            "syscall",
            inlateout("rax") number => status,
            inlateout("rdi") values[0],
            inlateout("rsi") values[1],
            inlateout("rdx") values[2],
            inlateout("r10") values[3],
            inlateout("r8") values[4],
            inlateout("r9") values[5],
            lateout("rcx") _,
            lateout("r11") _,
            options(nostack),
        );
    }
    (status, values)
}

fn call(number: u64, args: [u64; 6]) -> Result<[u64; 6], SysError> {
    let (status, values) = raw_syscall(number, args);
    SysError::check(status).map(|()| values)
}

fn handle(raw: u64) -> CapId {
    CapId::from_raw(raw).expect("the kernel returns valid handles")
}

fn transfer(pass: Option<(CapId, Rights)>) -> u64 {
    pass.map_or(NO_CAP, |(cap, rights)| syscall::pack_transfer(cap, rights))
}

// ---- console and control ----

/// Writes to the kernel debug console. At most
/// [`syscall::DEBUG_WRITE_MAX`] bytes of UTF-8.
pub fn debug_write(console: CapId, text: &str) -> Result<(), SysError> {
    call(
        syscall::DEBUG_WRITE,
        [
            console.to_raw(),
            text.as_ptr() as u64,
            text.len() as u64,
            0,
            0,
            0,
        ],
    )
    .map(drop)
}

pub fn yield_now() {
    let _ = call(syscall::YIELD, [0; 6]);
}

/// Ends the process.
pub fn exit(code: u64) -> ! {
    exit_saying(code, "")
}

/// Ends the process; the kernel prints `last_word` (at most
/// [`syscall::DEBUG_WRITE_MAX`] bytes, cut off after) on its debug
/// console with the process's name. No console capability is needed.
pub fn exit_saying(code: u64, last_word: &str) -> ! {
    let length = last_word.len().min(syscall::DEBUG_WRITE_MAX);
    loop {
        let _ = call(
            syscall::EXIT,
            [code, last_word.as_ptr() as u64, length as u64, 0, 0, 0],
        );
    }
}

pub fn set_name(name: &str) -> Result<(), SysError> {
    call(
        syscall::SET_NAME,
        [name.as_ptr() as u64, name.len() as u64, 0, 0, 0, 0],
    )
    .map(drop)
}

// ---- messages ----

#[derive(Debug, PartialEq, Eq)]
pub struct Received {
    /// Identifies which capability the sender used; set by whoever handed
    /// it out, not by the sender. Always 0 for replies.
    pub badge: u64,
    pub words: [u64; MESSAGE_WORDS],
    pub cap: Option<CapId>,
    /// Data bytes now at the start of the receiving thread's message
    /// buffer.
    pub length: usize,
    /// Not a message: the kernel reports that the last capability with
    /// this badge is gone (endpoints created with
    /// [`syscall::WATCH_BADGES`]).
    pub closed: bool,
    /// The message had data, but this thread has no message buffer.
    pub truncated: bool,
}

impl Received {
    fn from_values([badge, a, b, c, d, info]: [u64; 6]) -> Self {
        let (cap, flags, length) = syscall::unpack_received(info);
        Self {
            badge,
            words: [a, b, c, d],
            cap,
            length,
            closed: flags & syscall::CLOSED != 0,
            truncated: flags & syscall::TRUNCATED != 0,
        }
    }
}

fn describe(pass: Option<(CapId, Rights)>, length: usize) -> Result<u64, SysError> {
    syscall::pack_message(pass, length).ok_or(SysError::InvalidArgument)
}

/// A thread's message buffer: the page message data is sent from and
/// received into. Each thread that exchanges data installs its own; the
/// type cannot leave the thread.
pub struct MessageBuffer {
    address: u64,
    _not_send: core::marker::PhantomData<*mut u8>,
}

impl MessageBuffer {
    /// Maps a fresh page at `address` (page-aligned, free) and makes it the
    /// calling thread's message buffer.
    pub fn install(address: u64) -> Result<Self, SysError> {
        let page = memory_create(1)?;
        map(page, address, syscall::MAP_WRITE)?;
        call(syscall::SET_IPC_BUFFER, [address, 0, 0, 0, 0, 0])?;
        Ok(Self {
            address,
            _not_send: core::marker::PhantomData,
        })
    }

    pub fn data(&self) -> &[u8; MESSAGE_DATA_MAX] {
        // SAFETY: the page is mapped for as long as `self` lives (its
        // memory capability is never deleted) and only this thread uses it.
        unsafe { &*(self.address as *const [u8; MESSAGE_DATA_MAX]) }
    }

    pub fn data_mut(&mut self) -> &mut [u8; MESSAGE_DATA_MAX] {
        // SAFETY: as in `data`; `&mut self` makes the access exclusive.
        unsafe { &mut *(self.address as *mut [u8; MESSAGE_DATA_MAX]) }
    }

    /// Copies `bytes` to the start of the buffer, for a message of that
    /// length. Fails if they do not fit.
    pub fn put(&mut self, bytes: &[u8]) -> Result<usize, SysError> {
        self.data_mut()
            .get_mut(..bytes.len())
            .ok_or(SysError::InvalidArgument)?
            .copy_from_slice(bytes);
        Ok(bytes.len())
    }

    /// [`send`] with the first `length` bytes of the buffer as data.
    pub fn send(
        &mut self,
        endpoint: CapId,
        words: [u64; MESSAGE_WORDS],
        pass: Option<(CapId, Rights)>,
        length: usize,
    ) -> Result<(), SysError> {
        let [a, b, c, d] = words;
        let info = describe(pass, length)?;
        call(syscall::SEND, [endpoint.to_raw(), a, b, c, d, info]).map(drop)
    }

    /// [`recv`]; data arrives in the buffer.
    pub fn recv(&mut self, endpoint: CapId) -> Result<Received, SysError> {
        recv(endpoint)
    }

    /// [`call_endpoint`] with data both ways.
    pub fn call(
        &mut self,
        endpoint: CapId,
        words: [u64; MESSAGE_WORDS],
        pass: Option<(CapId, Rights)>,
        length: usize,
    ) -> Result<Received, SysError> {
        let [a, b, c, d] = words;
        let info = describe(pass, length)?;
        call(syscall::CALL, [endpoint.to_raw(), a, b, c, d, info]).map(Received::from_values)
    }

    /// [`reply`] with data.
    pub fn reply(
        &mut self,
        words: [u64; MESSAGE_WORDS],
        pass: Option<(CapId, Rights)>,
        length: usize,
    ) -> Result<(), SysError> {
        let [a, b, c, d] = words;
        let info = describe(pass, length)?;
        call(syscall::REPLY, [a, b, c, d, info, 0]).map(drop)
    }

    /// [`reply_recv`] with data both ways.
    pub fn reply_recv(
        &mut self,
        endpoint: CapId,
        words: [u64; MESSAGE_WORDS],
        pass: Option<(CapId, Rights)>,
        length: usize,
    ) -> Result<Received, SysError> {
        let [a, b, c, d] = words;
        let info = describe(pass, length)?;
        call(syscall::REPLY_RECV, [endpoint.to_raw(), a, b, c, d, info]).map(Received::from_values)
    }

    /// [`reply_to`] with data.
    pub fn reply_to(
        &mut self,
        reply: CapId,
        words: [u64; MESSAGE_WORDS],
        pass: Option<(CapId, Rights)>,
        length: usize,
    ) -> Result<(), SysError> {
        let [a, b, c, d] = words;
        let info = describe(pass, length)?;
        call(syscall::REPLY_TO, [reply.to_raw(), a, b, c, d, info]).map(drop)
    }
}

/// Keeps the call this thread just received for answering later, with
/// [`reply_to`]. Deleting the returned capability unanswered releases the
/// caller with [`SysError::PeerGone`].
pub fn reply_save() -> Result<CapId, SysError> {
    call(syscall::REPLY_SAVE, [0; 6]).map(|v| handle(v[0]))
}

/// Answers a saved call; uses up `reply`.
pub fn reply_to(
    reply: CapId,
    words: [u64; MESSAGE_WORDS],
    pass: Option<(CapId, Rights)>,
) -> Result<(), SysError> {
    let [a, b, c, d] = words;
    call(
        syscall::REPLY_TO,
        [reply.to_raw(), a, b, c, d, transfer(pass)],
    )
    .map(drop)
}

/// Sends `words` over `endpoint` and waits until a receiver has taken them.
/// With `pass`, the receiver also gets a copy of that capability, reduced
/// to the given rights.
pub fn send(
    endpoint: CapId,
    words: [u64; MESSAGE_WORDS],
    pass: Option<(CapId, Rights)>,
) -> Result<(), SysError> {
    let [a, b, c, d] = words;
    call(
        syscall::SEND,
        [endpoint.to_raw(), a, b, c, d, transfer(pass)],
    )
    .map(drop)
}

/// Waits for a message on `endpoint`.
pub fn recv(endpoint: CapId) -> Result<Received, SysError> {
    call(syscall::RECV, [endpoint.to_raw(), 0, 0, 0, 0, 0]).map(Received::from_values)
}

/// Sends a message and waits for the answer.
pub fn call_endpoint(
    endpoint: CapId,
    words: [u64; MESSAGE_WORDS],
    pass: Option<(CapId, Rights)>,
) -> Result<Received, SysError> {
    let [a, b, c, d] = words;
    call(
        syscall::CALL,
        [endpoint.to_raw(), a, b, c, d, transfer(pass)],
    )
    .map(Received::from_values)
}

/// Answers the last call received.
pub fn reply(words: [u64; MESSAGE_WORDS], pass: Option<(CapId, Rights)>) -> Result<(), SysError> {
    let [a, b, c, d] = words;
    call(syscall::REPLY, [a, b, c, d, transfer(pass), 0]).map(drop)
}

/// Answers the last call received, then waits for the next message.
pub fn reply_recv(
    endpoint: CapId,
    words: [u64; MESSAGE_WORDS],
    pass: Option<(CapId, Rights)>,
) -> Result<Received, SysError> {
    let [a, b, c, d] = words;
    call(
        syscall::REPLY_RECV,
        [endpoint.to_raw(), a, b, c, d, transfer(pass)],
    )
    .map(Received::from_values)
}

// ---- capabilities ----

/// Copies a capability with `rights` (a subset of its own) and, if it has
/// none yet, a badge.
pub fn cap_derive(cap: CapId, rights: Rights, badge: u64) -> Result<CapId, SysError> {
    call(
        syscall::CAP_DERIVE,
        [cap.to_raw(), rights.bits() as u64, badge, 0, 0, 0],
    )
    .map(|v| handle(v[0]))
}

/// Takes away every copy made from `cap`, in every process. Returns how
/// many were removed.
pub fn cap_revoke(cap: CapId) -> Result<u64, SysError> {
    call(syscall::CAP_REVOKE, [cap.to_raw(), 0, 0, 0, 0, 0]).map(|v| v[0])
}

pub fn cap_delete(cap: CapId) -> Result<(), SysError> {
    call(syscall::CAP_DELETE, [cap.to_raw(), 0, 0, 0, 0, 0]).map(drop)
}

// ---- objects and memory ----

/// Creates an endpoint whose receivers learn when the last capability with
/// some badge is gone ([`Received::closed`]).
pub fn endpoint_create_watching() -> Result<CapId, SysError> {
    call(
        syscall::ENDPOINT_CREATE,
        [syscall::WATCH_BADGES, 0, 0, 0, 0, 0],
    )
    .map(|v| handle(v[0]))
}

pub fn endpoint_create() -> Result<CapId, SysError> {
    call(syscall::ENDPOINT_CREATE, [0; 6]).map(|v| handle(v[0]))
}

/// Creates `pages` pages of zeroed memory, charged to this process.
pub fn memory_create(pages: u64) -> Result<CapId, SysError> {
    call(syscall::MEMORY_CREATE, [pages, 0, 0, 0, 0, 0]).map(|v| handle(v[0]))
}

/// The size of a memory object in pages.
pub fn memory_size(memory: CapId) -> Result<u64, SysError> {
    call(syscall::MEMORY_SIZE, [memory.to_raw(), 0, 0, 0, 0, 0]).map(|v| v[0])
}

/// Maps a memory object at `address`. The mapping goes away with `memory`.
pub fn map(memory: CapId, address: u64, flags: u64) -> Result<(), SysError> {
    call(syscall::MAP, [memory.to_raw(), address, flags, 0, 0, 0]).map(drop)
}

pub fn unmap(address: u64) -> Result<(), SysError> {
    call(syscall::UNMAP, [address, 0, 0, 0, 0, 0]).map(drop)
}

/// Changes what `pages` pages at `address`, all in one mapping, allow:
/// [`MAP_WRITE`](syscall::MAP_WRITE), [`MAP_EXECUTE`](syscall::MAP_EXECUTE)
/// or neither (see [`syscall::PROTECT`]).
pub fn protect(address: u64, pages: u64, flags: u64) -> Result<(), SysError> {
    call(syscall::PROTECT, [address, pages, flags, 0, 0, 0]).map(drop)
}

// ---- threads ----

/// Starts a thread at `entry` with `stack_top` as its stack and `arg` as
/// its first argument. `entry` must never return; end it with
/// [`thread_exit`]. Returns the thread id.
pub fn thread_create(
    entry: extern "C" fn(u64) -> !,
    stack_top: u64,
    arg: u64,
) -> Result<u64, SysError> {
    call(
        syscall::THREAD_CREATE,
        [entry as usize as u64, stack_top, arg, 0, 0, 0],
    )
    .map(|v| v[0])
}

/// Ends the calling thread. Once it is gone, the `u32` at `clear` (if not
/// null) is set to 0 and its futex waiters are woken.
pub fn thread_exit(clear: *const u32) -> ! {
    loop {
        let _ = call(syscall::THREAD_EXIT, [clear as u64, 0, 0, 0, 0, 0]);
    }
}

pub fn set_thread_pointer(address: u64) -> Result<(), SysError> {
    call(syscall::SET_TLS, [address, 0, 0, 0, 0, 0]).map(drop)
}

/// Waits while the `u32` at `address` holds `expected`. Wakeups can be
/// spurious; callers recheck their condition.
/// Sleeps until the tick count reaches `deadline`.
pub fn sleep_until(deadline: u64) {
    let _ = call(syscall::SLEEP, [deadline, 0, 0, 0, 0, 0]);
}

pub fn futex_wait(address: *const u32, expected: u32) -> Result<(), SysError> {
    call(
        syscall::FUTEX_WAIT,
        [address as u64, expected as u64, 0, 0, 0, 0],
    )
    .map(drop)
}

/// Wakes up to `count` threads waiting on `address`. Returns how many.
pub fn futex_wake(address: *const u32, count: u64) -> Result<u64, SysError> {
    call(syscall::FUTEX_WAKE, [address as u64, count, 0, 0, 0, 0]).map(|v| v[0])
}

/// Sleeps and wakes with futexes, for queues between single threads.
pub struct Futex;

impl jarvis_ipc::Waker for Futex {
    fn wait(&self, word: &core::sync::atomic::AtomicU32, value: u32) {
        // A changed value or a spurious wakeup both just mean "recheck".
        let _ = futex_wait(word.as_ptr(), value);
    }

    fn wake(&self, word: &core::sync::atomic::AtomicU32) {
        let _ = futex_wake(word.as_ptr(), u64::MAX);
    }
}

pub use jarvis_ipc as ipc;

// ---- processes ----

/// How a process ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Exit {
    Code(u64),
    /// Stopped by the kernel, with the architecture's fault number.
    Fault(u64),
    /// Ended by another process with [`kill`], with the code it gave.
    Killed(u64),
}

/// Makes a process with an empty address space and no thread, giving it
/// `budget` frames out of this process's own. Until [`process_start`], it
/// ends when its last capability goes.
pub fn process_create(budget: u64) -> Result<CapId, SysError> {
    process_create_with(budget, 0)
}

/// [`process_create`] with flags: [`PROCESS_CODE`](syscall::PROCESS_CODE)
/// lets the process make memory executable, which this process must be
/// allowed itself.
pub fn process_create_with(budget: u64, flags: u64) -> Result<CapId, SysError> {
    call(syscall::PROCESS_CREATE, [budget, flags, 0, 0, 0, 0]).map(|v| handle(v[0]))
}

/// Creates a zero-filled memory object of `pages` pages charged to
/// `process`, which must not have been started.
pub fn process_memory(process: CapId, pages: u64) -> Result<CapId, SysError> {
    call(
        syscall::PROCESS_MEMORY,
        [process.to_raw(), pages, 0, 0, 0, 0],
    )
    .map(|v| handle(v[0]))
}

/// Maps `memory` at `address` in `process`, which must not have been
/// started. Flags as for [`map`].
pub fn process_map(
    process: CapId,
    memory: CapId,
    address: u64,
    flags: u64,
) -> Result<(), SysError> {
    call(
        syscall::PROCESS_MAP,
        [process.to_raw(), memory.to_raw(), address, flags, 0, 0],
    )
    .map(drop)
}

/// Starts `process` at `entry` on the stack ending at `stack_top`, with
/// copies of up to two capabilities. The entry point receives `arg` and
/// the handles of those copies.
pub fn process_start(
    process: CapId,
    entry: u64,
    stack_top: u64,
    arg: u64,
    caps: [Option<(CapId, Rights)>; 2],
) -> Result<(), SysError> {
    let [first, second] = caps.map(transfer);
    call(
        syscall::PROCESS_START,
        [process.to_raw(), entry, stack_top, arg, first, second],
    )
    .map(drop)
}

/// Waits for a process to end.
pub fn wait(process: CapId) -> Result<Exit, SysError> {
    wait_with(process, false)
}

/// How a process ended, or [`SysError::TryAgain`] while it runs.
pub fn try_wait(process: CapId) -> Result<Exit, SysError> {
    wait_with(process, true)
}

fn wait_with(process: CapId, poll: bool) -> Result<Exit, SysError> {
    let values = call(syscall::WAIT, [process.to_raw(), poll as u64, 0, 0, 0, 0])?;
    Ok(match values[0] {
        syscall::FAULTED => Exit::Fault(values[1]),
        syscall::KILLED => Exit::Killed(values[1]),
        _ => Exit::Code(values[1]),
    })
}

/// Sets the wall-clock time: `now` in seconds since 1970.
pub fn clock_set(clock: CapId, now: u64) -> Result<(), SysError> {
    call(syscall::CLOCK_SET, [clock.to_raw(), now, 0, 0, 0, 0]).map(drop)
}

/// Gives `frames` of this process's memory budget to `process`.
pub fn budget_give(process: CapId, frames: u64) -> Result<(), SysError> {
    call(syscall::BUDGET_GIVE, [process.to_raw(), frames, 0, 0, 0, 0]).map(drop)
}

/// Ends a process; whoever waits for it sees [`Exit::Killed`] with `code`.
pub fn kill(process: CapId, code: u64) -> Result<(), SysError> {
    call(syscall::KILL, [process.to_raw(), code, 0, 0, 0, 0]).map(drop)
}

// ---- notifications ----

pub fn notification_create() -> Result<CapId, SysError> {
    call(syscall::NOTIFICATION_CREATE, [0; 6]).map(|v| handle(v[0]))
}

/// Sets the notification's bits named by the capability's badge.
pub fn signal(notification: CapId) -> Result<(), SysError> {
    call(syscall::SIGNAL, [notification.to_raw(), 0, 0, 0, 0, 0]).map(drop)
}

/// Waits for any bit and takes them all.
pub fn notification_wait(notification: CapId) -> Result<u64, SysError> {
    notification_wait_until(notification, 0)
}

/// As [`notification_wait`], until the tick count reaches `deadline` at
/// most (0: for good): then it fails with [`SysError::TimedOut`], and
/// bits set later are there for the next wait.
pub fn notification_wait_until(notification: CapId, deadline: u64) -> Result<u64, SysError> {
    call(
        syscall::NOTIFICATION_WAIT,
        [notification.to_raw(), deadline, 0, 0, 0, 0],
    )
    .map(|v| v[0])
}

// ---- system information ----

/// A snapshot of the information page the kernel keeps in every process.
pub fn system_info() -> SystemInfo {
    // SAFETY: the kernel maps the page read-only at this address in every
    // process, and only ever writes whole valid values to it.
    unsafe { (info::ADDRESS as *const SystemInfo).read_volatile() }
}

/// The table of initial capabilities, for init, whose entry point gets
/// its address.
///
/// # Safety
/// `address` must be the one the kernel passed to init.
pub unsafe fn boot_table(address: u64) -> &'static BootTable {
    // SAFETY: forwarded to the caller; the kernel maps the table read-only
    // for the life of the process.
    unsafe { &*(address as *const BootTable) }
}

// ---- audit ----

/// Takes the oldest unread audit event. Without `wait`, fails with
/// [`SysError::TryAgain`] when there is none.
pub fn audit_read(stream: CapId, wait: bool) -> Result<AuditEvent, SysError> {
    let [seq, subject, kind, object, detail, _] = call(
        syscall::AUDIT_READ,
        [stream.to_raw(), wait as u64, 0, 0, 0, 0],
    )?;
    let kind = AuditKind::from_raw(kind).ok_or(SysError::InvalidArgument)?;
    Ok(AuditEvent {
        seq,
        subject: TaskId(subject as u32),
        kind,
        object: ObjectId(object),
        detail,
    })
}

// ---- devices ----

/// Creates the capability for one interrupt line.
pub fn irq_create(control: CapId, line: u8, level: bool) -> Result<CapId, SysError> {
    let flags = if level { syscall::IRQ_LEVEL } else { 0 };
    call(
        syscall::IRQ_CREATE,
        [control.to_raw(), line as u64, flags, 0, 0, 0],
    )
    .map(|v| handle(v[0]))
}

/// Creates a capability for `count` ports from `first`, out of `ports`.
pub fn ports_create(ports: CapId, first: u16, count: u16) -> Result<CapId, SysError> {
    call(
        syscall::PORTS_CREATE,
        [ports.to_raw(), first as u64, count as u64, 0, 0, 0],
    )
    .map(|v| handle(v[0]))
}

/// A memory object for `pages` pages of device registers at physical
/// address `base`.
pub fn device_memory(authority: CapId, base: u64, pages: u64) -> Result<CapId, SysError> {
    call(
        syscall::DEVICE_MEMORY,
        [authority.to_raw(), base, pages, 0, 0, 0],
    )
    .map(|v| handle(v[0]))
}

/// The physical address of page `page` of `memory`, for a device to use.
pub fn memory_physical(authority: CapId, memory: CapId, page: u64) -> Result<u64, SysError> {
    call(
        syscall::MEMORY_PHYSICAL,
        [authority.to_raw(), memory.to_raw(), page, 0, 0, 0],
    )
    .map(|v| v[0])
}

/// Waits for the interrupt `irq` stands for.
pub fn irq_wait(irq: CapId) -> Result<(), SysError> {
    call(syscall::IRQ_WAIT, [irq.to_raw(), 0, 0, 0, 0, 0]).map(drop)
}

pub fn port_in(ports: CapId, port: u16, width: u8) -> Result<u32, SysError> {
    call(
        syscall::PORT_IN,
        [ports.to_raw(), port as u64, width as u64, 0, 0, 0],
    )
    .map(|v| v[0] as u32)
}

pub fn port_out(ports: CapId, port: u16, width: u8, value: u32) -> Result<(), SysError> {
    call(
        syscall::PORT_OUT,
        [
            ports.to_raw(),
            port as u64,
            width as u64,
            value as u64,
            0,
            0,
        ],
    )
    .map(drop)
}

// ---- formatting ----

/// Formats into a fixed buffer for [`debug_write`]; output that does not
/// fit is cut off.
pub struct LineBuffer {
    bytes: [u8; syscall::DEBUG_WRITE_MAX],
    len: usize,
}

impl Default for LineBuffer {
    fn default() -> Self {
        Self {
            bytes: [0; syscall::DEBUG_WRITE_MAX],
            len: 0,
        }
    }
}

impl LineBuffer {
    pub fn as_str(&self) -> &str {
        // Only whole `str`s are appended, cut at character boundaries.
        core::str::from_utf8(&self.bytes[..self.len]).unwrap_or("")
    }
}

impl fmt::Write for LineBuffer {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        let mut take = text.len().min(self.bytes.len() - self.len);
        while !text.is_char_boundary(take) {
            take -= 1;
        }
        self.bytes[self.len..self.len + take].copy_from_slice(&text.as_bytes()[..take]);
        self.len += take;
        Ok(())
    }
}

/// Formats and writes one line to the debug console through `console`.
#[macro_export]
macro_rules! println {
    ($console:expr, $($arg:tt)*) => {{
        use core::fmt::Write as _;
        let mut line = $crate::LineBuffer::default();
        let _ = write!(line, $($arg)*);
        $crate::debug_write($console, line.as_str())
    }};
}

/// Exit code of a program that panicked.
pub const PANIC_EXIT_CODE: u64 = 0xdead;

/// A panic ends the program with [`PANIC_EXIT_CODE`]; the kernel prints
/// where and why, so a server that panics does not vanish without a word.
#[cfg(target_os = "none")]
#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    use core::fmt::Write as _;
    use core::sync::atomic::{AtomicBool, Ordering};
    // A panic while saying why (in a value's formatting, or in another
    // thread meanwhile) ends the program without more words.
    static PANICKING: AtomicBool = AtomicBool::new(false);
    if PANICKING.swap(true, Ordering::Relaxed) {
        exit(PANIC_EXIT_CODE)
    }
    let mut line = LineBuffer::default();
    let _ = match info.location() {
        Some(at) => write!(line, "panicked at {at}: {}", info.message()),
        None => write!(line, "panicked: {}", info.message()),
    };
    exit_saying(PANIC_EXIT_CODE, line.as_str())
}

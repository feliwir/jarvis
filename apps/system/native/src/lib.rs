//! Native Jarvis calls for Rust programs built with `std`: the
//! capabilities a program was started with, messages over endpoints, the
//! audit stream and the information page.
//!
//! Everything goes through the C library's native interface
//! (`jarvis_slot`, `jarvis_message_buffer`, `jarvis_syscall`), so messages
//! use the same per-thread buffer as the C library's own calls.

pub use jarvis_abi::syscall::{self, MESSAGE_DATA_MAX, SysError};
pub use jarvis_abi::{AuditEvent, AuditKind, CapId, ObjectId, Rights, TaskId};
pub use jarvis_proto::gpu;
pub use jarvis_proto::process::{
    SLOT_ASSISTANT, SLOT_AUDIT, SLOT_FRAMEBUFFER, SLOT_GPU, SLOT_SERVE,
};

unsafe extern "C" {
    fn jarvis_slot(slot: u64) -> u64;
    fn jarvis_manager() -> u64;
    fn jarvis_fd_cap(fd: i32) -> u64;
    fn jarvis_message_buffer() -> *mut u8;
    fn jarvis_syscall(number: u64, args: *const u64, values: *mut u64) -> u64;
}

/// The capability the program was started with in `slot`.
pub fn slot(slot: u64) -> Option<CapId> {
    // SAFETY: a plain lookup in the C library.
    CapId::from_raw(unsafe { jarvis_slot(slot) })
}

/// The capability behind file descriptor `fd`; it stays the descriptor's.
pub fn fd_cap(fd: i32) -> Option<CapId> {
    // SAFETY: a plain lookup in the C library.
    CapId::from_raw(unsafe { jarvis_fd_cap(fd) })
}

/// The program's capability to the process manager.
pub fn manager() -> Option<CapId> {
    // SAFETY: as above.
    CapId::from_raw(unsafe { jarvis_manager() })
}

fn call(number: u64, args: [u64; 6]) -> Result<[u64; 6], SysError> {
    let mut values = [0u64; 6];
    // SAFETY: both arrays hold six values.
    let status = unsafe { jarvis_syscall(number, args.as_ptr(), values.as_mut_ptr()) };
    SysError::check(status).map(|()| values)
}

/// The calling thread's message buffer.
fn buffer() -> Result<&'static mut [u8; MESSAGE_DATA_MAX], SysError> {
    // SAFETY: the C library returns this thread's mapped buffer page, or
    // null.
    let pointer = unsafe { jarvis_message_buffer() };
    if pointer.is_null() {
        return Err(SysError::OutOfMemory);
    }
    // SAFETY: as above; only this thread uses it.
    Ok(unsafe { &mut *(pointer as *mut [u8; MESSAGE_DATA_MAX]) })
}

/// A message that arrived: who sent it (the badge), its words and data.
#[derive(Debug)]
pub struct Message {
    pub badge: u64,
    pub words: [u64; 4],
    pub data: Vec<u8>,
    /// A capability that came with the message.
    pub cap: Option<CapId>,
    /// The kernel reports that the last capability with this badge is gone.
    pub closed: bool,
}

fn received(values: [u64; 6]) -> Result<Message, SysError> {
    let (cap, flags, length) = syscall::unpack_received(values[5]);
    let data = buffer()?[..length.min(MESSAGE_DATA_MAX)].to_vec();
    Ok(Message {
        badge: values[0],
        words: [values[1], values[2], values[3], values[4]],
        data,
        cap,
        closed: flags & syscall::CLOSED != 0,
    })
}

fn describe(data: &[u8]) -> Result<u64, SysError> {
    let length = data.len().min(MESSAGE_DATA_MAX);
    buffer()?[..length].copy_from_slice(&data[..length]);
    syscall::pack_message(None, length).ok_or(SysError::InvalidArgument)
}

/// Calls `endpoint` with `words` and `data` (cut to a page) and waits for
/// the answer.
pub fn call_endpoint(endpoint: CapId, words: [u64; 4], data: &[u8]) -> Result<Message, SysError> {
    let info = describe(data)?;
    let [a, b, c, d] = words;
    call(syscall::CALL, [endpoint.to_raw(), a, b, c, d, info]).and_then(received)
}

/// Calls `endpoint` with `words` and `data`, passing `cap` along (with
/// send and grant rights; the caller keeps its own).
pub fn call_endpoint_passing(
    endpoint: CapId,
    words: [u64; 4],
    data: &[u8],
    cap: CapId,
) -> Result<Message, SysError> {
    let length = data.len().min(MESSAGE_DATA_MAX);
    buffer()?[..length].copy_from_slice(&data[..length]);
    let transfer = Some((cap, Rights::SEND | Rights::GRANT));
    let info = syscall::pack_message(transfer, length).ok_or(SysError::InvalidArgument)?;
    let [a, b, c, d] = words;
    call(syscall::CALL, [endpoint.to_raw(), a, b, c, d, info]).and_then(received)
}

/// Writes all of `data` to the file `cap` (a pipe, say) through the file
/// protocol. Fails if the file does.
pub fn write_file(cap: CapId, data: &[u8]) -> Result<(), SysError> {
    for chunk in data.chunks(jarvis_proto::file::IO_MAX) {
        let reply = call_endpoint(cap, [jarvis_proto::file::WRITE, 0, 0, 0], chunk)?;
        if reply.words[0] != jarvis_proto::file::OK {
            return Err(SysError::InvalidArgument);
        }
    }
    Ok(())
}

/// Maps the memory object `memory` at `address` (page-aligned, outside
/// what the C library hands out: it uses 0x2000_0000_0000 to
/// 0x6000_0000_0000). `flags`: `syscall::MAP_WRITE`, and for device
/// memory `syscall::MAP_WRITE_COMBINE`.
pub fn map(memory: CapId, address: u64, flags: u64) -> Result<(), SysError> {
    call(syscall::MAP, [memory.to_raw(), address, flags, 0, 0, 0]).map(drop)
}

/// Deletes the program's capability `cap`.
pub fn cap_delete(cap: CapId) {
    let _ = call(syscall::CAP_DELETE, [cap.to_raw(), 0, 0, 0, 0, 0]);
}

/// Waits for a message on `endpoint`.
pub fn receive(endpoint: CapId) -> Result<Message, SysError> {
    call(syscall::RECV, [endpoint.to_raw(), 0, 0, 0, 0, 0]).and_then(received)
}

/// Answers the last call received, then waits for the next message.
pub fn reply_receive(endpoint: CapId, words: [u64; 4], data: &[u8]) -> Result<Message, SysError> {
    let info = describe(data)?;
    let [a, b, c, d] = words;
    call(syscall::REPLY_RECV, [endpoint.to_raw(), a, b, c, d, info]).and_then(received)
}

/// Calls `endpoint`, passing `cap` along (with send and grant rights).
pub fn call_passing(endpoint: CapId, words: [u64; 4], cap: CapId) -> Result<Message, SysError> {
    let transfer = Some((cap, Rights::SEND | Rights::GRANT));
    let info = syscall::pack_message(transfer, 0).ok_or(SysError::InvalidArgument)?;
    let [a, b, c, d] = words;
    call(syscall::CALL, [endpoint.to_raw(), a, b, c, d, info]).and_then(received)
}

/// Serves requests on `endpoint` forever: `handle` gets each call's
/// operation (first word), the other three words and its data, and
/// returns the reply's first word and data. Notices of released badges
/// are skipped.
pub fn serve(endpoint: CapId, mut handle: impl FnMut(u64, [u64; 3], &[u8]) -> (u64, Vec<u8>)) -> ! {
    let mut next = receive(endpoint);
    loop {
        let message = match next {
            Ok(message) if !message.closed => message,
            _ => {
                next = receive(endpoint);
                continue;
            }
        };
        let [op, a, b, c] = message.words;
        let (status, data) = handle(op, [a, b, c], &message.data);
        next = reply_receive(endpoint, [status, 0, 0, 0], &data);
    }
}

/// Takes the next audit event, waiting for one if `wait`.
pub fn audit_read(stream: CapId, wait: bool) -> Result<AuditEvent, SysError> {
    let [seq, subject, kind, object, detail, _] = call(
        syscall::AUDIT_READ,
        [stream.to_raw(), wait as u64, 0, 0, 0, 0],
    )?;
    Ok(AuditEvent {
        seq,
        subject: TaskId(subject as u32),
        kind: AuditKind::from_raw(kind).ok_or(SysError::InvalidArgument)?,
        object: ObjectId(object),
        detail,
    })
}

/// A snapshot of the information page.
pub fn system_info() -> jarvis_abi::info::SystemInfo {
    // SAFETY: the kernel maps the page read-only in every process.
    unsafe { (jarvis_abi::info::ADDRESS as *const jarvis_abi::info::SystemInfo).read_volatile() }
}

/// A process as the process manager lists it.
#[derive(Debug, Clone)]
pub struct Process {
    pub pid: u64,
    pub parent: u64,
    pub ended: bool,
    pub name: String,
    /// Effective user id.
    pub uid: u32,
}

/// Every process the process manager knows.
pub fn processes() -> Result<Vec<Process>, SysError> {
    use jarvis_proto::process::{LIST, ProcessEntry};
    let manager = manager().ok_or(SysError::InvalidCap)?;
    let mut list = Vec::new();
    let mut index = 0;
    loop {
        let reply = call_endpoint(manager, [LIST, index, 0, 0], &[])?;
        if reply.words[0] != 0 || reply.data.is_empty() {
            return Ok(list);
        }
        let mut rest = &reply.data[..];
        while let Some((entry, name, after)) = ProcessEntry::parse(rest) {
            list.push(Process {
                pid: entry.pid,
                parent: entry.parent,
                ended: entry.ended,
                name: String::from_utf8_lossy(name).into_owned(),
                uid: entry.uid,
            });
            rest = after;
        }
        index = reply.words[1];
    }
}

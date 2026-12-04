//! Sockets: IPv4 TCP and UDP through the network server
//! (`jarvis_proto::net`), and Unix domain stream sockets through the local
//! socket server (`jarvis_proto::local`). A socket is a file capability
//! like any other, so `read`, `write`, `close` and passing it to children
//! work as for files; the calls here do what files do not.
//!
//! Both servers take the same calls; only names differ: an IPv4 address
//! and port travel in the call's words, a Unix socket's name as its data.
//! Descriptors passed over a Unix socket (`SCM_RIGHTS`) travel as
//! capabilities, each with its kind (a server's file, or a memory file
//! with its size).

use alloc::vec::Vec;
use core::{mem::size_of, sync::atomic::Ordering};

use super::{
    super::{Pal, PalSocket, types::c_int},
    Sys, fd, ipc, kernel, memfd,
};
use crate::{
    error::{Errno, Result},
    header::{
        errno::{EAFNOSUPPORT, EAGAIN, EINVAL, EMSGSIZE, ENETDOWN, ENOPROTOOPT, EOPNOTSUPP},
        sys_socket::{
            cmsghdr,
            constants::{
                AF_INET, AF_UNIX, MSG_CMSG_CLOEXEC, MSG_CTRUNC, MSG_DONTWAIT, MSG_PEEK, SCM_RIGHTS, SHUT_RD, SHUT_RDWR,
                SHUT_WR, SO_ERROR, SO_PEERCRED, SO_TYPE, SOCK_CLOEXEC, SOCK_DGRAM, SOCK_NONBLOCK,
                SOCK_STREAM, SOL_SOCKET,
            },
            msghdr, socklen_t,
        },
    },
    out::Out,
};
use jarvis_abi::CapId;
use jarvis_proto::{
    file as proto, local, net,
    process::{SLOT_LOCAL, SLOT_NET},
};

/// Bytes of a `sockaddr_in`.
const ADDRESS_SIZE: usize = 16;
/// Bytes before a Unix socket's name in a `sockaddr_un`.
const UNIX_HEADER: usize = 2;

fn slot(wanted: u64) -> Result<CapId> {
    fd::STATE
        .lock()
        .slots
        .iter()
        .find(|(slot, _)| *slot == wanted)
        .map(|(_, cap)| *cap)
        .ok_or(Errno(ENETDOWN))
}

fn network() -> Result<CapId> {
    slot(SLOT_NET)
}

/// A socket address, as the caller gave it.
enum Address {
    Inet(u64, u64),
    /// A path, or an abstract name (starting with NUL).
    Unix(Vec<u8>),
}

fn parse_any(raw: &[u8]) -> Result<Address> {
    if raw.len() < UNIX_HEADER {
        return Err(Errno(EINVAL));
    }
    match u16::from_ne_bytes([raw[0], raw[1]]) as c_int {
        AF_INET if raw.len() >= 8 => {
            let port = u16::from_be_bytes([raw[2], raw[3]]);
            let address = u32::from_be_bytes([raw[4], raw[5], raw[6], raw[7]]);
            Ok(Address::Inet(address as u64, port as u64))
        }
        AF_UNIX => {
            let name = &raw[UNIX_HEADER..];
            let name = match name.first() {
                // Abstract: every byte given counts.
                Some(0) => name,
                _ => &name[..name.iter().position(|&b| b == 0).unwrap_or(name.len())],
            };
            if name.is_empty() || name.len() > local::NAME_MAX {
                return Err(Errno(EINVAL));
            }
            Ok(Address::Unix(name.to_vec()))
        }
        _ => Err(Errno(EAFNOSUPPORT)),
    }
}

/// Writes a `sockaddr_in` into `out` (cut to its size); returns the full
/// size.
fn put(out: &mut [u8], address: u64, port: u64) -> socklen_t {
    let mut raw = [0u8; ADDRESS_SIZE];
    raw[..2].copy_from_slice(&(AF_INET as u16).to_ne_bytes());
    raw[2..4].copy_from_slice(&(port as u16).to_be_bytes());
    raw[4..8].copy_from_slice(&(address as u32).to_be_bytes());
    let n = out.len().min(ADDRESS_SIZE);
    out[..n].copy_from_slice(&raw[..n]);
    ADDRESS_SIZE as socklen_t
}

/// Writes a `sockaddr_un` with `name` into `out` (cut to its size); returns
/// the full size.
fn put_unix(out: &mut [u8], name: &[u8]) -> socklen_t {
    let mut raw = Vec::with_capacity(UNIX_HEADER + name.len() + 1);
    raw.extend_from_slice(&(AF_UNIX as u16).to_ne_bytes());
    raw.extend_from_slice(name);
    if !name.is_empty() && name[0] != 0 {
        raw.push(0);
    }
    let n = out.len().min(raw.len());
    out[..n].copy_from_slice(&raw[..n]);
    raw.len() as socklen_t
}

/// Whether the socket is a Unix domain socket (its server says so).
fn is_local(cap: CapId) -> bool {
    ipc::file_call(cap, proto::GET_FLAGS, [0; 3], &[]).is_ok_and(|reply| reply.words[3] == local::LOCAL_FLAGS_MARK)
}

fn new_fd(cap: CapId, cloexec: bool) -> Result<c_int> {
    fd::insert(
        fd::Fd {
            cap,
            cloexec,
            path: None,
            memory: None,
        },
        0,
    )
}

/// A new socket from `server`, with the `SOCK_` flags of `kind`.
fn open(server: CapId, protocol: u64, kind: c_int) -> Result<c_int> {
    let reply = ipc::file_call(server, net::SOCKET, [protocol, 0, 0], &[])?;
    let cap = reply.cap.ok_or(Errno(ENETDOWN))?;
    if kind & SOCK_NONBLOCK != 0 {
        let _ = ipc::file_call(cap, proto::SET_FLAGS, [proto::NONBLOCK, 0, 0], &[]);
    }
    new_fd(cap, kind & SOCK_CLOEXEC != 0).inspect_err(|_| kernel::cap_delete(cap))
}

/// The bytes the `iovec`s of `msg` describe.
///
/// # Safety
/// `msg` must describe valid buffers.
unsafe fn iovecs(msg: &msghdr) -> &mut [crate::header::bits_iovec::iovec] {
    if msg.msg_iov.is_null() || msg.msg_iovlen == 0 {
        return &mut [];
    }
    // SAFETY: forwarded to the caller.
    unsafe { core::slice::from_raw_parts_mut(msg.msg_iov, msg.msg_iovlen) }
}

/// Bytes a control message's data starts after its header.
const CMSG_HEADER: usize = size_of::<cmsghdr>();

const fn align(n: usize) -> usize {
    n.next_multiple_of(size_of::<usize>())
}

/// The descriptors in the `SCM_RIGHTS` control messages of `msg`.
///
/// # Safety
/// `msg` must describe a valid control buffer.
unsafe fn passed_fds(msg: &msghdr) -> Vec<c_int> {
    let mut fds = Vec::new();
    if msg.msg_control.is_null() {
        return fds;
    }
    // SAFETY: forwarded to the caller.
    let control = unsafe { core::slice::from_raw_parts(msg.msg_control.cast::<u8>(), msg.msg_controllen) };
    let mut at = 0;
    while at + CMSG_HEADER <= control.len() {
        // SAFETY: a header fits here; read unaligned to be safe.
        let header = unsafe { control.as_ptr().add(at).cast::<cmsghdr>().read_unaligned() };
        let length = header.cmsg_len;
        if length < CMSG_HEADER || at + length > control.len() {
            break;
        }
        if header.cmsg_level == SOL_SOCKET && header.cmsg_type == SCM_RIGHTS {
            for chunk in control[at + CMSG_HEADER..at + length].chunks_exact(size_of::<c_int>()) {
                fds.push(c_int::from_ne_bytes(chunk.try_into().unwrap()));
            }
        }
        at += align(length);
    }
    fds
}

/// For a call with `MSG_DONTWAIT`: fails with `EAGAIN` unless `events`
/// (`READABLE` or `WRITABLE`) are ready on `socket` now, so the call that
/// follows does not wait. A socket that is non-blocking anyway needs no
/// asking.
fn ready_or_again(socket: c_int, flags: c_int, events: u64) -> Result<()> {
    if flags & MSG_DONTWAIT == 0 {
        return Ok(());
    }
    let ready = super::poll::watch(socket, events | proto::HANGUP, 63)?;
    if ready & (events | proto::HANGUP) != 0 {
        Ok(())
    } else {
        Err(Errno(EAGAIN))
    }
}

/// Sends `fd` along the socket `socket` (a capability with its kind).
fn pass(socket: CapId, fd: c_int) -> Result<()> {
    let entry = fd::entry(fd)?;
    let (words, rights) = match &entry.memory {
        Some(file) => {
            // Shared now: it must not move to another object.
            file.shared.store(true, Ordering::Release);
            let words = [
                local::PASSED_MEMORY,
                file.size.load(Ordering::Acquire),
                file.capacity.load(Ordering::Acquire),
            ];
            (words, fd::memory_rights())
        }
        None => (
            [local::PASSED_FILE, 0, 0],
            jarvis_abi::Rights::SEND | jarvis_abi::Rights::GRANT,
        ),
    };
    // The server keeps a copy; ours stays the descriptor's.
    let reply = ipc::call_passing(socket, local::PASS, words, entry.cap, rights)?;
    proto::Error::check(reply.words[0]).map_err(ipc::file_errno)
}

impl PalSocket for Sys {
    fn accept(socket: c_int, address_dst: Option<&mut [u8]>) -> Result<(c_int, socklen_t)> {
        let cap = fd::cap(socket)?;
        let reply = ipc::file_call(cap, net::ACCEPT, [0; 3], &[])?;
        let accepted = reply.cap.ok_or(Errno(EINVAL))?;
        let length = match address_dst {
            Some(out) if is_local(accepted) => put_unix(out, &[]),
            Some(out) => put(out, reply.words[1], reply.words[2]),
            None => 0,
        };
        Ok((new_fd(accepted, false)?, length))
    }

    fn bind(socket: c_int, address_raw: &[u8]) -> Result<()> {
        let cap = fd::cap(socket)?;
        match parse_any(address_raw)? {
            Address::Inet(address, port) => ipc::file_call(cap, net::BIND, [address, port, 0], &[]),
            Address::Unix(name) => ipc::file_call(cap, net::BIND, [0; 3], &name),
        }
        .map(drop)
    }

    fn connect(socket: c_int, address_raw: &[u8]) -> Result<c_int> {
        let cap = fd::cap(socket)?;
        match parse_any(address_raw)? {
            Address::Inet(address, port) => ipc::file_call(cap, net::CONNECT, [address, port, 0], &[]),
            Address::Unix(name) => ipc::file_call(cap, net::CONNECT, [0; 3], &name),
        }
        .map(|_| 0)
    }

    fn getpeername(socket: c_int, address_dst: &mut [u8]) -> Result<socklen_t> {
        let cap = fd::cap(socket)?;
        let reply = ipc::file_call(cap, net::PEER_NAME, [0; 3], &[])?;
        Ok(if is_local(cap) {
            put_unix(address_dst, reply.data())
        } else {
            put(address_dst, reply.words[1], reply.words[2])
        })
    }

    fn getsockname(socket: c_int, address_dst: &mut [u8]) -> Result<socklen_t> {
        let cap = fd::cap(socket)?;
        let reply = ipc::file_call(cap, net::LOCAL_NAME, [0; 3], &[])?;
        Ok(if is_local(cap) {
            put_unix(address_dst, reply.data())
        } else {
            put(address_dst, reply.words[1], reply.words[2])
        })
    }

    fn getsockopt(socket: c_int, level: c_int, option_name: c_int, option_value: &mut [u8]) -> Result<socklen_t> {
        let cap = fd::cap(socket)?;
        let value: c_int = match (level, option_name) {
            // Errors are reported by the calls themselves.
            (SOL_SOCKET, SO_ERROR) => 0,
            (SOL_SOCKET, SO_TYPE) => match ipc::file_call(cap, proto::GET_FLAGS, [0; 3], &[])?.words[2] {
                net::UDP => SOCK_DGRAM,
                _ => SOCK_STREAM,
            },
            (SOL_SOCKET, SO_PEERCRED) => {
                // The servers do not know who the peer is; this process's
                // own ids stand in (`struct ucred`: pid, uid, gid).
                let ids = super::ids::current();
                let mut credentials = [0u8; 12];
                credentials[..4].copy_from_slice(&super::process::pid().to_ne_bytes());
                credentials[4..8].copy_from_slice(&ids.uid[jarvis_proto::process::EFFECTIVE].to_ne_bytes());
                credentials[8..].copy_from_slice(&ids.gid[jarvis_proto::process::EFFECTIVE].to_ne_bytes());
                let n = option_value.len().min(credentials.len());
                option_value[..n].copy_from_slice(&credentials[..n]);
                return Ok(credentials.len() as socklen_t);
            }
            _ => return Err(Errno(ENOPROTOOPT)),
        };
        let bytes = value.to_ne_bytes();
        let n = option_value.len().min(bytes.len());
        option_value[..n].copy_from_slice(&bytes[..n]);
        Ok(bytes.len() as socklen_t)
    }

    fn listen(socket: c_int, backlog: c_int) -> Result<()> {
        ipc::file_call(fd::cap(socket)?, net::LISTEN, [backlog.max(1) as u64, 0, 0], &[]).map(drop)
    }

    fn recvfrom(socket: c_int, mut buf: Out<[u8]>, flags: c_int, address_raw: Option<&mut [u8]>) -> Result<(usize, socklen_t)> {
        if flags & MSG_PEEK != 0 {
            return Err(Errno(EOPNOTSUPP));
        }
        ready_or_again(socket, flags, proto::READABLE)?;
        let cap = fd::cap(socket)?;
        let want = buf.len().min(proto::IO_MAX);
        if let Some(out) = address_raw {
            match ipc::file_call(cap, net::RECEIVE_FROM, [want as u64, 0, 0], &[]) {
                Ok(reply) => {
                    let data = reply.data();
                    let n = data.len().min(want);
                    buf.subslice(0, n).copy_from_slice(&data[..n]);
                    return Ok((n, put(out, reply.words[2], reply.words[3])));
                }
                // A stream socket: a plain read, without an address.
                Err(Errno(ENOTTY_OR_UNSUPPORTED)) => {}
                Err(error) => return Err(error),
            }
        }
        let mut bytes = alloc::vec![0u8; want];
        let n = fd::read(cap, &mut bytes)?;
        buf.subslice(0, n).copy_from_slice(&bytes[..n]);
        Ok((n, 0))
    }

    unsafe fn recvmsg(socket: c_int, msg: *mut msghdr, flags: c_int) -> Result<usize> {
        if msg.is_null() {
            return Err(Errno(EINVAL));
        }
        // SAFETY: the caller passes a valid message header.
        let msg = unsafe { &mut *msg };
        ready_or_again(socket, flags, proto::READABLE)?;
        let cap = fd::cap(socket)?;
        // SAFETY: as above.
        let buffers = unsafe { iovecs(msg) };
        let total: usize = buffers.iter().map(|b| b.iov_len).sum();
        let want = total.min(proto::IO_MAX);
        let reply = ipc::file_call(cap, proto::READ, [want as u64, 0, 0], &[])?;
        let data = reply.data();
        let n = data.len().min(want);
        let mut done = 0;
        for buffer in buffers.iter() {
            let take = buffer.iov_len.min(n - done);
            // SAFETY: the caller's buffer holds `iov_len` bytes.
            unsafe { core::ptr::copy_nonoverlapping(data[done..].as_ptr(), buffer.iov_base.cast::<u8>(), take) };
            done += take;
            if done == n {
                break;
            }
        }
        // Descriptors that arrived with these bytes.
        let due = reply.words[2] as usize;
        let cloexec = flags & MSG_CMSG_CLOEXEC != 0;
        let mut received = Vec::new();
        for _ in 0..due {
            let Ok(taken) = ipc::file_call(cap, local::TAKE, [0; 3], &[]) else {
                break;
            };
            let Some(passed) = taken.cap else { continue };
            let [_, kind, a, b] = taken.words;
            let fd = match kind {
                local::PASSED_MEMORY => memfd::adopt(passed, a, b, cloexec),
                _ => new_fd(passed, cloexec),
            };
            match fd {
                Ok(fd) => received.push(fd),
                Err(_) => kernel::cap_delete(passed),
            }
        }
        // They go to the caller as one SCM_RIGHTS message, as far as they fit.
        msg.msg_flags = 0;
        let room = if msg.msg_control.is_null() { 0 } else { msg.msg_controllen };
        let fits = room.saturating_sub(CMSG_HEADER) / size_of::<c_int>();
        if received.len() > fits {
            for &extra in &received[fits..] {
                let _ = Sys::close(extra);
            }
            received.truncate(fits);
            msg.msg_flags |= MSG_CTRUNC;
        }
        if received.is_empty() {
            msg.msg_controllen = 0;
        } else {
            let length = CMSG_HEADER + received.len() * size_of::<c_int>();
            let header = cmsghdr {
                cmsg_len: length,
                cmsg_level: SOL_SOCKET,
                cmsg_type: SCM_RIGHTS,
            };
            // SAFETY: the control buffer holds `room` bytes, at least `length`.
            unsafe {
                let control = msg.msg_control.cast::<u8>();
                control.cast::<cmsghdr>().write_unaligned(header);
                for (index, fd) in received.iter().enumerate() {
                    control
                        .add(CMSG_HEADER + index * size_of::<c_int>())
                        .cast::<c_int>()
                        .write_unaligned(*fd);
                }
            }
            msg.msg_controllen = align(length).min(room);
        }
        if !msg.msg_name.is_null() {
            msg.msg_namelen = 0;
        }
        Ok(n)
    }

    unsafe fn sendmsg(socket: c_int, msg: *const msghdr, flags: c_int) -> Result<usize> {
        if msg.is_null() {
            return Err(Errno(EINVAL));
        }
        ready_or_again(socket, flags, proto::WRITABLE)?;
        // SAFETY: the caller passes a valid message header.
        let msg = unsafe { &*msg };
        let cap = fd::cap(socket)?;
        let mut data = Vec::new();
        // SAFETY: as above.
        for buffer in unsafe { iovecs(msg) }.iter() {
            // SAFETY: the caller's buffer holds `iov_len` bytes.
            data.extend_from_slice(unsafe { core::slice::from_raw_parts(buffer.iov_base.cast::<u8>(), buffer.iov_len) });
        }
        // SAFETY: as above.
        let fds = unsafe { passed_fds(msg) };
        if !fds.is_empty() {
            // Descriptors arrive with the first byte sent after them.
            if data.is_empty() {
                return Err(Errno(EINVAL));
            }
            if data.len() > proto::IO_MAX {
                return Err(Errno(EMSGSIZE));
            }
            for fd in fds {
                pass(cap, fd)?;
            }
        }
        if !msg.msg_name.is_null() && msg.msg_namelen > 0 {
            // SAFETY: the caller's address holds `msg_namelen` bytes.
            let name = unsafe { core::slice::from_raw_parts(msg.msg_name.cast::<u8>(), msg.msg_namelen as usize) };
            return Self::sendto(socket, &data, 0, Some(name));
        }
        fd::write(cap, &data)
    }

    fn sendto(socket: c_int, buf: &[u8], flags: c_int, dest_addr: Option<&[u8]>) -> Result<usize> {
        ready_or_again(socket, flags, proto::WRITABLE)?;
        let cap = fd::cap(socket)?;
        match dest_addr.map(parse_any).transpose()? {
            Some(Address::Inet(address, port)) => {
                let data = &buf[..buf.len().min(proto::IO_MAX)];
                let reply = ipc::file_call(cap, net::SEND_TO, [address, port, 0], data)?;
                Ok(reply.words[1] as usize)
            }
            Some(Address::Unix(_)) => Err(Errno(EOPNOTSUPP)),
            None => fd::write(cap, buf),
        }
    }

    fn setsockopt(_socket: c_int, _level: c_int, _option_name: c_int, _option_value: &[u8]) -> Result<()> {
        // Reuse of addresses, Nagle (always off) and buffer sizes are the
        // servers'; accepting the options keeps programs going.
        Ok(())
    }

    fn shutdown(socket: c_int, how: c_int) -> Result<()> {
        let how = match how {
            SHUT_RD => net::SHUT_READ,
            SHUT_WR => net::SHUT_WRITE,
            SHUT_RDWR => net::SHUT_READ | net::SHUT_WRITE,
            _ => return Err(Errno(EINVAL)),
        };
        ipc::file_call(fd::cap(socket)?, net::SHUTDOWN, [how, 0, 0], &[]).map(drop)
    }

    fn socket(domain: c_int, kind: c_int, _protocol: c_int) -> Result<c_int> {
        let base = kind & !(SOCK_NONBLOCK | SOCK_CLOEXEC);
        match domain {
            AF_INET => {
                let protocol = match base {
                    SOCK_STREAM => net::TCP,
                    SOCK_DGRAM => net::UDP,
                    _ => return Err(Errno(EOPNOTSUPP)),
                };
                open(network()?, protocol, kind)
            }
            AF_UNIX => {
                if base != SOCK_STREAM {
                    return Err(Errno(EOPNOTSUPP));
                }
                open(slot(SLOT_LOCAL)?, net::TCP, kind)
            }
            _ => Err(Errno(EAFNOSUPPORT)),
        }
    }

    fn socketpair(domain: c_int, kind: c_int, protocol: c_int, sv: &mut [c_int; 2]) -> Result<()> {
        if domain != AF_UNIX {
            return Err(Errno(EAFNOSUPPORT));
        }
        // A listener on a name nobody else knows, connected to and let go.
        static NEXT: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
        let mut name = alloc::format!(
            "\0jarvis-socketpair-{}-{}",
            super::process::pid(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        )
        .into_bytes();
        let listener = Self::socket(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, protocol)?;
        let result = (|| {
            let listener_cap = fd::cap(listener)?;
            ipc::file_call(listener_cap, net::BIND, [0; 3], &name)?;
            ipc::file_call(listener_cap, net::LISTEN, [1, 0, 0], &[])?;
            let one = Self::socket(AF_UNIX, kind, protocol)?;
            if let Err(error) = ipc::file_call(fd::cap(one)?, net::CONNECT, [0; 3], &name) {
                let _ = Sys::close(one);
                return Err(error);
            }
            let reply = ipc::file_call(listener_cap, net::ACCEPT, [0; 3], &[])?;
            let other_cap = reply.cap.ok_or(Errno(EINVAL))?;
            if kind & SOCK_NONBLOCK != 0 {
                let _ = ipc::file_call(other_cap, proto::SET_FLAGS, [proto::NONBLOCK, 0, 0], &[]);
            }
            let other = new_fd(other_cap, kind & SOCK_CLOEXEC != 0)?;
            sv[0] = one;
            sv[1] = other;
            Ok(())
        })();
        name.clear();
        let _ = Sys::close(listener);
        result
    }
}

/// The errno `NotSupported` from a server becomes (see `ipc::file_errno`).
const ENOTTY_OR_UNSUPPORTED: c_int = crate::header::errno::ENOTTY;

/// The first name server DHCP gave the network server, as text; for
/// `netdb` when there is no `/etc/resolv.conf`.
pub fn dns_server() -> Option<alloc::string::String> {
    let reply = ipc::file_call(network().ok()?, net::STATUS, [0; 3], &[]).ok()?;
    let status = net::Status::from_bytes(reply.data())?;
    let server = status.dns[0];
    if !status.configured || server == 0 {
        return None;
    }
    let [a, b, c, d] = server.to_be_bytes();
    Some(alloc::format!("{a}.{b}.{c}.{d}"))
}

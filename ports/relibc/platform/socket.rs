//! Sockets, through the network server (`jarvis_proto::net`): IPv4 TCP
//! and UDP. A socket is a file capability like any other, so `read`,
//! `write`, `close` and passing it to children work as for files; the
//! calls here do what files do not.

use super::{
    super::{PalSocket, types::c_int},
    Sys, fd, ipc, kernel,
};
use crate::{
    error::{Errno, Result},
    header::{
        errno::{EAFNOSUPPORT, EINVAL, ENETDOWN, ENOPROTOOPT, EOPNOTSUPP},
        sys_socket::{
            constants::{
                AF_INET, MSG_PEEK, SHUT_RD, SHUT_RDWR, SHUT_WR, SO_ERROR, SO_TYPE, SOCK_CLOEXEC,
                SOCK_DGRAM, SOCK_NONBLOCK, SOCK_STREAM, SOL_SOCKET,
            },
            msghdr, socklen_t,
        },
    },
    out::Out,
};
use jarvis_abi::CapId;
use jarvis_proto::{file as proto, net, process::SLOT_NET};

/// Bytes of a `sockaddr_in`.
const ADDRESS_SIZE: usize = 16;

fn network() -> Result<CapId> {
    fd::STATE
        .lock()
        .slots
        .iter()
        .find(|(slot, _)| *slot == SLOT_NET)
        .map(|(_, cap)| *cap)
        .ok_or(Errno(ENETDOWN))
}

/// Address and port of a `sockaddr_in`.
fn parse(raw: &[u8]) -> Result<(u64, u64)> {
    if raw.len() < 8 || u16::from_ne_bytes([raw[0], raw[1]]) as c_int != AF_INET {
        return Err(Errno(EAFNOSUPPORT));
    }
    let port = u16::from_be_bytes([raw[2], raw[3]]);
    let address = u32::from_be_bytes([raw[4], raw[5], raw[6], raw[7]]);
    Ok((address as u64, port as u64))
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

impl PalSocket for Sys {
    fn accept(socket: c_int, address_dst: Option<&mut [u8]>) -> Result<(c_int, socklen_t)> {
        let reply = ipc::file_call(fd::cap(socket)?, net::ACCEPT, [0; 3], &[])?;
        let cap = reply.cap.ok_or(Errno(EINVAL))?;
        let length = match address_dst {
            Some(out) => put(out, reply.words[1], reply.words[2]),
            None => 0,
        };
        Ok((new_fd(cap, false)?, length))
    }

    fn bind(socket: c_int, address_raw: &[u8]) -> Result<()> {
        let (address, port) = parse(address_raw)?;
        ipc::file_call(fd::cap(socket)?, net::BIND, [address, port, 0], &[]).map(drop)
    }

    fn connect(socket: c_int, address_raw: &[u8]) -> Result<c_int> {
        let (address, port) = parse(address_raw)?;
        ipc::file_call(fd::cap(socket)?, net::CONNECT, [address, port, 0], &[]).map(|_| 0)
    }

    fn getpeername(socket: c_int, address_dst: &mut [u8]) -> Result<socklen_t> {
        let reply = ipc::file_call(fd::cap(socket)?, net::PEER_NAME, [0; 3], &[])?;
        Ok(put(address_dst, reply.words[1], reply.words[2]))
    }

    fn getsockname(socket: c_int, address_dst: &mut [u8]) -> Result<socklen_t> {
        let reply = ipc::file_call(fd::cap(socket)?, net::LOCAL_NAME, [0; 3], &[])?;
        Ok(put(address_dst, reply.words[1], reply.words[2]))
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
                // A TCP socket: a plain read, without an address.
                Err(Errno(ENOTTY_OR_UNSUPPORTED)) => {}
                Err(error) => return Err(error),
            }
        }
        let mut bytes = alloc::vec![0u8; want];
        let n = fd::read(cap, &mut bytes)?;
        buf.subslice(0, n).copy_from_slice(&bytes[..n]);
        Ok((n, 0))
    }

    unsafe fn recvmsg(_socket: c_int, _msg: *mut msghdr, _flags: c_int) -> Result<usize> {
        Err(Errno(EOPNOTSUPP))
    }

    unsafe fn sendmsg(_socket: c_int, _msg: *const msghdr, _flags: c_int) -> Result<usize> {
        Err(Errno(EOPNOTSUPP))
    }

    fn sendto(socket: c_int, buf: &[u8], _flags: c_int, dest_addr: Option<&[u8]>) -> Result<usize> {
        let cap = fd::cap(socket)?;
        match dest_addr {
            Some(raw) => {
                let (address, port) = parse(raw)?;
                let data = &buf[..buf.len().min(proto::IO_MAX)];
                let reply = ipc::file_call(cap, net::SEND_TO, [address, port, 0], data)?;
                Ok(reply.words[1] as usize)
            }
            None => fd::write(cap, buf),
        }
    }

    fn setsockopt(_socket: c_int, _level: c_int, _option_name: c_int, _option_value: &[u8]) -> Result<()> {
        // Reuse of addresses, Nagle (always off) and buffer sizes are the
        // server's; accepting the options keeps programs going.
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
        if domain != AF_INET {
            return Err(Errno(EAFNOSUPPORT));
        }
        let protocol = match kind & !(SOCK_NONBLOCK | SOCK_CLOEXEC) {
            SOCK_STREAM => net::TCP,
            SOCK_DGRAM => net::UDP,
            _ => return Err(Errno(EOPNOTSUPP)),
        };
        let reply = ipc::file_call(network()?, net::SOCKET, [protocol, 0, 0], &[])?;
        let cap = reply.cap.ok_or(Errno(ENETDOWN))?;
        if kind & SOCK_NONBLOCK != 0 {
            let _ = ipc::file_call(cap, proto::SET_FLAGS, [proto::NONBLOCK, 0, 0], &[]);
        }
        match new_fd(cap, kind & SOCK_CLOEXEC != 0) {
            Ok(fd) => Ok(fd),
            Err(error) => {
                kernel::cap_delete(cap);
                Err(error)
            }
        }
    }

    fn socketpair(_domain: c_int, _kind: c_int, _protocol: c_int, _sv: &mut [c_int; 2]) -> Result<()> {
        Err(Errno(EAFNOSUPPORT))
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

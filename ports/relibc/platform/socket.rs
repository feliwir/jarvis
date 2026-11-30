//! Sockets: not yet; networking comes with the network server.

use super::{
    super::{PalSocket, types::c_int},
    Sys,
};
use crate::{
    error::{Errno, Result},
    header::{
        errno::EAFNOSUPPORT,
        sys_socket::{msghdr, socklen_t},
    },
    out::Out,
};

const UNSUPPORTED: Errno = Errno(EAFNOSUPPORT);

impl PalSocket for Sys {
    fn accept(_socket: c_int, _address_dst: Option<&mut [u8]>) -> Result<(c_int, socklen_t)> {
        Err(UNSUPPORTED)
    }
    fn bind(_socket: c_int, _address_raw: &[u8]) -> Result<()> {
        Err(UNSUPPORTED)
    }
    fn connect(_socket: c_int, _address_raw: &[u8]) -> Result<c_int> {
        Err(UNSUPPORTED)
    }
    fn getpeername(_socket: c_int, _address_dst: &mut [u8]) -> Result<socklen_t> {
        Err(UNSUPPORTED)
    }
    fn getsockname(_socket: c_int, _address_dst: &mut [u8]) -> Result<socklen_t> {
        Err(UNSUPPORTED)
    }
    fn getsockopt(_socket: c_int, _level: c_int, _option_name: c_int, _option_value: &mut [u8]) -> Result<socklen_t> {
        Err(UNSUPPORTED)
    }
    fn listen(_socket: c_int, _backlog: c_int) -> Result<()> {
        Err(UNSUPPORTED)
    }
    fn recvfrom(_socket: c_int, _buf: Out<[u8]>, _flags: c_int, _address_raw: Option<&mut [u8]>) -> Result<(usize, socklen_t)> {
        Err(UNSUPPORTED)
    }
    unsafe fn recvmsg(_socket: c_int, _msg: *mut msghdr, _flags: c_int) -> Result<usize> {
        Err(UNSUPPORTED)
    }
    unsafe fn sendmsg(_socket: c_int, _msg: *const msghdr, _flags: c_int) -> Result<usize> {
        Err(UNSUPPORTED)
    }
    fn sendto(_socket: c_int, _buf: &[u8], _flags: c_int, _dest_addr: Option<&[u8]>) -> Result<usize> {
        Err(UNSUPPORTED)
    }
    fn setsockopt(_socket: c_int, _level: c_int, _option_name: c_int, _option_value: &[u8]) -> Result<()> {
        Err(UNSUPPORTED)
    }
    fn shutdown(_socket: c_int, _how: c_int) -> Result<()> {
        Err(UNSUPPORTED)
    }
    fn socket(_domain: c_int, _kind: c_int, _protocol: c_int) -> Result<c_int> {
        Err(UNSUPPORTED)
    }
    fn socketpair(_domain: c_int, _kind: c_int, _protocol: c_int, _sv: &mut [c_int; 2]) -> Result<()> {
        Err(UNSUPPORTED)
    }
}

//! Where name lookups go: the first `nameserver` in `/etc/resolv.conf`, as
//! on Unix, or else the name server DHCP gave the network server.
//!
//! Compiled as `header::netdb::sys` (not as part of the platform module).

use crate::{
    error::Errno,
    fs::File,
    header::{errno, fcntl},
    io::{BufRead, BufReader},
};
use alloc::string::String;

pub fn get_dns_server() -> Result<String, Errno> {
    if let Ok(file) = File::open(c"/etc/resolv.conf".into(), fcntl::O_RDONLY) {
        for line in BufReader::new(file).lines().map_while(core::result::Result::ok) {
            if let Some(server) = line.trim().strip_prefix("nameserver") {
                return Ok(server.trim().into());
            }
        }
    }
    crate::platform::sys::socket::dns_server().ok_or(Errno(errno::EIO))
}

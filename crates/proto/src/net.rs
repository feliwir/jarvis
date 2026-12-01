//! The network server's protocol.
//!
//! The network capability (badge [`NETWORK_BADGE`]; init holds it and
//! processes inherit it in `process::SLOT_NET`) makes sockets
//! ([`SOCKET`]) and reports the interface ([`STATUS`]). A socket is a
//! file (`crate::file`): READ and WRITE carry a TCP stream's bytes, STAT,
//! GET_FLAGS (which also gives [`TCP`] or [`UDP`] as its second result)
//! and SET_FLAGS (non-blocking) work as on other files, and
//! releasing the last capability closes it. The calls below do the rest.
//!
//! Addresses are IPv4, as a `u32` with the first octet in the high byte;
//! ports are plain numbers. A call that has to wait for the network
//! (connecting, accepting, reading with nothing there, writing to a full
//! buffer) waits, unless the socket is non-blocking: then it fails with
//! `WouldBlock`, or `InProgress` for a connect.
//!
//! Replies: first word `file::OK` or a `file::Error`, then results.

/// `[kind]` ([`TCP`] or [`UDP`]) → a new socket, as a capability.
pub const SOCKET: u64 = 70;
/// → data: [`Status`].
pub const STATUS: u64 = 71;
/// `[address, port]`: connects a TCP socket (waits until it is up), or
/// sets a UDP socket's default destination.
pub const CONNECT: u64 = 72;
/// `[address, port]` (0 for any) → `[port]`: the local address.
pub const BIND: u64 = 73;
/// `[backlog]`: a bound TCP socket takes connections.
pub const LISTEN: u64 = 74;
/// → `[address, port]` of the peer, and the connection as a new socket
/// capability. Waits for one.
pub const ACCEPT: u64 = 75;
/// `[address, port]`, data: one UDP datagram → `[bytes]`.
pub const SEND_TO: u64 = 76;
/// `[max]` → `[bytes, address, port]`, data: one UDP datagram (cut to
/// `max`). Waits for one.
pub const RECEIVE_FROM: u64 = 77;
/// `[how]` ([`SHUT_WRITE`] and/or [`SHUT_READ`]).
pub const SHUTDOWN: u64 = 78;
/// → `[address, port]` of this end.
pub const LOCAL_NAME: u64 = 79;
/// → `[address, port]` of the other end.
pub const PEER_NAME: u64 = 80;

pub const TCP: u64 = 1;
pub const UDP: u64 = 2;
pub const SHUT_READ: u64 = 1;
pub const SHUT_WRITE: u64 = 2;

/// Badge of the network capability.
pub const NETWORK_BADGE: u64 = 1;

/// An IPv4 address from its octets.
pub const fn address(octets: [u8; 4]) -> u32 {
    u32::from_be_bytes(octets)
}

/// The interface, as [`STATUS`] reports it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Status {
    pub mac: [u8; 6],
    /// Whether DHCP gave an address.
    pub configured: bool,
    pub address: u32,
    pub prefix: u8,
    pub gateway: u32,
    /// Name servers; 0 for none.
    pub dns: [u32; 3],
}

impl Status {
    pub const SIZE: usize = 6 + 1 + 4 + 1 + 4 + 12;

    pub fn to_bytes(&self) -> [u8; Self::SIZE] {
        let mut bytes = [0; Self::SIZE];
        bytes[..6].copy_from_slice(&self.mac);
        bytes[6] = self.configured as u8;
        bytes[7..11].copy_from_slice(&self.address.to_le_bytes());
        bytes[11] = self.prefix;
        bytes[12..16].copy_from_slice(&self.gateway.to_le_bytes());
        for (index, server) in self.dns.iter().enumerate() {
            bytes[16 + index * 4..20 + index * 4].copy_from_slice(&server.to_le_bytes());
        }
        bytes
    }

    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        let bytes = bytes.get(..Self::SIZE)?;
        let word = |at: usize| u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
        Some(Self {
            mac: bytes[..6].try_into().ok()?,
            configured: bytes[6] != 0,
            address: word(7),
            prefix: bytes[11],
            gateway: word(12),
            dns: [word(16), word(20), word(24)],
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_round_trips() {
        let status = Status {
            mac: [0x52, 0x54, 0, 0x12, 0x34, 0x56],
            configured: true,
            address: address([10, 0, 2, 15]),
            prefix: 24,
            gateway: address([10, 0, 2, 2]),
            dns: [address([10, 0, 2, 3]), 0, 0],
        };
        assert_eq!(Status::from_bytes(&status.to_bytes()), Some(status));
        assert_eq!(address([10, 0, 2, 15]), 0x0a00_020f);
    }
}

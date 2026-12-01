//! The network server.
//!
//! Owns the virtio network device (through the driver library in
//! `crates/drivers/virtio-net`) and runs TCP/IP on it with smoltcp. It
//! gets an address by DHCP and offers sockets as files (protocol in
//! `jarvis_proto::net`): badge [`NETWORK_BADGE`] is the network, which
//! makes sockets; every socket has a badge of its own.
//!
//! All state belongs to the serving thread. Two helper threads only wake
//! it, by message: one when the stack's timers are due (and, while no
//! interrupt has come, every tick, to look for frames), one when the
//! device interrupts. Calls that must wait for the network are saved and
//! answered when the stack has moved on.
//!
//! Started by init with its endpoint (all rights) and the device
//! authority. Init then sends [`CONFIGURE`] with where the device's
//! registers are, and the device's interrupt if it has one.
#![no_std]
#![no_main]

extern crate alloc;

use alloc::collections::BTreeMap;
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use jarvis_proto::file::{self as proto, Error, Kind, Stat};
use jarvis_proto::net::{self, NETWORK_BADGE};
use jarvis_user::server::{Answer, serve};
use jarvis_user::syscall::MAP_WRITE;
use jarvis_user::watch::Watchers;
use jarvis_user::{
    CapId, MessageBuffer, Received, Rights, cap_delete, cap_derive, exit, irq_wait, map,
    memory_create, recv, reply, reply_save, set_name, system_info, thread_create,
};
use jarvis_virtio::Layout;
use jarvis_virtio_net::{MTU, Net};
use smoltcp::iface::{Config, Interface, SocketHandle, SocketSet};
use smoltcp::phy::{self, DeviceCapabilities, Medium};
use smoltcp::socket::{dhcpv4, tcp, udp};
use smoltcp::time::{Duration, Instant};
use smoltcp::wire::{EthernetAddress, HardwareAddress, IpAddress, IpCidr, IpEndpoint, Ipv4Address};

/// `[CONFIGURE, BAR address, BAR size, layout]`, data: the interrupt
/// status offset (`u16`) and the interrupt line (`u8`, 255 for none);
/// capability: the interrupt, if any → `[OK]` once the device is up.
pub const CONFIGURE: u64 = 100;

const MESSAGE_BUFFER: u64 = 0x0000_0020_0000_0000;
const TIMER_MESSAGE_BUFFER: u64 = 0x0000_0020_0001_0000;
const IRQ_MESSAGE_BUFFER: u64 = 0x0000_0020_0002_0000;
const DEVICE: u64 = 0x0000_0030_0000_0000;
const TIMER_STACK: u64 = 0x0000_0040_0000_0000;
const IRQ_STACK: u64 = 0x0000_0040_0010_0000;
const STACK_PAGES: u64 = 8;

/// Badges of the helper threads' messages.
const TIMER_BADGE: u64 = 1 << 62;
const IRQ_BADGE: u64 = (1 << 62) | 1;
/// Sockets' badges start here.
const FIRST_SOCKET: u64 = 16;

const TCP_BUFFER: usize = 64 * 1024;
const UDP_PACKETS: usize = 32;
const UDP_BUFFER: usize = 64 * 1024;
/// Connections a listening socket keeps ready, at most.
const MAX_BACKLOG: usize = 8;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
const FIRST_EPHEMERAL: u16 = 49152;

/// The tick the timer thread should wake at.
static WAKE_AT: AtomicU64 = AtomicU64::new(0);
/// Changed, with a wake-up for the timer thread, whenever [`WAKE_AT`]
/// moves earlier: the thread is asleep until the time it read before.
static WAKE_AT_MOVED: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
/// Set once the device has interrupted: frames no longer need looking
/// for on every tick.
static INTERRUPTS: AtomicBool = AtomicBool::new(false);
static TIMER_ENDPOINT: AtomicU64 = AtomicU64::new(u64::MAX);
static IRQ_ENDPOINT: AtomicU64 = AtomicU64::new(u64::MAX);
static IRQ: AtomicU64 = AtomicU64::new(u64::MAX);
static ISR: AtomicU64 = AtomicU64::new(0);

fn now() -> Instant {
    let info = system_info();
    Instant::from_millis((info.ticks * 1000 / info.tick_hz.max(1) as u64) as i64)
}

fn ticks_from(at: Instant) -> u64 {
    let info = system_info();
    (at.total_millis().max(0) as u64 * info.tick_hz as u64).div_ceil(1000)
}

/// The timer thread: wakes the server when the stack asks for it.
extern "C" fn timer_main(_: u64) -> ! {
    let endpoint = CapId::from_raw(TIMER_ENDPOINT.load(Ordering::Relaxed)).expect("set first");
    let Ok(mut buffer) = MessageBuffer::install(TIMER_MESSAGE_BUFFER) else {
        jarvis_user::thread_exit(core::ptr::null())
    };
    loop {
        let moved = WAKE_AT_MOVED.load(Ordering::Relaxed);
        let ticks = system_info().ticks;
        let mut at = WAKE_AT.load(Ordering::Relaxed);
        if !INTERRUPTS.load(Ordering::Relaxed) {
            // Without interrupts, frames are looked for every tick.
            at = at.min(ticks + 1);
        }
        // Until then, or until the server wants to be woken earlier
        // than that: a connection it has just begun, say, whose first
        // retry is due long before whatever the stack was waiting for.
        let _ = jarvis_user::raw_syscall(
            jarvis_user::syscall::FUTEX_WAIT,
            [
                WAKE_AT_MOVED.as_ptr() as u64,
                moved as u64,
                at.max(ticks + 1),
                0,
                0,
                0,
            ],
        );
        if WAKE_AT_MOVED.load(Ordering::Relaxed) != moved {
            // The time changed: look at it again.
            continue;
        }
        let _ = buffer.send(endpoint, [0; 4], None, 0);
    }
}

/// The interrupt thread: acknowledges the device's interrupts and wakes
/// the server for each.
extern "C" fn irq_main(_: u64) -> ! {
    let endpoint = CapId::from_raw(IRQ_ENDPOINT.load(Ordering::Relaxed)).expect("set first");
    let irq = CapId::from_raw(IRQ.load(Ordering::Relaxed)).expect("set first");
    let isr = ISR.load(Ordering::Relaxed);
    let Ok(mut buffer) = MessageBuffer::install(IRQ_MESSAGE_BUFFER) else {
        jarvis_user::thread_exit(core::ptr::null())
    };
    loop {
        if irq_wait(irq).is_err() {
            jarvis_user::thread_exit(core::ptr::null())
        }
        // Reading the status acknowledges it, so the line can be unmasked
        // at the next wait without firing again at once.
        // SAFETY: the device's registers stay mapped.
        let status = unsafe { jarvis_virtio::read::<u8>(isr) };
        if status != 0 {
            INTERRUPTS.store(true, Ordering::Relaxed);
            let _ = buffer.send(endpoint, [0; 4], None, 0);
        }
    }
}

fn start_thread(entry: extern "C" fn(u64) -> !, stack: u64) -> Option<()> {
    let memory = memory_create(STACK_PAGES).ok()?;
    map(memory, stack, MAP_WRITE).ok()?;
    thread_create(entry, stack + STACK_PAGES * 4096, 0).ok()?;
    Some(())
}

/// The device as smoltcp sees it.
struct Device<'a>(&'a mut Net);

struct Receive(Vec<u8>);
struct Transmit<'a>(&'a mut Net);

impl phy::RxToken for Receive {
    fn consume<R, F: FnOnce(&[u8]) -> R>(self, f: F) -> R {
        f(&self.0)
    }
}

impl phy::TxToken for Transmit<'_> {
    fn consume<R, F: FnOnce(&mut [u8]) -> R>(self, length: usize, f: F) -> R {
        let mut f = Some(f);
        // A buffer was free when the token was made, and only this token
        // uses it.
        match self
            .0
            .send(length, |frame| (f.take().expect("once"))(frame))
        {
            Some(result) => result,
            None => (f.take().expect("not called"))(&mut vec![0; length]),
        }
    }
}

impl phy::Device for Device<'_> {
    type RxToken<'a>
        = Receive
    where
        Self: 'a;
    type TxToken<'a>
        = Transmit<'a>
    where
        Self: 'a;

    fn receive(&mut self, _: Instant) -> Option<(Receive, Transmit<'_>)> {
        if !self.0.can_send() {
            return None;
        }
        let frame = self.0.receive(|frame| frame.to_vec())?;
        Some((Receive(frame), Transmit(self.0)))
    }

    fn transmit(&mut self, _: Instant) -> Option<Transmit<'_>> {
        self.0.can_send().then_some(Transmit(self.0))
    }

    fn capabilities(&self) -> DeviceCapabilities {
        let mut capabilities = DeviceCapabilities::default();
        capabilities.medium = Medium::Ethernet;
        capabilities.max_transmission_unit = MTU;
        capabilities
    }
}

/// A call waiting for the network.
enum Wait {
    Connect(CapId),
    Accept(CapId),
    Read {
        reply: CapId,
        max: usize,
    },
    /// The bytes still to send, and how many were sent already.
    Write {
        reply: CapId,
        data: Vec<u8>,
        sent: usize,
    },
    ReceiveFrom {
        reply: CapId,
        max: usize,
    },
}

impl Wait {
    fn reply(&self) -> CapId {
        match self {
            Self::Connect(reply) | Self::Accept(reply) => *reply,
            Self::Read { reply, .. }
            | Self::Write { reply, .. }
            | Self::ReceiveFrom { reply, .. } => *reply,
        }
    }
}

enum Role {
    /// A TCP socket: unconnected, connecting or connected.
    Tcp(SocketHandle),
    /// A TCP socket taking connections: the sockets listening for them.
    Listener(Vec<SocketHandle>),
    Udp(SocketHandle),
}

struct Socket {
    kind: Role,
    /// The local port it was bound to, if any.
    port: u16,
    /// Where a UDP socket sends by default (`CONNECT`).
    peer: Option<IpEndpoint>,
    nonblocking: bool,
    /// When a connect began, to tell a timeout from a refusal.
    connecting_since: Option<Instant>,
    waiting: Option<Wait>,
    /// Who waits for it to be ready (`proto::WATCH`).
    watchers: Watchers,
}

struct Server {
    endpoint: CapId,
    net: Net,
    interface: Interface,
    sockets: SocketSet<'static>,
    dhcp: SocketHandle,
    status: net::Status,
    open: BTreeMap<u64, Socket>,
    next_badge: u64,
    next_port: u16,
    /// TCP sockets whose files are closed but which are still saying
    /// goodbye to their peer.
    closing: Vec<SocketHandle>,
}

type Outcome = Result<Answer, Error>;

fn done(words: [u64; 3]) -> Outcome {
    Ok(Answer::words([proto::OK, words[0], words[1], words[2]]))
}

fn endpoint_words(endpoint: Option<IpEndpoint>) -> [u64; 3] {
    match endpoint {
        Some(IpEndpoint {
            addr: IpAddress::Ipv4(address),
            port,
        }) => [u32::from(address) as u64, port as u64, 0],
        _ => [0; 3],
    }
}

fn endpoint_from(address: u64, port: u64) -> IpEndpoint {
    IpEndpoint::new(
        IpAddress::Ipv4(Ipv4Address::from(address as u32)),
        port as u16,
    )
}

fn tcp_socket() -> tcp::Socket<'static> {
    let mut socket = tcp::Socket::new(
        tcp::SocketBuffer::new(vec![0; TCP_BUFFER]),
        tcp::SocketBuffer::new(vec![0; TCP_BUFFER]),
    );
    socket.set_nagle_enabled(false);
    socket
}

fn udp_socket() -> udp::Socket<'static> {
    udp::Socket::new(
        udp::PacketBuffer::new(
            vec![udp::PacketMetadata::EMPTY; UDP_PACKETS],
            vec![0; UDP_BUFFER],
        ),
        udp::PacketBuffer::new(
            vec![udp::PacketMetadata::EMPTY; UDP_PACKETS],
            vec![0; UDP_BUFFER],
        ),
    )
}

impl Server {
    fn handle(&mut self, buffer: &mut MessageBuffer, request: Received) -> Answer {
        let answer = if request.closed {
            self.close(request.badge);
            Answer::Later
        } else if request.badge == TIMER_BADGE || request.badge == IRQ_BADGE {
            Answer::Later
        } else {
            let result = if request.badge == NETWORK_BADGE {
                self.network(buffer, &request)
            } else {
                self.socket(buffer, &request)
            };
            match result {
                Ok(answer) => answer,
                Err(error) => {
                    if let Some(cap) = request.cap {
                        let _ = cap_delete(cap);
                    }
                    Answer::status(error as u64)
                }
            }
        };
        self.poll(buffer);
        answer
    }

    /// Lets the stack work, then answers what can be answered and tells
    /// the timer thread when to come back.
    fn poll(&mut self, buffer: &mut MessageBuffer) {
        for _ in 0..8 {
            let at = now();
            let mut device = Device(&mut self.net);
            self.interface.poll(at, &mut device, &mut self.sockets);
            self.dhcp_events();
            if !self.serve_waiting(buffer) {
                break;
            }
        }
        self.refresh_watchers();
        self.closing.retain(|&handle| {
            let state = self.sockets.get::<tcp::Socket>(handle).state();
            let gone = matches!(state, tcp::State::Closed | tcp::State::TimeWait);
            if gone {
                self.sockets.remove(handle);
            }
            !gone
        });
        let at = now();
        let next = self
            .interface
            .poll_at(at, &self.sockets)
            .unwrap_or(at + Duration::from_secs(1));
        let wake_at = ticks_from(next);
        if wake_at < WAKE_AT.swap(wake_at, Ordering::Relaxed) {
            WAKE_AT_MOVED.fetch_add(1, Ordering::Relaxed);
            let _ = jarvis_user::futex_wake(WAKE_AT_MOVED.as_ptr(), 1);
        }
    }

    /// What is ready on a socket now.
    fn readiness(&self, role: &Role) -> u64 {
        match role {
            Role::Tcp(handle) => {
                let tcp = self.sockets.get::<tcp::Socket>(*handle);
                let mut ready = 0;
                if tcp.can_recv() || (!tcp.may_recv() && !connecting(tcp.state())) {
                    ready |= proto::READABLE;
                }
                if tcp.can_send() {
                    ready |= proto::WRITABLE;
                }
                if tcp.state() == tcp::State::Closed || !tcp.may_recv() && !connecting(tcp.state())
                {
                    // Gone, or the peer finished: a write fails or a read
                    // ends, at once.
                    ready |= proto::HANGUP;
                    if tcp.state() == tcp::State::Closed {
                        ready |= proto::WRITABLE;
                    }
                }
                ready
            }
            Role::Listener(handles) => {
                let any = handles.iter().any(|&handle| {
                    !matches!(
                        self.sockets.get::<tcp::Socket>(handle).state(),
                        tcp::State::Listen | tcp::State::SynReceived
                    )
                });
                if any { proto::READABLE } else { 0 }
            }
            Role::Udp(handle) => {
                let udp = self.sockets.get::<udp::Socket>(*handle);
                let mut ready = 0;
                if udp.can_recv() {
                    ready |= proto::READABLE;
                }
                if udp.can_send() {
                    ready |= proto::WRITABLE;
                }
                ready
            }
        }
    }

    /// Tells every socket's watchers what is ready now.
    fn refresh_watchers(&mut self) {
        let badges: Vec<u64> = self.open.keys().copied().collect();
        for badge in badges {
            let ready = self.readiness(&self.open[&badge].kind);
            self.open
                .get_mut(&badge)
                .expect("listed above")
                .watchers
                .ready(ready);
        }
    }

    fn dhcp_events(&mut self) {
        let event = self.sockets.get_mut::<dhcpv4::Socket>(self.dhcp).poll();
        match event {
            None => {}
            Some(dhcpv4::Event::Configured(config)) => {
                self.interface.update_ip_addrs(|addresses| {
                    addresses.clear();
                    let _ = addresses.push(IpCidr::Ipv4(config.address));
                });
                match config.router {
                    Some(router) => {
                        let _ = self.interface.routes_mut().add_default_ipv4_route(router);
                    }
                    None => {
                        self.interface.routes_mut().remove_default_ipv4_route();
                    }
                }
                self.status.configured = true;
                self.status.address = config.address.address().into();
                self.status.prefix = config.address.prefix_len();
                self.status.gateway = config.router.map_or(0, u32::from);
                self.status.dns = [0; 3];
                for (slot, server) in self.status.dns.iter_mut().zip(config.dns_servers.iter()) {
                    *slot = (*server).into();
                }
            }
            Some(dhcpv4::Event::Deconfigured) => {
                self.interface
                    .update_ip_addrs(|addresses| addresses.clear());
                self.interface.routes_mut().remove_default_ipv4_route();
                self.status.configured = false;
            }
        }
    }

    fn network(&mut self, buffer: &mut MessageBuffer, request: &Received) -> Outcome {
        let [op, a, _, _] = request.words;
        match op {
            net::SOCKET => {
                let kind = match a {
                    net::TCP => Role::Tcp(self.sockets.add(tcp_socket())),
                    net::UDP => Role::Udp(self.sockets.add(udp_socket())),
                    _ => return Err(Error::BadRequest),
                };
                self.add_socket(kind, 0)
            }
            net::STATUS => {
                buffer.data_mut()[..net::Status::SIZE].copy_from_slice(&self.status.to_bytes());
                Ok(Answer::Reply {
                    words: [proto::OK, 0, 0, 0],
                    cap: None,
                    length: net::Status::SIZE,
                })
            }
            _ => Err(Error::NotSupported),
        }
    }

    /// Hands out a capability to a new socket.
    fn add_socket(&mut self, kind: Role, port: u16) -> Outcome {
        let badge = self.next_badge;
        let Ok(cap) = cap_derive(self.endpoint, Rights::SEND | Rights::GRANT, badge) else {
            self.remove_kind(kind);
            return Err(Error::NoSpace);
        };
        self.next_badge += 1;
        self.open.insert(
            badge,
            Socket {
                kind,
                port,
                peer: None,
                nonblocking: false,
                connecting_since: None,
                waiting: None,
                watchers: Watchers::new(),
            },
        );
        Ok(Answer::Reply {
            words: [proto::OK, 0, 0, 0],
            cap: Some(cap),
            length: 0,
        })
    }

    fn remove_kind(&mut self, kind: Role) {
        match kind {
            Role::Tcp(handle) | Role::Udp(handle) => {
                self.sockets.remove(handle);
            }
            Role::Listener(handles) => {
                for handle in handles {
                    self.sockets.remove(handle);
                }
            }
        }
    }

    /// The last capability to a socket is gone.
    fn close(&mut self, badge: u64) {
        let Some(socket) = self.open.remove(&badge) else {
            return;
        };
        if let Some(wait) = socket.waiting {
            let _ = cap_delete(wait.reply());
        }
        let mut watchers = socket.watchers;
        watchers.close();
        match socket.kind {
            Role::Tcp(handle) => {
                let tcp = self.sockets.get_mut::<tcp::Socket>(handle);
                if tcp.is_open() {
                    // A goodbye to the peer, which takes a while.
                    tcp.close();
                    self.closing.push(handle);
                } else {
                    self.sockets.remove(handle);
                }
            }
            kind => self.remove_kind(kind),
        }
    }

    fn ephemeral_port(&mut self) -> u16 {
        let port = self.next_port;
        self.next_port = if port == u16::MAX {
            FIRST_EPHEMERAL
        } else {
            port + 1
        };
        port
    }

    fn socket(&mut self, buffer: &mut MessageBuffer, request: &Received) -> Outcome {
        let badge = request.badge;
        let [op, a, b, _] = request.words;
        let socket = self.open.get(&badge).ok_or(Error::BadRequest)?;
        if socket.waiting.is_some()
            && matches!(
                op,
                proto::READ
                    | proto::WRITE
                    | net::CONNECT
                    | net::ACCEPT
                    | net::RECEIVE_FROM
                    | net::SEND_TO
            )
        {
            // One waiting call per socket.
            return Err(Error::Busy);
        }
        match op {
            proto::STAT => {
                let stat = Stat {
                    kind: Kind::Socket as u32,
                    mode: 0o600,
                    inode: badge,
                    links: 1,
                    ..Stat::default()
                };
                buffer.data_mut()[..Stat::SIZE].copy_from_slice(&stat.to_bytes());
                Ok(Answer::Reply {
                    words: [proto::OK, 0, 0, 0],
                    cap: None,
                    length: Stat::SIZE,
                })
            }
            proto::GET_FLAGS => {
                let flags = proto::READ_ACCESS
                    | proto::WRITE_ACCESS
                    | if socket.nonblocking {
                        proto::NONBLOCK
                    } else {
                        0
                    };
                let protocol = match socket.kind {
                    Role::Udp(_) => net::UDP,
                    _ => net::TCP,
                };
                done([flags, protocol, 0])
            }
            proto::WATCH => {
                let notification = request.cap.ok_or(Error::BadRequest)?;
                let ready = self.readiness(&socket.kind);
                let now = self
                    .open
                    .get_mut(&badge)
                    .expect("found above")
                    .watchers
                    .watch(a, notification, ready);
                done([now, 0, 0])
            }
            proto::SET_FLAGS => {
                self.open.get_mut(&badge).expect("found above").nonblocking =
                    a & proto::NONBLOCK != 0;
                done([0; 3])
            }
            net::BIND => self.bind(badge, a, b),
            net::CONNECT => self.connect(badge, a, b),
            net::LISTEN => self.listen(badge, a as usize),
            net::ACCEPT => self.wait_or(badge, Wait::Accept, |server| server.try_accept(badge)),
            proto::READ => {
                let max = (a as usize).min(proto::IO_MAX);
                self.wait_or(
                    badge,
                    |reply| Wait::Read { reply, max },
                    |server| server.try_read(badge, buffer, max),
                )
            }
            net::RECEIVE_FROM => {
                let max = (a as usize).min(proto::IO_MAX);
                self.wait_or(
                    badge,
                    |reply| Wait::ReceiveFrom { reply, max },
                    |server| server.try_receive_from(badge, buffer, max),
                )
            }
            proto::WRITE => {
                let data = buffer.data()[..request.length].to_vec();
                self.write(badge, data)
            }
            net::SEND_TO => {
                let data = &buffer.data()[..request.length];
                self.send_to(badge, Some(endpoint_from(a, b)), data)
            }
            net::SHUTDOWN => {
                if let Role::Tcp(handle) = socket.kind
                    && a & net::SHUT_WRITE != 0
                {
                    self.sockets.get_mut::<tcp::Socket>(handle).close();
                }
                done([0; 3])
            }
            net::LOCAL_NAME => {
                let local = match &socket.kind {
                    Role::Tcp(handle) => self.sockets.get::<tcp::Socket>(*handle).local_endpoint(),
                    _ => None,
                };
                let address = self.status.address as u64;
                match local {
                    Some(_) => done(endpoint_words(local)),
                    None => done([address, socket.port as u64, 0]),
                }
            }
            net::PEER_NAME => {
                let peer = match &socket.kind {
                    Role::Tcp(handle) => self.sockets.get::<tcp::Socket>(*handle).remote_endpoint(),
                    Role::Udp(_) => socket.peer,
                    Role::Listener(_) => None,
                };
                peer.map_or(Err(Error::NotConnected), |peer| {
                    done(endpoint_words(Some(peer)))
                })
            }
            _ => Err(Error::NotSupported),
        }
    }

    /// Answers at once if `attempt` can, otherwise saves the call (or
    /// fails with `WouldBlock` for a non-blocking socket).
    fn wait_or(
        &mut self,
        badge: u64,
        wait: impl FnOnce(CapId) -> Wait,
        attempt: impl FnOnce(&mut Self) -> Option<Outcome>,
    ) -> Outcome {
        if let Some(outcome) = attempt(self) {
            return outcome;
        }
        let socket = self.open.get_mut(&badge).expect("checked by the caller");
        if socket.nonblocking {
            return Err(Error::WouldBlock);
        }
        let reply = reply_save().map_err(|_| Error::NoSpace)?;
        socket.waiting = Some(wait(reply));
        Ok(Answer::Later)
    }

    fn bind(&mut self, badge: u64, _address: u64, port: u64) -> Outcome {
        let port = match port as u16 {
            0 => self.ephemeral_port(),
            port => port,
        };
        let in_use = self.open.values().any(|s| s.port == port);
        let socket = self.open.get_mut(&badge).expect("checked");
        if socket.port != 0 {
            return Err(Error::BadRequest);
        }
        if in_use {
            return Err(Error::AddressInUse);
        }
        socket.port = port;
        if let Role::Udp(handle) = socket.kind {
            self.sockets
                .get_mut::<udp::Socket>(handle)
                .bind(port)
                .map_err(|_| Error::AddressInUse)?;
        }
        done([port as u64, 0, 0])
    }

    fn connect(&mut self, badge: u64, address: u64, port: u64) -> Outcome {
        let remote = endpoint_from(address, port);
        if !self.status.configured {
            return Err(Error::Unreachable);
        }
        let socket = self.open.get(&badge).expect("checked");
        match socket.kind {
            Role::Udp(_) => {
                if socket.port == 0 {
                    self.bind(badge, 0, 0)?;
                }
                self.open.get_mut(&badge).expect("checked").peer = Some(remote);
                done([0; 3])
            }
            Role::Listener(_) => Err(Error::AlreadyConnected),
            Role::Tcp(handle) => {
                let port = match socket.port {
                    0 => self.ephemeral_port(),
                    port => port,
                };
                let tcp = self.sockets.get_mut::<tcp::Socket>(handle);
                if tcp.is_open() {
                    return Err(Error::AlreadyConnected);
                }
                tcp.set_timeout(Some(CONNECT_TIMEOUT));
                tcp.connect(self.interface.context(), remote, port)
                    .map_err(|_| Error::Unreachable)?;
                let socket = self.open.get_mut(&badge).expect("checked");
                socket.port = port;
                socket.connecting_since = Some(now());
                if socket.nonblocking {
                    return Err(Error::InProgress);
                }
                let reply = reply_save().map_err(|_| Error::NoSpace)?;
                socket.waiting = Some(Wait::Connect(reply));
                Ok(Answer::Later)
            }
        }
    }

    fn listen(&mut self, badge: u64, backlog: usize) -> Outcome {
        let socket = self.open.get_mut(&badge).expect("checked");
        let Role::Tcp(handle) = socket.kind else {
            return Err(Error::NotSupported);
        };
        if socket.port == 0 {
            return Err(Error::BadRequest);
        }
        let port = socket.port;
        let backlog = backlog.clamp(1, MAX_BACKLOG);
        let mut handles = vec![handle];
        while handles.len() < backlog {
            handles.push(self.sockets.add(tcp_socket()));
        }
        for &handle in &handles {
            self.sockets
                .get_mut::<tcp::Socket>(handle)
                .listen(port)
                .map_err(|_| Error::AddressInUse)?;
        }
        self.open.get_mut(&badge).expect("checked").kind = Role::Listener(handles);
        done([0; 3])
    }

    fn try_accept(&mut self, badge: u64) -> Option<Outcome> {
        let socket = self.open.get_mut(&badge)?;
        let Role::Listener(handles) = &mut socket.kind else {
            return Some(Err(Error::BadRequest));
        };
        let port = socket.port;
        let ready = handles.iter().position(|&handle| {
            !matches!(
                self.sockets.get::<tcp::Socket>(handle).state(),
                tcp::State::Listen | tcp::State::SynReceived
            )
        })?;
        let handle = handles[ready];
        // A fresh socket takes its place in the backlog.
        let mut fresh = tcp_socket();
        let _ = fresh.listen(port);
        handles[ready] = self.sockets.add(fresh);
        let peer = self.sockets.get::<tcp::Socket>(handle).remote_endpoint();
        Some(
            self.add_socket(Role::Tcp(handle), port)
                .map(|answer| match answer {
                    Answer::Reply { cap, .. } => {
                        let [address, port, _] = endpoint_words(peer);
                        Answer::Reply {
                            words: [proto::OK, address, port, 0],
                            cap,
                            length: 0,
                        }
                    }
                    other => other,
                }),
        )
    }

    fn try_read(&mut self, badge: u64, buffer: &mut MessageBuffer, max: usize) -> Option<Outcome> {
        let socket = self.open.get(&badge)?;
        match socket.kind {
            Role::Tcp(handle) => {
                let tcp = self.sockets.get_mut::<tcp::Socket>(handle);
                if tcp.can_recv() {
                    let n = tcp.recv_slice(&mut buffer.data_mut()[..max]).unwrap_or(0);
                    return Some(Ok(Answer::Reply {
                        words: [proto::OK, n as u64, 0, 0],
                        cap: None,
                        length: n,
                    }));
                }
                if !tcp.may_recv() {
                    // The peer finished, or the connection is gone: the end.
                    return match tcp.state() {
                        tcp::State::Closed if socket.connecting_since.is_none() => {
                            Some(Err(Error::NotConnected))
                        }
                        _ => Some(done([0; 3])),
                    };
                }
                None
            }
            Role::Udp(_) => self.try_receive_from(badge, buffer, max).map(|outcome| {
                outcome.map(|answer| match answer {
                    Answer::Reply { words, length, .. } => Answer::Reply {
                        words: [words[0], words[1], 0, 0],
                        cap: None,
                        length,
                    },
                    other => other,
                })
            }),
            Role::Listener(_) => Some(Err(Error::NotConnected)),
        }
    }

    fn try_receive_from(
        &mut self,
        badge: u64,
        buffer: &mut MessageBuffer,
        max: usize,
    ) -> Option<Outcome> {
        let Role::Udp(handle) = self.open.get(&badge)?.kind else {
            return Some(Err(Error::NotSupported));
        };
        let udp = self.sockets.get_mut::<udp::Socket>(handle);
        let (n, meta) = udp.recv_slice(&mut buffer.data_mut()[..max]).ok()?;
        let [address, port, _] = endpoint_words(Some(meta.endpoint));
        Some(Ok(Answer::Reply {
            words: [proto::OK, n as u64, address, port],
            cap: None,
            length: n,
        }))
    }

    fn write(&mut self, badge: u64, data: Vec<u8>) -> Outcome {
        let socket = self.open.get(&badge).expect("checked");
        match socket.kind {
            Role::Udp(_) => {
                let peer = socket.peer.ok_or(Error::NotConnected)?;
                self.send_to(badge, Some(peer), &data)
            }
            Role::Listener(_) => Err(Error::NotConnected),
            Role::Tcp(handle) => {
                let nonblocking = socket.nonblocking;
                let tcp = self.sockets.get_mut::<tcp::Socket>(handle);
                if !tcp.may_send() {
                    return Err(if tcp.is_open() {
                        Error::NotConnected
                    } else {
                        Error::BrokenPipe
                    });
                }
                let sent = tcp.send_slice(&data).unwrap_or(0);
                if sent == data.len() {
                    return done([sent as u64, 0, 0]);
                }
                if nonblocking {
                    return if sent > 0 {
                        done([sent as u64, 0, 0])
                    } else {
                        Err(Error::WouldBlock)
                    };
                }
                // The rest goes as the peer takes it.
                let reply = reply_save().map_err(|_| Error::NoSpace)?;
                self.open.get_mut(&badge).expect("checked").waiting =
                    Some(Wait::Write { reply, data, sent });
                Ok(Answer::Later)
            }
        }
    }

    fn send_to(&mut self, badge: u64, to: Option<IpEndpoint>, data: &[u8]) -> Outcome {
        let to = to.ok_or(Error::NotConnected)?;
        if !self.status.configured {
            return Err(Error::Unreachable);
        }
        if self.open.get(&badge).expect("checked").port == 0 {
            self.bind(badge, 0, 0)?;
        }
        let Role::Udp(handle) = self.open.get(&badge).expect("checked").kind else {
            return Err(Error::NotSupported);
        };
        let udp = self.sockets.get_mut::<udp::Socket>(handle);
        match udp.send_slice(data, to) {
            Ok(()) => done([data.len() as u64, 0, 0]),
            Err(udp::SendError::BufferFull) => Err(Error::WouldBlock),
            Err(_) => Err(Error::Unreachable),
        }
    }

    /// Answers saved calls the stack can now answer. Returns whether any
    /// was, as that may give the stack more to do.
    fn serve_waiting(&mut self, buffer: &mut MessageBuffer) -> bool {
        let badges: Vec<u64> = self
            .open
            .iter()
            .filter(|(_, socket)| socket.waiting.is_some())
            .map(|(&badge, _)| badge)
            .collect();
        let mut any = false;
        for badge in badges {
            let Some(mut wait) = self.open.get_mut(&badge).and_then(|s| s.waiting.take()) else {
                continue;
            };
            let outcome = match &mut wait {
                Wait::Connect(_) => self.connect_outcome(badge),
                Wait::Accept(_) => self.try_accept(badge),
                Wait::Read { max, .. } => self.try_read(badge, buffer, *max),
                Wait::ReceiveFrom { max, .. } => self.try_receive_from(badge, buffer, *max),
                Wait::Write { data, sent, .. } => self.continue_write(badge, data, sent),
            };
            match outcome {
                Some(outcome) => {
                    any = true;
                    send_answer(buffer, wait.reply(), outcome);
                }
                // Not yet.
                None => self.open.get_mut(&badge).expect("present").waiting = Some(wait),
            }
        }
        any
    }

    /// Sends more of a waiting write; an outcome once all is sent or the
    /// connection is gone.
    fn continue_write(&mut self, badge: u64, data: &[u8], sent: &mut usize) -> Option<Outcome> {
        let Role::Tcp(handle) = self.open.get(&badge)?.kind else {
            return Some(Err(Error::BadRequest));
        };
        let tcp = self.sockets.get_mut::<tcp::Socket>(handle);
        if !tcp.may_send() {
            return Some(Err(Error::BrokenPipe));
        }
        *sent += tcp.send_slice(&data[*sent..]).unwrap_or(0);
        (*sent == data.len()).then(|| done([*sent as u64, 0, 0]))
    }

    fn connect_outcome(&mut self, badge: u64) -> Option<Outcome> {
        let socket = self.open.get_mut(&badge)?;
        let Role::Tcp(handle) = socket.kind else {
            return Some(Err(Error::BadRequest));
        };
        let state = self.sockets.get::<tcp::Socket>(handle).state();
        match state {
            tcp::State::SynSent | tcp::State::SynReceived => None,
            tcp::State::Closed => {
                let since = socket.connecting_since.take();
                let timed_out = since.is_some_and(|since| now() - since >= CONNECT_TIMEOUT);
                Some(Err(if timed_out {
                    Error::TimedOut
                } else {
                    Error::ConnectionRefused
                }))
            }
            _ => {
                socket.connecting_since = None;
                Some(done([0; 3]))
            }
        }
    }
}

/// Whether a TCP socket is still being connected.
fn connecting(state: tcp::State) -> bool {
    matches!(state, tcp::State::SynSent | tcp::State::SynReceived)
}

fn send_answer(buffer: &mut MessageBuffer, reply: CapId, outcome: Outcome) {
    match outcome {
        Ok(Answer::Reply { words, cap, length }) => {
            let pass = cap.map(|cap| (cap, Rights::SEND | Rights::GRANT));
            let _ = buffer.reply_to(reply, words, pass, length);
            if let Some(cap) = cap {
                let _ = cap_delete(cap);
            }
        }
        Ok(_) => {
            let _ = buffer.reply_to(reply, [proto::OK, 0, 0, 0], None, 0);
        }
        Err(error) => {
            let _ = buffer.reply_to(reply, [error as u64, 0, 0, 0], None, 0);
        }
    }
    let _ = cap_delete(reply);
}

#[unsafe(no_mangle)]
extern "C" fn _start(_arg: u64, endpoint: u64, authority: u64) -> ! {
    let _ = set_name("net");
    let (Some(endpoint), Some(authority)) = (CapId::from_raw(endpoint), CapId::from_raw(authority))
    else {
        exit(1)
    };
    let Ok(mut buffer) = MessageBuffer::install(MESSAGE_BUFFER) else {
        exit(2)
    };
    // The first call says where the device is.
    let (mut net, irq) = loop {
        let Ok(request) = recv(endpoint) else {
            continue;
        };
        let [op, bar, size, packed] = request.words;
        let data = buffer.data();
        if op != CONFIGURE || request.length < 3 {
            let _ = reply([Error::BadRequest as u64, 0, 0, 0], None);
            continue;
        }
        let isr = u16::from_le_bytes([data[0], data[1]]);
        let layout = Layout::unpack(bar, size, packed, isr);
        match Net::start(authority, &layout, DEVICE) {
            Some(net) => {
                let _ = reply([proto::OK, 0, 0, 0], None);
                break (net, request.cap);
            }
            None => {
                let _ = reply([Error::NotSupported as u64, 0, 0, 0], None);
                exit(3)
            }
        }
    };

    let mac = net.mac();
    let mut config = Config::new(HardwareAddress::Ethernet(EthernetAddress(mac)));
    config.random_seed = system_info().ticks
        ^ u64::from_le_bytes([mac[0], mac[1], mac[2], mac[3], mac[4], mac[5], 0x4a, 0x76]);
    let interface = Interface::new(config, &mut Device(&mut net), now());
    let mut sockets = SocketSet::new(Vec::new());
    let dhcp = sockets.add(dhcpv4::Socket::new());

    // The helper threads, each with a capability of its own badge.
    let (Ok(timer), Ok(interrupt)) = (
        cap_derive(endpoint, Rights::SEND, TIMER_BADGE),
        cap_derive(endpoint, Rights::SEND, IRQ_BADGE),
    ) else {
        exit(4)
    };
    TIMER_ENDPOINT.store(timer.to_raw(), Ordering::Relaxed);
    if start_thread(timer_main, TIMER_STACK).is_none() {
        exit(5)
    }
    if let Some(irq) = irq {
        IRQ_ENDPOINT.store(interrupt.to_raw(), Ordering::Relaxed);
        IRQ.store(irq.to_raw(), Ordering::Relaxed);
        ISR.store(net.interrupt_status_address(), Ordering::Relaxed);
        let _ = start_thread(irq_main, IRQ_STACK);
    }

    let mut server = Server {
        endpoint,
        status: net::Status {
            mac,
            ..net::Status::default()
        },
        net,
        interface,
        sockets,
        dhcp,
        open: BTreeMap::new(),
        next_badge: FIRST_SOCKET,
        next_port: FIRST_EPHEMERAL,
        closing: Vec::new(),
    };
    server.poll(&mut buffer);
    serve(endpoint, &mut buffer, |buffer, request| {
        server.handle(buffer, request)
    })
}

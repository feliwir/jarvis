//! The local socket server: Unix domain stream sockets.
//!
//! Protocol in `jarvis_proto::local`: badge [`LOCAL_BADGE`] makes
//! sockets; every socket has a badge of its own, and the endpoint watches
//! badges, so the server knows when a socket's last capability is gone.
//! Names live in this server's own namespace (they are not files).
//!
//! A connection is two byte queues, one per direction. Capabilities
//! passed along (`SCM_RIGHTS`) wait in their direction at the position in
//! the stream where they were passed, and arrive with the byte there.
//! Reads that find nothing, writes that find no room and accepts with no
//! connection are saved and answered when the other side moves.
//!
//! Started by init with its endpoint (all rights).
#![no_std]
#![no_main]

extern crate alloc;

use alloc::collections::{BTreeMap, VecDeque};
use alloc::vec::Vec;

use jarvis_proto::file::{self as proto, Error, Kind, Stat};
use jarvis_proto::local::{self, LOCAL_BADGE};
use jarvis_proto::net;
use jarvis_user::server::{Answer, serve};
use jarvis_user::watch::Watchers;
use jarvis_user::{
    CapId, MessageBuffer, Received, Rights, cap_delete, cap_derive, exit, reply_save, reply_to,
    set_name,
};

const MESSAGE_BUFFER: u64 = 0x0000_0020_0000_0000;
/// Bytes one direction holds before writers wait.
const CAPACITY: usize = 256 * 1024;
/// Capabilities waiting in one direction, at most.
const MAX_PASSED: usize = 256;
/// Sockets at once.
const MAX_SOCKETS: usize = 4096;
const MAX_BACKLOG: usize = 64;
/// Sockets' badges start here.
const FIRST_SOCKET: u64 = 16;

/// A capability passed along, and where in the stream it arrives.
struct Passed {
    at: u64,
    words: [u64; 3],
    cap: CapId,
}

struct WaitingRead {
    reply: CapId,
    max: usize,
}

struct WaitingWrite {
    reply: CapId,
    data: Vec<u8>,
}

/// One direction of a connection.
#[derive(Default)]
struct Direction {
    data: VecDeque<u8>,
    /// Bytes ever read and ever written: positions in the stream.
    read: u64,
    written: u64,
    passed: VecDeque<Passed>,
    /// The writing side is gone: readers see the end once the data is.
    closed: bool,
    waiting_reads: VecDeque<WaitingRead>,
    waiting_writes: VecDeque<WaitingWrite>,
}

impl Direction {
    /// Bytes a read may take now: up to the next passed capabilities that
    /// are not due yet.
    fn readable(&self) -> usize {
        match self.passed.iter().find(|p| p.at > self.read) {
            Some(next) => ((next.at - self.read) as usize).min(self.data.len()),
            None => self.data.len(),
        }
    }

    fn release(&mut self) {
        for passed in self.passed.drain(..) {
            let _ = cap_delete(passed.cap);
        }
        for read in self.waiting_reads.drain(..) {
            let _ = reply_to(read.reply, [proto::OK, 0, 0, 0], None);
        }
        for write in self.waiting_writes.drain(..) {
            let _ = reply_to(write.reply, [Error::BrokenPipe as u64, 0, 0, 0], None);
        }
    }
}

/// A connection: `directions[side]` is what socket `side` reads.
struct Connection {
    directions: [Direction; 2],
    /// The badges of the two sockets, while they live (the accepting side
    /// has none until accepted).
    sockets: [Option<u64>; 2],
    /// Names of each side (what it is bound to, or the name it connected
    /// to for the connecting side's peer).
    names: [Vec<u8>; 2],
}

enum State {
    Unbound,
    Bound,
    Listening {
        backlog: usize,
        /// Connections waiting to be accepted.
        pending: VecDeque<u64>,
        waiting: VecDeque<CapId>,
    },
    Connected {
        connection: u64,
        side: usize,
    },
}

struct Socket {
    state: State,
    name: Vec<u8>,
    nonblocking: bool,
    watchers: Watchers,
    /// Capabilities that arrived with the data last read, for TAKE.
    taken: VecDeque<([u64; 3], CapId)>,
}

impl Socket {
    fn new(state: State) -> Self {
        Self {
            state,
            name: Vec::new(),
            nonblocking: false,
            watchers: Watchers::new(),
            taken: VecDeque::new(),
        }
    }

    fn drop_taken(&mut self) {
        for (_, cap) in self.taken.drain(..) {
            let _ = cap_delete(cap);
        }
    }
}

struct Server {
    endpoint: CapId,
    sockets: BTreeMap<u64, Socket>,
    connections: BTreeMap<u64, Connection>,
    /// Bound names, by the socket bound to them.
    names: BTreeMap<Vec<u8>, u64>,
    next_badge: u64,
    next_connection: u64,
}

type Outcome = Result<Answer, Error>;

fn done(words: [u64; 3]) -> Outcome {
    Ok(Answer::words([proto::OK, words[0], words[1], words[2]]))
}

impl Server {
    fn handle(&mut self, buffer: &mut MessageBuffer, request: Received) -> Answer {
        if request.closed {
            self.closed(buffer, request.badge);
            return Answer::Later;
        }
        let result = if request.badge == LOCAL_BADGE {
            match request.words[0] {
                net::SOCKET => self.new_socket(State::Unbound).map(|(_, answer)| answer),
                _ => Err(Error::NotSupported),
            }
        } else {
            let connection = self.connection_of(request.badge);
            let result = self.request(buffer, &request);
            if let Some(connection) = connection {
                self.pump(buffer, connection);
            }
            self.refresh(request.badge);
            result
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
    }

    fn connection_of(&self, badge: u64) -> Option<u64> {
        match self.sockets.get(&badge)?.state {
            State::Connected { connection, .. } => Some(connection),
            _ => None,
        }
    }

    /// A new socket and a capability to it.
    fn new_socket(&mut self, state: State) -> Result<(u64, Answer), Error> {
        if self.sockets.len() >= MAX_SOCKETS {
            return Err(Error::NoSpace);
        }
        let badge = self.next_badge;
        let cap = cap_derive(self.endpoint, Rights::SEND | Rights::GRANT, badge)
            .map_err(|_| Error::NoSpace)?;
        self.next_badge += 1;
        self.sockets.insert(badge, Socket::new(state));
        Ok((
            badge,
            Answer::Reply {
                words: [proto::OK, 0, 0, 0],
                cap: Some(cap),
                length: 0,
            },
        ))
    }

    fn request(&mut self, buffer: &mut MessageBuffer, request: &Received) -> Outcome {
        let badge = request.badge;
        let [op, a, b, c] = request.words;
        let data = &buffer.data()[..request.length];
        let socket = self.sockets.get_mut(&badge).ok_or(Error::BadRequest)?;
        match op {
            net::BIND => {
                if !matches!(socket.state, State::Unbound) {
                    return Err(Error::BadRequest);
                }
                if data.is_empty() || data.len() > local::NAME_MAX {
                    return Err(Error::InvalidPath);
                }
                if self.names.contains_key(data) {
                    return Err(Error::AddressInUse);
                }
                socket.state = State::Bound;
                socket.name = data.to_vec();
                self.names.insert(data.to_vec(), badge);
                done([0; 3])
            }
            net::LISTEN => {
                let backlog = (a as usize).clamp(1, MAX_BACKLOG);
                match &mut socket.state {
                    State::Bound => {
                        socket.state = State::Listening {
                            backlog,
                            pending: VecDeque::new(),
                            waiting: VecDeque::new(),
                        };
                        done([0; 3])
                    }
                    State::Listening { backlog: old, .. } => {
                        *old = backlog;
                        done([0; 3])
                    }
                    _ => Err(Error::BadRequest),
                }
            }
            net::CONNECT => self.connect(badge, data),
            net::ACCEPT => {
                let nonblocking = socket.nonblocking;
                let State::Listening {
                    pending, waiting, ..
                } = &mut socket.state
                else {
                    return Err(Error::BadRequest);
                };
                match pending.pop_front() {
                    Some(connection) => self.hand_out(connection),
                    None if nonblocking => Err(Error::WouldBlock),
                    None => {
                        let reply = reply_save().map_err(|_| Error::NoSpace)?;
                        waiting.push_back(reply);
                        Ok(Answer::Later)
                    }
                }
            }
            net::LOCAL_NAME => {
                let name = socket.name.clone();
                with_data(buffer, &name)
            }
            net::PEER_NAME => {
                let State::Connected { connection, side } = socket.state else {
                    return Err(Error::NotConnected);
                };
                let name = self.connections[&connection].names[1 - side].clone();
                with_data(buffer, &name)
            }
            proto::READ => {
                let max = (a as usize).min(proto::IO_MAX);
                let State::Connected { connection, side } = socket.state else {
                    return Err(Error::NotConnected);
                };
                let nonblocking = socket.nonblocking;
                if let Some(answer) = self.try_read(buffer, badge, connection, side, max) {
                    return Ok(answer);
                }
                if nonblocking {
                    return Err(Error::WouldBlock);
                }
                let reply = reply_save().map_err(|_| Error::NoSpace)?;
                self.connections
                    .get_mut(&connection)
                    .expect("connected")
                    .directions[side]
                    .waiting_reads
                    .push_back(WaitingRead { reply, max });
                Ok(Answer::Later)
            }
            proto::WRITE => {
                let State::Connected { connection, side } = socket.state else {
                    return Err(Error::NotConnected);
                };
                let nonblocking = socket.nonblocking;
                let peer_gone = self.connections[&connection].sockets[1 - side].is_none()
                    && !self.is_pending(connection);
                let direction = &mut self
                    .connections
                    .get_mut(&connection)
                    .expect("connected")
                    .directions[1 - side];
                if peer_gone || direction.closed {
                    return Err(Error::BrokenPipe);
                }
                if direction.data.len() + data.len() <= CAPACITY
                    && direction.waiting_writes.is_empty()
                {
                    direction.data.extend(data);
                    direction.written += data.len() as u64;
                    return done([data.len() as u64, 0, 0]);
                }
                if nonblocking {
                    return Err(Error::WouldBlock);
                }
                let reply = reply_save().map_err(|_| Error::NoSpace)?;
                direction.waiting_writes.push_back(WaitingWrite {
                    reply,
                    data: data.to_vec(),
                });
                Ok(Answer::Later)
            }
            local::PASS => {
                let cap = request.cap.ok_or(Error::BadRequest)?;
                let State::Connected { connection, side } = socket.state else {
                    return Err(Error::NotConnected);
                };
                let direction = &mut self
                    .connections
                    .get_mut(&connection)
                    .expect("connected")
                    .directions[1 - side];
                if direction.passed.len() >= MAX_PASSED {
                    return Err(Error::NoSpace);
                }
                // After any writes still waiting for room.
                let at = direction.written
                    + direction
                        .waiting_writes
                        .iter()
                        .map(|w| w.data.len() as u64)
                        .sum::<u64>();
                direction.passed.push_back(Passed {
                    at,
                    words: [a, b, c],
                    cap,
                });
                done([0; 3])
            }
            local::TAKE => match socket.taken.pop_front() {
                // Each kind with the rights it was passed with: a memory
                // object's are read and write, a file's send.
                Some((words, cap)) => Ok(Answer::ReplyWith {
                    words: [proto::OK, words[0], words[1], words[2]],
                    cap,
                    rights: if words[0] == local::PASSED_MEMORY {
                        Rights::READ | Rights::WRITE | Rights::GRANT
                    } else {
                        Rights::SEND | Rights::GRANT
                    },
                }),
                None => Err(Error::NotFound),
            },
            proto::WATCH => {
                let notification = request.cap.ok_or(Error::BadRequest)?;
                let ready = self.readiness(badge);
                let socket = self.sockets.get_mut(&badge).expect("found above");
                let now = socket.watchers.watch(a, notification, ready);
                done([now, 0, 0])
            }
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
                // The third result tells a local socket from a network one.
                done([flags, net::TCP, local::LOCAL_FLAGS_MARK])
            }
            proto::SET_FLAGS => {
                socket.nonblocking = a & proto::NONBLOCK != 0;
                done([0; 3])
            }
            net::SHUTDOWN => {
                if let State::Connected { connection, side } = socket.state
                    && a & net::SHUT_WRITE != 0
                {
                    self.connections
                        .get_mut(&connection)
                        .expect("connected")
                        .directions[1 - side]
                        .closed = true;
                }
                done([0; 3])
            }
            _ => Err(Error::NotSupported),
        }
    }

    /// Whether `connection` waits in a listener's backlog (its accepting
    /// side has no socket yet, but will).
    fn is_pending(&self, connection: u64) -> bool {
        self.sockets.values().any(|s| match &s.state {
            State::Listening { pending, .. } => pending.contains(&connection),
            _ => false,
        })
    }

    fn connect(&mut self, badge: u64, name: &[u8]) -> Outcome {
        if !matches!(self.sockets[&badge].state, State::Unbound | State::Bound) {
            return Err(Error::AlreadyConnected);
        }
        let listener = *self.names.get(name).ok_or(Error::ConnectionRefused)?;
        let id = self.next_connection;
        let own_name = self.sockets[&badge].name.clone();
        let State::Listening {
            backlog,
            pending,
            waiting,
        } = &mut self.sockets.get_mut(&listener).expect("named").state
        else {
            return Err(Error::ConnectionRefused);
        };
        if pending.len() >= *backlog {
            return Err(Error::ConnectionRefused);
        }
        self.next_connection += 1;
        // Side 0 connects, side 1 is accepted.
        self.connections.insert(
            id,
            Connection {
                directions: [Direction::default(), Direction::default()],
                sockets: [Some(badge), None],
                names: [own_name, name.to_vec()],
            },
        );
        let waiter = waiting.pop_front();
        pending.push_back(id);
        self.sockets.get_mut(&badge).expect("checked").state = State::Connected {
            connection: id,
            side: 0,
        };
        if let Some(reply) = waiter {
            // An accept was waiting: it gets this connection now.
            let State::Listening { pending, .. } =
                &mut self.sockets.get_mut(&listener).expect("named").state
            else {
                unreachable!("checked above")
            };
            pending.pop_back();
            send_outcome(reply, self.hand_out(id));
        }
        self.refresh(listener);
        done([0; 3])
    }

    /// Gives the accepting side of `connection` a socket.
    fn hand_out(&mut self, connection: u64) -> Outcome {
        if !self.connections.contains_key(&connection) {
            return Err(Error::ConnectionReset);
        }
        let (badge, answer) = self.new_socket(State::Connected {
            connection,
            side: 1,
        })?;
        let entry = self.connections.get_mut(&connection).expect("pending");
        entry.sockets[1] = Some(badge);
        self.sockets.get_mut(&badge).expect("just made").name = entry.names[1].clone();
        Ok(answer)
    }

    /// Answers a read on side `side` of `connection` if it need not wait.
    fn try_read(
        &mut self,
        buffer: &mut MessageBuffer,
        badge: u64,
        connection: u64,
        side: usize,
        max: usize,
    ) -> Option<Answer> {
        // The accepting side has no socket until accepted, but is there.
        let pending = self.is_pending(connection);
        let entry = self.connections.get_mut(&connection)?;
        let peer_gone = entry.sockets[1 - side].is_none() && !pending;
        let direction = &mut entry.directions[side];
        let socket = self.sockets.get_mut(&badge)?;
        socket.drop_taken();
        let available = direction.readable();
        if available == 0 && !(peer_gone || direction.closed) && max > 0 {
            return None;
        }
        // Capabilities due here arrive with this read.
        let mut due = 0;
        if available > 0 {
            while direction
                .passed
                .front()
                .is_some_and(|p| p.at <= direction.read)
            {
                let passed = direction.passed.pop_front().expect("just seen");
                socket.taken.push_back((passed.words, passed.cap));
                due += 1;
            }
        }
        let n = available.min(max);
        for (slot, byte) in buffer.data_mut()[..n]
            .iter_mut()
            .zip(direction.data.drain(..n))
        {
            *slot = byte;
        }
        direction.read += n as u64;
        Some(Answer::Reply {
            words: [proto::OK, n as u64, due, 0],
            cap: None,
            length: n,
        })
    }

    /// Moves a connection forward: waiting writes while there is room,
    /// waiting reads while there is data (or the end).
    fn pump(&mut self, buffer: &mut MessageBuffer, connection: u64) {
        for side in 0..2 {
            loop {
                let Some(entry) = self.connections.get_mut(&connection) else {
                    return;
                };
                let direction = &mut entry.directions[side];
                let Some(write) = direction.waiting_writes.front() else {
                    break;
                };
                if direction.data.len() + write.data.len() > CAPACITY {
                    break;
                }
                let write = direction.waiting_writes.pop_front().expect("just seen");
                direction.data.extend(&write.data);
                direction.written += write.data.len() as u64;
                let _ = reply_to(
                    write.reply,
                    [proto::OK, write.data.len() as u64, 0, 0],
                    None,
                );
            }
            loop {
                let Some(entry) = self.connections.get(&connection) else {
                    return;
                };
                let Some(badge) = entry.sockets[side] else {
                    break;
                };
                let Some(read) = entry.directions[side].waiting_reads.front() else {
                    break;
                };
                let max = read.max;
                match self.try_read(buffer, badge, connection, side, max) {
                    Some(Answer::Reply { words, length, .. }) => {
                        let read = self
                            .connections
                            .get_mut(&connection)
                            .expect("seen")
                            .directions[side]
                            .waiting_reads
                            .pop_front()
                            .expect("seen");
                        let _ = buffer.reply_to(read.reply, words, None, length);
                    }
                    _ => break,
                }
            }
        }
        if let Some(entry) = self.connections.get(&connection) {
            let badges: Vec<u64> = entry.sockets.iter().flatten().copied().collect();
            for badge in badges {
                self.refresh(badge);
            }
        }
    }

    /// What is ready on socket `badge`.
    fn readiness(&self, badge: u64) -> u64 {
        let Some(socket) = self.sockets.get(&badge) else {
            return proto::HANGUP;
        };
        match &socket.state {
            State::Listening { pending, .. } => {
                if pending.is_empty() {
                    0
                } else {
                    proto::READABLE
                }
            }
            State::Connected { connection, side } => {
                let entry = &self.connections[connection];
                let peer_gone = entry.sockets[1 - side].is_none() && !self.is_pending(*connection);
                let incoming = &entry.directions[*side];
                let outgoing = &entry.directions[1 - side];
                let mut ready = 0;
                if incoming.readable() > 0 || incoming.closed || peer_gone {
                    ready |= proto::READABLE;
                }
                if outgoing.data.len() < CAPACITY && outgoing.waiting_writes.is_empty() || peer_gone
                {
                    ready |= proto::WRITABLE;
                }
                if peer_gone {
                    ready |= proto::HANGUP;
                }
                ready
            }
            State::Unbound | State::Bound => 0,
        }
    }

    fn refresh(&mut self, badge: u64) {
        let ready = self.readiness(badge);
        if let Some(socket) = self.sockets.get_mut(&badge) {
            socket.watchers.ready(ready);
        }
    }

    /// The last capability to socket `badge` is gone.
    fn closed(&mut self, buffer: &mut MessageBuffer, badge: u64) {
        let Some(mut socket) = self.sockets.remove(&badge) else {
            return;
        };
        socket.drop_taken();
        socket.watchers.close();
        if self.names.get(&socket.name) == Some(&badge) {
            self.names.remove(&socket.name);
        }
        match socket.state {
            State::Listening {
                pending, waiting, ..
            } => {
                for reply in waiting {
                    let _ = reply_to(reply, [Error::BadRequest as u64, 0, 0, 0], None);
                }
                // Connections never accepted: their other side sees the end.
                for connection in pending {
                    self.end_side(buffer, connection, 1);
                }
            }
            State::Connected { connection, side } => self.end_side(buffer, connection, side),
            State::Unbound | State::Bound => {}
        }
    }

    /// Side `side` of `connection` is gone.
    fn end_side(&mut self, buffer: &mut MessageBuffer, connection: u64, side: usize) {
        let Some(entry) = self.connections.get_mut(&connection) else {
            return;
        };
        entry.sockets[side] = None;
        // What it would have read goes; what it wrote stays for the peer.
        entry.directions[side].release();
        entry.directions[1 - side].closed = true;
        // A connection still in a listener's backlog stays: it is accepted
        // later, and its accepting side then reads the end.
        if entry.sockets[1 - side].is_none() && !self.is_pending(connection) {
            let mut entry = self.connections.remove(&connection).expect("seen");
            for direction in &mut entry.directions {
                direction.release();
            }
            return;
        }
        self.pump(buffer, connection);
    }
}

fn with_data(buffer: &mut MessageBuffer, bytes: &[u8]) -> Outcome {
    buffer.data_mut()[..bytes.len()].copy_from_slice(bytes);
    Ok(Answer::Reply {
        words: [proto::OK, bytes.len() as u64, 0, 0],
        cap: None,
        length: bytes.len(),
    })
}

/// Answers a saved call with `outcome`.
fn send_outcome(reply: CapId, outcome: Outcome) {
    match outcome {
        Ok(Answer::Reply { words, cap, .. }) => {
            let _ = reply_to(
                reply,
                words,
                cap.map(|cap| (cap, Rights::SEND | Rights::GRANT)),
            );
            if let Some(cap) = cap {
                let _ = cap_delete(cap);
            }
        }
        Ok(_) => {
            let _ = reply_to(reply, [proto::OK, 0, 0, 0], None);
        }
        Err(error) => {
            let _ = reply_to(reply, [error as u64, 0, 0, 0], None);
        }
    }
}

#[unsafe(no_mangle)]
extern "C" fn _start(_arg: u64, endpoint: u64) -> ! {
    let _ = set_name("local");
    let Some(endpoint) = CapId::from_raw(endpoint) else {
        exit(1)
    };
    let Ok(mut buffer) = MessageBuffer::install(MESSAGE_BUFFER) else {
        exit(2)
    };
    let mut server = Server {
        endpoint,
        sockets: BTreeMap::new(),
        connections: BTreeMap::new(),
        names: BTreeMap::new(),
        next_badge: FIRST_SOCKET,
        next_connection: 0,
    };
    serve(endpoint, &mut buffer, |buffer, request| {
        server.handle(buffer, request)
    })
}

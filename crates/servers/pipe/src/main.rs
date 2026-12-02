//! The pipe server.
//!
//! Unix pipes, spoken to through the file protocol (`jarvis_proto::file`).
//! Badge 1 is the factory: [`PIPE_CREATE`](proto::PIPE_CREATE) on it makes
//! a pipe and returns its read end; [`PIPE_WRITER`](proto::PIPE_WRITER) on
//! a read end returns a write end. Each end is its own badge, and the
//! endpoint watches badges, so the server knows when every copy of an end
//! is gone: readers then see the end of the data, writers a broken pipe.
//!
//! Reads that find no data and writes that find no room are saved and
//! answered once the other side moves.
//!
//! The factory also makes pseudo-terminals (see [`pty`]), the null
//! device and a source of random bytes.
//!
//! Started by init with its endpoint (all rights).
#![no_std]
#![no_main]

extern crate alloc;

mod pty;

use alloc::collections::{BTreeMap, VecDeque};
use alloc::vec::Vec;

use jarvis_proto::file::{self as proto, Error, Kind, Stat};
use jarvis_user::server::{Answer, serve};
use jarvis_user::watch::Watchers;
use jarvis_user::{CapId, MessageBuffer, Received, Rights, cap_derive, exit, set_name};

const FACTORY_BADGE: u64 = 1;
const MESSAGE_BUFFER: u64 = 0x0000_0020_0000_0000;
/// Bytes a pipe holds before writers wait.
const CAPACITY: usize = 64 * 1024;
/// Pipe ends at once, to bound the server's memory.
const MAX_ENDS: usize = 4096;

pub(crate) struct WaitingRead {
    pub(crate) reply: CapId,
    pub(crate) max: usize,
}

struct WaitingWrite {
    reply: CapId,
    data: Vec<u8>,
}

#[derive(Default)]
struct Pipe {
    data: VecDeque<u8>,
    /// Read and write ends still held by someone.
    readers: u32,
    writers: u32,
    waiting_reads: VecDeque<WaitingRead>,
    waiting_writes: VecDeque<WaitingWrite>,
    /// Who waits for the read end, and the write end, to be ready
    /// (`proto::WATCH`).
    watch_read: Watchers,
    watch_write: Watchers,
}

impl Pipe {
    /// What is ready on the read end, or the write end.
    fn readiness(&self, write: bool) -> u64 {
        if write {
            if self.readers == 0 {
                proto::WRITABLE | proto::HANGUP
            } else if self.data.len() < CAPACITY && self.waiting_writes.is_empty() {
                proto::WRITABLE
            } else {
                0
            }
        } else {
            let mut ready = 0;
            if !self.data.is_empty() || self.writers == 0 {
                ready |= proto::READABLE;
            }
            if self.writers == 0 {
                ready |= proto::HANGUP;
            }
            ready
        }
    }

    /// Tells watchers what is ready now.
    fn refresh(&mut self) {
        let (read, write) = (self.readiness(false), self.readiness(true));
        self.watch_read.ready(read);
        self.watch_write.ready(write);
    }
}

struct End {
    pipe: u64,
    write: bool,
    nonblocking: bool,
}

struct Server {
    endpoint: CapId,
    pipes: BTreeMap<u64, Pipe>,
    ends: BTreeMap<u64, End>,
    /// Badges of devices, and whether each is the random one.
    nulls: BTreeMap<u64, bool>,
    ptys: pty::Ptys,
    next_badge: u64,
    next_pipe: u64,
}

pub(crate) fn status(error: Error) -> [u64; 4] {
    [error as u64, 0, 0, 0]
}

impl Server {
    fn handle(&mut self, buffer: &mut MessageBuffer, request: Received) -> Answer {
        if request.closed {
            self.nulls.remove(&request.badge);
            self.ptys.closed(buffer, request.badge);
            self.end_closed(buffer, request.badge);
            return Answer::Later;
        }
        let result = if request.badge == FACTORY_BADGE {
            match request.words[0] {
                proto::PIPE_CREATE => self.create(),
                proto::NULL_OPEN => self.device(false),
                proto::RANDOM_OPEN => self.device(true),
                proto::PTY_CREATE => self.ptys.create(self.endpoint, &mut self.next_badge),
                _ => Err(Error::NotSupported),
            }
        } else if let Some(&random) = self.nulls.get(&request.badge) {
            self.null_request(buffer, &request, random)
        } else if self.ptys.owns(request.badge) {
            self.ptys
                .request(buffer, &request, self.endpoint, &mut self.next_badge)
        } else {
            let pipe = self.ends.get(&request.badge).map(|end| end.pipe);
            let result = self.request(buffer, &request);
            // Whatever the call did may have made an end ready.
            if let Some(pipe) = pipe.and_then(|id| self.pipes.get_mut(&id)) {
                pipe.refresh();
            }
            result
        };
        if result.is_err()
            && let Some(cap) = request.cap
        {
            let _ = jarvis_user::cap_delete(cap);
        }
        result.unwrap_or_else(|error| Answer::words(status(error)))
    }

    /// Hands out a new end of `pipe`.
    fn new_end(&mut self, pipe: u64, write: bool) -> Result<Answer, Error> {
        if self.ends.len() >= MAX_ENDS {
            return Err(Error::NoSpace);
        }
        let badge = self.next_badge;
        let cap = cap_derive(self.endpoint, Rights::SEND | Rights::GRANT, badge)
            .map_err(|_| Error::NoSpace)?;
        self.next_badge += 1;
        self.ends.insert(
            badge,
            End {
                pipe,
                write,
                nonblocking: false,
            },
        );
        let pipe = self
            .pipes
            .get_mut(&pipe)
            .expect("ends belong to live pipes");
        if write {
            pipe.writers += 1;
        } else {
            pipe.readers += 1;
        }
        Ok(Answer::Reply {
            words: [proto::OK, 0, 0, 0],
            cap: Some(cap),
            length: 0,
        })
    }

    /// A device of its own: the null device (reads end at once, writes
    /// vanish) or a source of random bytes.
    fn device(&mut self, random: bool) -> Result<Answer, Error> {
        if self.nulls.len() >= MAX_ENDS {
            return Err(Error::NoSpace);
        }
        let badge = self.next_badge;
        let cap = cap_derive(self.endpoint, Rights::SEND | Rights::GRANT, badge)
            .map_err(|_| Error::NoSpace)?;
        self.next_badge += 1;
        self.nulls.insert(badge, random);
        Ok(Answer::Reply {
            words: [proto::OK, 0, 0, 0],
            cap: Some(cap),
            length: 0,
        })
    }

    fn null_request(
        &mut self,
        buffer: &mut MessageBuffer,
        request: &Received,
        random: bool,
    ) -> Result<Answer, Error> {
        match request.words[0] {
            proto::READ if random => {
                let n = (request.words[1] as usize).min(proto::IO_MAX);
                fill_random(&mut buffer.data_mut()[..n]);
                Ok(Answer::Reply {
                    words: [proto::OK, n as u64, 0, 0],
                    cap: None,
                    length: n,
                })
            }
            proto::READ => Ok(Answer::words([proto::OK, 0, 0, 0])),
            proto::WRITE => Ok(Answer::words([proto::OK, request.length as u64, 0, 0])),
            proto::STAT => {
                let stat = Stat {
                    kind: Kind::Terminal as u32,
                    mode: 0o666,
                    inode: 0,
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
            proto::SEEK => Ok(Answer::words([proto::OK, 0, 0, 0])),
            proto::GET_FLAGS => Ok(Answer::words([
                proto::OK,
                proto::READ_ACCESS | proto::WRITE_ACCESS,
                0,
                0,
            ])),
            proto::SET_FLAGS => Ok(Answer::status(proto::OK)),
            // Always ready.
            proto::WATCH => {
                if let Some(cap) = request.cap {
                    let _ = jarvis_user::cap_delete(cap);
                }
                let ready = request.words[1] & (proto::READABLE | proto::WRITABLE);
                Ok(Answer::words([proto::OK, ready, 0, 0]))
            }
            _ => Err(Error::NotSupported),
        }
    }

    fn create(&mut self) -> Result<Answer, Error> {
        let id = self.next_pipe;
        self.next_pipe += 1;
        self.pipes.insert(id, Pipe::default());
        let answer = self.new_end(id, false);
        if answer.is_err() {
            self.pipes.remove(&id);
        }
        answer
    }

    fn request(&mut self, buffer: &mut MessageBuffer, request: &Received) -> Result<Answer, Error> {
        let [op, a, _, _] = request.words;
        let end = self.ends.get_mut(&request.badge).ok_or(Error::BadRequest)?;
        let (id, write, nonblocking) = (end.pipe, end.write, end.nonblocking);
        match op {
            proto::READ if !write => {
                let max = (a as usize).min(proto::IO_MAX);
                let pipe = self.pipes.get_mut(&id).expect("ends belong to live pipes");
                if !pipe.data.is_empty() || pipe.writers == 0 || max == 0 {
                    let n = take(pipe, &mut buffer.data_mut()[..max]);
                    // The answer is sent last, so the buffer must not be
                    // reused before then: waiting writers are answered
                    // without data.
                    self.pump(buffer, id, Some(n));
                    return Ok(Answer::Reply {
                        words: [proto::OK, n as u64, 0, 0],
                        cap: None,
                        length: n,
                    });
                }
                if nonblocking {
                    return Err(Error::WouldBlock);
                }
                let reply = jarvis_user::reply_save().map_err(|_| Error::NoSpace)?;
                pipe.waiting_reads.push_back(WaitingRead { reply, max });
                Ok(Answer::Later)
            }
            proto::WRITE if write => {
                let pipe = self.pipes.get_mut(&id).expect("ends belong to live pipes");
                if pipe.readers == 0 {
                    return Err(Error::BrokenPipe);
                }
                let length = request.length;
                if pipe.data.len() + length <= CAPACITY && pipe.waiting_writes.is_empty() {
                    pipe.data.extend(&buffer.data()[..length]);
                    self.pump(buffer, id, None);
                    return Ok(Answer::words([proto::OK, length as u64, 0, 0]));
                }
                if nonblocking {
                    return Err(Error::WouldBlock);
                }
                let mut data = Vec::new();
                data.try_reserve_exact(length).map_err(|_| Error::NoSpace)?;
                data.extend_from_slice(&buffer.data()[..length]);
                let reply = jarvis_user::reply_save().map_err(|_| Error::NoSpace)?;
                pipe.waiting_writes.push_back(WaitingWrite { reply, data });
                Ok(Answer::Later)
            }
            proto::READ | proto::WRITE => Err(Error::NotPermitted),
            proto::PIPE_WRITER if !write => self.new_end(id, true),
            proto::STAT => {
                let pipe = &self.pipes[&id];
                let stat = Stat {
                    kind: Kind::Pipe as u32,
                    mode: 0o600,
                    size: pipe.data.len() as u64,
                    inode: id,
                    links: 1,
                    modified: 0,
                    uid: 0,
                    gid: 0,
                };
                buffer.data_mut()[..Stat::SIZE].copy_from_slice(&stat.to_bytes());
                Ok(Answer::Reply {
                    words: [proto::OK, 0, 0, 0],
                    cap: None,
                    length: Stat::SIZE,
                })
            }
            proto::SEEK => Err(Error::NotSeekable),
            proto::GET_FLAGS => {
                let mut flags = if write {
                    proto::WRITE_ACCESS
                } else {
                    proto::READ_ACCESS
                };
                if nonblocking {
                    flags |= proto::NONBLOCK;
                }
                Ok(Answer::words([proto::OK, flags, 0, 0]))
            }
            proto::SET_FLAGS => {
                end.nonblocking = a & proto::NONBLOCK != 0;
                Ok(Answer::status(proto::OK))
            }
            proto::WATCH => {
                let notification = request.cap.ok_or(Error::BadRequest)?;
                let pipe = self.pipes.get_mut(&id).expect("ends belong to live pipes");
                let ready = pipe.readiness(write);
                let watchers = if write {
                    &mut pipe.watch_write
                } else {
                    &mut pipe.watch_read
                };
                let now = watchers.watch(a, notification, ready);
                Ok(Answer::words([proto::OK, now, 0, 0]))
            }
            _ => Err(Error::NotSupported),
        }
    }

    /// Moves a pipe forward: answers waiting readers while there is data
    /// (or no writer is left) and waiting writers while there is room.
    /// With `keep`, the first that many bytes of `buffer` hold an answer
    /// still to be sent, so readers are not served now.
    fn pump(&mut self, buffer: &mut MessageBuffer, id: u64, keep: Option<usize>) {
        let Some(pipe) = self.pipes.get_mut(&id) else {
            return;
        };
        loop {
            let mut progress = false;
            while let Some(write) = pipe.waiting_writes.front() {
                if pipe.readers == 0 {
                    let write = pipe.waiting_writes.pop_front().expect("just seen");
                    let _ = jarvis_user::reply_to(write.reply, status(Error::BrokenPipe), None);
                    continue;
                }
                if pipe.data.len() + write.data.len() > CAPACITY {
                    break;
                }
                let write = pipe.waiting_writes.pop_front().expect("just seen");
                pipe.data.extend(&write.data);
                let words = [proto::OK, write.data.len() as u64, 0, 0];
                let _ = jarvis_user::reply_to(write.reply, words, None);
                progress = true;
            }
            if keep.is_none() {
                while !pipe.data.is_empty() || (pipe.writers == 0 && !pipe.waiting_reads.is_empty())
                {
                    let Some(read) = pipe.waiting_reads.pop_front() else {
                        break;
                    };
                    let n = take(pipe, &mut buffer.data_mut()[..read.max]);
                    let words = [proto::OK, n as u64, 0, 0];
                    let _ = buffer.reply_to(read.reply, words, None, n);
                    progress = true;
                }
            }
            if !progress {
                break;
            }
        }
    }

    fn end_closed(&mut self, buffer: &mut MessageBuffer, badge: u64) {
        let Some(end) = self.ends.remove(&badge) else {
            return;
        };
        let pipe = self
            .pipes
            .get_mut(&end.pipe)
            .expect("ends belong to live pipes");
        if end.write {
            pipe.writers -= 1;
        } else {
            pipe.readers -= 1;
            if pipe.readers == 0 {
                pipe.data.clear();
            }
        }
        if pipe.readers == 0 && pipe.writers == 0 {
            let mut pipe = self.pipes.remove(&end.pipe).expect("just seen");
            pipe.watch_read.close();
            pipe.watch_write.close();
            // Nobody can be waiting without holding an end, but answer
            // anything left rather than leave it hanging.
            for read in pipe.waiting_reads {
                let _ = jarvis_user::reply_to(read.reply, [proto::OK, 0, 0, 0], None);
            }
            for write in pipe.waiting_writes {
                let _ = jarvis_user::reply_to(write.reply, status(Error::BrokenPipe), None);
            }
            return;
        }
        self.pump(buffer, end.pipe, None);
        if let Some(pipe) = self.pipes.get_mut(&end.pipe) {
            pipe.refresh();
        }
    }
}

/// Fills `out` from the processor's random number generator, falling back
/// to a generator seeded from the time stamp counter where it fails.
fn fill_random(out: &mut [u8]) {
    let mut state = 0u64;
    for chunk in out.chunks_mut(8) {
        let mut value: u64;
        let ok: u8;
        // SAFETY: `rdrand` only writes the given registers.
        unsafe {
            core::arch::asm!("rdrand {0}", "setc {1}", out(reg) value, out(reg_byte) ok);
        }
        if ok == 0 {
            // SAFETY: reading the time stamp counter has no side effects.
            state ^= unsafe { core::arch::x86_64::_rdtsc() };
            state = state.wrapping_mul(0x9e37_79b9_7f4a_7c15).rotate_left(29);
            value = state;
        }
        chunk.copy_from_slice(&value.to_ne_bytes()[..chunk.len()]);
    }
}

/// Moves up to `out.len()` bytes out of the pipe. Returns how many.
fn take(pipe: &mut Pipe, out: &mut [u8]) -> usize {
    let n = out.len().min(pipe.data.len());
    for (slot, byte) in out.iter_mut().zip(pipe.data.drain(..n)) {
        *slot = byte;
    }
    n
}

#[unsafe(no_mangle)]
extern "C" fn _start(_arg: u64, endpoint: u64) -> ! {
    let _ = set_name("pipe");
    let Some(endpoint) = CapId::from_raw(endpoint) else {
        exit(1)
    };
    let Ok(mut buffer) = MessageBuffer::install(MESSAGE_BUFFER) else {
        exit(2)
    };
    let mut server = Server {
        endpoint,
        pipes: BTreeMap::new(),
        ends: BTreeMap::new(),
        nulls: BTreeMap::new(),
        ptys: pty::Ptys::default(),
        next_badge: FACTORY_BADGE + 1,
        next_pipe: 1,
    };
    serve(endpoint, &mut buffer, |buffer, request| {
        server.handle(buffer, request)
    })
}

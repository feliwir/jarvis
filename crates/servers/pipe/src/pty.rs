//! Pseudo-terminals: [`PTY_CREATE`](proto::PTY_CREATE) on the factory
//! makes one and returns its controlling end, which a terminal emulator
//! holds; [`PTY_TERMINAL`](proto::PTY_TERMINAL) on that returns the
//! terminal end, which the programs in it get as their terminal. The
//! state (line discipline, output) is `jarvis_tty::Pty`.
//!
//! As with pipes, each end is a badge, and the server learns when every
//! copy of one is gone: with no controlling end left, programs read the
//! end of input and their writes fail; with no terminal end left, the
//! emulator reads the end of the output once it has read the rest.

use alloc::collections::{BTreeMap, VecDeque};
use alloc::vec::Vec;

use jarvis_proto::file::{self as proto, Error, Kind, Stat};
use jarvis_tty::{Mode, Pty};
use jarvis_user::server::Answer;
use jarvis_user::watch::Watchers;
use jarvis_user::{CapId, MessageBuffer, Received, Rights, cap_derive};

use crate::{MAX_ENDS, WaitingRead, status};

/// A program's write that waits for room, and how much of it went out.
struct WaitingWrite {
    reply: CapId,
    data: Vec<u8>,
    taken: usize,
}

struct Terminal {
    pty: Pty,
    /// Copies of the controlling and terminal ends still held.
    controllers: u32,
    terminals: u32,
    /// Programs waiting for input, the emulator for output.
    waiting_input: VecDeque<WaitingRead>,
    waiting_output: VecDeque<WaitingRead>,
    waiting_writes: VecDeque<WaitingWrite>,
    watch_controller: Watchers,
    watch_terminal: Watchers,
}

impl Terminal {
    fn readiness(&self, controller: bool) -> u64 {
        if controller {
            let mut ready = proto::WRITABLE;
            if self.pty.has_output() || self.terminals == 0 {
                ready |= proto::READABLE;
            }
            if self.terminals == 0 {
                ready |= proto::HANGUP;
            }
            ready
        } else {
            let mut ready = 0;
            if self.pty.has_input() || self.controllers == 0 {
                ready |= proto::READABLE;
            }
            if self.controllers == 0 {
                ready |= proto::HANGUP | proto::WRITABLE;
            } else if self.pty.output_room() > 0 && self.waiting_writes.is_empty() {
                ready |= proto::WRITABLE;
            }
            ready
        }
    }

    fn refresh(&mut self) {
        let (controller, terminal) = (self.readiness(true), self.readiness(false));
        self.watch_controller.ready(controller);
        self.watch_terminal.ready(terminal);
    }

    fn mode_bits(&self) -> u64 {
        let mode = self.pty.mode();
        let mut bits = 0;
        if mode.canonical {
            bits |= proto::TTY_CANONICAL;
        }
        if mode.echo {
            bits |= proto::TTY_ECHO;
        }
        if self.pty.signals {
            bits |= proto::TTY_SIGNALS;
        }
        bits
    }
}

struct End {
    pty: u64,
    controller: bool,
    nonblocking: bool,
}

#[derive(Default)]
pub struct Ptys {
    terminals: BTreeMap<u64, Terminal>,
    ends: BTreeMap<u64, End>,
    next: u64,
}

impl Ptys {
    pub fn owns(&self, badge: u64) -> bool {
        self.ends.contains_key(&badge)
    }

    /// A new pseudo-terminal; answers its controlling end.
    pub fn create(&mut self, endpoint: CapId, next_badge: &mut u64) -> Result<Answer, Error> {
        let id = self.next;
        self.next += 1;
        self.terminals.insert(
            id,
            Terminal {
                pty: Pty::new(),
                controllers: 0,
                terminals: 0,
                waiting_input: VecDeque::new(),
                waiting_output: VecDeque::new(),
                waiting_writes: VecDeque::new(),
                watch_controller: Watchers::new(),
                watch_terminal: Watchers::new(),
            },
        );
        let answer = self.new_end(id, true, endpoint, next_badge);
        if answer.is_err() {
            self.terminals.remove(&id);
        }
        answer
    }

    fn new_end(
        &mut self,
        pty: u64,
        controller: bool,
        endpoint: CapId,
        next_badge: &mut u64,
    ) -> Result<Answer, Error> {
        if self.ends.len() >= MAX_ENDS {
            return Err(Error::NoSpace);
        }
        let badge = *next_badge;
        let cap = cap_derive(endpoint, Rights::SEND | Rights::GRANT, badge)
            .map_err(|_| Error::NoSpace)?;
        *next_badge += 1;
        self.ends.insert(
            badge,
            End {
                pty,
                controller,
                nonblocking: false,
            },
        );
        let terminal = self
            .terminals
            .get_mut(&pty)
            .expect("ends belong to live ptys");
        if controller {
            terminal.controllers += 1;
        } else {
            terminal.terminals += 1;
        }
        Ok(Answer::Reply {
            words: [proto::OK, 0, 0, 0],
            cap: Some(cap),
            length: 0,
        })
    }

    pub fn request(
        &mut self,
        buffer: &mut MessageBuffer,
        request: &Received,
        endpoint: CapId,
        next_badge: &mut u64,
    ) -> Result<Answer, Error> {
        let id = self.ends.get(&request.badge).ok_or(Error::BadRequest)?.pty;
        let answer = self.serve(buffer, request, endpoint, next_badge);
        // Whatever the call did may have made an end ready.
        if let Some(terminal) = self.terminals.get_mut(&id) {
            terminal.refresh();
        }
        answer
    }

    fn serve(
        &mut self,
        buffer: &mut MessageBuffer,
        request: &Received,
        endpoint: CapId,
        next_badge: &mut u64,
    ) -> Result<Answer, Error> {
        let [op, a, b, _] = request.words;
        let end = self.ends.get_mut(&request.badge).ok_or(Error::BadRequest)?;
        let (id, controller, nonblocking) = (end.pty, end.controller, end.nonblocking);
        match op {
            proto::READ => {
                let max = (a as usize).min(proto::IO_MAX);
                let terminal = self
                    .terminals
                    .get_mut(&id)
                    .expect("ends belong to live ptys");
                let ready = if controller {
                    terminal.pty.has_output() || terminal.terminals == 0
                } else {
                    terminal.pty.has_input() || terminal.controllers == 0
                };
                if ready || max == 0 {
                    let n = if controller {
                        terminal.pty.read_output(&mut buffer.data_mut()[..max])
                    } else {
                        terminal.pty.read_input(&mut buffer.data_mut()[..max]).0
                    };
                    // Room was made for waiting writers; readers wait for
                    // the next event, as the buffer holds this answer.
                    self.pump(buffer, id, true);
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
                let queue = if controller {
                    &mut terminal.waiting_output
                } else {
                    &mut terminal.waiting_input
                };
                queue.push_back(WaitingRead { reply, max });
                Ok(Answer::Later)
            }
            proto::WRITE if controller => {
                let terminal = self
                    .terminals
                    .get_mut(&id)
                    .expect("ends belong to live ptys");
                let length = request.length;
                let typed = buffer.data()[..length].to_vec();
                terminal.pty.type_in(&typed);
                self.pump(buffer, id, false);
                Ok(Answer::words([proto::OK, length as u64, 0, 0]))
            }
            proto::WRITE => {
                let terminal = self
                    .terminals
                    .get_mut(&id)
                    .expect("ends belong to live ptys");
                if terminal.controllers == 0 {
                    return Err(Error::BrokenPipe);
                }
                let length = request.length;
                let taken = if terminal.waiting_writes.is_empty() {
                    terminal.pty.write_output(&buffer.data()[..length])
                } else {
                    0
                };
                if taken == length || (nonblocking && taken > 0) {
                    self.pump(buffer, id, false);
                    return Ok(Answer::words([proto::OK, taken as u64, 0, 0]));
                }
                if nonblocking {
                    return Err(Error::WouldBlock);
                }
                let mut data = Vec::new();
                data.try_reserve_exact(length).map_err(|_| Error::NoSpace)?;
                data.extend_from_slice(&buffer.data()[..length]);
                let reply = jarvis_user::reply_save().map_err(|_| Error::NoSpace)?;
                terminal
                    .waiting_writes
                    .push_back(WaitingWrite { reply, data, taken });
                self.pump(buffer, id, false);
                Ok(Answer::Later)
            }
            proto::PTY_TERMINAL if controller => self.new_end(id, false, endpoint, next_badge),
            proto::STAT => {
                let stat = Stat {
                    kind: Kind::Terminal as u32,
                    mode: 0o620,
                    inode: id,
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
            proto::SEEK => Err(Error::NotSeekable),
            proto::GET_FLAGS => {
                let mut flags = proto::READ_ACCESS | proto::WRITE_ACCESS;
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
                let terminal = self
                    .terminals
                    .get_mut(&id)
                    .expect("ends belong to live ptys");
                let ready = terminal.readiness(controller);
                let watchers = if controller {
                    &mut terminal.watch_controller
                } else {
                    &mut terminal.watch_terminal
                };
                let now = watchers.watch(a, notification, ready);
                Ok(Answer::words([proto::OK, now, 0, 0]))
            }
            proto::TTY_GET => {
                let terminal = &self.terminals[&id];
                Ok(Answer::words([
                    proto::OK,
                    terminal.mode_bits(),
                    terminal.pty.rows as u64,
                    terminal.pty.columns as u64,
                ]))
            }
            proto::TTY_SET => {
                let terminal = self
                    .terminals
                    .get_mut(&id)
                    .expect("ends belong to live ptys");
                terminal.pty.set_mode(Mode {
                    canonical: a & proto::TTY_CANONICAL != 0,
                    echo: a & proto::TTY_ECHO != 0,
                });
                terminal.pty.signals = a & proto::TTY_SIGNALS != 0;
                // A switch to raw mode may have handed over a line.
                self.pump(buffer, id, false);
                Ok(Answer::status(proto::OK))
            }
            proto::TTY_SET_GROUP => {
                let terminal = self
                    .terminals
                    .get_mut(&id)
                    .expect("ends belong to live ptys");
                terminal.pty.group = a;
                Ok(Answer::status(proto::OK))
            }
            proto::TTY_GET_GROUP => {
                let terminal = &self.terminals[&id];
                Ok(Answer::words([
                    proto::OK,
                    terminal.pty.group,
                    terminal.mode_bits(),
                    0,
                ]))
            }
            proto::TTY_RESIZE => {
                if a == 0 || b == 0 || a > u16::MAX as u64 || b > u16::MAX as u64 {
                    return Err(Error::BadRequest);
                }
                let terminal = self
                    .terminals
                    .get_mut(&id)
                    .expect("ends belong to live ptys");
                terminal.pty.rows = a as u16;
                terminal.pty.columns = b as u16;
                Ok(Answer::status(proto::OK))
            }
            _ => Err(Error::NotSupported),
        }
    }

    /// Moves a pseudo-terminal forward: waiting program writes into the
    /// room there is, then (unless `keep`: the buffer holds an answer
    /// still to be sent) waiting reads on both sides.
    fn pump(&mut self, buffer: &mut MessageBuffer, id: u64, keep: bool) {
        let Some(terminal) = self.terminals.get_mut(&id) else {
            return;
        };
        while let Some(write) = terminal.waiting_writes.front_mut() {
            if terminal.controllers == 0 {
                let write = terminal.waiting_writes.pop_front().expect("just seen");
                let _ = jarvis_user::reply_to(write.reply, status(Error::BrokenPipe), None);
                continue;
            }
            write.taken += terminal.pty.write_output(&write.data[write.taken..]);
            if write.taken < write.data.len() {
                break;
            }
            let write = terminal.waiting_writes.pop_front().expect("just seen");
            let words = [proto::OK, write.data.len() as u64, 0, 0];
            let _ = jarvis_user::reply_to(write.reply, words, None);
        }
        if keep {
            return;
        }
        let mut drained = false;
        while terminal.pty.has_output() || terminal.terminals == 0 {
            let Some(read) = terminal.waiting_output.pop_front() else {
                break;
            };
            let n = terminal.pty.read_output(&mut buffer.data_mut()[..read.max]);
            drained |= n > 0;
            let _ = buffer.reply_to(read.reply, [proto::OK, n as u64, 0, 0], None, n);
        }
        while terminal.pty.has_input() || terminal.controllers == 0 {
            let Some(read) = terminal.waiting_input.pop_front() else {
                break;
            };
            let (n, end) = terminal.pty.read_input(&mut buffer.data_mut()[..read.max]);
            if buffer
                .reply_to(read.reply, [proto::OK, n as u64, 0, 0], None, n)
                .is_err()
            {
                // The reader is gone (Ctrl-C ended it while it waited):
                // what it would have got goes to the next one.
                let taken = buffer.data()[..n].to_vec();
                terminal.pty.unread_input(&taken, end);
            }
        }
        // Reading made room for more writes. Only if it did: room for a
        // byte may still be too little for the next (a newline takes two),
        // and trying again then would never end.
        if drained && !terminal.waiting_writes.is_empty() {
            self.pump(buffer, id, false);
        }
    }

    /// Every copy of the end `badge` is gone.
    pub fn closed(&mut self, buffer: &mut MessageBuffer, badge: u64) {
        let Some(end) = self.ends.remove(&badge) else {
            return;
        };
        let terminal = self
            .terminals
            .get_mut(&end.pty)
            .expect("ends belong to live ptys");
        if end.controller {
            terminal.controllers -= 1;
        } else {
            terminal.terminals -= 1;
        }
        if terminal.controllers == 0 && terminal.terminals == 0 {
            let mut terminal = self.terminals.remove(&end.pty).expect("just seen");
            terminal.watch_controller.close();
            terminal.watch_terminal.close();
            for read in terminal
                .waiting_input
                .into_iter()
                .chain(terminal.waiting_output)
            {
                let _ = jarvis_user::reply_to(read.reply, [proto::OK, 0, 0, 0], None);
            }
            for write in terminal.waiting_writes {
                let _ = jarvis_user::reply_to(write.reply, status(Error::BrokenPipe), None);
            }
            return;
        }
        self.pump(buffer, end.pty, false);
        if let Some(terminal) = self.terminals.get_mut(&end.pty) {
            terminal.refresh();
        }
    }
}

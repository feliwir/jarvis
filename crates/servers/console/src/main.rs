//! The terminal server.
//!
//! Drives the serial port and turns it into a terminal, spoken to through
//! the file protocol (`jarvis_proto::file`). Typed input goes through the line
//! discipline (editing, echo, end of input); output gets newlines
//! translated. Badge 1 is the terminal; init holds it and hands copies to
//! the programs that use the terminal.
//!
//! A read with no input ready is saved and answered when input arrives.
//! An input thread waits for the port's interrupt, takes what was typed
//! and passes it to the serving thread as a message, so all state stays
//! with one thread.
//!
//! The port is a 16550: the kernel set its speed and format for its own
//! messages, which it still writes there, and leaves the rest to this
//! server.
//!
//! Started by init with its endpoint (all rights) and the port's
//! registers (an I/O port capability); the port's interrupt line comes in
//! a first message ([`SETUP`]).
#![no_std]
#![no_main]

extern crate alloc;

use alloc::collections::VecDeque;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};

use jarvis_proto::file::{self as proto, Error, Kind, Stat};
use jarvis_tty::{LineDiscipline, Mode};
use jarvis_user::server::{Answer, serve};
use jarvis_user::syscall::MAP_WRITE;
use jarvis_user::watch::Watchers;
use jarvis_user::{
    CapId, MessageBuffer, Received, Rights, cap_derive, exit, irq_wait, map, memory_create,
    port_in, port_out, set_name, thread_create,
};

/// Badge of the messages the input thread sends.
const INPUT_BADGE: u64 = 1 << 62;
const MESSAGE_BUFFER: u64 = 0x0000_0020_0000_0000;
const INPUT_MESSAGE_BUFFER: u64 = 0x0000_0020_0001_0000;
const INPUT_STACK: u64 = 0x0000_0030_0000_0000;
const INPUT_STACK_PAGES: u64 = 8;
/// Reads that may wait at once.
const MAX_WAITING: usize = 64;
const ROWS: u64 = 24;
const COLUMNS: u64 = 80;

/// The message init sends first, with the interrupt capability.
const SETUP: u64 = 100;

/// The port's registers, from the first of its I/O ports.
const PORT: u16 = 0x3f8;
const DATA: u16 = PORT;
const INTERRUPT_ENABLE: u16 = PORT + 1;
const MODEM_CONTROL: u16 = PORT + 4;
const LINE_STATUS: u16 = PORT + 5;
/// Line status: a byte was received; the transmitter can take more.
const RECEIVED: u32 = 1 << 0;
const TRANSMIT_EMPTY: u32 = 1 << 5;
/// Bytes the transmitter takes once it reports empty: its queue's size.
const TRANSMIT_QUEUE: usize = 16;

static PORTS: AtomicU64 = AtomicU64::new(u64::MAX);
static INTERRUPT: AtomicU64 = AtomicU64::new(u64::MAX);
static INPUT_ENDPOINT: AtomicU64 = AtomicU64::new(u64::MAX);

fn ports() -> CapId {
    CapId::from_raw(PORTS.load(Ordering::Relaxed)).expect("set before the threads start")
}

/// Sends bytes out of the port as they are.
fn output_raw(bytes: &[u8]) {
    let ports = ports();
    for piece in bytes.chunks(TRANSMIT_QUEUE) {
        // One look at the status for a queue's worth of bytes: every
        // access to the port is a system call.
        while port_in(ports, LINE_STATUS, 1).is_ok_and(|status| status & TRANSMIT_EMPTY == 0) {
            core::hint::spin_loop();
        }
        for &byte in piece {
            let _ = port_out(ports, DATA, 1, byte as u32);
        }
    }
}

/// Writes to the terminal, translating `\n` into `\r\n` as a terminal
/// expects.
fn output(bytes: &[u8]) {
    let mut chunk = Vec::with_capacity(bytes.len() + 16);
    for &byte in bytes {
        if byte == b'\n' {
            chunk.push(b'\r');
        }
        chunk.push(byte);
    }
    output_raw(&chunk);
}

/// The input thread: waits for the port's interrupt and passes what was
/// typed to the serving thread.
extern "C" fn input_main(_arg: u64) -> ! {
    let endpoint =
        CapId::from_raw(INPUT_ENDPOINT.load(Ordering::Relaxed)).expect("set before the thread");
    let interrupt =
        CapId::from_raw(INTERRUPT.load(Ordering::Relaxed)).expect("set before the thread");
    let ports = ports();
    let Ok(mut buffer) = MessageBuffer::install(INPUT_MESSAGE_BUFFER) else {
        jarvis_user::thread_exit(core::ptr::null())
    };
    // Interrupt when a byte arrives. The second output line is what lets
    // the port's interrupt through to the interrupt controller.
    let _ = port_out(ports, MODEM_CONTROL, 1, 0x0b);
    let _ = port_out(ports, INTERRUPT_ENABLE, 1, 0x01);
    let mut bytes = [0u8; 256];
    loop {
        // Everything that has arrived, also before the first wait and
        // while the last batch was passed on: taking it is what lets the
        // port interrupt again.
        let mut n = 0;
        while n < bytes.len()
            && port_in(ports, LINE_STATUS, 1).is_ok_and(|status| status & RECEIVED != 0)
        {
            bytes[n] = port_in(ports, DATA, 1).unwrap_or(0) as u8;
            n += 1;
        }
        if n > 0 {
            if buffer.put(&bytes[..n]).is_ok() {
                let _ = buffer.send(endpoint, [0; 4], None, n);
            }
            continue;
        }
        if irq_wait(interrupt).is_err() {
            jarvis_user::thread_exit(core::ptr::null())
        }
    }
}

/// A read waiting for input.
struct Waiting {
    reply: CapId,
    max: usize,
}

struct Terminal {
    tty: LineDiscipline,
    waiting: VecDeque<Waiting>,
    nonblocking: bool,
    /// Who waits for input (`proto::WATCH`).
    watchers: Watchers,
}

/// Output never waits; input is ready once a line (or the end of input)
/// is.
fn readiness(tty: &LineDiscipline) -> u64 {
    proto::WRITABLE | if tty.has_input() { proto::READABLE } else { 0 }
}

impl Terminal {
    fn handle(&mut self, buffer: &mut MessageBuffer, request: Received) -> Answer {
        if request.closed {
            return Answer::Later;
        }
        if request.badge == INPUT_BADGE {
            self.input(buffer, request.length);
            return Answer::Later;
        }
        match self.request(buffer, &request) {
            Ok(answer) => answer,
            Err(error) => Answer::status(error as u64),
        }
    }

    fn input(&mut self, buffer: &mut MessageBuffer, length: usize) {
        let mut echo = Vec::new();
        for &byte in &buffer.data()[..length] {
            self.tty.input(byte, &mut echo);
        }
        output_raw(&echo);
        while self.tty.has_input() {
            let Some(waiting) = self.waiting.pop_front() else {
                break;
            };
            let (n, end) = self.tty.read(&mut buffer.data_mut()[..waiting.max]);
            if buffer
                .reply_to(waiting.reply, [proto::OK, n as u64, 0, 0], None, n)
                .is_err()
            {
                // The reader is gone (ended while it waited): what it
                // would have got goes to the next one.
                let taken = buffer.data()[..n].to_vec();
                self.tty.unread(&taken, end);
            }
        }
        self.watchers.ready(readiness(&self.tty));
    }

    fn request(&mut self, buffer: &mut MessageBuffer, request: &Received) -> Result<Answer, Error> {
        let [op, a, _, _] = request.words;
        match op {
            proto::READ => {
                let max = (a as usize).min(proto::IO_MAX);
                if max == 0 || self.tty.has_input() {
                    let (n, _) = self.tty.read(&mut buffer.data_mut()[..max]);
                    return Ok(Answer::Reply {
                        words: [proto::OK, n as u64, 0, 0],
                        cap: None,
                        length: n,
                    });
                }
                if self.nonblocking {
                    return Err(Error::WouldBlock);
                }
                if self.waiting.len() >= MAX_WAITING {
                    return Err(Error::NoSpace);
                }
                let reply = jarvis_user::reply_save().map_err(|_| Error::NoSpace)?;
                self.waiting.push_back(Waiting { reply, max });
                Ok(Answer::Later)
            }
            proto::WRITE => {
                output(&buffer.data()[..request.length]);
                Ok(Answer::words([proto::OK, request.length as u64, 0, 0]))
            }
            proto::STAT => {
                let stat = Stat {
                    kind: Kind::Terminal as u32,
                    mode: 0o620,
                    inode: 1,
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
                if self.nonblocking {
                    flags |= proto::NONBLOCK;
                }
                Ok(Answer::words([proto::OK, flags, 0, 0]))
            }
            proto::WATCH => {
                let notification = request.cap.ok_or(Error::BadRequest)?;
                let now = self.watchers.watch(a, notification, readiness(&self.tty));
                Ok(Answer::words([proto::OK, now, 0, 0]))
            }
            proto::SET_FLAGS => {
                self.nonblocking = a & proto::NONBLOCK != 0;
                Ok(Answer::status(proto::OK))
            }
            proto::TTY_GET => {
                let mode = self.tty.mode();
                let mut bits = 0;
                if mode.canonical {
                    bits |= proto::TTY_CANONICAL;
                }
                if mode.echo {
                    bits |= proto::TTY_ECHO;
                }
                Ok(Answer::words([proto::OK, bits, ROWS, COLUMNS]))
            }
            proto::TTY_SET => {
                self.tty.set_mode(Mode {
                    canonical: a & proto::TTY_CANONICAL != 0,
                    echo: a & proto::TTY_ECHO != 0,
                });
                Ok(Answer::status(proto::OK))
            }
            proto::TTY_SET_GROUP => Ok(Answer::status(proto::OK)),
            _ => Err(Error::NotSupported),
        }
    }
}

#[unsafe(no_mangle)]
extern "C" fn _start(_arg: u64, endpoint: u64, ports: u64) -> ! {
    let _ = set_name("console");
    let (Some(endpoint), Some(_)) = (CapId::from_raw(endpoint), CapId::from_raw(ports)) else {
        exit(1)
    };
    PORTS.store(ports, Ordering::Relaxed);
    let Ok(input) = cap_derive(endpoint, Rights::SEND, INPUT_BADGE) else {
        exit(2)
    };
    INPUT_ENDPOINT.store(input.to_raw(), Ordering::Relaxed);
    let Ok(mut buffer) = MessageBuffer::install(MESSAGE_BUFFER) else {
        exit(3)
    };

    // The first call brings the port's interrupt line. Output works
    // without it; input starts once it is here.
    loop {
        let Ok(request) = jarvis_user::recv(endpoint) else {
            continue;
        };
        match (request.words[0], request.cap) {
            (SETUP, Some(interrupt)) => {
                INTERRUPT.store(interrupt.to_raw(), Ordering::Relaxed);
                let _ = jarvis_user::reply([proto::OK, 0, 0, 0], None);
                break;
            }
            _ if request.closed => {}
            _ => {
                let _ = jarvis_user::reply([Error::BadRequest as u64, 0, 0, 0], None);
            }
        }
    }

    let Ok(stack) = memory_create(INPUT_STACK_PAGES) else {
        exit(4)
    };
    if map(stack, INPUT_STACK, MAP_WRITE).is_err() {
        exit(5);
    }
    let stack_top = INPUT_STACK + INPUT_STACK_PAGES * 4096;
    if thread_create(input_main, stack_top, 0).is_err() {
        exit(6);
    }

    let mut terminal = Terminal {
        tty: LineDiscipline::new(),
        waiting: VecDeque::new(),
        nonblocking: false,
        watchers: Watchers::new(),
    };
    serve(endpoint, &mut buffer, |buffer, request| {
        terminal.handle(buffer, request)
    })
}

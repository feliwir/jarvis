//! The terminal server.
//!
//! Owns the console and turns it into a terminal for its clients: typed
//! input goes through the line discipline (editing, echo, end of input),
//! output gets newlines translated. Protocol in `jarvis_proto::tty`.
//!
//! Two threads share the state: one waits for console input, the other
//! answers calls. Started by init with its endpoint (all rights) and the
//! console (read and write).
#![no_std]
#![no_main]

extern crate alloc;

use alloc::collections::BTreeMap;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use jarvis_kcore::sync::SpinLock;
use jarvis_proto::tty::{self as proto, Error};
use jarvis_tty::{LineDiscipline, Mode};
use jarvis_user::syscall::MAP_WRITE;
use jarvis_user::{
    CapId, Received, Rights, cap_delete, cap_derive, console_read, console_write, exit, futex_wake,
    map, memory_create, memory_size, recv, reply_recv, set_name, thread_create, unmap,
};

const AREA_BASE: u64 = 0x0000_0020_0000_0000;
const AREA_STRIDE: u64 = 64 * 1024;
const INPUT_STACK: u64 = 0x0000_0030_0000_0000;
const INPUT_STACK_PAGES: u64 = 8;
const MAX_SESSIONS: usize = 200;

struct Session {
    area: u64,
    memory: CapId,
}

struct State {
    tty: LineDiscipline,
    sessions: BTreeMap<u64, Session>,
}

static STATE: SpinLock<Option<State>> = SpinLock::new(None);
static CONSOLE: AtomicU64 = AtomicU64::new(u64::MAX);

fn console() -> CapId {
    CapId::from_raw(CONSOLE.load(Ordering::Relaxed)).expect("set before the threads start")
}

/// Writes to the console, translating `\n` into `\r\n` as a terminal
/// expects.
fn output(bytes: &[u8]) {
    let mut chunk = Vec::with_capacity(bytes.len() + 16);
    for &byte in bytes {
        if byte == b'\n' {
            chunk.push(b'\r');
        }
        chunk.push(byte);
    }
    for piece in chunk.chunks(jarvis_user::syscall::DEBUG_WRITE_MAX) {
        let _ = console_write(console(), piece);
    }
}

/// Tells every session that input is ready.
fn announce_input(sessions: &BTreeMap<u64, Session>) {
    for session in sessions.values() {
        // SAFETY: the area is mapped for the session's lifetime, and the
        // counter is an aligned `u32` at its start.
        let counter =
            unsafe { &*((session.area + proto::INPUT_COUNTER as u64) as *const AtomicU32) };
        counter.fetch_add(1, Ordering::Release);
        let _ = futex_wake(counter.as_ptr(), u64::MAX);
    }
}

/// The input thread: waits for typed bytes and feeds the line discipline.
extern "C" fn input_main(_arg: u64) -> ! {
    let mut buffer = [0u8; 256];
    loop {
        let Ok(n) = console_read(console(), &mut buffer) else {
            jarvis_user::thread_exit(core::ptr::null())
        };
        let mut echo = Vec::new();
        let mut guard = STATE.lock();
        let state = guard.as_mut().expect("set before the threads start");
        for &byte in &buffer[..n] {
            state.tty.input(byte, &mut echo);
        }
        if state.tty.has_input() {
            announce_input(&state.sessions);
        }
        drop(guard);
        let _ = console_write(console(), &echo);
    }
}

type Outcome = ([u64; 4], Option<CapId>);

fn reply(status: u64, results: [u64; 3]) -> Outcome {
    ([status, results[0], results[1], results[2]], None)
}

fn failure(error: Error) -> Outcome {
    reply(error as u64, [0; 3])
}

struct Server {
    endpoint: CapId,
    next_session: u64,
}

impl Server {
    fn handle(&mut self, request: Received) -> Outcome {
        let [op, a, b, _] = request.words;
        if request.badge == 0 {
            return match (op, request.cap) {
                (proto::CONNECT, Some(memory)) => self.connect(memory),
                (_, cap) => {
                    if let Some(cap) = cap {
                        let _ = cap_delete(cap);
                    }
                    failure(Error::BadRequest)
                }
            };
        }
        if let Some(cap) = request.cap {
            let _ = cap_delete(cap);
        }
        let mut guard = STATE.lock();
        let state = guard.as_mut().expect("set before serving");
        let Some(session) = state.sessions.get(&request.badge) else {
            return failure(Error::NoSession);
        };
        let data = (session.area + proto::DATA as u64) as *mut u8;
        match op {
            proto::WRITE => {
                let len = (a as usize).min(proto::DATA_MAX);
                let mut bytes = alloc::vec![0u8; len];
                // SAFETY: the area is mapped for the session's lifetime;
                // the range lies within it.
                unsafe { core::ptr::copy_nonoverlapping(data, bytes.as_mut_ptr(), len) };
                drop(guard);
                output(&bytes);
                reply(proto::OK, [len as u64, 0, 0])
            }
            proto::READ => {
                let mut bytes = alloc::vec![0u8; (a as usize).min(proto::DATA_MAX)];
                let (n, end) = state.tty.read(&mut bytes);
                // SAFETY: as above.
                unsafe { core::ptr::copy_nonoverlapping(bytes.as_ptr(), data, n) };
                reply(proto::OK, [n as u64, end as u64, 0])
            }
            proto::SET_MODE => {
                state.tty.set_mode(Mode {
                    canonical: a != 0,
                    echo: b != 0,
                });
                if state.tty.has_input() {
                    announce_input(&state.sessions);
                }
                reply(proto::OK, [0; 3])
            }
            proto::GET_MODE => {
                let mode = state.tty.mode();
                reply(proto::OK, [mode.canonical as u64, mode.echo as u64, 0])
            }
            proto::DISCONNECT => {
                let session = state
                    .sessions
                    .remove(&request.badge)
                    .expect("looked up above");
                let _ = unmap(session.area);
                let _ = cap_delete(session.memory);
                reply(proto::OK, [0; 3])
            }
            _ => failure(Error::BadRequest),
        }
    }

    fn connect(&mut self, memory: CapId) -> Outcome {
        let refuse = |error| {
            let _ = cap_delete(memory);
            failure(error)
        };
        if memory_size(memory) != Ok(proto::AREA_PAGES) {
            return refuse(Error::BadRequest);
        }
        let mut guard = STATE.lock();
        let state = guard.as_mut().expect("set before serving");
        if state.sessions.len() >= MAX_SESSIONS {
            return refuse(Error::NoSpace);
        }
        let id = self.next_session;
        let area = AREA_BASE + id * AREA_STRIDE;
        if map(memory, area, MAP_WRITE).is_err() {
            return refuse(Error::BadRequest);
        }
        let Ok(session_cap) = cap_derive(self.endpoint, Rights::SEND | Rights::GRANT, id) else {
            let _ = unmap(area);
            return refuse(Error::NoSpace);
        };
        self.next_session += 1;
        state.sessions.insert(id, Session { area, memory });
        ([proto::OK, 0, 0, 0], Some(session_cap))
    }
}

#[unsafe(no_mangle)]
extern "C" fn _start(_arg: u64, endpoint: u64, console: u64) -> ! {
    let _ = set_name("console");
    let (Some(endpoint), Some(_)) = (CapId::from_raw(endpoint), CapId::from_raw(console)) else {
        exit(1)
    };
    CONSOLE.store(console, Ordering::Relaxed);
    *STATE.lock() = Some(State {
        tty: LineDiscipline::new(),
        sessions: BTreeMap::new(),
    });

    let Ok(stack) = memory_create(INPUT_STACK_PAGES) else {
        exit(2)
    };
    if map(stack, INPUT_STACK, MAP_WRITE).is_err() {
        exit(3);
    }
    let stack_top = INPUT_STACK + INPUT_STACK_PAGES * 4096;
    if thread_create(input_main, stack_top, 0).is_err() {
        exit(4);
    }

    let mut server = Server {
        endpoint,
        next_session: 1,
    };
    let mut request = recv(endpoint);
    loop {
        let (words, cap) = match request {
            Ok(request) => server.handle(request),
            Err(_) => {
                request = recv(endpoint);
                continue;
            }
        };
        request = reply_recv(endpoint, words, cap.map(|cap| (cap, Rights::SEND)));
        if let Some(cap) = cap {
            let _ = cap_delete(cap);
        }
    }
}

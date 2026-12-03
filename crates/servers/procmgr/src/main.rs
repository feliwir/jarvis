//! The process manager.
//!
//! Starts and tracks Unix processes (protocol in
//! `jarvis_proto::process`). It is the kernel-level parent of every Unix
//! process, so it holds their process capabilities and learns how they
//! ended; it keeps the Unix parent relation, process groups and exit
//! statuses on top.
//!
//! Each process holds a capability to the manager badged with its process
//! id and without the grant right, so it cannot hand it on. When the badge
//! is released, the process is gone. Process 1 is init, which holds badge
//! 1 from the start and has no process capability here.
//!
//! It also keeps each process's user and group ids (`proto::Ids`): they
//! pass to children, change only as Unix allows, and decide who may
//! signal whom. What a process may do with files is not decided here but
//! by the directory capabilities it holds.
//!
//! Started by init with its endpoint (all rights) and a large memory
//! budget, from which every process it starts gets [`CHILD_BUDGET`] or the
//! amount its parent asked for.
#![no_std]
#![no_main]

extern crate alloc;

use alloc::collections::BTreeMap;
use alloc::vec::Vec;

use jarvis_proto::process::{self as proto, Error, Ids};
use jarvis_user::file::File;
use jarvis_user::server::{Answer, serve};
use jarvis_user::{
    CapId, Exit, MessageBuffer, Received, Rights, SysError, cap_delete, cap_derive, exit, kill,
    set_name, try_wait,
};

type Pid = u64;

const INIT: Pid = 1;
/// Init's parent: no process.
const NO_PARENT: Pid = 0;
const MESSAGE_BUFFER: u64 = 0x0000_0020_0000_0000;
/// Where program images are mapped while being read.
const SCRATCH: u64 = 0x0000_0040_0000_0000;
/// Longest program path passed on to a dynamically linked program.
const PATH_MAX: usize = 1024;
/// Frames each process gets.
const CHILD_BUDGET: u64 = 16384;
/// Most pages one `GROW` gives (1 GiB), and in all to one process: 12
/// GiB, the machine's usual memory. The assistant with Qwen3-4B needs
/// about 6: candle keeps its weights twice, as read and rearranged for
/// faster AVX2 code.
const MAX_GROW: u64 = 262_144;
const MAX_GROWN: u64 = 3 << 20;
/// Unix signal numbers the manager reports.
const SIGKILL: u64 = 9;
const SIGSEGV: u64 = 11;
const SIGILL: u64 = 4;
const SIGFPE: u64 = 8;

/// What a parent prepares for a child, and the child later fetches.
#[derive(Default)]
struct Startup {
    block: Vec<u8>,
    /// Slot, rights to pass it on with, and the capability; `None` once
    /// the child has fetched it.
    files: Vec<(u64, Rights, Option<CapId>)>,
    /// Ids for the child other than the parent's (`SPAWN_IDS`).
    ids: Option<Ids>,
}

impl Startup {
    fn release(self) {
        for cap in self.files.into_iter().filter_map(|(_, _, cap)| cap) {
            let _ = cap_delete(cap);
        }
    }
}

enum State {
    Running,
    /// Ended and not yet waited for: how and the value.
    Ended(u64, u64),
}

struct Process {
    parent: Pid,
    group: Pid,
    session: Pid,
    /// The kernel's process capability; none for init.
    task: Option<CapId>,
    state: State,
    /// What its parent prepared, until it says it has everything.
    startup: Option<Startup>,
    /// A start it is preparing.
    building: Option<Startup>,
    /// A saved `WAIT`: the reply and which child it waits for.
    waiting: Option<(CapId, i64)>,
    /// Pages given beyond its start, through `GROW`.
    grown: u64,
    /// The program's name: its first argument, without directories.
    name: Vec<u8>,
    ids: Ids,
    /// May make memory executable (load libraries, compile code), and
    /// so give that to the programs it starts.
    code: bool,
}

impl Process {
    fn new(parent: Pid, group: Pid, session: Pid, ids: Ids, code: bool) -> Self {
        Self {
            ids,
            code,
            parent,
            group,
            session,
            task: None,
            state: State::Running,
            startup: None,
            building: None,
            waiting: None,
            grown: 0,
            name: Vec::new(),
        }
    }
}

struct Manager {
    endpoint: CapId,
    processes: BTreeMap<Pid, Process>,
    next_pid: Pid,
}

type Outcome = Result<Answer, Error>;

fn pid_of_caller(request: &Received) -> Pid {
    request.badge
}

fn done(results: [u64; 3]) -> Outcome {
    Ok(Answer::words([0, results[0], results[1], results[2]]))
}

/// How the kernel's report of an ending reads in Unix terms.
fn status(exit: Exit) -> (u64, u64) {
    match exit {
        Exit::Code(code) => (proto::EXITED, code & 0xff),
        Exit::Killed(signal) => (proto::SIGNALED, signal),
        Exit::Fault(number) => (
            proto::SIGNALED,
            match number {
                0 => SIGFPE,
                6 => SIGILL,
                _ => SIGSEGV,
            },
        ),
    }
}

fn matches(child: Pid, wanted: i64) -> bool {
    wanted < 0 || wanted as u64 == child
}

impl Manager {
    fn handle(&mut self, buffer: &mut MessageBuffer, request: Received) -> Answer {
        let pid = request.badge;
        if request.closed {
            self.ended(pid);
            return Answer::Later;
        }
        if !self.processes.contains_key(&pid) {
            if let Some(cap) = request.cap {
                let _ = cap_delete(cap);
            }
            return Answer::status(Error::NotFound as u64);
        }
        match self.request(buffer, pid, &request) {
            Ok(answer) => answer,
            Err(error) => {
                if let Some(cap) = request.cap {
                    let _ = cap_delete(cap);
                }
                Answer::status(error as u64)
            }
        }
    }

    fn process(&mut self, pid: Pid) -> &mut Process {
        self.processes.get_mut(&pid).expect("checked by the caller")
    }

    fn request(&mut self, buffer: &mut MessageBuffer, pid: Pid, request: &Received) -> Outcome {
        let [op, a, b, _] = request.words;
        match op {
            proto::SPAWN_BEGIN => {
                if let Some(old) = self.process(pid).building.replace(Startup::default()) {
                    old.release();
                }
                done([0; 3])
            }
            proto::SPAWN_BLOCK => {
                let building = self
                    .process(pid)
                    .building
                    .as_mut()
                    .ok_or(Error::BadRequest)?;
                let data = &buffer.data()[..request.length];
                if building.block.len() + data.len() > proto::BLOCK_MAX {
                    return Err(Error::NoSpace);
                }
                building
                    .block
                    .try_reserve(data.len())
                    .map_err(|_| Error::NoSpace)?;
                building.block.extend_from_slice(data);
                done([0; 3])
            }
            proto::SPAWN_FILE => {
                let cap = request.cap.ok_or(Error::BadRequest)?;
                let building = self
                    .process(pid)
                    .building
                    .as_mut()
                    .ok_or(Error::BadRequest)?;
                if building.files.len() >= proto::FILES_MAX {
                    return Err(Error::NoSpace);
                }
                let rights = match b {
                    0 => Rights::SEND | Rights::GRANT,
                    bits => Rights::from_bits_truncate(bits as u32),
                };
                building.files.push((a, rights, Some(cap)));
                done([0; 3])
            }
            proto::SPAWN_IDS => {
                let ids = Ids::parse(&buffer.data()[..request.length]).ok_or(Error::BadRequest)?;
                let process = self.process(pid);
                if !process.ids.may_become(&ids) {
                    return Err(Error::NotPermitted);
                }
                process.building.as_mut().ok_or(Error::BadRequest)?.ids = Some(ids);
                done([0; 3])
            }
            proto::IDS => {
                let length = self.process(pid).ids.write(buffer.data_mut());
                Ok(Answer::Reply {
                    words: [0; 4],
                    cap: None,
                    length,
                })
            }
            proto::SET_IDS => {
                let ids = Ids::parse(&buffer.data()[..request.length]).ok_or(Error::BadRequest)?;
                let process = self.process(pid);
                if !process.ids.may_become(&ids) {
                    return Err(Error::NotPermitted);
                }
                process.ids = ids;
                done([0; 3])
            }
            proto::SPAWN_START => {
                let program = request.cap.ok_or(Error::BadRequest)?;
                let budget = if b == 0 { CHILD_BUDGET } else { b };
                let code = a & proto::NO_CODE == 0;
                let path = buffer.data()[..request.length.min(PATH_MAX)].to_vec();
                let flags = (a & proto::REPLACE != 0, code);
                self.start(buffer, pid, program, &path, flags, budget)
            }
            proto::SPAWN_EXITED => {
                let pid = self.next_pid;
                self.next_pid += 1;
                let (group, session, ids) = {
                    let process = self.process(pid_of_caller(request));
                    (process.group, process.session, process.ids)
                };
                let mut child = Process::new(request.badge, group, session, ids, false);
                child.state = State::Ended(proto::EXITED, a & 0xff);
                self.processes.insert(pid, child);
                done([pid, 0, 0])
            }
            proto::STARTUP_BLOCK => {
                let startup = self.process(pid).startup.as_ref().ok_or(Error::NotFound)?;
                let total = startup.block.len();
                let offset = (a as usize).min(total);
                let n = (total - offset).min(jarvis_user::syscall::MESSAGE_DATA_MAX);
                buffer.data_mut()[..n].copy_from_slice(&startup.block[offset..offset + n]);
                Ok(Answer::Reply {
                    words: [0, total as u64, 0, 0],
                    cap: None,
                    length: n,
                })
            }
            proto::STARTUP_FILE => {
                let startup = self.process(pid).startup.as_mut().ok_or(Error::NotFound)?;
                let (slot, rights, cap) =
                    startup.files.get_mut(a as usize).ok_or(Error::NotFound)?;
                // The reply moves the capability: it is deleted here once
                // sent. Its place stays, so indexes do not shift.
                let cap = cap.take().ok_or(Error::BadRequest)?;
                Ok(Answer::ReplyWith {
                    words: [0, *slot, 0, 0],
                    cap,
                    rights: *rights,
                })
            }
            proto::STARTUP_DONE => {
                if let Some(startup) = self.process(pid).startup.take() {
                    startup.release();
                }
                done([0; 3])
            }
            proto::WAIT => self.wait(pid, a as i64, b),
            proto::KILL => self.kill(pid, a as i64, b),
            proto::GROW => {
                let process = self.process(pid);
                let task = process.task.ok_or(Error::NotPermitted)?;
                let pages = a.min(MAX_GROW);
                if process.grown + pages > MAX_GROWN {
                    return Err(Error::NoSpace);
                }
                jarvis_user::budget_give(task, pages).map_err(|_| Error::NoSpace)?;
                self.process(pid).grown += pages;
                done([pages, 0, 0])
            }
            proto::PARENT => done([self.process(pid).parent, 0, 0]),
            proto::LIST => {
                let mut length = 0;
                let mut next = a as usize;
                for (&id, process) in self.processes.iter().skip(a as usize) {
                    let name = &process.name[..process.name.len().min(64)];
                    let size = proto::ProcessEntry::SIZE + name.len();
                    if length + size > jarvis_user::syscall::MESSAGE_DATA_MAX {
                        break;
                    }
                    let entry = proto::ProcessEntry {
                        pid: id,
                        parent: process.parent,
                        ended: matches!(process.state, State::Ended(..)),
                        name_len: name.len() as u8,
                        uid: process.ids.uid[proto::EFFECTIVE],
                    };
                    let out = &mut buffer.data_mut()[length..length + size];
                    out[..proto::ProcessEntry::SIZE].copy_from_slice(&entry.to_bytes());
                    out[proto::ProcessEntry::SIZE..].copy_from_slice(name);
                    length += size;
                    next += 1;
                }
                Ok(Answer::Reply {
                    words: [0, next as u64, 0, 0],
                    cap: None,
                    length,
                })
            }
            proto::SET_GROUP => {
                let target = if a == 0 { pid } else { a };
                let group = if b == 0 { target } else { b };
                let allowed =
                    target == pid || self.processes.get(&target).is_some_and(|p| p.parent == pid);
                if !allowed {
                    return Err(Error::NotPermitted);
                }
                let process = self.processes.get_mut(&target).ok_or(Error::NotFound)?;
                process.group = group;
                done([0; 3])
            }
            proto::GROUP => {
                let target = if a == 0 { pid } else { a };
                let process = self.processes.get(&target).ok_or(Error::NotFound)?;
                done([process.group, 0, 0])
            }
            proto::NEW_SESSION => {
                let process = self.process(pid);
                process.session = pid;
                process.group = pid;
                done([pid, 0, 0])
            }
            _ => Err(Error::BadRequest),
        }
    }

    /// Starts `program` with what `parent` prepared.
    fn start(
        &mut self,
        buffer: &mut MessageBuffer,
        parent: Pid,
        program: CapId,
        path: &[u8],
        (replace, code): (bool, bool),
        budget: u64,
    ) -> Outcome {
        // Only what the parent may itself.
        let code = code && self.process(parent).code;
        let startup = self
            .process(parent)
            .building
            .take()
            .ok_or(Error::BadRequest)?;
        let pid = if replace { parent } else { self.next_pid };
        let name = proto::Block::parse(&startup.block)
            .and_then(|block| block.arguments().next())
            .map(|first| {
                first
                    .rsplit(|&b| b == b'/')
                    .next()
                    .unwrap_or(first)
                    .to_vec()
            })
            .unwrap_or_default();
        let ids = startup.ids.unwrap_or(self.process(parent).ids).after_exec();
        let release = |startup: Startup| {
            startup.release();
            let _ = cap_delete(program);
        };
        let Ok(manager) = cap_derive(self.endpoint, Rights::SEND | Rights::GRANT, pid) else {
            release(startup);
            return Err(Error::NoSpace);
        };
        let caps = [Some((manager, Rights::SEND)), None];
        // A dynamically linked program's interpreter is found below the
        // root it will have.
        let root = startup
            .files
            .iter()
            .find(|(slot, _, _)| *slot == proto::SLOT_ROOT)
            .and_then(|(_, _, cap)| *cap)
            .map(File::from_cap);
        let started = jarvis_user::file::spawn_file(
            buffer,
            File::from_cap(program),
            SCRATCH,
            budget,
            pid | proto::STARTED,
            caps,
            code,
            root,
            path,
        );
        let _ = cap_delete(program);
        // The child holds its own copy now; this one would keep the badge
        // alive after the child is gone. If the start failed, the release
        // arrives for a process id nobody has and is ignored.
        let _ = cap_delete(manager);
        let task = match started {
            Ok(task) => task,
            Err(jarvis_user::file::Error::Sys(SysError::OutOfMemory)) => {
                startup.release();
                return Err(Error::NoSpace);
            }
            Err(_) => {
                startup.release();
                return Err(Error::BadProgram);
            }
        };
        if replace {
            // The old program ends; the process lives on in the new one.
            let process = self.process(parent);
            process.name = name;
            process.ids = ids;
            process.code = code;
            let old = process.task.replace(task);
            if let Some(old_startup) = process.startup.replace(startup) {
                old_startup.release();
            }
            if let Some(old) = old {
                let _ = kill(old, 0);
                let _ = cap_delete(old);
            }
            // The caller is gone; there is nobody to answer.
            return Ok(Answer::Later);
        }
        self.next_pid += 1;
        let (group, session) = {
            let parent = self.process(parent);
            (parent.group, parent.session)
        };
        let mut process = Process::new(parent, group, session, ids, code);
        process.task = Some(task);
        process.name = name;
        process.startup = Some(startup);
        self.processes.insert(pid, process);
        done([pid, 0, 0])
    }

    /// The badge of `pid` is released: the process is gone.
    fn ended(&mut self, pid: Pid) {
        let Some(process) = self.processes.get_mut(&pid) else {
            return;
        };
        let Some(task) = process.task.take() else {
            return;
        };
        let exit = match try_wait(task) {
            Ok(exit) => exit,
            // It let go of its manager capability but runs on; without it,
            // it is no longer a process here.
            Err(_) => {
                let _ = kill(task, SIGKILL);
                Exit::Killed(SIGKILL)
            }
        };
        let _ = cap_delete(task);
        let (how, value) = status(exit);
        process.state = State::Ended(how, value);
        for startup in [process.startup.take(), process.building.take()]
            .into_iter()
            .flatten()
        {
            startup.release();
        }
        if let Some((reply, _)) = process.waiting.take() {
            let _ = cap_delete(reply);
        }
        let parent = process.parent;
        // Its children go to init; those already ended are let go, as
        // nobody will wait for them.
        let children: Vec<Pid> = self
            .processes
            .iter()
            .filter(|(_, p)| p.parent == pid)
            .map(|(&child, _)| child)
            .collect();
        for child in children {
            if matches!(self.processes[&child].state, State::Ended(..)) {
                self.processes.remove(&child);
            } else {
                self.process(child).parent = INIT;
            }
        }
        // Tell a parent that waits.
        let waits_for = self
            .processes
            .get(&parent)
            .and_then(|p| p.waiting.as_ref())
            .is_some_and(|&(_, wanted)| matches(pid, wanted));
        if waits_for {
            let (reply, _) = self.process(parent).waiting.take().expect("checked above");
            self.processes.remove(&pid);
            let _ = jarvis_user::reply_to(reply, [0, pid, how, value], None);
        } else if !self.processes.contains_key(&parent) {
            self.processes.remove(&pid);
        }
    }

    fn wait(&mut self, pid: Pid, wanted: i64, flags: u64) -> Outcome {
        let children: Vec<Pid> = self
            .processes
            .iter()
            .filter(|&(&child, p)| p.parent == pid && matches(child, wanted))
            .map(|(&child, _)| child)
            .collect();
        if children.is_empty() {
            return Err(Error::NoChildren);
        }
        for child in children {
            if let State::Ended(how, value) = self.processes[&child].state {
                self.processes.remove(&child);
                return done([child, how, value]);
            }
        }
        if flags & proto::NO_HANG != 0 {
            return done([0; 3]);
        }
        let reply = jarvis_user::reply_save().map_err(|_| Error::NoSpace)?;
        if let Some((old, _)) = self.process(pid).waiting.replace((reply, wanted)) {
            let _ = cap_delete(old);
        }
        Ok(Answer::Later)
    }

    fn kill(&mut self, pid: Pid, target: i64, signal: u64) -> Outcome {
        let sender = self.processes[&pid].ids;
        let targets: Vec<Pid> = self
            .processes
            .iter()
            .filter(|&(&id, p)| {
                matches!(p.state, State::Running)
                    && match target {
                        0 => p.group == self.processes[&pid].group,
                        -1 => id != INIT,
                        t if t < 0 => p.group == (-t) as u64,
                        t => id == t as u64,
                    }
            })
            .map(|(&id, _)| id)
            .collect();
        if targets.is_empty() {
            return Err(Error::NotFound);
        }
        // Unix answers a group or everyone if any one may be signalled, and
        // signals those; a single target must be allowed.
        let allowed: Vec<Pid> = targets
            .iter()
            .copied()
            .filter(|id| sender.may_signal(&self.processes[id].ids))
            .collect();
        if allowed.is_empty() {
            return Err(Error::NotPermitted);
        }
        if signal == 0 {
            return done([0; 3]);
        }
        for id in allowed {
            match self.processes[&id].task {
                Some(task) => {
                    let _ = kill(task, signal);
                }
                None if target > 0 => return Err(Error::NotPermitted),
                None => {}
            }
        }
        done([0; 3])
    }
}

#[unsafe(no_mangle)]
extern "C" fn _start(_arg: u64, endpoint: u64, console: u64) -> ! {
    let _ = set_name("procmgr");
    let Some(endpoint) = CapId::from_raw(endpoint) else {
        exit(1)
    };
    let Ok(mut buffer) = MessageBuffer::install(MESSAGE_BUFFER) else {
        exit(2)
    };
    let mut manager = Manager {
        endpoint,
        processes: BTreeMap::new(),
        next_pid: INIT + 1,
    };
    manager
        .processes
        // Init may make code; so may what it starts, unless it says not.
        .insert(INIT, Process::new(NO_PARENT, INIT, INIT, Ids::ROOT, true));
    manager.process(INIT).name = b"init".to_vec();
    if let Some(console) = CapId::from_raw(console) {
        let _ = jarvis_user::println!(console, "managing processes");
    }
    serve(endpoint, &mut buffer, |buffer, request| {
        manager.handle(buffer, request)
    })
}

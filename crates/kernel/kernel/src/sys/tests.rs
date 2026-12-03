//! The system under random system calls, on the host.
//!
//! One test: it sets the system up as the kernel does at boot, on
//! simulated memory, and then has random threads make random system calls,
//! thousands of them, with arguments chosen to be valid often enough to
//! get deep and invalid often enough to try every refusal. After every
//! call the invariants are checked (`invariants.rs`). Whatever the calls,
//! the kernel must not panic and the invariants must hold.
//!
//! The calls go straight to [`System::syscall`]. Nothing runs threads or
//! switches between them: which thread is "running" does not matter to
//! the system's own state, and the scheduler's side is checked elsewhere
//! (`kcore/tests/smp_protocol.rs`).
//!
//! `JARVIS_SYSTEM_STEPS` and `JARVIS_SYSTEM_SEED` change how long it runs
//! and from where; a failure prints both.

use std::collections::HashMap;

use jarvis_abi::syscall as sc;
use jarvis_abi::{CapId, ObjectKind, Rights, info};

use super::sched::SCHEDULER;
use super::{Exit, InitialCap, Pid, State, System, Tid};
use crate::arch::{self, Fault, PAGE_SIZE};
use crate::mm;

/// Simulated memory: 128 MiB.
const FRAMES: usize = 32768;
const LAST_SYSCALL: u64 = sc::PROTECT;

struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, limit: u64) -> u64 {
        self.next() % limit
    }

    fn one_in(&mut self, n: u64) -> bool {
        self.below(n) == 0
    }

    fn pick<T: Copy>(&mut self, from: &[T]) -> T {
        from[self.below(from.len() as u64) as usize]
    }
}

/// The smallest program the loader accepts: one segment of code.
fn image() -> Vec<u8> {
    const LOAD_ADDRESS: u64 = 0x40_0000;
    let mut image = vec![0u8; 64 + 56 + 8];
    let size = image.len() as u64;
    image[..6].copy_from_slice(&[0x7f, b'E', b'L', b'F', 2, 1]);
    image[16..18].copy_from_slice(&2u16.to_le_bytes());
    image[18..20].copy_from_slice(&arch::ELF_MACHINE.to_le_bytes());
    image[24..32].copy_from_slice(&(LOAD_ADDRESS + 120).to_le_bytes());
    image[32..40].copy_from_slice(&64u64.to_le_bytes());
    image[54..56].copy_from_slice(&56u16.to_le_bytes());
    image[56..58].copy_from_slice(&1u16.to_le_bytes());
    let header = &mut image[64..120];
    header[0..4].copy_from_slice(&1u32.to_le_bytes());
    header[4..8].copy_from_slice(&5u32.to_le_bytes());
    header[16..24].copy_from_slice(&LOAD_ADDRESS.to_le_bytes());
    header[32..40].copy_from_slice(&size.to_le_bytes());
    header[40..48].copy_from_slice(&size.to_le_bytes());
    image
}

/// Sets the system up as `boot::run` does, with one boot program.
fn boot(image: &[u8]) -> (System, Pid) {
    mm::init_host(FRAMES);
    arch::init_address_space();
    let mut system = System::new();
    let all = Rights::ALL;
    let mut caps = Vec::new();
    let mut add = |name, cap, size| caps.push(InitialCap { name, cap, size });
    let console = system.console();
    add("console", system.capability(console, all, 0), 0);
    let audit = system.audit_stream();
    add("audit", system.capability(audit, all, 0), 0);
    let ports = system.create_io_ports(0, arch::PORT_COUNT);
    add("ports", system.capability(ports, all, 0), 0);
    let devices = system.create_device_authority();
    add("devices", system.capability(devices, all, 0), 0);
    let clock = system.create_clock();
    add("clock", system.capability(clock, all, 0), 0);
    let irqs = system.create_irq_control();
    add("irqs", system.capability(irqs, all, 0), 0);
    let program = system
        .create_memory_from(image)
        .expect("memory for the image");
    let cap = system.capability(program, Rights::READ | Rights::GRANT, 0);
    add("program", cap, image.len() as u64);
    let budget = mm::free_frames() as u64 - 2048;
    let init = system
        .start_init(image, &caps, budget, "", Default::default())
        .expect("init starts");
    (system, init)
}

/// What the test remembers of the system, to choose arguments from.
struct Harness {
    random: Random,
    init: Pid,
    init_main: Tid,
    /// Values each process got back from the kernel or was started with:
    /// most of its handles are among them.
    seen: HashMap<Pid, Vec<u64>>,
    /// Calls made and calls that succeeded, by number.
    made: [u64; LAST_SYSCALL as usize + 2],
    succeeded: [u64; LAST_SYSCALL as usize + 2],
    /// Print every call and its result (`JARVIS_SYSTEM_TRACE=1`).
    trace: bool,
}

/// Calls after which a thread may wait for another, or be gone.
const WAITS_OR_ENDS: [u64; 13] = [
    sc::SEND,
    sc::RECV,
    sc::CALL,
    sc::REPLY_RECV,
    sc::FUTEX_WAIT,
    sc::WAIT,
    sc::IRQ_WAIT,
    sc::AUDIT_READ,
    sc::NOTIFICATION_WAIT,
    sc::SLEEP,
    sc::EXIT,
    sc::THREAD_EXIT,
    sc::KILL,
];

impl Harness {
    fn remember(&mut self, pid: Pid, value: u64) {
        let seen = self.seen.entry(pid).or_default();
        if !seen.contains(&value) {
            if seen.len() == 48 {
                seen.remove(0);
            }
            seen.push(value);
        }
    }

    /// Takes in what `tid` was started with and what its last call
    /// returned.
    fn harvest(&mut self, pid: Pid, tid: Tid) {
        let Some(context) = SCHEDULER.context(tid) else {
            return;
        };
        for value in [context.args[1], context.args[2], context.values[0]] {
            self.remember(pid, value);
        }
        if let (Some(cap), _, _) = sc::unpack_received(context.values[5]) {
            self.remember(pid, cap.to_raw());
        }
    }

    fn handle(&mut self, pid: Pid) -> u64 {
        match self.seen.get(&pid) {
            Some(seen) if !seen.is_empty() && !self.random.one_in(8) => {
                let seen = seen.clone();
                self.random.pick(&seen)
            }
            _ => self
                .random
                .pick(&[0, 1, 2, 3, 4, 5, 6, 7, sc::NO_CAP, 0xffff_ffff]),
        }
    }

    /// A handle of `pid` for an object of `kind`, if it has seen one;
    /// now and then any handle, for the refusal.
    fn handle_for(&mut self, system: &System, pid: Pid, kind: ObjectKind) -> u64 {
        let fitting: Vec<u64> = self
            .seen
            .get(&pid)
            .into_iter()
            .flatten()
            .copied()
            .filter(|&raw| {
                CapId::from_raw(raw)
                    .and_then(|id| system.caps.get(pid, id).ok())
                    .is_some_and(|cap| cap.kind == kind)
            })
            .collect();
        if fitting.is_empty() || self.random.one_in(10) {
            self.handle(pid)
        } else {
            self.random.pick(&fitting)
        }
    }

    fn address(&mut self) -> u64 {
        let top = arch::USER_STACK_TOP;
        let base = match self.random.below(12) {
            0..=2 => top - PAGE_SIZE * (1 + self.random.below(4)),
            3..=6 => 0x1000_0000 + (self.random.below(8) << 21),
            7 => self.random.below(4) << 30,
            8 => top,
            9 => info::ADDRESS,
            10 => self
                .random
                .pick(&[0, 8, arch::USER_END, 0xffff_ffff_8000_0000, u64::MAX]),
            _ => 0x40_0000,
        };
        match self.random.below(6) {
            0 => base.wrapping_add(self.random.below(PAGE_SIZE)),
            1 => base.wrapping_add(4 * self.random.below(1024)),
            _ => base,
        }
    }

    fn small(&mut self) -> u64 {
        self.random.pick(&[
            0,
            1,
            2,
            3,
            4,
            7,
            16,
            255,
            256,
            4095,
            4096,
            4097,
            1 << 20,
            u64::MAX,
        ])
    }

    fn anything(&mut self, pid: Pid) -> u64 {
        match self.random.below(4) {
            0 => self.handle(pid),
            1 => self.address(),
            2 => self.small(),
            _ => self.random.next(),
        }
    }

    fn transfer(&mut self, pid: Pid) -> Option<(CapId, Rights)> {
        if self.random.one_in(3) {
            return None;
        }
        let cap = CapId::from_raw(self.handle(pid))?;
        // Mostly rights the capability is likely to carry.
        let rights = if self.random.one_in(6) {
            Rights::from_bits_truncate(self.random.below(64) as u32)
        } else {
            self.random.pick(&[
                Rights::NONE,
                Rights::SEND,
                Rights::SEND.union(Rights::GRANT),
                Rights::RECV,
                Rights::SEND.union(Rights::RECV).union(Rights::GRANT),
                Rights::READ,
                Rights::READ.union(Rights::WRITE).union(Rights::GRANT),
            ])
        };
        Some((cap, rights))
    }

    /// What to send: a capability or none, and some bytes of the buffer.
    fn message(&mut self, pid: Pid) -> u64 {
        if self.random.one_in(10) {
            return self.random.next();
        }
        let transfer = self.transfer(pid);
        let length = self.random.pick(&[0, 0, 8, 100, 4096]);
        sc::pack_message(transfer, length).unwrap_or(sc::NO_CAP)
    }

    fn arguments(&mut self, system: &System, pid: Pid, number: u64) -> [u64; 6] {
        let mut args: [u64; 6] = core::array::from_fn(|_| self.anything(pid));
        // Now and then exactly that: anything at all.
        if self.random.one_in(10) {
            return args;
        }
        // A handle for the kind of object the call is about.
        let kind = match number {
            sc::SEND | sc::RECV | sc::CALL | sc::REPLY_RECV => Some(ObjectKind::Endpoint),
            sc::REPLY_TO => Some(ObjectKind::Reply),
            sc::KILL
            | sc::WAIT
            | sc::BUDGET_GIVE
            | sc::PROCESS_MEMORY
            | sc::PROCESS_MAP
            | sc::PROCESS_START => Some(ObjectKind::Task),
            sc::MAP | sc::MEMORY_SIZE => Some(ObjectKind::Memory),
            sc::SIGNAL | sc::NOTIFICATION_WAIT => Some(ObjectKind::Notification),
            sc::IRQ_WAIT => Some(ObjectKind::Irq),
            sc::IRQ_CREATE => Some(ObjectKind::IrqControl),
            sc::PORT_IN | sc::PORT_OUT | sc::PORTS_CREATE => Some(ObjectKind::IoPorts),
            sc::DEVICE_MEMORY | sc::MEMORY_PHYSICAL => Some(ObjectKind::DeviceAuthority),
            sc::DEBUG_WRITE => Some(ObjectKind::Console),
            sc::AUDIT_READ => Some(ObjectKind::AuditStream),
            sc::CLOCK_SET => Some(ObjectKind::Clock),
            _ => None,
        };
        let h = match kind {
            Some(kind) => self.handle_for(system, pid, kind),
            None => self.handle(pid),
        };
        let ticks = crate::time::ticks();
        match number {
            sc::PROCESS_CREATE => {
                args[0] = self
                    .random
                    .pick(&[0, 4, 48, 64, 64, 200, 200, 2000, u64::MAX]);
                args[1] = self.random.pick(&[0, 0, sc::PROCESS_CODE, 2]);
            }
            sc::PROTECT => {
                args = [
                    self.address(),
                    self.random.pick(&[0, 1, 1, 2, 3, 512, u64::MAX]),
                    self.random.below(4),
                    0,
                    0,
                    0,
                ];
            }
            sc::PROCESS_MEMORY => {
                args = [h, self.random.pick(&[0, 1, 2, 8, 40, 1 << 40]), 0, 0, 0, 0];
            }
            sc::PROCESS_MAP => {
                let memory = self.handle_for(system, pid, ObjectKind::Memory);
                args = [h, memory, self.address(), self.random.below(4), 0, 0];
            }
            sc::PROCESS_START => {
                let passed = self.passed(system, pid);
                args = [h, self.address(), self.address(), 0, passed, sc::NO_CAP];
            }
            sc::MAP => args = [h, self.address(), self.random.below(4), 0, 0, 0],
            sc::UNMAP | sc::SET_IPC_BUFFER | sc::SET_TLS => args[0] = self.address(),
            sc::SEND | sc::CALL | sc::REPLY_RECV | sc::REPLY_TO => {
                args[0] = h;
                args[5] = self.message(pid);
            }
            sc::REPLY => args[4] = self.message(pid),
            sc::CAP_DERIVE => args = [h, self.random.below(64), self.random.below(4), 0, 0, 0],
            sc::MEMORY_CREATE => args[0] = self.random.pick(&[0, 1, 1, 2, 3, 16, 40, 600, 1 << 40]),
            sc::THREAD_CREATE => args = [self.address(), self.address(), 0, 0, 0, 0],
            sc::FUTEX_WAIT => {
                let deadline = self.random.pick(&[0, ticks + 2, ticks + 50]);
                args = [self.address(), self.random.below(2), deadline, 0, 0, 0];
            }
            sc::FUTEX_WAKE => args = [self.address(), self.small(), 0, 0, 0, 0],
            sc::SLEEP => args[0] = ticks + self.random.below(5),
            sc::NOTIFICATION_WAIT => {
                args = [
                    h,
                    self.random.pick(&[0, 1, ticks + 1, ticks + 3]),
                    0,
                    0,
                    0,
                    0,
                ];
            }
            sc::DEBUG_WRITE => {
                args = [h, self.address(), self.small(), 0, 0, 0];
            }
            sc::SET_NAME => args = [self.address(), self.small(), 0, 0, 0, 0],
            sc::IRQ_CREATE => args = [h, self.random.below(20), 0, 0, 0, 0],
            sc::PORTS_CREATE => args = [h, self.random.below(0x400), self.small(), 0, 0, 0],
            sc::PORT_IN | sc::PORT_OUT => {
                args = [
                    h,
                    self.random.below(0x400),
                    self.random.pick(&[1, 2, 4, 3]),
                    0,
                    0,
                    0,
                ];
            }
            sc::DEVICE_MEMORY => {
                let base =
                    self.random
                        .pick(&[0, 0x1000, 1 << 40, (1 << 40) + 0x1000, (1 << 40) + 7]);
                args = [h, base, self.small(), 0, 0, 0];
            }
            sc::MEMORY_PHYSICAL => {
                let memory = self.handle_for(system, pid, ObjectKind::Memory);
                args = [h, memory, self.small(), 0, 0, 0];
            }
            sc::BUDGET_GIVE | sc::KILL => args = [h, self.small(), 0, 0, 0, 0],
            sc::WAIT | sc::AUDIT_READ => args = [h, self.random.below(2), 0, 0, 0, 0],
            _ => args[0] = h,
        }
        args
    }

    /// A capability to start a process with: often an endpoint, to talk
    /// to its parent and siblings on.
    fn passed(&mut self, system: &System, pid: Pid) -> u64 {
        let endpoint = CapId::from_raw(self.handle_for(system, pid, ObjectKind::Endpoint));
        match (endpoint, self.transfer(pid)) {
            (Some(cap), _) if !self.random.one_in(3) => {
                let rights = self.random.pick(&[
                    Rights::SEND,
                    Rights::RECV,
                    Rights::SEND.union(Rights::RECV).union(Rights::GRANT),
                ]);
                sc::pack_transfer(cap, rights)
            }
            (_, Some((cap, rights))) => sc::pack_transfer(cap, rights),
            _ => sc::NO_CAP,
        }
    }

    /// Makes one call and returns its first value if it succeeded at once.
    fn call(&mut self, system: &mut System, tid: Tid, number: u64, args: [u64; 6]) -> Option<u64> {
        if self.trace {
            println!("thread {tid}: call {number} {args:x?}");
        }
        system.syscall(tid, number, args);
        system.check_invariants();
        let context = SCHEDULER.context(tid)?;
        if self.trace {
            println!("  -> {:?}", (context.status, context.values[0]));
        }
        self.made[number as usize] += 1;
        (context.status == sc::OK).then(|| {
            self.succeeded[number as usize] += 1;
            context.values[0]
        })
    }

    /// Starts a process the way the loader does: created, given memory
    /// for a program and a stack, started. Random calls alone would
    /// hardly ever get that far. Steps are left out now and then, so
    /// that processes are also left half made.
    fn start_process(&mut self, system: &mut System, tid: Tid, pid: Pid) {
        let budget = self.random.pick(&[48, 64, 64, 200, 200, 2000]);
        let code = self.random.pick(&[0, sc::PROCESS_CODE]);
        let Some(process) = self.call(system, tid, sc::PROCESS_CREATE, [budget, code, 0, 0, 0, 0])
        else {
            return;
        };
        self.remember(pid, process);
        let stack_top = arch::USER_STACK_TOP;
        for (address, pages, flags) in [
            (0x40_0000, 1 + self.random.below(3), sc::MAP_EXECUTE),
            (stack_top - 4 * PAGE_SIZE, 4, sc::MAP_WRITE),
        ] {
            if self.random.one_in(8) {
                continue;
            }
            let memory = self.call(
                system,
                tid,
                sc::PROCESS_MEMORY,
                [process, pages, 0, 0, 0, 0],
            );
            let Some(memory) = memory else { return };
            self.call(
                system,
                tid,
                sc::PROCESS_MAP,
                [process, memory, address, flags, 0, 0],
            );
            if self.random.one_in(6) {
                // Kept: shared with the new process from now on.
                self.remember(pid, memory);
            } else {
                self.call(system, tid, sc::CAP_DELETE, [memory, 0, 0, 0, 0, 0]);
            }
        }
        if self.random.one_in(10) {
            return;
        }
        let passed = self.passed(system, pid);
        self.call(
            system,
            tid,
            sc::PROCESS_START,
            [process, 0x40_0000, stack_top, 0, passed, sc::NO_CAP],
        );
    }

    /// One random event.
    fn step(&mut self, system: &mut System) {
        // Time passes, and waits with a deadline end.
        if self.random.one_in(60) {
            crate::time::tick();
            SCHEDULER.expire(crate::time::ticks());
            system.expire_waits(crate::time::ticks());
            return;
        }
        // A process other than init touches memory it should not, or
        // memory it has not used yet.
        if self.random.one_in(1500) {
            let others: Vec<Pid> = system
                .processes
                .iter()
                .filter(|(pid, process)| **pid != self.init && process.exit.is_none())
                .map(|(pid, _)| *pid)
                .collect();
            if !others.is_empty() {
                let pid = self.random.pick(&others);
                let (address, write) = (self.address(), self.random.one_in(2));
                if !system.fault_in(pid, address, write) && self.random.one_in(3) {
                    let fault = Fault {
                        number: 14,
                        error: 4,
                        address: Some(address),
                        ip: 0,
                    };
                    system.terminate(pid, Exit::Fault(fault), false);
                }
            }
            return;
        }

        // A thread that waits for nothing makes a system call.
        let ready: Vec<(Tid, Pid)> = system
            .threads
            .iter()
            .filter(|(tid, thread)| {
                matches!(thread.state, State::Ready) && SCHEDULER.is_ready(**tid)
            })
            .map(|(tid, thread)| (*tid, thread.process))
            .collect();
        // Init's first thread is always among them; the others get most
        // of the turns when there are any.
        let others: Vec<(Tid, Pid)> = ready
            .iter()
            .copied()
            .filter(|(tid, _)| *tid != self.init_main)
            .collect();
        let (tid, pid) = if others.is_empty() || self.random.one_in(4) {
            self.random.pick(&ready)
        } else {
            self.random.pick(&others)
        };
        self.harvest(pid, tid);
        if self.random.one_in(100) {
            self.start_process(system, tid, pid);
            return;
        }
        let number = if self.random.one_in(40) {
            self.random.next()
        } else {
            self.random.below(LAST_SYSCALL + 1)
        };
        // Init's first thread stays, and stays ready, so that there is
        // always someone to carry on; and init does not exit, which
        // would be the end of the system.
        if tid == self.init_main && WAITS_OR_ENDS.contains(&number) {
            return;
        }
        if pid == self.init && number == sc::EXIT {
            return;
        }
        // The others wait or end less often than chance would have it:
        // a thread that waits for good makes no more calls.
        if WAITS_OR_ENDS.contains(&number) {
            let ends = [sc::EXIT, sc::THREAD_EXIT, sc::KILL].contains(&number);
            if !self.random.one_in(if ends { 25 } else { 3 }) {
                return;
            }
        }
        let args = self.arguments(system, pid, number);
        if self.trace {
            println!("thread {tid} of process {pid}: call {number} {args:x?}");
        }
        system.syscall(tid, number, args);
        if self.trace {
            let result = SCHEDULER.context(tid).map(|c| (c.status, c.values[0]));
            println!("  -> {result:?}");
        }
        let slot = number.min(LAST_SYSCALL + 1) as usize;
        self.made[slot] += 1;
        if let Some(context) = SCHEDULER.context(tid)
            && context.status == sc::OK
            && system
                .threads
                .get(&tid)
                .is_some_and(|t| matches!(t.state, State::Ready))
        {
            self.succeeded[slot] += 1;
        }
    }
}

#[test]
fn random_system_calls_keep_the_invariants() {
    let number = |name: &str, default: u64| {
        std::env::var(name)
            .ok()
            .and_then(|value| value.parse().ok())
            .unwrap_or(default)
    };
    const SEED: u64 = 0x2545_f491_4f6c_dd1d;
    let steps = number("JARVIS_SYSTEM_STEPS", 200_000);
    let seed = number("JARVIS_SYSTEM_SEED", SEED);
    println!("JARVIS_SYSTEM_STEPS={steps} JARVIS_SYSTEM_SEED={seed}");

    let image = image();
    let (mut system, init) = boot(&image);
    let init_main = *system.threads.keys().next().expect("init has a thread");
    system.check_invariants();
    let mut harness = Harness {
        random: Random(seed | 1),
        init,
        init_main,
        seen: HashMap::from([(init, (0..6).collect())]),
        made: [0; LAST_SYSCALL as usize + 2],
        succeeded: [0; LAST_SYSCALL as usize + 2],
        trace: number("JARVIS_SYSTEM_TRACE", 0) != 0,
    };
    let mut most_processes = 0;
    for _ in 0..steps {
        harness.step(&mut system);
        system.check_invariants();
        most_processes = most_processes.max(system.processes.len());
    }

    // Every process but init ends: all it was given comes back.
    let others: Vec<Pid> = system
        .processes
        .iter()
        .filter(|(pid, process)| **pid != init && process.exit.is_none())
        .map(|(pid, _)| *pid)
        .collect();
    for pid in others {
        // Ending one may have ended others: those it had made and not
        // started.
        if system.processes.get(&pid).is_some_and(|p| p.exit.is_none()) {
            system.terminate(pid, Exit::Killed(0), false);
            system.check_invariants();
        }
    }

    // The test is worth something only if calls got through, not just
    // refused: these are the ones everything else builds on. Checked for
    // the run everybody gets; another seed may reach a little less.
    println!("up to {most_processes} processes at once; calls made and succeeded, by number:");
    for call in 0..=LAST_SYSCALL as usize {
        println!(
            "{call:3}: {:6} {:6}",
            harness.made[call], harness.succeeded[call]
        );
    }
    if (steps, seed) != (200_000, SEED) {
        return;
    }
    for call in [
        sc::PROCESS_CREATE,
        sc::PROCESS_MEMORY,
        sc::PROCESS_MAP,
        sc::PROCESS_START,
        sc::MAP,
        sc::UNMAP,
        sc::PROTECT,
        sc::MEMORY_CREATE,
        sc::ENDPOINT_CREATE,
        sc::CAP_DERIVE,
        sc::CAP_REVOKE,
        sc::CAP_DELETE,
        sc::THREAD_CREATE,
        sc::KILL,
        sc::SIGNAL,
        sc::REPLY,
    ] {
        assert!(
            harness.succeeded[call as usize] > 0,
            "system call {call} never succeeded: the test does not reach it"
        );
    }
    assert!(most_processes > 3, "hardly any process was ever started");
}

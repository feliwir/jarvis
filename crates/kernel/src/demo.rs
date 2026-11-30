//! Boot-time scenario that exercises processes, threads, IPC, memory,
//! revocation and userspace drivers.
//!
//! Stands in for a real init process until one exists: the kernel starts
//! the `jarvis-demo` program several times in different roles, wires up
//! their capabilities by hand, and checks the outcome when nothing is left
//! to run. The roles are defined in `crates/demo`.

use core::sync::atomic::{AtomicUsize, Ordering};

use jarvis_abi::{AuditKind, Rights};

use crate::arch::PAGE_SIZE;
use crate::sys::{Exit, System};
use crate::{kprintln, mm};

/// Role numbers, as the test program knows them.
mod role {
    pub const CLIENT: u64 = 0;
    pub const SERVER: u64 = 1;
    pub const SPINNER: u64 = 2;
    pub const INTRUDER: u64 = 3;
    pub const LAUNCHER: u64 = 4;
    pub const RTC: u64 = 6;
}

/// Badge on the client's endpoint capability; the server checks it.
const CLIENT_BADGE: u64 = 7;
/// Frames each process may use, including its image and stack.
const BUDGET: u64 = 256;
/// The real-time clock's interrupt line and ports.
const RTC_LINE: u8 = 8;
const RTC_PORTS: (u16, u16) = (0x70, 2);

/// How each process the kernel starts is expected to end.
#[derive(Clone, Copy)]
enum Expect {
    Exit(u64),
    Fault(u64),
}

const PROCESSES: [(&str, Expect); 7] = [
    ("client", Expect::Exit(0)),
    ("server", Expect::Exit(0)),
    ("spinner-a", Expect::Exit(0)),
    ("spinner-b", Expect::Exit(0)),
    ("intruder", Expect::Fault(14)),
    ("launcher", Expect::Exit(0)),
    ("rtc", Expect::Exit(0)),
];

static FRAMES_BEFORE: AtomicUsize = AtomicUsize::new(0);

pub fn run(image: &[u8]) -> ! {
    FRAMES_BEFORE.store(mm::free_frames(), Ordering::Relaxed);
    let mut system = System::new(verify);
    let endpoint = system.create_endpoint();
    let console = system.capability(system.console(), Rights::WRITE | Rights::GRANT, 0);
    let image_object = system
        .create_memory_from(image)
        .expect("memory for the program image");
    let image_pages = image.len().div_ceil(PAGE_SIZE as usize) as u64;
    let irq = system.create_irq(RTC_LINE);
    let ports = system.create_io_ports(RTC_PORTS.0, RTC_PORTS.1);

    for (name, _) in PROCESSES {
        let (arg, caps) = match name {
            "client" => (
                role::CLIENT,
                [
                    system.capability(endpoint, Rights::SEND, CLIENT_BADGE),
                    console,
                ]
                .to_vec(),
            ),
            // The server gets no console: it can only print while the
            // client lends it one.
            "server" => (
                role::SERVER,
                [system.capability(endpoint, Rights::RECV, 0)].to_vec(),
            ),
            "spinner-a" => (role::SPINNER, [].to_vec()),
            // The second spinner's argument picks different register values.
            "spinner-b" => (role::SPINNER | 1 << 8, [].to_vec()),
            "intruder" => (role::INTRUDER, [].to_vec()),
            // The launcher learns the image size (in pages) from its argument.
            "launcher" => (
                role::LAUNCHER | image_pages << 8,
                [
                    system.capability(image_object, Rights::READ | Rights::GRANT, 0),
                    console,
                ]
                .to_vec(),
            ),
            "rtc" => (
                role::RTC,
                [
                    system.capability(irq, Rights::READ, 0),
                    system.capability(ports, Rights::READ | Rights::WRITE, 0),
                ]
                .to_vec(),
            ),
            _ => unreachable!(),
        };
        if let Err(error) = system.spawn(name, image, arg, &caps, BUDGET) {
            panic!("starting {name}: {error:?}");
        }
    }
    crate::sys::start(system)
}

fn verify(system: &mut System) -> bool {
    let mut ok = true;
    let mut check = |condition: bool, what: &str| {
        if !condition {
            kprintln!("FAILED: {what}");
            ok = false;
        }
    };

    for ((name, exit), (_, expected)) in system.kernel_processes().zip(PROCESSES) {
        match exit {
            Some(Exit::Code(code)) => kprintln!("process {name}: exit code {code}"),
            Some(Exit::Fault(fault)) => {
                kprintln!("process {name}: stopped, fault {}", fault.number)
            }
            None => kprintln!("process {name}: still waiting"),
        }
        let as_expected = match (exit, expected) {
            (Some(Exit::Code(code)), Expect::Exit(want)) => code == want,
            (Some(Exit::Fault(fault)), Expect::Fault(want)) => fault.number == want,
            _ => false,
        };
        check(as_expected, "process ended differently than expected");
    }

    let (preemptions, idle) = (system.stats.preemptions, system.stats.idle);
    kprintln!(
        "scheduler: {preemptions} preemptions, {idle} idle waits, {} timer ticks",
        crate::time::ticks()
    );
    check(preemptions > 0, "the timer never preempted a thread");
    check(
        idle > 0,
        "the CPU never idled while a driver waited for its interrupt",
    );

    let mut counts = [0usize; 8];
    while let Some(event) = system.next_audit_event() {
        counts[event.kind as usize] += 1;
    }
    let count = |kind: AuditKind| counts[kind as usize];
    kprintln!(
        "audit: {} spawns, {} exits, {} faults, {} sends, {} receives, {} grants, {} revocations, {} refusals",
        count(AuditKind::TaskSpawn),
        count(AuditKind::TaskExit),
        count(AuditKind::TaskFault),
        count(AuditKind::IpcSend),
        count(AuditKind::IpcRecv),
        count(AuditKind::CapDerive),
        count(AuditKind::CapRevoke),
        count(AuditKind::CapDenied),
    );
    // The launcher starts five more processes: a worker, a crasher, one
    // using the old system-call gate, and two that exit right away. The
    // intruder and the two others that misbehave are stopped.
    let processes = PROCESSES.len() + 5;
    check(
        count(AuditKind::TaskSpawn) == processes,
        "one spawn event per process",
    );
    check(
        count(AuditKind::TaskFault) == 3,
        "three processes were stopped",
    );
    check(
        count(AuditKind::TaskExit) == processes - 3,
        "the rest exited",
    );
    check(
        count(AuditKind::IpcSend) == count(AuditKind::IpcRecv),
        "every message sent was received",
    );
    check(
        count(AuditKind::CapRevoke) >= 1,
        "the client's revocation is audited",
    );
    check(
        count(AuditKind::CapDenied) >= 8,
        "refused operations are audited",
    );

    let leaked = FRAMES_BEFORE.load(Ordering::Relaxed) as isize - mm::free_frames() as isize;
    kprintln!("memory: {leaked} frames not returned");
    check(leaked == 0, "frames leaked");

    kprintln!(
        "{}",
        if ok {
            "all checks passed"
        } else {
            "CHECKS FAILED"
        }
    );
    ok
}

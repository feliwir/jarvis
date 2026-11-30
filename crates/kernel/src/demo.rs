//! Boot-time scenario that exercises tasks, scheduling and IPC.
//!
//! Stands in for a real init task until one exists: the kernel starts the
//! `jarvis-demo` program several times in different roles, wires up their
//! capabilities by hand, and checks the outcome when they have all exited.
//! The roles are defined in `crates/demo`.

use core::sync::atomic::{AtomicUsize, Ordering};

use jarvis_abi::{AuditKind, Capability, ObjectId, ObjectKind, Rights};

use crate::sys::System;
use crate::task::Exit;
use crate::{kprintln, mm};

/// Role number and whether the kernel is expected to stop the task.
const ROLES: [(&str, u64, bool); 4] = [
    ("client", 0, false),
    ("server", 1, false),
    ("spinner", 2, false),
    ("intruder", 3, true),
];
/// Badge on the client's endpoint capability; the server checks it.
const CLIENT_BADGE: u64 = 7;

static FRAMES_BEFORE: AtomicUsize = AtomicUsize::new(0);

pub fn run(image: &[u8]) -> ! {
    FRAMES_BEFORE.store(mm::free_frames(), Ordering::Relaxed);
    let mut system = System::new(verify);
    let endpoint = system.create_endpoint();
    let endpoint = |rights, badge| Capability {
        object: endpoint,
        kind: ObjectKind::Endpoint,
        rights,
        badge,
    };
    let console = Capability {
        object: system.console(),
        kind: ObjectKind::Console,
        rights: Rights::WRITE | Rights::GRANT,
        badge: 0,
    };

    for (name, role, _) in ROLES {
        let caps: &[Capability] = match name {
            "client" => &[endpoint(Rights::SEND, CLIENT_BADGE), console],
            // The server gets no console: it can only print once the
            // client sends it one.
            "server" => &[endpoint(Rights::RECV, 0)],
            _ => &[],
        };
        if let Err(error) = system.spawn(name, image, role, caps) {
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

    for ((name, exit), (_, _, expect_fault)) in system.exits().zip(ROLES) {
        match exit {
            Some(Exit::Code(code)) => {
                kprintln!("task {name}: exit code {code}");
                check(code == 0 && !expect_fault, "task exit status");
            }
            Some(Exit::Fault(fault)) => {
                kprintln!("task {name}: stopped, fault {}", fault.number);
                check(expect_fault, "task was stopped unexpectedly");
            }
            None => {
                kprintln!("task {name}: still waiting");
                check(false, "a task waits for something that can never happen");
            }
        }
    }

    let preemptions = system.preemptions();
    kprintln!(
        "scheduler: {preemptions} preemptions in {} timer ticks",
        crate::time::ticks()
    );
    check(preemptions > 0, "the timer never preempted a task");

    let mut counts = [0usize; 8];
    while let Some(event) = system.next_audit_event() {
        kprintln!(
            "audit #{} task={} {:?} {} detail={:#x}",
            event.seq,
            event.subject.0,
            event.kind,
            Object(event.object),
            event.detail
        );
        counts[event.kind as usize] += 1;
    }
    let count = |kind: AuditKind| counts[kind as usize];
    check(
        count(AuditKind::TaskSpawn) == ROLES.len(),
        "one spawn event per task",
    );
    check(
        count(AuditKind::TaskExit) == 3 && count(AuditKind::TaskFault) == 1,
        "exit and fault events",
    );
    check(
        count(AuditKind::IpcSend) == 2 && count(AuditKind::IpcRecv) == 2,
        "two messages sent and received",
    );
    check(count(AuditKind::CapDerive) == 1, "one capability passed on");
    check(
        count(AuditKind::CapDenied) >= 4,
        "refused operations are audited",
    );

    let leaked = FRAMES_BEFORE.load(Ordering::Relaxed) as isize - mm::free_frames() as isize;
    kprintln!("memory: {leaked} frames not returned by exited tasks");
    check(leaked == 0, "exited tasks leaked memory");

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

struct Object(ObjectId);

impl core::fmt::Display for Object {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self.0 {
            ObjectId::NONE => f.write_str("object=-"),
            ObjectId(id) => write!(f, "object={id}"),
        }
    }
}

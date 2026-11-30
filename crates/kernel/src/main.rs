//! The Jarvis microkernel.
#![no_std]
#![no_main]

mod arch;
mod console;
mod time;

use arch::BootInfo;
use jarvis_abi::{AuditKind, Capability, ObjectId, ObjectKind, Rights, TaskId};
use jarvis_kcore::audit::AuditRing;
use jarvis_kcore::cspace::{CSpace, CapError};

/// Portable kernel entry, called by the architecture's boot code.
fn kmain(boot: &BootInfo) -> ! {
    kprintln!("Jarvis {} on {}", env!("CARGO_PKG_VERSION"), arch::NAME);
    kprintln!(
        "memory: {} MiB usable in {} regions",
        boot.usable_bytes / (1024 * 1024),
        boot.usable_regions
    );
    arch::start_timer(time::TICK_HZ);
    arch::interrupts_enable();
    self_check();
    kprintln!("nothing to schedule yet, powering off");
    arch::shutdown(true)
}

/// Runs the capability and audit code on the real target.
///
/// The host unit tests cover the logic; this catches a build that only
/// misbehaves on bare metal. It stands in for real tasks until those exist.
fn self_check() {
    const KERNEL: TaskId = TaskId(0);
    let mut cspace = CSpace::<16>::new();
    let mut audit = AuditRing::<16>::new();

    let stream = Capability {
        object: ObjectId(1),
        kind: ObjectKind::AuditStream,
        rights: Rights::ALL,
        badge: 0,
    };
    let root = cspace.insert_root(stream).expect("empty cspace has room");

    // What the AI daemon will be handed: observe, and nothing else.
    let observer = cspace
        .derive(root, Rights::OBSERVE, 1)
        .expect("attenuating derive");
    audit.record(
        KERNEL,
        AuditKind::CapDerive,
        stream.object,
        Rights::OBSERVE.bits() as u64,
    );

    let wanted = Rights::OBSERVE | Rights::WRITE;
    assert_eq!(
        cspace.derive(observer, wanted, 2),
        Err(CapError::MissingGrant)
    );
    audit.record(
        KERNEL,
        AuditKind::CapDenied,
        stream.object,
        wanted.bits() as u64,
    );

    assert_eq!(cspace.revoke(root), Ok(2));
    assert_eq!(cspace.get(observer), Err(CapError::Stale));
    audit.record(KERNEL, AuditKind::CapRevoke, stream.object, 2);

    let mut seen = 0;
    while let Some(event) = audit.pop() {
        kprintln!(
            "audit #{} task={} {:?} object={} detail={:#x}",
            event.seq,
            event.subject.0,
            event.kind,
            event.object.0,
            event.detail
        );
        seen += 1;
    }
    assert_eq!(seen, 3);

    arch::self_check();
    kprintln!("traps: exception round trip ok");

    // Bounded, so a dead timer fails the check instead of hanging the boot.
    let start = time::ticks();
    let mut spins = 0u64;
    while time::ticks() < start + 3 {
        spins += 1;
        assert!(spins < 2_000_000_000, "timer interrupt never arrived");
        core::hint::spin_loop();
    }
    kprintln!("timer: ticking at {} Hz", time::TICK_HZ);
    kprintln!("self-check passed");
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    kprintln!("KERNEL PANIC: {info}");
    arch::shutdown(false)
}

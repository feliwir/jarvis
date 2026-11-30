//! The Jarvis microkernel.
#![no_std]
#![no_main]

extern crate alloc;

mod arch;
mod console;
mod mm;
mod time;

use alloc::boxed::Box;
use alloc::vec::Vec;

use arch::{BootInfo, MapFlags, PAGE_SIZE};
use jarvis_abi::{AuditKind, Capability, ObjectId, ObjectKind, Rights, TaskId};
use jarvis_kcore::audit::AuditRing;
use jarvis_kcore::cspace::{CSpace, CapError};

/// Portable kernel entry, called by the architecture's boot code.
fn kmain(boot: &BootInfo) -> ! {
    kprintln!("Jarvis {} on {}", env!("CARGO_PKG_VERSION"), arch::NAME);
    mm::init(boot);
    kprintln!(
        "memory: {} MiB free in {} regions, {} KiB heap",
        mm::free_frames() as u64 * PAGE_SIZE / (1024 * 1024),
        boot.usable().len(),
        mm::HEAP_SIZE / 1024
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

    memory_check();
    kprintln!("memory: frames, paging and heap ok");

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

fn memory_check() {
    let frames_before = mm::free_frames();
    let heap_before = mm::heap_free_bytes();

    // Frames: two allocations differ, and a freed frame is counted again.
    let a = mm::alloc_frame().expect("free frame");
    let b = mm::alloc_frame().expect("free frame");
    assert_ne!(a, b);
    assert_eq!(mm::free_frames(), frames_before - 2);
    mm::free_frame(b);

    // Paging: map a frame at a fresh address, see the same memory through
    // the new mapping and the direct map, then unmap it again. The address
    // is in the heap's reserved range, past the part the heap uses.
    let virt = arch::KERNEL_HEAP_BASE + 64 * mm::HEAP_SIZE;
    let flags = MapFlags {
        writable: true,
        executable: false,
    };
    assert_eq!(arch::paging::translate(virt), None);
    // SAFETY: `a` is owned by this function and `virt` is otherwise unused.
    unsafe {
        arch::paging::map_page(virt, a, flags, &mut mm::alloc_frame).expect("map test page");
        assert_eq!(
            arch::paging::map_page(virt, a, flags, &mut mm::alloc_frame),
            Err(arch::MapError::AlreadyMapped)
        );
        assert_eq!(arch::paging::translate(virt + 0x123), Some(a + 0x123));
        (virt as *mut u64).write_volatile(0x6a61_7276_6973);
        assert_eq!(
            mm::phys_to_virt(a).cast::<u64>().read_volatile(),
            0x6a61_7276_6973
        );
        assert_eq!(arch::paging::unmap_page(virt), Some(a));
    }
    assert_eq!(arch::paging::translate(virt), None);
    mm::free_frame(a);

    // Heap: allocations hold their contents and everything is returned.
    {
        let boxed = Box::new(0x5eed_u64);
        let mut numbers: Vec<u64> = (0..1000).collect();
        numbers.extend(1000..5000);
        assert_eq!(*boxed, 0x5eed);
        assert_eq!(numbers.iter().sum::<u64>(), 4999 * 5000 / 2);
        assert!(mm::heap_free_bytes() < heap_before);
    }
    assert_eq!(mm::heap_free_bytes(), heap_before);
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    kprintln!("KERNEL PANIC: {info}");
    arch::shutdown(false)
}

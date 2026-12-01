//! Starting the first process.
//!
//! The kernel's last act of setup: it creates the objects the system starts
//! with, gives init a capability to each, and hands it the CPU. From then
//! on, everything else is up to init, and when init ends, so does the
//! system.

use alloc::vec::Vec;

use jarvis_abi::{Rights, boot};

use crate::arch::{self, BootInfo};
use crate::kprintln;
use crate::mm;
use crate::sys::{InitialCap, System};

/// The program started as init, among the boot programs.
const INIT: &str = "jarvis-init";
/// Frames kept back from init's budget for what the kernel keeps that no
/// process pays for: a fixed part, and a share of memory for records that
/// grow with it, such as the list of frames behind each memory object.
const KERNEL_RESERVE: u64 = 2048;
const KERNEL_RESERVE_SHARE: u64 = 256;

pub fn run(boot: &BootInfo) -> ! {
    let mut system = System::new();
    let all = Rights::ALL;
    let mut caps = Vec::new();
    let console_rights = Rights::READ | Rights::WRITE | Rights::GRANT;
    let console = system.capability(system.console(), console_rights, 0);
    caps.push(InitialCap {
        name: boot::CONSOLE,
        cap: console,
        size: 0,
    });
    let audit = system.capability(system.audit_stream(), Rights::OBSERVE | Rights::GRANT, 0);
    caps.push(InitialCap {
        name: boot::AUDIT,
        cap: audit,
        size: 0,
    });
    let ports = system.create_io_ports(0, arch::PORT_COUNT);
    caps.push(InitialCap {
        name: boot::IO_PORTS,
        cap: system.capability(ports, all, 0),
        size: 0,
    });
    let devices = system.create_device_authority();
    caps.push(InitialCap {
        name: boot::DEVICES,
        cap: system.capability(devices, Rights::READ | Rights::WRITE | Rights::GRANT, 0),
        size: 0,
    });
    let clock = system.create_clock();
    caps.push(InitialCap {
        name: boot::CLOCK,
        cap: system.capability(clock, Rights::WRITE | Rights::GRANT, 0),
        size: 0,
    });
    let irq_control = system.create_irq_control();
    let irq_control = system.capability(irq_control, Rights::READ | Rights::GRANT, 0);
    caps.push(InitialCap {
        name: boot::IRQ_CONTROL,
        cap: irq_control,
        size: 0,
    });

    let mut init_image = None;
    for &(name, image) in boot.modules() {
        if name == INIT {
            init_image = Some(image);
        }
        let Some(object) = system.create_memory_from(image) else {
            panic!("no memory for boot program {name}");
        };
        let cap = system.capability(object, Rights::READ | Rights::GRANT, 0);
        caps.push(InitialCap {
            name,
            cap,
            size: image.len() as u64,
        });
    }
    let Some(image) = init_image else {
        panic!("no boot program named {INIT}");
    };

    let free = mm::free_frames() as u64;
    let budget = free.saturating_sub(KERNEL_RESERVE + free / KERNEL_RESERVE_SHARE);
    let started = crate::sys::boot(&mut system, |system| {
        system.start_init(image, &caps, budget, boot.command_line)
    });
    if let Err(error) = started {
        panic!("starting {INIT}: {error:?}");
    }
    kprintln!(
        "starting {INIT} with {} capabilities and {} MiB",
        caps.len(),
        budget * arch::PAGE_SIZE / (1024 * 1024)
    );
    arch::start_timer(crate::time::TICK_HZ);
    arch::console_enable_input();
    crate::sys::start(system)
}

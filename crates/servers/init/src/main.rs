//! The first process.
//!
//! The kernel starts init with every capability the system begins with and
//! shuts down when it exits. For now, init runs the boot checks: it starts
//! the test program (`jarvis-demo`) in its different roles, hands each
//! exactly the capabilities that role needs, and verifies how they end,
//! what the audit stream recorded, and that all memory came back. It exits
//! with 0 if everything held.
#![no_std]
#![no_main]

use jarvis_user::file::File;
use jarvis_user::syscall::MAP_WRITE;
use jarvis_user::{
    AuditKind, BootTable, CapId, Exit, Futex, MessageBuffer, Rights, SysError, audit_read, boot,
    cap_delete, cap_derive, endpoint_create, exit, ipc, irq_create, map, memory_create,
    notification_create, notification_wait, ports_create, println, signal, spawn, system_info,
    unmap, wait,
};

/// The test program among the boot programs.
const DEMO: &str = "jarvis-demo";
/// The file system server.
const FS: &str = "jarvis-fs";
/// The terminal server.
const CONSOLE_SERVER: &str = "jarvis-console";
/// The pipe server.
const PIPE_SERVER: &str = "jarvis-pipe";
const LOCAL_SERVER: &str = "jarvis-local";
/// The process manager.
const PROCESS_MANAGER: &str = "jarvis-procmgr";
/// The virtio block driver.
const BLOCK_DRIVER: &str = "jarvis-blk";
/// The ext2 file system server.
const EXT2_SERVER: &str = "jarvis-ext2fs";
const NET_SERVER: &str = "jarvis-net";
const PAGE: u64 = 4096;

/// Role numbers, as the test program knows them.
mod rtc;

mod role {
    pub const CLIENT: u64 = 0;
    pub const SERVER: u64 = 1;
    pub const SPINNER: u64 = 2;
    pub const INTRUDER: u64 = 3;
    pub const LAUNCHER: u64 = 4;
    pub const RTC: u64 = 6;
    pub const QUICK: u64 = 7;
    pub const SIGNALLER: u64 = 9;
    pub const PIPE_WRITER: u64 = 10;
    pub const FS_CLIENT: u64 = 11;
    pub const MESSENGER: u64 = 12;
    pub const BLOCKER: u64 = 13;
    pub const PIPE_CLIENT: u64 = 14;
}

/// Badge on the client's endpoint capability; the server checks it.
const CLIENT_BADGE: u64 = 7;
/// The real-time clock's interrupt line and ports.
const RTC_LINE: u8 = 8;
const RTC_PORTS: (u16, u16) = (0x70, 2);
/// Processes the launcher starts: a worker, a crasher, one using the old
/// system-call gate, one calling from the edge of user memory, three
/// that hoard, and two that exit right away.
const LAUNCHED: usize = 10;
const LAUNCHED_FAULTS: usize = 3;

/// How a process is expected to end.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Expect {
    Exit(u64),
    Fault(u64),
}

/// A process init starts for the checks.
struct Role {
    name: &'static str,
    /// What its entry point receives: role number and details.
    arg: u64,
    budget: u64,
    /// Capabilities to copy into it, with the rights to copy them with.
    caps: [Option<(CapId, Rights)>; 2],
    expect: Expect,
}

struct Checks {
    console: CapId,
    failures: u32,
}

impl Checks {
    fn check(&mut self, condition: bool, what: &str) {
        if !condition {
            let _ = println!(self.console, "FAILED: {what}");
            self.failures += 1;
        }
    }
}

/// The capability named `name` in the boot table, or exit.
fn initial(table: &BootTable, name: &str) -> (CapId, u64) {
    match table
        .find(name)
        .and_then(|entry| Some((entry.cap()?, entry.size)))
    {
        Some(found) => found,
        None => exit(100),
    }
}

fn require<T>(result: Result<T, SysError>, code: u64) -> T {
    result.unwrap_or_else(|_| exit(code))
}

#[unsafe(no_mangle)]
extern "C" fn _start(table: u64) -> ! {
    // SAFETY: the kernel passes init the address of its boot table.
    let table = unsafe { jarvis_user::boot_table(table) };
    let (console, _) = initial(table, boot::CONSOLE);
    let _ = println!(
        console,
        "started with {} capabilities",
        table.entries().len()
    );
    let mut checks = Checks {
        console,
        failures: 0,
    };
    // "shell" alone brings the system up and opens a shell; "checks"
    // runs the checks on the way, and so does saying nothing.
    let asked = |wanted: &str| {
        table
            .command_line()
            .split_whitespace()
            .any(|word| word == wanted)
    };
    // "desktop" is like "shell", with the graphical desktop on the screen.
    let desktop = asked("desktop");
    DESKTOP.store(desktop, core::sync::atomic::Ordering::Relaxed);
    // "gfx=gpu": programs draw on any Vulkan device, even one on the CPU
    // (lavapipe, as in CI).
    GFX_GPU.store(asked("gfx=gpu"), core::sync::atomic::Ordering::Relaxed);
    let interactive = asked("shell") || desktop;
    INTERACTIVE.store(interactive, core::sync::atomic::Ordering::Relaxed);
    CHECKING.store(
        asked("checks") || !interactive,
        core::sync::atomic::Ordering::Relaxed,
    );
    run_boot_checks(table, &mut checks);
    if checking() || checks.failures != 0 {
        let verdict = if checks.failures == 0 {
            "all checks passed"
        } else {
            "CHECKS FAILED"
        };
        let _ = println!(console, "{verdict}");
    }
    exit(checks.failures as u64)
}

/// Sets the system's time from the hardware's clock, which only init can
/// reach: the kernel has no driver for it.
fn set_clock(table: &BootTable, io_ports: CapId, checks: &mut Checks) {
    let (clock, _) = initial(table, boot::CLOCK);
    let now = ports_create(io_ports, rtc::PORTS.0, rtc::PORTS.1)
        .ok()
        .and_then(|ports| {
            let now = rtc::now(ports);
            let _ = cap_delete(ports);
            now
        });
    let set = now.is_some_and(|now| jarvis_user::clock_set(clock, now).is_ok());
    checks.check(set, "read the hardware clock and set the time");
    // A time in this century, and the information page shows it.
    checks.check(
        system_info().boot_time > 946_684_800,
        "the time is set for every process to see",
    );
}

fn run_boot_checks(table: &BootTable, checks: &mut Checks) {
    let console = checks.console;
    let (image, image_size) = initial(table, DEMO);
    let (audit, _) = initial(table, boot::AUDIT);
    let (io_ports, _) = initial(table, boot::IO_PORTS);
    let (irq_control, _) = initial(table, boot::IRQ_CONTROL);
    set_clock(table, io_ports, checks);
    // Starting a program maps its image and its segments into windows in
    // this process, whose page tables stay. One program is started first,
    // so that the count of frames below does not take them for a leak.
    if checking() {
        let quick = require(spawn(image, image_size, 64, role::QUICK, [None, None]), 100);
        let _ = wait(quick);
    }
    let frames_before = system_info().free_frames;

    if checking() {
        // Wire up the roles. Each gets only what it needs.
        let endpoint = require(endpoint_create(), 101);
        let client_endpoint = require(
            cap_derive(endpoint, Rights::SEND | Rights::GRANT, CLIENT_BADGE),
            102,
        );
        let rtc_irq = require(irq_create(irq_control, RTC_LINE, false), 103);
        let rtc_ports = require(ports_create(io_ports, RTC_PORTS.0, RTC_PORTS.1), 104);
        // Ports the kernel keeps are out of reach even of the full range.
        checks.check(
            jarvis_user::port_in(io_ports, 0x20, 1) == Err(SysError::Denied),
            "the kernel's interrupt controller ports are reserved",
        );
        let lend_console = Some((console, Rights::WRITE | Rights::GRANT));
        let image_pages = image_size.div_ceil(PAGE);

        let role = |name, arg, budget, caps, expect| Role {
            name,
            arg,
            budget,
            caps,
            expect,
        };
        let roles = [
            role(
                "client",
                role::CLIENT,
                64,
                [Some((client_endpoint, Rights::SEND)), lend_console],
                Expect::Exit(0),
            ),
            role(
                "server",
                role::SERVER,
                64,
                [Some((endpoint, Rights::RECV)), None],
                Expect::Exit(0),
            ),
            role(
                "spinner-a",
                role::SPINNER,
                64,
                [None, None],
                Expect::Exit(0),
            ),
            role(
                "spinner-b",
                role::SPINNER | 1 << 8,
                64,
                [None, None],
                Expect::Exit(0),
            ),
            role(
                "intruder",
                role::INTRUDER,
                64,
                [None, None],
                Expect::Fault(14),
            ),
            role(
                "launcher",
                role::LAUNCHER | image_pages << 8,
                512,
                [Some((image, Rights::READ | Rights::GRANT)), lend_console],
                Expect::Exit(0),
            ),
            role(
                "rtc",
                role::RTC,
                64,
                [
                    Some((rtc_irq, Rights::READ)),
                    Some((rtc_ports, Rights::READ | Rights::WRITE)),
                ],
                Expect::Exit(0),
            ),
        ];
        let mut started = [None; 7];
        for (slot, role) in started.iter_mut().zip(&roles) {
            // The launcher loads programs: it may make code.
            let code = role.arg & 0xff == role::LAUNCHER;
            match jarvis_user::spawn_with_code(
                image,
                image_size,
                role.budget,
                role.arg,
                role.caps,
                code,
            ) {
                Ok(process) => *slot = Some(process),
                Err(error) => {
                    let _ = println!(console, "starting {}: {error:?}", role.name);
                    checks.failures += 1;
                }
            }
        }
        // Two spinners more than there are processors, so the timer has to
        // share one between them, and the registers are checked across real
        // preemptions. (With one more only, the spinner left over can take the
        // processor init frees when it waits.)
        let cpus = system_info().cpus.max(1);
        let mut extra_spinners = [None; 16];
        for (variant, slot) in extra_spinners.iter_mut().enumerate().take(cpus as usize) {
            let arg = role::SPINNER | (variant as u64 + 2) << 8;
            *slot = spawn(image, image_size, 64, arg, [None, None]).ok();
            checks.check(slot.is_some(), "start another spinner");
        }
        for (process, role) in started.iter().zip(&roles) {
            let Some(process) = process else { continue };
            let ended = match wait(*process) {
                Ok(Exit::Code(code)) => Expect::Exit(code),
                Ok(Exit::Fault(number)) => Expect::Fault(number),
                Ok(Exit::Killed(_)) | Err(_) => Expect::Exit(u64::MAX),
            };
            match ended {
                Expect::Exit(code) => {
                    let _ = println!(console, "{}: exit code {code}", role.name);
                }
                Expect::Fault(number) => {
                    let _ = println!(console, "{}: stopped, fault {number}", role.name);
                }
            }
            checks.check(
                ended == role.expect,
                "process ended differently than expected",
            );
        }

        for process in extra_spinners.iter().flatten() {
            checks.check(
                matches!(wait(*process), Ok(Exit::Code(0))),
                "another spinner kept its registers",
            );
        }
        let info = system_info();
        let _ = println!(
            console,
            "scheduler: {} processors, {} preemptions, {} idle waits, {} ticks at {} Hz",
            cpus,
            info.preemptions,
            info.idle_waits,
            info.ticks,
            info.tick_hz
        );
        checks.check(info.preemptions > 0, "the timer never preempted a thread");
        checks.check(
            info.idle_waits > 0,
            "the CPU never idled while a driver waited",
        );

        check_audit(
            audit,
            // The roles, the further spinners, and the program started
            // before the frames were counted.
            roles.len() + extra_spinners.iter().flatten().count() + 1,
            roles
                .iter()
                .filter(|r| matches!(r.expect, Expect::Fault(_)))
                .count(),
            checks,
        );

        // Everything the children used is back once they are gone. Init's own
        // capabilities to them hold no memory.
        let leaked = frames_before as i64 - system_info().free_frames as i64;
        let _ = println!(console, "memory: {leaked} frames not returned");
        checks.check(leaked == 0, "frames leaked");
    }

    let mut buffer = require(MessageBuffer::install(MESSAGE_BUFFER), 109);
    if checking() {
        check_messages(&mut buffer, image, image_size, checks);
    }
    let (block_layout, network_device, input_devices, gpu_device) = check_devices(table, checks);
    if checking() {
        check_framebuffer(table, checks);
    }
    if checking() {
        check_notifications(image, image_size, checks);
        check_pipe(image, image_size, checks);
    }
    let root = check_files(table, &mut buffer, image, image_size, checks);
    check_disks(table, &mut buffer, &block_layout, root, checks);
    match network_device {
        Some(device) => {
            if let Some(network) = start_network(table, &mut buffer, device, checks) {
                NETWORK.store(
                    network.cap().to_raw(),
                    core::sync::atomic::Ordering::Relaxed,
                );
            }
        }
        None => checks.check(false, "find the network device's registers"),
    }
    start_local(table);
    start_input(table, &mut buffer, &input_devices, checks);
    start_gpu(table, &mut buffer, gpu_device, checks);
    let terminal = check_terminal(table, &mut buffer, checks);
    let pipes = check_pipes(table, &mut buffer, image, image_size, checks);
    let manager = check_processes(table, &mut buffer, root, pipes, terminal, checks);
    setup_accounts(&mut buffer, root, checks);
    if checking() {
        check_accounts(&mut buffer, manager, root, pipes, checks);
    }
    if checking() && NETWORK.load(core::sync::atomic::Ordering::Relaxed) != u64::MAX {
        check_tls(&mut buffer, manager, root, pipes, checks);
    }

    // A blocking audit read wakes up when an event arrives. Older events
    // are taken first, so only a new one can end the wait.
    if checking() {
        while audit_read(audit, false).is_ok() {}
        let quick = require(spawn(image, image_size, 64, role::QUICK, [None, None]), 105);
        let mut saw_exit = false;
        while !saw_exit {
            match audit_read(audit, true) {
                Ok(event) => saw_exit = event.kind == AuditKind::TaskExit,
                Err(_) => break,
            }
        }
        checks.check(saw_exit, "a blocking audit read saw the next exit");
        checks.check(wait(quick) == Ok(Exit::Code(0)), "the quick process exited");
    }

    index_manuals(&mut buffer, manager, root, pipes, checks);
    // The assistant reads the audit stream from now on, so it starts
    // after the checks that read it themselves.
    // `model=NAME` on the command line picks the assistant's model.
    let model = table
        .command_line()
        .split(' ')
        .find_map(|word| word.strip_prefix("model="));
    let assistant = start_assistant(
        &mut buffer,
        manager,
        root,
        pipes,
        terminal,
        audit,
        model,
        checks,
    );
    if checking() {
        check_desktop(
            table,
            &mut buffer,
            manager,
            root,
            pipes,
            terminal,
            assistant,
            checks,
        );
        check_menu(
            table,
            &mut buffer,
            manager,
            root,
            pipes,
            terminal,
            assistant,
            checks,
        );
        check_vkcube(
            table,
            &mut buffer,
            manager,
            root,
            pipes,
            terminal,
            assistant,
            checks,
        );
    }
    if DESKTOP.load(core::sync::atomic::Ordering::Relaxed) {
        // The desktop until it ends; then the terminal's login as usual.
        let started = start_desktop(
            table,
            &mut buffer,
            manager,
            root,
            pipes,
            terminal,
            assistant,
            // The assistant's window, and the photo library's indexer,
            // which keeps it up to date in the background.
            "/bin/assistant;/bin/images --index --watch",
            None,
            None,
        );
        match started {
            Ok(pid) => {
                // It runs until the machine stops: say how it ended, which
                // its own output may not (an abort, a signal).
                let ended = manager.wait(&mut buffer, pid as i64, 0);
                match ended {
                    Ok(status) if status.how == jarvis_proto::process::SIGNALED => {
                        let _ =
                            println!(checks.console, "desktop: ended by signal {}", status.value);
                    }
                    Ok(status) => {
                        let _ = println!(
                            checks.console,
                            "desktop: ended with exit code {}", status.value as i64
                        );
                    }
                    Err(error) => {
                        let _ = println!(checks.console, "desktop: ended ({error:?})");
                    }
                }
            }
            Err(error) => {
                let _ = println!(checks.console, "desktop: cannot start: {error:?}");
            }
        }
    }
    if INTERACTIVE.load(core::sync::atomic::Ordering::Relaxed) {
        interactive_shell(
            &mut buffer,
            manager,
            root,
            pipes,
            terminal,
            assistant,
            checks,
        );
    }
    if let Some(assistant) = assistant {
        let _ = cap_delete(assistant);
    }
    root.close();
    pipes.close();
    terminal.close();
}

/// PCI configuration space through the legacy ports: an address
/// register at 0xcf8 and a data register at 0xcfc.
struct PortConfig {
    ports: CapId,
}

impl jarvis_pci::ConfigSpace for PortConfig {
    fn read32(&mut self, address: jarvis_pci::Address, offset: u8) -> u32 {
        let _ = jarvis_user::port_out(self.ports, 0xcf8, 4, config_address(address, offset));
        jarvis_user::port_in(self.ports, 0xcfc, 4).unwrap_or(u32::MAX)
    }

    fn write32(&mut self, address: jarvis_pci::Address, offset: u8, value: u32) {
        let _ = jarvis_user::port_out(self.ports, 0xcf8, 4, config_address(address, offset));
        let _ = jarvis_user::port_out(self.ports, 0xcfc, 4, value);
    }
}

fn config_address(address: jarvis_pci::Address, offset: u8) -> u32 {
    1 << 31
        | (address.bus as u32) << 16
        | (address.device as u32) << 11
        | (address.function as u32) << 8
        | (offset & 0xfc) as u32
}

/// Lists the PCI devices, maps a virtio device's registers through the
/// device authority, and checks what that authority refuses.
/// Where a modern virtio device's register areas are, from its PCI
/// capabilities: BAR address and size, and the layout word the virtio
/// drivers take (offsets of the common, notify and device areas, and the
/// notify multiplier). All three must be in the same BAR. Turns on memory
/// decoding and bus mastering, which DMA needs.
fn virtio_layout(config: &mut PortConfig, address: jarvis_pci::Address) -> Option<(u64, u64, u64)> {
    use jarvis_pci::ConfigSpace as _;
    let mut areas = [None; 5];
    let mut multiplier = 0;
    jarvis_pci::capabilities(config, address, |config, offset, id| {
        if id != 0x09 {
            return;
        }
        let kind = config.read8(address, offset + 3) as usize;
        let bar = config.read8(address, offset + 4);
        let at = config.read32(address, offset + 8);
        if kind == 2 {
            multiplier = config.read32(address, offset + 16);
        }
        if let Some(slot) = areas.get_mut(kind)
            && slot.is_none()
        {
            *slot = Some((bar, at));
        }
    });
    let (bar, common) = areas[1]?;
    let (notify_bar, notify) = areas[2]?;
    let (device_bar, device) = areas[4]?;
    if notify_bar != bar || device_bar != bar {
        return None;
    }
    let jarvis_pci::Bar::Memory { base, size, .. } = jarvis_pci::bar(config, address, bar)? else {
        return None;
    };
    jarvis_pci::enable(
        config,
        address,
        jarvis_pci::COMMAND_MEMORY | jarvis_pci::COMMAND_BUS_MASTER,
    );
    let layout =
        common as u64 | (notify as u64) << 16 | (device as u64) << 32 | (multiplier as u64) << 48;
    Some((base, size, layout))
}

/// Whether the machine has a display controller (PCI class 03): without
/// one there is no screen, and no framebuffer to expect.
static SCREEN: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// Where init maps the framebuffer for its check.
const FRAMEBUFFER_WINDOW: u64 = 0x0000_0050_0000_0000;

/// The screen the firmware set up: init maps it (write-combining), fills
/// it, reads a pixel back, and times a full-screen fill uncached against
/// write-combining.
fn check_framebuffer(table: &BootTable, checks: &mut Checks) {
    use jarvis_user::syscall::{MAP_WRITE, MAP_WRITE_COMBINE};
    let Some(screen) = table.framebuffer() else {
        if SCREEN.load(core::sync::atomic::Ordering::Relaxed) {
            checks.check(false, "the firmware set up a framebuffer");
        } else {
            let _ = println!(
                checks.console,
                "framebuffer: none, the machine has no screen"
            );
        }
        return;
    };
    let _ = println!(
        checks.console,
        "framebuffer: {}x{}, {} bits per pixel, pitch {}, at {:#x}",
        screen.width,
        screen.height,
        screen.bits_per_pixel,
        screen.pitch,
        screen.address
    );
    checks.check(
        screen.bits_per_pixel == 32,
        "the framebuffer has 32-bit pixels",
    );
    let (devices, _) = initial(table, boot::DEVICES);
    let offset = screen.address % PAGE;
    let pages = (offset + screen.size()).div_ceil(PAGE);
    let Ok(memory) = jarvis_user::device_memory(devices, screen.address - offset, pages) else {
        checks.check(false, "map the framebuffer as device memory");
        return;
    };
    let pixels = (screen.pitch / 4) as usize * screen.height as usize;
    let colour = |r: u32, g: u32, b: u32| {
        (r << screen.red_shift) | (g << screen.green_shift) | (b << screen.blue_shift)
    };
    // A full screen of one colour; ticks it took.
    let fill = |value: u32| {
        let start = system_info().ticks;
        // SAFETY: mapped just before, writable, `pixels` pixels long.
        let screen = unsafe {
            core::slice::from_raw_parts_mut((FRAMEBUFFER_WINDOW + offset) as *mut u32, pixels)
        };
        for _ in 0..4 {
            for pixel in screen.iter_mut() {
                // SAFETY: a pixel of the mapped framebuffer.
                unsafe { (pixel as *mut u32).write_volatile(value) };
            }
        }
        system_info().ticks - start
    };
    let mut timings = [0u64; 2];
    let mut ok = true;
    for (index, flags) in [MAP_WRITE, MAP_WRITE | MAP_WRITE_COMBINE]
        .into_iter()
        .enumerate()
    {
        if map(memory, FRAMEBUFFER_WINDOW, flags).is_err() {
            ok = false;
            break;
        }
        // Zinc 950, the desktop's background, then read back.
        timings[index] = fill(colour(0x09, 0x09, 0x0b));
        // SAFETY: as in `fill`.
        let back = unsafe { ((FRAMEBUFFER_WINDOW + offset) as *const u32).read_volatile() };
        ok &= back == colour(0x09, 0x09, 0x0b);
        let _ = unmap(FRAMEBUFFER_WINDOW);
    }
    let _ = cap_delete(memory);
    checks.check(ok, "draw on the framebuffer, uncached and write-combining");
    let hz = system_info().tick_hz.max(1) as u64;
    let _ = println!(
        checks.console,
        "framebuffer: 4 full-screen fills take {} ms uncached, {} ms write-combining",
        timings[0] * 1000 / hz,
        timings[1] * 1000 / hz
    );
}

/// Register layouts of the virtio block devices found, in bus order.
type Disks = [Option<(u64, u64, u64)>; 4];

/// A virtio device (network, input): its register layout, the offset of
/// its interrupt status, and its legacy interrupt line.
#[derive(Clone, Copy)]
struct VirtioDevice {
    layout: (u64, u64, u64),
    isr: u16,
    line: u8,
    /// A GPU's window of host memory (address, length), if it has one.
    window: (u64, u64),
}

/// A virtio GPU's window of host memory: the shared memory region (a
/// vendor capability of type 8) numbered 1, in a memory BAR of its own.
/// Where the host's GPU maps memory for the guest.
fn virtio_window(config: &mut PortConfig, address: jarvis_pci::Address) -> (u64, u64) {
    use jarvis_pci::ConfigSpace as _;
    let mut region = None;
    jarvis_pci::capabilities(config, address, |config, offset, id| {
        if id == 0x09
            && config.read8(address, offset + 3) == 8
            && config.read8(address, offset + 5) == 1
            && region.is_none()
        {
            let mut wide = |low: u8, high: u8| {
                (config.read32(address, offset + high) as u64) << 32
                    | config.read32(address, offset + low) as u64
            };
            let (at, length) = (wide(8, 16), wide(12, 20));
            region = Some((config.read8(address, offset + 4), at, length));
        }
    });
    let Some((bar, at, length)) = region else {
        return (0, 0);
    };
    match jarvis_pci::bar(config, address, bar) {
        // The firmware gave the BAR an address, and the region lies in it.
        Some(jarvis_pci::Bar::Memory { base, size, .. })
            if base != 0 && at.checked_add(length).is_some_and(|end| end <= size) =>
        {
            (base + at, length)
        }
        _ => (0, 0),
    }
}

/// The offset of a virtio device's interrupt status in its BAR: the
/// vendor capability of type 3.
fn virtio_isr(config: &mut PortConfig, address: jarvis_pci::Address) -> Option<u16> {
    use jarvis_pci::ConfigSpace as _;
    let mut isr = None;
    jarvis_pci::capabilities(config, address, |config, offset, id| {
        if id == 0x09 && config.read8(address, offset + 3) == 3 && isr.is_none() {
            isr = Some(config.read32(address, offset + 8) as u16);
        }
    });
    isr
}

/// Input devices found on the bus.
type InputDevices = [Option<VirtioDevice>; 4];

fn check_devices(
    table: &BootTable,
    checks: &mut Checks,
) -> (
    Disks,
    Option<VirtioDevice>,
    InputDevices,
    Option<VirtioDevice>,
) {
    use jarvis_pci::ConfigSpace as _;
    let (devices, _) = initial(table, boot::DEVICES);
    let (io_ports, _) = initial(table, boot::IO_PORTS);
    let ports = require(ports_create(io_ports, 0xcf8, 8), 190);
    let mut config = PortConfig { ports };
    let mut virtio = [None; 8];
    let mut count = 0;
    jarvis_pci::enumerate(&mut config, |_, function| {
        count += 1;
        let _ = println!(
            checks.console,
            "pci {}: {:04x}:{:04x} class {:02x}.{:02x}",
            function.address,
            function.vendor,
            function.device,
            function.class,
            function.subclass
        );
        if function.class == 0x03 {
            SCREEN.store(true, core::sync::atomic::Ordering::Relaxed);
        }
        // Modern virtio devices: vendor 1af4, device 1040 + type.
        if function.vendor == 0x1af4
            && function.device >= 0x1040
            && let Some(slot) = virtio.iter_mut().find(|slot| slot.is_none())
        {
            *slot = Some(function);
        }
    });
    checks.check(count > 0, "find PCI devices");
    let block = virtio
        .iter()
        .flatten()
        .find(|f| f.device == 0x1042)
        .copied();
    let network = virtio
        .iter()
        .flatten()
        .find(|f| f.device == 0x1041)
        .copied();
    checks.check(block.is_some(), "find the virtio block device");
    checks.check(network.is_some(), "find the virtio network device");

    // The common configuration of the block device: a virtio vendor
    // capability (id 9) of type 1 names the BAR and the offset in it.
    if let Some(block) = block {
        let mut common = None;
        jarvis_pci::capabilities(&mut config, block.address, |config, offset, id| {
            if id == 0x09 && config.read8(block.address, offset + 3) == 1 {
                let bar = config.read8(block.address, offset + 4);
                let at = config.read32(block.address, offset + 8);
                common = Some((bar, at));
            }
        });
        let mapped = common.and_then(|(index, at)| {
            let jarvis_pci::Bar::Memory { base, size, .. } =
                jarvis_pci::bar(&mut config, block.address, index)?
            else {
                return None;
            };
            jarvis_pci::enable(&mut config, block.address, jarvis_pci::COMMAND_MEMORY);
            let memory = jarvis_user::device_memory(devices, base, size.div_ceil(PAGE)).ok()?;
            map(memory, DEVICE_WINDOW, MAP_WRITE).ok()?;
            // `num_queues` is the 16-bit field at offset 0x12.
            let address = DEVICE_WINDOW + at as u64 + 0x12;
            // SAFETY: mapped just above, uncached; the device answers
            // reads of its common configuration.
            let queues = unsafe { (address as *const u16).read_volatile() };
            let _ = unmap(DEVICE_WINDOW);
            let _ = cap_delete(memory);
            Some(queues)
        });
        let _ = println!(checks.console, "virtio block: {mapped:?} queues");
        checks.check(
            mapped.is_some_and(|queues| queues >= 1),
            "read a device register through device memory",
        );
    }

    // RAM is never device memory: the start of the kernel's free memory
    // lies well above 1 MiB on every machine this boots on.
    checks.check(
        jarvis_user::device_memory(devices, 0x10_0000, 1) == Err(SysError::Denied),
        "RAM cannot be mapped as a device",
    );
    // A page given to a device has a physical address, but only with the
    // authority.
    let page = require(memory_create(1), 191);
    let physical = jarvis_user::memory_physical(devices, page, 0);
    checks.check(
        physical.is_ok_and(|p| p != 0 && p % PAGE == 0),
        "a DMA page has a physical address",
    );
    checks.check(
        jarvis_user::memory_physical(page, page, 0) == Err(SysError::WrongKind),
        "physical addresses need the device authority",
    );
    let _ = cap_delete(page);
    let mut disks: Disks = [None; 4];
    for (slot, function) in disks
        .iter_mut()
        .zip(virtio.iter().flatten().filter(|f| f.device == 0x1042))
    {
        *slot = virtio_layout(&mut config, function.address);
    }
    let network = network.and_then(|function| {
        Some(VirtioDevice {
            layout: virtio_layout(&mut config, function.address)?,
            isr: virtio_isr(&mut config, function.address)?,
            // The interrupt line register; 0xff or 0 when unassigned.
            line: config.read8(function.address, 0x3c),
            window: (0, 0),
        })
    });
    let mut inputs: InputDevices = [None; 4];
    for (slot, function) in inputs
        .iter_mut()
        .zip(virtio.iter().flatten().filter(|f| f.device == 0x1052))
    {
        *slot = (|| {
            Some(VirtioDevice {
                layout: virtio_layout(&mut config, function.address)?,
                isr: virtio_isr(&mut config, function.address)?,
                line: config.read8(function.address, 0x3c),
                window: (0, 0),
            })
        })();
    }
    // The screen, where the machine has a virtio GPU.
    let gpu = virtio
        .iter()
        .flatten()
        .find(|f| f.device == 0x1050)
        .and_then(|function| {
            Some(VirtioDevice {
                layout: virtio_layout(&mut config, function.address)?,
                isr: virtio_isr(&mut config, function.address)?,
                line: config.read8(function.address, 0x3c),
                window: virtio_window(&mut config, function.address),
            })
        });
    let _ = cap_delete(ports);
    (disks, network, inputs, gpu)
}

/// The input device files, once their drivers run, for the display server:
/// capability handles, `u64::MAX` for none.
static INPUTS: [core::sync::atomic::AtomicU64; 4] =
    [const { core::sync::atomic::AtomicU64::new(u64::MAX) }; 4];
const INPUT_DRIVER: &str = "jarvis-input";

/// Starts a virtio driver (`image`) on a device and configures it: the
/// register layout in the words, the interrupt status offset (and a
/// GPU's window of host memory) as data, the interrupt (if the device has
/// a line) as a capability. Returns the
/// device's file (badge 1) and the driver's answer.
fn start_virtio_driver(
    table: &BootTable,
    buffer: &mut MessageBuffer,
    image: &str,
    budget: u64,
    device: VirtioDevice,
) -> Option<(File, [u64; 4])> {
    let (devices, _) = initial(table, boot::DEVICES);
    let (irq_control, _) = initial(table, boot::IRQ_CONTROL);
    let (image, size) = initial(table, image);
    let endpoint = jarvis_user::endpoint_create_watching().ok()?;
    let file = File::from_cap(cap_derive(endpoint, Rights::SEND | Rights::GRANT, 1).ok()?);
    let caps = [
        Some((endpoint, Rights::SEND | Rights::RECV | Rights::GRANT)),
        Some((devices, Rights::READ | Rights::WRITE)),
    ];
    let started = spawn(image, size, budget, 0, caps);
    let _ = cap_delete(endpoint);
    started.ok()?;
    let irq = (device.line != 0 && device.line != 0xff)
        // PCI interrupts are level-triggered.
        .then(|| irq_create(irq_control, device.line, true).ok())
        .flatten();
    let (bar, bar_size, layout) = device.layout;
    let mut data = [0u8; 18];
    data[..2].copy_from_slice(&device.isr.to_le_bytes());
    data[2..10].copy_from_slice(&device.window.0.to_le_bytes());
    data[10..].copy_from_slice(&device.window.1.to_le_bytes());
    let sent = if device.window.1 == 0 { 2 } else { data.len() };
    let length = buffer.put(&data[..sent]).unwrap_or(0);
    let reply = buffer.call(
        file.cap(),
        [100, bar, bar_size, layout],
        irq.map(|irq| (irq, Rights::READ)),
        length,
    );
    if let Some(irq) = irq {
        let _ = cap_delete(irq);
    }
    match reply {
        Ok(reply) if reply.words[0] == 0 => Some((file, reply.words)),
        _ => {
            file.close();
            None
        }
    }
}

/// For trying input by hand (kernel command line `input-test`): prints
/// every event the input devices send for ten seconds.
fn show_input(buffer: &mut MessageBuffer, checks: &mut Checks) {
    use jarvis_proto::file as proto;
    use jarvis_proto::input::Event;
    let files: [Option<CapId>; 4] = core::array::from_fn(|index| {
        CapId::from_raw(INPUTS[index].load(core::sync::atomic::Ordering::Relaxed))
    });
    for file in files.iter().flatten() {
        let _ = buffer.call(*file, [proto::SET_FLAGS, proto::NONBLOCK, 0, 0], None, 0);
    }
    let _ = println!(checks.console, "input-test: showing input for ten seconds");
    let hz = system_info().tick_hz as u64;
    let end = system_info().ticks + 10 * hz;
    while system_info().ticks < end {
        for (index, file) in files.iter().enumerate() {
            let Some(file) = *file else { continue };
            let Ok(reply) = buffer.call(file, [proto::READ, 512, 0, 0], None, 0) else {
                continue;
            };
            if reply.words[0] != proto::OK {
                continue;
            }
            for record in buffer.data()[..reply.length]
                .as_chunks::<{ Event::SIZE }>()
                .0
            {
                if let Some(event) = Event::from_bytes(record)
                    && event.kind != jarvis_proto::input::EV_SYN
                {
                    let _ = println!(
                        checks.console,
                        "input-test: device {index}: type {} code {} value {}",
                        event.kind,
                        event.code,
                        event.value
                    );
                }
            }
        }
        jarvis_user::sleep_until(system_info().ticks + 1);
    }
    for file in files.iter().flatten() {
        let _ = buffer.call(*file, [proto::SET_FLAGS, 0, 0, 0], None, 0);
    }
}

/// Starts a driver for each input device and keeps their files (for the
/// display server). Checks what they say they are.
fn start_input(
    table: &BootTable,
    buffer: &mut MessageBuffer,
    devices: &InputDevices,
    checks: &mut Checks,
) {
    let mut kinds = [0u8; 4];
    for (index, device) in devices.iter().enumerate() {
        let Some(device) = *device else { continue };
        let Some((file, _)) = start_virtio_driver(table, buffer, INPUT_DRIVER, 512, device) else {
            checks.check(false, "start an input driver");
            continue;
        };
        let info = buffer
            .call(file.cap(), [jarvis_proto::input::INFO, 0, 0, 0], None, 0)
            .ok()
            .filter(|reply| reply.words[0] == 0)
            .and_then(|_| jarvis_proto::input::Info::from_bytes(buffer.data()));
        if let Some(info) = info {
            kinds[index] = info.kind;
            let kind = match info.kind {
                jarvis_proto::input::KEYBOARD => "keyboard",
                jarvis_proto::input::MOUSE => "mouse",
                _ => "tablet",
            };
            let name = core::str::from_utf8(info.name()).unwrap_or("?");
            let _ = println!(
                checks.console,
                "input: {name}, a {kind} (line {}), positions up to {}x{}",
                device.line,
                info.max_x,
                info.max_y
            );
        }
        INPUTS[index].store(file.cap().to_raw(), core::sync::atomic::Ordering::Relaxed);
    }
    if table
        .command_line()
        .split(' ')
        .any(|word| word == "input-test")
    {
        show_input(buffer, checks);
    }
    if checking() {
        checks.check(
            kinds.contains(&jarvis_proto::input::KEYBOARD)
                && kinds.contains(&jarvis_proto::input::TABLET),
            "find a keyboard and a tablet, and start their drivers",
        );
    }
}

/// The screen's driver, once it runs, for the display server: a
/// capability handle, `u64::MAX` for none.
static GPU: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(u64::MAX);
/// The driver's render capability, where the device has the host's
/// Vulkan, for programs: a capability handle, `u64::MAX` for none.
static RENDER: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(u64::MAX);
const GPU_DRIVER: &str = "jarvis-gpu";
/// Pages the screen's driver may use: the largest frame takes 8100.
const GPU_BUDGET: u64 = 10240;

/// Starts the screen's driver on the virtio GPU, if the machine has one,
/// and keeps its capability for the display server. Until that asks for
/// a frame, the firmware's framebuffer stays on the screen.
fn start_gpu(
    table: &BootTable,
    buffer: &mut MessageBuffer,
    device: Option<VirtioDevice>,
    checks: &mut Checks,
) {
    let Some(device) = device else {
        return;
    };
    let Some((file, words)) = start_virtio_driver(table, buffer, GPU_DRIVER, GPU_BUDGET, device)
    else {
        checks.check(false, "start the screen's driver");
        return;
    };
    let _ = println!(
        checks.console,
        "screen: virtio GPU (line {}), would like {}x{}", device.line, words[1], words[2]
    );
    GPU.store(file.cap().to_raw(), core::sync::atomic::Ordering::Relaxed);
    // The host's Vulkan, where the device has it.
    if words[3] != 0
        && let Ok(reply) = buffer.call(file.cap(), [jarvis_proto::gpu::RENDER, 0, 0, 0], None, 0)
        && reply.words[0] == jarvis_proto::gpu::OK
        && let Some(render) = reply.cap
    {
        let _ = println!(
            checks.console,
            "screen: the host's Vulkan, through a window of {} MiB at {:#x}",
            device.window.1 >> 20,
            device.window.0
        );
        RENDER.store(render.to_raw(), core::sync::atomic::Ordering::Relaxed);
    }
    if checking() {
        let info = buffer.call(file.cap(), [jarvis_proto::gpu::INFO, 0, 0, 0], None, 0);
        checks.check(
            info.is_ok_and(|reply| {
                reply.words[0] == jarvis_proto::gpu::OK && reply.words[1] > 0 && reply.words[2] > 0
            }),
            "the screen's driver says what size it would like",
        );
    }
}

/// How many parts of a frame the screen's driver has shown, if it runs.
fn frames_shown(buffer: &mut MessageBuffer) -> Option<u64> {
    let gpu = CapId::from_raw(GPU.load(core::sync::atomic::Ordering::Relaxed))?;
    let reply = buffer
        .call(gpu, [jarvis_proto::gpu::INFO, 0, 0, 0], None, 0)
        .ok()?;
    (reply.words[0] == jarvis_proto::gpu::OK).then_some(reply.words[3])
}

/// Starts the network server on the network device and waits a little
/// for DHCP. Returns the network capability.
fn start_network(
    table: &BootTable,
    buffer: &mut MessageBuffer,
    device: VirtioDevice,
    checks: &mut Checks,
) -> Option<File> {
    let (devices, _) = initial(table, boot::DEVICES);
    let (irq_control, _) = initial(table, boot::IRQ_CONTROL);
    let (image, size) = initial(table, NET_SERVER);
    let endpoint = require(jarvis_user::endpoint_create_watching(), 240);
    let network = File::from_cap(require(
        cap_derive(
            endpoint,
            Rights::SEND | Rights::GRANT,
            jarvis_proto::net::NETWORK_BADGE,
        ),
        241,
    ));
    let caps = [
        Some((endpoint, Rights::SEND | Rights::RECV | Rights::GRANT)),
        Some((devices, Rights::READ | Rights::WRITE)),
    ];
    // Buffers for the device and the sockets'.
    require(spawn(image, size, 4096, 0, caps), 242);
    let _ = cap_delete(endpoint);
    let irq = (device.line != 0 && device.line != 0xff)
        // PCI interrupts are level-triggered.
        .then(|| jarvis_user::irq_create(irq_control, device.line, true).ok())
        .flatten();
    let (bar, bar_size, layout) = device.layout;
    let data = [
        device.isr.to_le_bytes()[0],
        device.isr.to_le_bytes()[1],
        device.line,
    ];
    let length = buffer.put(&data).unwrap_or(0);
    let configured = buffer.call(
        network.cap(),
        [100, bar, bar_size, layout],
        irq.map(|irq| (irq, Rights::READ)),
        length,
    );
    if let Some(irq) = irq {
        let _ = cap_delete(irq);
    }
    if !configured.is_ok_and(|reply| reply.words[0] == 0) {
        checks.check(false, "start the network server");
        network.close();
        return None;
    }
    // DHCP takes a moment.
    let started = system_info().ticks;
    let hz = system_info().tick_hz as u64;
    let status = loop {
        let status = buffer
            .call(network.cap(), [jarvis_proto::net::STATUS, 0, 0, 0], None, 0)
            .ok()
            .filter(|reply| reply.words[0] == 0)
            .and_then(|_| jarvis_proto::net::Status::from_bytes(buffer.data()));
        if status.is_some_and(|s| s.configured) || system_info().ticks > started + 5 * hz {
            break status;
        }
        jarvis_user::sleep_until(system_info().ticks + hz / 20);
    };
    let configured = status.is_some_and(|s| s.configured);
    checks.check(configured, "the network is configured by DHCP");
    if let Some(status) = status {
        let [a, b, c, d] = status.address.to_be_bytes();
        let [g1, g2, g3, g4] = status.gateway.to_be_bytes();
        let [n1, n2, n3, n4] = status.dns[0].to_be_bytes();
        let interrupts = if irq.is_some() { "with" } else { "without" };
        let _ = println!(
            checks.console,
            "network: {a}.{b}.{c}.{d}/{}, gateway {g1}.{g2}.{g3}.{g4}, DNS {n1}.{n2}.{n3}.{n4}, \
             {interrupts} interrupts (line {})",
            status.prefix,
            device.line
        );
    }
    Some(network)
}

/// Starts the virtio block driver for a disk. Returns the disk file and
/// its size in sectors.
fn start_disk(
    table: &BootTable,
    (bar, size, layout): (u64, u64, u64),
    checks: &mut Checks,
) -> Option<(File, u64)> {
    let (devices, _) = initial(table, boot::DEVICES);
    let (driver_image, driver_size) = initial(table, BLOCK_DRIVER);
    let endpoint = require(jarvis_user::endpoint_create_watching(), 192);
    let disk = File::from_cap(require(
        cap_derive(endpoint, Rights::SEND | Rights::GRANT, 1),
        193,
    ));
    let caps = [
        Some((endpoint, Rights::SEND | Rights::RECV | Rights::GRANT)),
        Some((devices, Rights::READ | Rights::WRITE)),
    ];
    require(spawn(driver_image, driver_size, 256, 0, caps), 194);
    let _ = cap_delete(endpoint);
    let configured = jarvis_user::call_endpoint(disk.cap(), [100, bar, size, layout], None);
    match configured {
        Ok(reply) if reply.words[0] == 0 => Some((disk, reply.words[1])),
        _ => {
            checks.check(false, "start a disk driver");
            disk.close();
            None
        }
    }
}

/// The volume label of the ext2 file system on a disk, if it has one; an
/// empty label if the file system has none.
fn ext2_label(buffer: &mut MessageBuffer, disk: File) -> Option<([u8; 16], usize)> {
    let mut superblock = [0u8; 136];
    disk.seek(buffer, 1024, 0).ok()?;
    if disk.read_full(buffer, &mut superblock) != Ok(136) {
        return None;
    }
    if superblock[56..58] != [0x53, 0xef] {
        return None;
    }
    let mut label = [0u8; 16];
    label.copy_from_slice(&superblock[120..136]);
    let len = label.iter().position(|&b| b == 0).unwrap_or(16);
    Some((label, len))
}

/// Starts a driver for every disk. Disks with ext2 get a file system
/// server and are mounted at /mnt/<label> (or /mnt/vdN without a label);
/// the others get the raw read and write check.
fn check_disks(
    table: &BootTable,
    buffer: &mut MessageBuffer,
    disks: &Disks,
    root: File,
    checks: &mut Checks,
) {
    checks.check(disks.iter().flatten().count() >= 2, "find both disks");
    let _ = root.mkdir(buffer, "mnt", 0o755);
    let mut mounted = 0;
    let mut raw_checked = false;
    for (index, layout) in disks.iter().enumerate() {
        let Some(layout) = *layout else { continue };
        let Some((disk, sectors)) = start_disk(table, layout, checks) else {
            continue;
        };
        let mut name = [0u8; 16];
        let name = match ext2_label(buffer, disk) {
            Some((label, len)) if len > 0 && label[..len].iter().all(|b| b.is_ascii_graphic()) => {
                name[..len].copy_from_slice(&label[..len]);
                core::str::from_utf8(&name[..len]).unwrap_or("disk")
            }
            Some(_) => {
                name[..3].copy_from_slice(b"vda");
                name[2] = b'a' + index as u8;
                core::str::from_utf8(&name[..3]).unwrap_or("disk")
            }
            None => {
                if !raw_checked {
                    raw_checked = true;
                    if checking() {
                        check_raw_disk(buffer, disk, sectors, checks);
                    }
                }
                disk.close();
                continue;
            }
        };
        let mut path = [0u8; 24];
        path[..4].copy_from_slice(b"mnt/");
        path[4..4 + name.len()].copy_from_slice(name.as_bytes());
        let path = core::str::from_utf8(&path[..4 + name.len()]).unwrap_or("mnt/disk");
        if mount_ext2(table, buffer, disk, root, path, checks) {
            let _ = println!(
                checks.console,
                "disk {index}: ext2 \"{name}\", {} MiB, mounted at /{path}",
                sectors * 512 / (1024 * 1024)
            );
            mounted += 1;
        }
        disk.close();
    }
    checks.check(raw_checked, "find a raw disk");
    checks.check(mounted > 0, "mount an ext2 disk");
    if mounted > 0 && checking() {
        check_mounted(buffer, root, checks);
    }
}

/// Starts an ext2 server on `disk` and mounts its root at `path`.
fn mount_ext2(
    table: &BootTable,
    buffer: &mut MessageBuffer,
    disk: File,
    root: File,
    path: &str,
    checks: &mut Checks,
) -> bool {
    let (image, size) = initial(table, EXT2_SERVER);
    let endpoint = require(jarvis_user::endpoint_create_watching(), 195);
    let ext2_root = File::from_cap(require(
        cap_derive(endpoint, Rights::SEND | Rights::GRANT, 1),
        196,
    ));
    let caps = [
        Some((endpoint, Rights::SEND | Rights::RECV | Rights::GRANT)),
        Some((disk.cap(), Rights::SEND | Rights::GRANT)),
    ];
    // Room for the disk cache (16 MiB), 4 MiB of buffers shared with
    // clients, and the open files.
    require(spawn(image, size, 10240, 0, caps), 197);
    let _ = cap_delete(endpoint);
    let ok = root.mkdir(buffer, path, 0o755).is_ok() && root.mount(buffer, path, ext2_root).is_ok();
    checks.check(ok, "mount a disk");
    ext2_root.close();
    ok
}

/// Works with files on the mounted data disk through the root's paths.
fn check_mounted(buffer: &mut MessageBuffer, root: File, checks: &mut Checks) {
    use jarvis_user::file::{CREATE, Kind, READ_ACCESS, TRUNCATE_ON_OPEN, WRITE_ACCESS};
    let text = b"written to ext2 through the mount at /mnt/data";
    let flags = CREATE | TRUNCATE_ON_OPEN | WRITE_ACCESS;
    let wrote = root
        .open(buffer, "mnt/data/jarvis-check.txt", flags, 0o644)
        .and_then(|file| {
            let written = file.write(buffer, text);
            file.close();
            written
        });
    checks.check(wrote.is_ok(), "write a file on the disk");
    let mut back = [0u8; 64];
    let read = root
        .open(buffer, "mnt/data/jarvis-check.txt", READ_ACCESS, 0)
        .and_then(|file| {
            let n = file.read_full(buffer, &mut back);
            file.close();
            n
        });
    checks.check(
        read.is_ok_and(|n| &back[..n] == text),
        "read it back through a new open",
    );
    checks.check(
        root.stat_path(buffer, "mnt/data")
            .is_ok_and(|s| s.kind == Kind::Directory as u32),
        "the mount point is the disk's root directory",
    );
    checks.check(
        root.rename(buffer, "mnt/data/jarvis-check.txt", "mnt/data/renamed.txt")
            .is_ok()
            && root.unlink(buffer, "mnt/data/renamed.txt", false).is_ok(),
        "rename and remove on the disk",
    );
    checks.check(
        root.rename(buffer, "etc/greeting", "mnt/data/greeting")
            == Err(jarvis_user::file::Error::File(
                jarvis_user::file::FileError::CrossDevice,
            )),
        "rename across file systems is refused",
    );

    // Users, in memory and on the disk (through the mount point).
    for base in ["", "mnt/data/"] {
        check_permissions(buffer, root, base, checks);
    }

    // A read-only view reads everywhere and changes nothing, on either
    // side of the mount point.
    let Ok(view) = read_only_view(buffer, root) else {
        checks.check(false, "open a read-only view of the root");
        return;
    };
    let refused = Err(jarvis_user::file::Error::File(
        jarvis_user::file::FileError::NotPermitted,
    ));
    for path in ["etc/view-check", "mnt/data/view-check"] {
        checks.check(
            view.open(buffer, path, CREATE | WRITE_ACCESS, 0o644)
                .map(File::close)
                == refused,
            "a read-only view creates no file",
        );
    }
    let writable = view
        .open(buffer, "etc/greeting", WRITE_ACCESS, 0)
        .map(File::close);
    checks.check(writable == refused, "a read-only view writes no file");
    checks.check(
        view.mkdir(buffer, "mnt/data/view-dir", 0o755).is_err()
            && view.unlink(buffer, "etc/greeting", false).is_err(),
        "a read-only view makes and removes nothing",
    );
    let inner = view.open(
        buffer,
        "mnt/data",
        jarvis_user::file::DIRECTORY | READ_ACCESS,
        0,
    );
    checks.check(
        inner.is_ok_and(|inner| {
            let refused_inside = inner
                .open(buffer, "view-check", CREATE | WRITE_ACCESS, 0o644)
                .map(File::close)
                == refused;
            let reads = inner.stat_path(buffer, "jarvis").is_ok()
                || inner.stat_path(buffer, "models").is_ok();
            inner.close();
            refused_inside && reads
        }),
        "a directory opened through it is read-only too, and reads",
    );
    checks.check(
        view.stat_path(buffer, "etc/greeting").is_ok(),
        "a read-only view reads",
    );
    view.close();
}

/// Unix permissions for two users, below `base` of the root: what they may
/// open, make, change and remove (see `jarvis_proto::file`).
fn check_permissions(buffer: &mut MessageBuffer, root: File, base: &str, checks: &mut Checks) {
    use jarvis_proto::file::Credentials;
    use jarvis_user::file::{CREATE, DIRECTORY, Error, FileError, READ_ACCESS, WRITE_ACCESS};
    let path = |rest: &str| {
        let mut path = alloc_path::Long::new(base);
        path.push(rest);
        path
    };
    let denied = |error: Error| matches!(error, Error::File(FileError::AccessDenied));
    let not_owner = |error: Error| matches!(error, Error::File(FileError::NotOwner));
    let (Ok(alice), Ok(bob)) = (
        root.as_user(buffer, &Credentials::new(1000, 1000, &[])),
        root.as_user(buffer, &Credentials::new(1001, 1001, &[])),
    ) else {
        checks.check(false, "open the root as another user");
        return;
    };
    let ok = root.mkdir(buffer, &path("perm"), 0o755).is_ok()
        && root.mkdir(buffer, &path("perm/alice"), 0o755).is_ok()
        && root.mkdir(buffer, &path("perm/shared"), 0o777).is_ok()
        && root
            .open(buffer, &path("perm/alice"), DIRECTORY | READ_ACCESS, 0)
            .is_ok_and(|dir| {
                let given = dir.chown(buffer, 1000, 1000).is_ok();
                dir.close();
                given
            })
        && root
            .open(buffer, &path("perm/shared"), DIRECTORY | READ_ACCESS, 0)
            .is_ok_and(|dir| {
                let sticky = dir.chmod(buffer, 0o1777).is_ok();
                dir.close();
                sticky
            });
    checks.check(ok, "set up directories for two users");
    let create = CREATE | WRITE_ACCESS;
    checks.check(
        alice
            .open(buffer, &path("perm/note"), create, 0o644)
            .is_err_and(denied),
        "a user cannot write in root's directory",
    );
    let note = alice.open(buffer, &path("perm/alice/note"), create, 0o644);
    checks.check(
        note.is_ok_and(|file| {
            let mine = file
                .stat(buffer)
                .is_ok_and(|s| (s.uid, s.gid) == (1000, 1000));
            file.close();
            mine
        }),
        "a user makes files in its own directory, and owns them",
    );
    checks.check(
        bob.open(buffer, &path("perm/alice/note"), READ_ACCESS, 0)
            .is_ok_and(|file| {
                let refused = file.chmod(buffer, 0o666).is_err_and(not_owner);
                file.close();
                refused
            }),
        "another user reads it, but cannot change its bits",
    );
    checks.check(
        bob.open(buffer, &path("perm/alice/note"), WRITE_ACCESS, 0)
            .is_err_and(denied),
        "nor write it",
    );
    checks.check(
        alice
            .open(buffer, &path("perm/alice/note"), READ_ACCESS, 0)
            .is_ok_and(|file| {
                let refused = file.chown(buffer, 1001, u32::MAX).is_err_and(not_owner);
                file.close();
                refused
            }),
        "a user cannot give its files away",
    );
    checks.check(
        alice
            .as_user(buffer, &Credentials::ROOT)
            .is_err_and(not_owner),
        "nor become someone else",
    );
    let shared_made = alice
        .open(buffer, &path("perm/shared/a"), create, 0o666)
        .map(File::close)
        .is_ok();
    checks.check(
        shared_made
            && bob
                .unlink(buffer, &path("perm/shared/a"), false)
                .is_err_and(not_owner)
            && alice.unlink(buffer, &path("perm/shared/a"), false).is_ok(),
        "in a sticky directory, only the owner removes a file",
    );
    for gone in ["perm/alice/note", "perm/alice", "perm/shared", "perm"] {
        let _ = root.unlink(buffer, &path(gone), gone != "perm/alice/note");
    }
    alice.close();
    bob.close();
}

/// Writes and reads back across sector and request boundaries on a disk
/// without a file system.
fn check_raw_disk(buffer: &mut MessageBuffer, disk: File, sectors: u64, checks: &mut Checks) {
    let at = (sectors * 512 - 8192 - 100) as i64;
    let text = b"written by init through the virtio block driver, across sectors";
    let mut data = [0u8; 5000];
    for (i, byte) in data.iter_mut().enumerate() {
        *byte = text[i % text.len()];
    }
    let wrote = disk.seek(buffer, at, 0).is_ok() && disk.write(buffer, &data).is_ok();
    checks.check(wrote, "write to the raw disk");
    let mut back = [0u8; 5000];
    let read = disk.seek(buffer, at, 0).is_ok() && disk.read_full(buffer, &mut back) == Ok(5000);
    checks.check(read && back == data, "read it back");
}

/// Where init maps device registers while checking them.
const DEVICE_WINDOW: u64 = 0x5800_0000;

/// Where init keeps its message buffer.
const MESSAGE_BUFFER: u64 = 0x4800_0000;
const MESSENGER_BADGE: u64 = 5;
const BLOCKER_BADGE: u64 = 6;
/// Requests of the message check, as the demo knows them.
mod message_op {
    pub const ECHO: u64 = 1;
    pub const LATER: u64 = 2;
}

/// Serves two children over an endpoint that watches badges: echoes data,
/// saves both their calls for later, answers one with a full page of data,
/// kills the other, and expects to hear when each child's badge is gone.
fn check_messages(buffer: &mut MessageBuffer, image: CapId, image_size: u64, checks: &mut Checks) {
    let endpoint = require(jarvis_user::endpoint_create_watching(), 111);
    let badged = |badge| {
        require(
            cap_derive(endpoint, Rights::SEND | Rights::GRANT, badge),
            112,
        )
    };
    let (messenger_cap, blocker_cap) = (badged(MESSENGER_BADGE), badged(BLOCKER_BADGE));
    let start = |role, cap| {
        let caps = [Some((cap, Rights::SEND)), None];
        require(spawn(image, image_size, 64, role, caps), 113)
    };
    let messenger = start(role::MESSENGER, messenger_cap);
    let blocker = start(role::BLOCKER, blocker_cap);
    // Init's own copies go, so only the children hold the badges.
    let _ = cap_delete(messenger_cap);
    let _ = cap_delete(blocker_cap);

    let mut saved = [None, None];
    let mut echoed = false;
    while saved.iter().any(Option::is_none) {
        let request = require(buffer.recv(endpoint), 114);
        let slot = match request.badge {
            MESSENGER_BADGE => 0,
            BLOCKER_BADGE => 1,
            _ => exit(115),
        };
        match request.words[0] {
            message_op::ECHO => {
                let length = request.length;
                buffer.data_mut()[..length].reverse();
                echoed = buffer.reply([0; 4], None, length).is_ok();
            }
            message_op::LATER => saved[slot] = Some(require(jarvis_user::reply_save(), 116)),
            _ => exit(117),
        }
    }
    checks.check(echoed, "a reply carried data back");

    let pattern = |i: usize| (i * 7 % 251) as u8;
    for (i, byte) in buffer.data_mut().iter_mut().enumerate() {
        *byte = pattern(i);
    }
    let [Some(for_messenger), Some(for_blocker)] = saved else {
        exit(118)
    };
    checks.check(
        buffer
            .reply_to(
                for_messenger,
                [99, 0, 0, 0],
                None,
                jarvis_user::syscall::MESSAGE_DATA_MAX,
            )
            .is_ok(),
        "a saved reply carried a page of data",
    );
    checks.check(
        jarvis_user::kill(blocker, 77).is_ok(),
        "a process can be killed",
    );
    checks.check(
        wait(blocker) == Ok(Exit::Killed(77)),
        "waiting sees the kill and its code",
    );
    checks.check(
        jarvis_user::reply_to(for_blocker, [0; 4], None) == Err(SysError::PeerGone),
        "answering a killed caller fails",
    );
    checks.check(
        wait(messenger) == Ok(Exit::Code(0)),
        "the messenger got its data right",
    );
    // Both children are gone, and with them the last copies of their
    // badges.
    let mut closed = [false, false];
    for _ in 0..2 {
        let notice = require(buffer.recv(endpoint), 119);
        if notice.closed {
            match notice.badge {
                MESSENGER_BADGE => closed[0] = true,
                BLOCKER_BADGE => closed[1] = true,
                _ => {}
            }
        }
    }
    checks.check(
        closed == [true, true],
        "the endpoint reported both badges released",
    );
    let _ = cap_delete(endpoint);
    // With the last capability that may receive gone, nobody can answer:
    // a call fails at once instead of waiting forever.
    let orphan = require(jarvis_user::endpoint_create(), 120);
    let only_send = require(cap_derive(orphan, Rights::SEND | Rights::GRANT, 0), 121);
    let _ = cap_delete(orphan);
    checks.check(
        jarvis_user::call_endpoint(only_send, [0; 4], None) == Err(SysError::PeerGone),
        "calling an endpoint nobody can receive on fails",
    );
    let _ = cap_delete(only_send);
    let _ = println!(
        checks.console,
        "messages: data, saved replies, kill and released badges work"
    );
}

/// Reads everything the audit stream holds and checks it against what the
/// roles did.
fn check_audit(audit: CapId, roles: usize, role_faults: usize, checks: &mut Checks) {
    let mut counts = [0usize; AuditKind::COUNT];
    let mut next_seq = 0;
    let mut gaps = 0;
    while let Ok(event) = audit_read(audit, false) {
        if event.seq != next_seq {
            gaps += 1;
        }
        next_seq = event.seq + 1;
        counts[event.kind as usize] += 1;
    }
    let count = |kind: AuditKind| counts[kind as usize];
    let _ = println!(
        checks.console,
        "audit: {} spawns, {} exits, {} faults, {} sends, {} receives, {} grants, {} revocations, {} refusals, {} code made",
        count(AuditKind::TaskSpawn),
        count(AuditKind::TaskExit),
        count(AuditKind::TaskFault),
        count(AuditKind::IpcSend),
        count(AuditKind::IpcRecv),
        count(AuditKind::CapDerive),
        count(AuditKind::CapRevoke),
        count(AuditKind::CapDenied),
        count(AuditKind::CodeMade),
    );
    checks.check(gaps == 0, "no audit events were lost");
    // Init itself, the roles (with the extra spinners), and what the
    // launcher starts.
    let processes = 1 + roles + LAUNCHED;
    let faults = role_faults + LAUNCHED_FAULTS;
    checks.check(
        count(AuditKind::TaskSpawn) == processes,
        "one spawn event per process",
    );
    checks.check(count(AuditKind::TaskFault) == faults, "faults are audited");
    // Init is still running.
    checks.check(
        count(AuditKind::TaskExit) == processes - 1 - faults,
        "exits are audited",
    );
    checks.check(
        count(AuditKind::IpcSend) == count(AuditKind::IpcRecv),
        "every message sent was received",
    );
    checks.check(
        count(AuditKind::CapRevoke) >= 1,
        "the client's revocation is audited",
    );
    checks.check(
        count(AuditKind::CapDenied) >= 8,
        "refused operations are audited",
    );
}

/// Notifications collect the badges of whoever signalled, within a process
/// and across processes.
fn check_notifications(image: CapId, image_size: u64, checks: &mut Checks) {
    let notification = require(notification_create(), 110);
    let first = require(
        cap_derive(notification, Rights::SEND | Rights::GRANT, 1 << 3),
        111,
    );
    let second = require(cap_derive(notification, Rights::SEND, 1 << 5), 112);
    checks.check(
        cap_derive(first, Rights::SEND, 1 << 4) == Err(SysError::Denied),
        "a signaller cannot pose as another",
    );
    checks.check(
        signal(first).is_ok() && signal(second).is_ok(),
        "signalling sets bits",
    );
    checks.check(
        notification_wait(notification) == Ok(1 << 3 | 1 << 5),
        "a wait collects both signallers' bits",
    );

    let caps = [Some((first, Rights::SEND)), None];
    let signaller = require(spawn(image, image_size, 64, role::SIGNALLER, caps), 113);
    checks.check(
        notification_wait(notification) == Ok(1 << 3),
        "a wait wakes when another process signals",
    );
    checks.check(wait(signaller) == Ok(Exit::Code(0)), "the signaller exited");

    // A wait with a deadline gives up when nobody signals, and what is
    // signalled afterwards is there for the next wait.
    let before = system_info().ticks;
    checks.check(
        jarvis_user::notification_wait_until(notification, before + 3) == Err(SysError::TimedOut),
        "a wait with a deadline times out",
    );
    checks.check(
        system_info().ticks >= before + 3,
        "and not before its deadline",
    );
    checks.check(
        signal(second).is_ok()
            && jarvis_user::notification_wait_until(notification, before + 1000) == Ok(1 << 5),
        "a signal after a timed-out wait is not lost",
    );
}

/// Where init maps the pipe's memory.
const PIPE_AT: u64 = 0x4000_0000;
const PIPE_BYTES: u64 = 256 * 1024;

/// A child streams bytes through a pipe in shared memory; init reads them.
/// The pipe holds far less than the stream, so both sides have to sleep
/// and wake each other through futexes many times.
fn check_pipe(image: CapId, image_size: u64, checks: &mut Checks) {
    let memory = require(memory_create(1), 120);
    require(map(memory, PIPE_AT, MAP_WRITE), 121);
    // SAFETY: the page was just mapped here and nothing else uses it yet.
    let pipe = unsafe { ipc::Pipe::create(PIPE_AT as *mut u8, PAGE as usize) };
    let Some(pipe) = pipe else { exit(122) };
    let caps = [Some((memory, Rights::READ | Rights::WRITE)), None];
    let writer = require(
        spawn(
            image,
            image_size,
            64,
            role::PIPE_WRITER | PIPE_BYTES << 8,
            caps,
        ),
        123,
    );

    let mut buffer = [0u8; 512];
    let mut received = 0u64;
    let mut intact = true;
    loop {
        let n = pipe.read(&mut buffer, &Futex);
        if n == 0 {
            break;
        }
        intact &= buffer[..n]
            .iter()
            .enumerate()
            .all(|(i, &byte)| byte == ((received + i as u64) * 31 % 253) as u8);
        received += n as u64;
    }
    let _ = println!(
        checks.console,
        "pipe: {received} bytes through a {} byte buffer",
        pipe.capacity()
    );
    checks.check(
        received == PIPE_BYTES && intact,
        "the pipe delivered the stream intact",
    );
    checks.check(wait(writer) == Ok(Exit::Code(0)), "the pipe writer exited");
    checks.check(
        unmap(PIPE_AT).is_ok() && cap_delete(memory).is_ok(),
        "the pipe is released",
    );
}

/// Where init maps the area it shares with the file system server.
const BIG_FILE: usize = 40_000;

fn check_files(
    table: &BootTable,
    buffer: &mut MessageBuffer,
    image: CapId,
    image_size: u64,
    checks: &mut Checks,
) -> File {
    use jarvis_user::file::{CREATE, DIRECTORY, Error, FileError, Kind, READ_ACCESS, WRITE_ACCESS};
    let console = checks.console;
    let (fs_image, fs_size) = initial(table, FS);
    let endpoint = require(jarvis_user::endpoint_create_watching(), 130);
    let root_cap = require(cap_derive(endpoint, Rights::SEND | Rights::GRANT, 1), 131);
    let caps = [
        Some((endpoint, Rights::SEND | Rights::RECV | Rights::GRANT)),
        Some((console, Rights::WRITE)),
    ];
    // Room (512 MiB) for the root archive's programs and copies of the
    // boot programs, which are large in debug builds: the full image's
    // root.tar alone is about 150 MB.
    require(spawn(fs_image, fs_size, 131072, 0, caps), 132);
    let _ = cap_delete(endpoint);
    let root = File::from_cap(root_cap);
    let rw = READ_ACCESS | WRITE_ACCESS;
    if !checking() {
        install_programs(table, buffer, root, checks);
        return root;
    }

    checks.check(root.mkdir(buffer, "etc", 0o755).is_ok(), "make a directory");
    checks.check(root.mkdir(buffer, "home", 0o755).is_ok(), "make another");
    let motd = require_file(root.open(buffer, "etc/motd", CREATE | rw, 0o644), 133);
    checks.check(
        motd.write(buffer, b"welcome to jarvis").is_ok(),
        "write a file",
    );
    let mut text = [0u8; 32];
    checks.check(motd.seek(buffer, 0, 0) == Ok(0), "seek back");
    let n = motd.read(buffer, &mut text).unwrap_or(0);
    checks.check(&text[..n] == b"welcome to jarvis", "read it back");
    motd.close();

    // Bigger than a message, so it takes several calls each way.
    let big = require_file(root.open(buffer, "big", CREATE | rw, 0o600), 134);
    let mut data = [0u8; BIG_FILE];
    for (i, byte) in data.iter_mut().enumerate() {
        *byte = (i % 241) as u8;
    }
    checks.check(big.write(buffer, &data).is_ok(), "write a big file");
    let stat = big.stat(buffer);
    checks.check(
        stat.is_ok_and(|s| s.size == BIG_FILE as u64 && s.mode == 0o600),
        "its size and mode",
    );
    let mut back = [0u8; BIG_FILE];
    let _ = big.seek(buffer, 0, 0);
    checks.check(
        big.read_full(buffer, &mut back) == Ok(BIG_FILE) && back == data,
        "read it back whole",
    );
    big.close();

    let mut names = [[0u8; 8]; 3];
    let mut found = 0;
    let listed = root.read_dir(buffer, 0, |entry, name| {
        if let Some(slot) = names.get_mut(found) {
            let n = name.len().min(8);
            slot[..n].copy_from_slice(&name[..n]);
            let directory = entry.kind == Kind::Directory as u8;
            checks.check(directory == (found > 0), "entry kinds");
        }
        found += 1;
    });
    checks.check(
        listed.is_ok_and(|next| next == Some(3))
            && found == 3
            && names[0].starts_with(b"big")
            && names[1].starts_with(b"etc"),
        "list the root",
    );
    checks.check(
        root.read_dir(buffer, 3, |_, _| {}) == Ok(None),
        "the listing ends",
    );

    checks.check(
        root.rename(buffer, "etc/motd", "etc/greeting").is_ok(),
        "rename a file",
    );
    checks.check(
        root.open(buffer, "etc/motd", READ_ACCESS, 0) == Err(Error::File(FileError::NotFound)),
        "the old name is gone",
    );
    checks.check(
        root.link(buffer, "etc/greeting", "etc/hello").is_ok()
            && root
                .stat_path(buffer, "etc/hello")
                .is_ok_and(|s| s.links == 2),
        "a second name for a file",
    );
    checks.check(
        root.unlink(buffer, "etc", true) == Err(Error::File(FileError::NotEmpty)),
        "a full directory stays",
    );
    checks.check(
        root.unlink(buffer, "etc/hello", true) == Err(Error::File(FileError::NotDirectory)),
        "rmdir refuses a file",
    );
    checks.check(
        root.open(buffer, "../x", READ_ACCESS, 0) == Err(Error::File(FileError::InvalidPath)),
        "no climbing out",
    );
    checks.check(
        root.open(buffer, "etc", WRITE_ACCESS, 0) == Err(Error::File(FileError::IsDirectory)),
        "directories are not written to",
    );
    let readonly = require_file(root.open(buffer, "etc/hello", READ_ACCESS, 0), 135);
    checks.check(
        readonly.write(buffer, b"x") == Err(Error::File(FileError::NotPermitted)),
        "a file opened for reading cannot be written",
    );
    readonly.close();

    // A child sees only /home.
    let home = require_file(root.open(buffer, "home", DIRECTORY | READ_ACCESS, 0), 136);
    let caps = [
        Some((home.cap(), Rights::SEND | Rights::GRANT)),
        Some((console, Rights::WRITE)),
    ];
    let child = require(spawn(image, image_size, 64, role::FS_CLIENT, caps), 137);
    home.close();
    checks.check(
        wait(child) == Ok(Exit::Code(0)),
        "the confined child succeeded",
    );
    let note = require_file(root.open(buffer, "home/note", READ_ACCESS, 0), 138);
    let n = note.read(buffer, &mut text).unwrap_or(0);
    checks.check(
        &text[..n] == b"written by a confined child",
        "its note landed in /home",
    );
    note.close();
    checks.check(
        root.stat_path(buffer, "home/docs")
            .is_ok_and(|s| s.kind == Kind::Directory as u32),
        "its directory landed in /home",
    );
    install_programs(table, buffer, root, checks);
    // Programs now start from the file system, not only from boot images.
    let quick = root
        .open(buffer, "bin/jarvis-demo", READ_ACCESS, 0)
        .and_then(|file| {
            let started = jarvis_user::file::spawn_file(
                buffer,
                file,
                SCRATCH,
                64,
                role::QUICK,
                [None, None],
                false,
                None,
                &[],
            );
            file.close();
            started
        });
    match quick {
        Ok(process) => checks.check(
            wait(process) == Ok(Exit::Code(0)),
            "a program started from /bin ran",
        ),
        Err(_) => checks.check(false, "start a program from /bin"),
    }
    let _ = println!(
        console,
        "files: server, open files and a confined child work"
    );
    root
}

fn require_file<T>(result: Result<T, jarvis_user::file::Error>, code: u64) -> T {
    result.unwrap_or_else(|_| exit(code))
}

/// The first serial port: its registers and its interrupt line.
const SERIAL_PORTS: (u16, u16) = (0x3f8, 8);
const SERIAL_LINE: u8 = 4;
/// The message that hands the terminal server its interrupt line.
const TERMINAL_SETUP: u64 = 100;

/// Starts the terminal server and uses it for output and mode changes.
/// Typed input needs a person, so it is not part of the boot checks.
fn check_terminal(table: &BootTable, buffer: &mut MessageBuffer, checks: &mut Checks) -> File {
    use jarvis_user::file::{Error, FileError, Kind, NONBLOCK, TTY_CANONICAL, TTY_ECHO};
    let (server_image, server_size) = initial(table, CONSOLE_SERVER);
    let endpoint = require(jarvis_user::endpoint_create_watching(), 140);
    let terminal = File::from_cap(require(
        cap_derive(endpoint, Rights::SEND | Rights::GRANT, 1),
        141,
    ));
    // The terminal server drives the serial port itself: it gets the
    // port's registers when it starts and its interrupt line in a first
    // message, as the kernel starts a process with two capabilities.
    let (io_ports, _) = initial(table, boot::IO_PORTS);
    let (irq_control, _) = initial(table, boot::IRQ_CONTROL);
    let ports = require(ports_create(io_ports, SERIAL_PORTS.0, SERIAL_PORTS.1), 143);
    let irq = require(irq_create(irq_control, SERIAL_LINE, false), 144);
    let caps = [
        Some((endpoint, Rights::SEND | Rights::RECV | Rights::GRANT)),
        Some((ports, Rights::READ | Rights::WRITE)),
    ];
    require(spawn(server_image, server_size, 256, 0, caps), 142);
    let _ = cap_delete(endpoint);
    let _ = cap_delete(ports);
    let configured = buffer.call(
        terminal.cap(),
        [TERMINAL_SETUP, 0, 0, 0],
        Some((irq, Rights::READ)),
        0,
    );
    let _ = cap_delete(irq);
    checks.check(
        configured.is_ok_and(|reply| reply.words[0] == 0),
        "give the terminal server the serial port's interrupt",
    );
    checks.check(
        terminal
            .write(
                buffer,
                b"terminal: output goes through the terminal server\n",
            )
            .is_ok(),
        "write to the terminal",
    );
    checks.check(
        terminal
            .stat(buffer)
            .is_ok_and(|s| s.kind == Kind::Terminal as u32),
        "it is a terminal",
    );
    // Only when no shell follows: someone about to use one may have typed
    // already, and the read would take it from them.
    if !INTERACTIVE.load(core::sync::atomic::Ordering::Relaxed) {
        let mut bytes = [0u8; 16];
        let nonblocking = terminal.set_flags(buffer, NONBLOCK).is_ok();
        let read = terminal.read(buffer, &mut bytes);
        checks.check(
            nonblocking && read == Err(Error::File(FileError::WouldBlock)),
            "nothing typed yet",
        );
    }
    checks.check(terminal.set_flags(buffer, 0).is_ok(), "reads block again");
    let canonical_echo = TTY_CANONICAL | TTY_ECHO;
    checks.check(
        terminal
            .tty_get(buffer)
            .is_ok_and(|m| m[0] == canonical_echo),
        "starts line-edited with echo",
    );
    checks.check(terminal.tty_set(buffer, 0).is_ok(), "switch to raw");
    checks.check(terminal.tty_get(buffer).is_ok_and(|m| m[0] == 0), "now raw");
    checks.check(
        terminal.tty_set(buffer, canonical_echo).is_ok(),
        "switch back",
    );
    terminal
}

/// Starts the pipe server, and has a child stream data into a pipe that
/// init reads until the end: the end arrives once the child is gone.
fn check_pipes(
    table: &BootTable,
    buffer: &mut MessageBuffer,
    image: CapId,
    image_size: u64,
    checks: &mut Checks,
) -> File {
    use jarvis_user::file::{Error, FileError};
    let (server_image, server_size) = initial(table, PIPE_SERVER);
    let endpoint = require(jarvis_user::endpoint_create_watching(), 150);
    let factory = File::from_cap(require(
        cap_derive(endpoint, Rights::SEND | Rights::GRANT, 1),
        151,
    ));
    let caps = [
        Some((endpoint, Rights::SEND | Rights::RECV | Rights::GRANT)),
        None,
    ];
    require(spawn(server_image, server_size, 256, 0, caps), 152);
    let _ = cap_delete(endpoint);

    if !checking() {
        return factory;
    }

    let (reader, writer) = require_file(factory.pipe(buffer), 153);
    let caps = [Some((writer.cap(), Rights::SEND | Rights::GRANT)), None];
    let child = require(
        spawn(image, image_size, 64, role::PIPE_CLIENT | PIPED << 8, caps),
        154,
    );
    // Init's own copy of the write end goes, so only the child holds one.
    writer.close();
    let mut total = 0u64;
    let mut intact = true;
    let mut chunk = [0u8; 4096];
    loop {
        match reader.read(buffer, &mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                for (i, &byte) in chunk[..n].iter().enumerate() {
                    intact &= byte == (((total + i as u64) * 13) % 256) as u8;
                }
                total += n as u64;
            }
            Err(_) => {
                intact = false;
                break;
            }
        }
    }
    checks.check(
        total == PIPED && intact,
        "a pipe carried everything, then reported its end",
    );
    checks.check(wait(child) == Ok(Exit::Code(0)), "the pipe writer finished");

    // With no reader left, writing fails.
    let (reader, writer) = require_file(factory.pipe(buffer), 155);
    reader.close();
    checks.check(
        writer.write(buffer, b"x") == Err(Error::File(FileError::BrokenPipe)),
        "writing to a pipe nobody reads fails",
    );
    writer.close();
    let _ = println!(
        checks.console,
        "pipes: {total} bytes through the pipe server"
    );
    factory
}

/// Starts the process manager and runs Unix processes through it: exit
/// codes, exec, inherited files, kill, and waiting.
fn check_processes(
    table: &BootTable,
    buffer: &mut MessageBuffer,
    root: File,
    pipes: File,
    terminal: File,
    checks: &mut Checks,
) -> jarvis_user::process::Manager {
    use jarvis_user::file::READ_ACCESS;
    use jarvis_user::process::{
        EXITED, Error, Manager, NO_HANG, ProcessError, SIGNALED, SLOT_PIPES, SLOT_ROOT, Status,
    };
    let (server_image, server_size) = initial(table, PROCESS_MANAGER);
    let endpoint = require(jarvis_user::endpoint_create_watching(), 160);
    let manager = Manager::from_cap(require(cap_derive(endpoint, Rights::SEND, 1), 161));
    let caps = [
        Some((endpoint, Rights::SEND | Rights::RECV | Rights::GRANT)),
        Some((checks.console, Rights::WRITE)),
    ];
    // Unix programs, the assistant and its model included, live on this.
    let budget = system_info().free_frames / 4 * 3;
    // It loads programs, and gives them the permission to load
    // libraries: it may make code.
    require(
        jarvis_user::spawn_with_code(server_image, server_size, budget, 0, caps, true),
        162,
    );
    let _ = cap_delete(endpoint);

    if !checking() {
        let _ = root.mkdir(buffer, "tmp", 0o777);
        return manager;
    }

    let program = require_file(root.open(buffer, "bin/jarvis-demo", READ_ACCESS, 0), 163);
    let run = |buffer: &mut MessageBuffer, args: &[&str], files: &[(u64, CapId)]| {
        manager.spawn(buffer, program, args, &["HOME=/"], "/", files)
    };
    let ended = |pid, how, value| Ok(Status { pid, how, value });

    let pid = run(buffer, &["demo", "exit", "3"], &[]);
    if let Err(error) = pid {
        let _ = println!(checks.console, "starting a Unix process: {error:?}");
    }
    checks.check(pid.is_ok(), "start a Unix process");
    let pid = pid.unwrap_or(0);
    checks.check(
        manager.wait(buffer, pid as i64, 0) == ended(pid, EXITED, 3),
        "its exit code reaches the parent",
    );

    let root_slot = [(SLOT_ROOT, root.cap())];
    let pid = run(buffer, &["demo", "exec"], &root_slot).unwrap_or(0);
    checks.check(
        manager.wait(buffer, -1, 0) == ended(pid, EXITED, 5),
        "exec keeps the process id",
    );

    let (reader, writer) = require_file(pipes.pipe(buffer), 164);
    let pid = run(buffer, &["demo", "write"], &[(1, writer.cap())]).unwrap_or(0);
    writer.close();
    let mut text = [0u8; 64];
    let n = reader.read_full(buffer, &mut text).unwrap_or(0);
    checks.check(
        &text[..n] == b"hello through an inherited pipe",
        "a child writes to a file it inherited",
    );
    reader.close();
    checks.check(
        manager.wait(buffer, pid as i64, 0) == ended(pid, EXITED, 0),
        "the writer exited",
    );

    let pid = run(buffer, &["demo", "sleep"], &[]).unwrap_or(0);
    checks.check(
        manager.wait(buffer, pid as i64, NO_HANG) == ended(0, 0, 0),
        "a running child is not reported",
    );
    checks.check(manager.kill(buffer, pid as i64, 15).is_ok(), "kill a child");
    checks.check(
        manager.wait(buffer, pid as i64, 0) == ended(pid, SIGNALED, 15),
        "it ended by the signal",
    );
    checks.check(
        manager.wait(buffer, -1, 0) == Err(Error::Process(ProcessError::NoChildren)),
        "no children left to wait for",
    );
    let pid = run(buffer, &["demo"], &[]).unwrap_or(0);
    checks.check(
        manager.wait(buffer, -1, 0) == ended(pid, EXITED, 91),
        "an unknown request ends with an error code",
    );
    program.close();
    let _ = println!(
        checks.console,
        "processes: exit codes, exec, inherited files and kill work"
    );

    // A Rust `std` program on relibc, with the terminal as its standard
    // input and output.
    checks.check(root.mkdir(buffer, "tmp", 0o777).is_ok(), "make /tmp");
    let hello = require_file(root.open(buffer, "bin/hello", READ_ACCESS, 0), 165);
    let files = [
        (0, terminal.cap()),
        (1, terminal.cap()),
        (2, terminal.cap()),
        (SLOT_ROOT, root.cap()),
        (SLOT_PIPES, pipes.cap()),
    ];
    let (files, count) = with_network(&files);
    let pid = manager.spawn(
        buffer,
        hello,
        &["hello", "first"],
        &["GREETING=hello", "PATH=/bin"],
        "/",
        &files[..count],
    );
    hello.close();
    match pid {
        Ok(pid) => {
            let status = manager.wait(buffer, pid as i64, 0);
            if let Ok(status) = status
                && status != ended(pid, EXITED, 0).unwrap()
            {
                let _ = println!(checks.console, "hello: {status:?}");
            }
            checks.check(
                status == ended(pid, EXITED, 0),
                "a Rust std program passed its own checks",
            );
        }
        Err(error) => {
            let _ = println!(checks.console, "starting hello: {error:?}");
            checks.check(false, "start a Rust std program");
        }
    }

    check_shell(buffer, manager, root, pipes, terminal, checks);
    check_dynamic(buffer, manager, root, pipes, checks);
    check_vulkan(buffer, manager, root, pipes, checks);
    check_vulkan_tools(buffer, manager, root, pipes, checks);
    // The model checks take many seconds; before a shell they are left
    // out (`cargo run-x86 -- checks` runs them).
    if !INTERACTIVE.load(core::sync::atomic::Ordering::Relaxed) {
        check_inference(buffer, manager, root, pipes, terminal, checks);
    }
    manager
}

/// The network capability, once the network server runs; processes init
/// starts get it in `SLOT_NET`.
static NETWORK: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(u64::MAX);

/// `files` with the network added, if there is one, and the host's
/// Vulkan, where the machine has it.
fn with_network(files: &[(u64, CapId)]) -> ([(u64, CapId); 16], usize) {
    // Room for the files and the three slots added here.
    assert!(files.len() <= 13, "too many files for with_network");
    let mut all = [(0, files[0].1); 16];
    all[..files.len()].copy_from_slice(files);
    let mut count = files.len();
    if let Some(network) = CapId::from_raw(NETWORK.load(core::sync::atomic::Ordering::Relaxed)) {
        all[count] = (jarvis_user::process::SLOT_NET, network);
        count += 1;
    }
    if let Some(local) = CapId::from_raw(LOCAL.load(core::sync::atomic::Ordering::Relaxed)) {
        all[count] = (jarvis_proto::process::SLOT_LOCAL, local);
        count += 1;
    }
    if let Some(render) = CapId::from_raw(RENDER.load(core::sync::atomic::Ordering::Relaxed)) {
        all[count] = (jarvis_proto::process::SLOT_RENDER, render);
        count += 1;
    }
    (all, count)
}

/// The local socket server's capability (Unix domain sockets); processes
/// init starts get it in `SLOT_LOCAL`.
static LOCAL: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(u64::MAX);

/// Starts the local socket server.
fn start_local(table: &BootTable) {
    let (image, size) = initial(table, LOCAL_SERVER);
    let endpoint = require(jarvis_user::endpoint_create_watching(), 250);
    let local = require(
        cap_derive(
            endpoint,
            Rights::SEND | Rights::GRANT,
            jarvis_proto::local::LOCAL_BADGE,
        ),
        251,
    );
    let caps = [
        Some((endpoint, Rights::SEND | Rights::RECV | Rights::GRANT)),
        None,
    ];
    require(spawn(image, size, 1024, 0, caps), 252);
    let _ = cap_delete(endpoint);
    LOCAL.store(local.to_raw(), core::sync::atomic::Ordering::Relaxed);
}

/// Set when the kernel command line asks for a shell.
static INTERACTIVE: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// Cleared when the kernel command line asks for a shell and not for the
/// checks: the system is then only brought up. Starting the servers and
/// checking them are interleaved below; whatever only checks is left out.
static CHECKING: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(true);
/// Set when the kernel command line asks for the graphical desktop.
static DESKTOP: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// `gfx=gpu` on the command line: the desktop and the checks' programs get
/// `GFX=gpu`, so gfx draws on any Vulkan device.
static GFX_GPU: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// The environment of the programs the checks run.
fn check_env() -> &'static [&'static str] {
    if GFX_GPU.load(core::sync::atomic::Ordering::Relaxed) {
        &["PATH=/bin", "HOME=/", "GFX=gpu"]
    } else {
        &["PATH=/bin", "HOME=/"]
    }
}

fn checking() -> bool {
    CHECKING.load(core::sync::atomic::Ordering::Relaxed)
}

/// The small model the inference check uses, on the data disk, and its
/// tokenizer.
const SMALL_MODEL: &str = "mnt/data/models/smollm2-135m-instruct-q8_0.gguf";
const SMALL_TOKENIZER: &str = "/mnt/data/models/smollm2-135m-instruct-tokenizer.json";
/// [`SMALL_MODEL`] as an absolute path, for programs.
const SMALL_MODEL_PATH: &str = "/mnt/data/models/smollm2-135m-instruct-q8_0.gguf";
/// The assistant's models (the `llm` library's `KNOWN`): it is started
/// if one of them is on the data disk.
const ASSISTANT_MODELS: [&str; 2] = [
    "mnt/data/models/qwen3-4b-instruct-2507-q4_k_m.gguf",
    "mnt/data/models/qwen2.5-1.5b-instruct-q4_k_m.gguf",
];

/// If the model is on the data disk, has it answer a short prompt: the
/// program must print something and exit with 0. Its memory grows from the
/// process manager as it loads the model.
fn check_inference(
    buffer: &mut MessageBuffer,
    manager: jarvis_user::process::Manager,
    root: File,
    pipes: File,
    terminal: File,
    checks: &mut Checks,
) {
    use jarvis_user::file::READ_ACCESS;
    use jarvis_user::process::{EXITED, SLOT_PIPES, SLOT_ROOT};
    if root.stat_path(buffer, SMALL_MODEL).is_err() {
        let _ = println!(
            checks.console,
            "inference: no model on the data disk; tools/fetch-model.sh fetches one"
        );
        return;
    }
    let program = require_file(root.open(buffer, "bin/infer", READ_ACCESS, 0), 200);
    let (reader, writer) = require_file(pipes.pipe(buffer), 201);
    let files = [
        (0, terminal.cap()),
        (1, writer.cap()),
        (2, terminal.cap()),
        (SLOT_ROOT, root.cap()),
        (SLOT_PIPES, pipes.cap()),
    ];
    // Linked dynamically: its dynamic linker reads it again from its path.
    let started = manager.spawn_at(
        buffer,
        program,
        "/bin/infer",
        &[
            "infer",
            "--model",
            SMALL_MODEL_PATH,
            "--tokenizer",
            SMALL_TOKENIZER,
            "--tokens",
            "16",
            "What is an operating system?",
        ],
        &[],
        "/",
        &files,
        &[],
    );
    program.close();
    writer.close();
    let mut output = [0u8; 512];
    let n = reader.read_full(buffer, &mut output).unwrap_or(0);
    reader.close();
    let status = started.and_then(|pid| manager.wait(buffer, pid as i64, 0));
    let answer = core::str::from_utf8(&output[..n]).unwrap_or("").trim();
    let _ = println!(checks.console, "inference: \"{answer}\"");
    checks.check(
        status.is_ok_and(|s| s.how == EXITED && s.value == 0) && !answer.is_empty(),
        "a local model answered",
    );
}

/// Starts the AI daemon if the model is on the data disk, and checks that
/// it answers through the `jarvis` command. Returns the capability for
/// asking it.
#[allow(clippy::too_many_arguments)]
fn start_assistant(
    buffer: &mut MessageBuffer,
    manager: jarvis_user::process::Manager,
    root: File,
    pipes: File,
    terminal: File,
    audit: CapId,
    model: Option<&str>,
    checks: &mut Checks,
) -> Option<CapId> {
    use jarvis_user::file::READ_ACCESS;
    use jarvis_user::process::{SLOT_AUDIT, SLOT_PIPES, SLOT_ROOT, SLOT_SERVE};
    if ASSISTANT_MODELS
        .iter()
        .all(|path| root.stat_path(buffer, path).is_err())
    {
        let _ = println!(
            checks.console,
            "assistant: no model on the data disk, not started"
        );
        return None;
    }
    let endpoint = require(jarvis_user::endpoint_create_watching(), 210);
    let ask = require(cap_derive(endpoint, Rights::SEND | Rights::GRANT, 1), 211);
    let program = require_file(root.open(buffer, "bin/jarvisd", READ_ACCESS, 0), 212);
    // The assistant and its skills see every file, but change none.
    let view = require_file(read_only_view(buffer, root), 217);
    let mut files = [
        (1, terminal.cap()),
        (2, terminal.cap()),
        (SLOT_ROOT, view.cap()),
        (SLOT_PIPES, pipes.cap()),
        (0, terminal.cap()),
    ];
    // The host's Vulkan, where there is one: the model runs on the GPU.
    let count = match CapId::from_raw(RENDER.load(core::sync::atomic::Ordering::Relaxed)) {
        Some(render) => {
            files[4] = (jarvis_proto::process::SLOT_RENDER, render);
            5
        }
        None => 4,
    };
    let special = [
        (SLOT_SERVE, endpoint, Rights::RECV),
        (SLOT_AUDIT, audit, Rights::OBSERVE),
    ];
    let arguments: &[&str] = match model {
        Some(name) => &["jarvisd", "--model", name],
        None => &["jarvisd"],
    };
    // Linked dynamically (it loads the Vulkan loader): its dynamic linker
    // reads it again from its path.
    let started = manager.spawn_at(
        buffer,
        program,
        "/bin/jarvisd",
        arguments,
        &[],
        "/",
        &files[..count],
        &special,
    );
    program.close();
    // The capability that registers skills; init keeps it.
    let registry = require(
        cap_derive(
            endpoint,
            Rights::SEND | Rights::GRANT,
            jarvis_proto::assistant::REGISTRY_BADGE,
        ),
        215,
    );
    let _ = cap_delete(endpoint);
    checks.check(started.is_ok(), "start the assistant");

    // The skills: each a process with only what its tools need, and an
    // endpoint the assistant calls it on.
    let mut registered = 0;
    // The programs skill also reaches the desktop, over a local socket, to
    // open programs in windows, and the network, for the programs it runs.
    // The manuals skill runs mandoc.
    const SKILLS: [&str; 4] = [
        "skill-system",
        "skill-files",
        "skill-programs",
        "skill-manuals",
    ];
    for name in SKILLS {
        let Ok(program) = root.open(buffer, &bin_path(name), READ_ACCESS, 0) else {
            continue;
        };
        let serve = require(jarvis_user::endpoint_create(), 216);
        // Rust's std wants the standard streams open, or opens /dev/null
        // from the pipe server.
        let mut files = [(0, terminal.cap()); 7];
        files[..5].copy_from_slice(&[
            (0, terminal.cap()),
            (1, terminal.cap()),
            (2, terminal.cap()),
            (SLOT_ROOT, view.cap()),
            (SLOT_PIPES, pipes.cap()),
        ]);
        let mut count = 5;
        let mut env: &[&str] = &[];
        if name == "skill-programs" {
            if let Some(local) = CapId::from_raw(LOCAL.load(core::sync::atomic::Ordering::Relaxed))
            {
                files[count] = (jarvis_proto::process::SLOT_LOCAL, local);
                count += 1;
            }
            if let Some(network) =
                CapId::from_raw(NETWORK.load(core::sync::atomic::Ordering::Relaxed))
            {
                files[count] = (jarvis_user::process::SLOT_NET, network);
                count += 1;
            }
            env = &["PATH=/bin", "XDG_RUNTIME_DIR=/run/user/0"];
        }
        if name == "skill-manuals" {
            env = &["PATH=/bin"];
        }
        let special = [(SLOT_SERVE, serve, Rights::RECV)];
        let started = manager.spawn_with(
            buffer,
            program,
            &[name],
            env,
            "/",
            &files[..count],
            &special,
        );
        program.close();
        let registered_now = started.is_ok()
            && jarvis_user::call_endpoint(
                registry,
                [jarvis_proto::assistant::REGISTER, 0, 0, 0],
                Some((serve, Rights::SEND | Rights::GRANT)),
            )
            .is_ok_and(|reply| reply.words[0] == 0);
        let _ = cap_delete(serve);
        if registered_now {
            registered += 1;
        }
    }
    let _ = cap_delete(registry);
    // The processes hold copies of it.
    view.close();
    checks.check(registered == SKILLS.len(), "start and register the skills");

    // Ask through the frontend, as a user would.
    let status = run_jarvis(buffer, manager, root, pipes, ask, &["jarvis", "--status"]);
    for line in status.1.lines() {
        let _ = println!(checks.console, "assistant: {line}");
    }
    checks.check(
        status.0
            && status.1.contains("list_programs")
            && status.1.contains("read_file")
            && status.1.contains("open_program")
            && status.1.contains("run_program")
            && status.1.contains("read_manual"),
        "the assistant offers the skills' tools",
    );
    // A question waits for the model to load and takes a while to answer.
    if INTERACTIVE.load(core::sync::atomic::Ordering::Relaxed) {
        return Some(ask);
    }
    let answer = run_jarvis(
        buffer,
        manager,
        root,
        pipes,
        ask,
        &["jarvis", "Which programs are running right now?"],
    );
    for line in answer.1.lines() {
        let _ = println!(checks.console, "assistant: {line}");
    }
    checks.check(
        answer.0 && !answer.1.trim().is_empty(),
        "the assistant answered a question",
    );
    Some(ask)
}

/// The root directory, read-only (`jarvis_proto::file::READ_ONLY`).
fn read_only_view(
    buffer: &mut MessageBuffer,
    root: File,
) -> Result<File, jarvis_user::file::Error> {
    use jarvis_user::file::{DIRECTORY, READ_ACCESS, READ_ONLY};
    root.open(buffer, "", DIRECTORY | READ_ACCESS | READ_ONLY, 0)
}

fn bin_path(name: &str) -> alloc_path::Path {
    alloc_path::Path::new(name)
}

/// Paths under /bin without a heap.
mod alloc_path {
    pub struct Path {
        bytes: [u8; 40],
        len: usize,
    }

    impl Path {
        pub fn new(name: &str) -> Self {
            let mut bytes = [0u8; 40];
            let len = (4 + name.len()).min(40);
            bytes[..4].copy_from_slice(b"bin/");
            bytes[4..len].copy_from_slice(&name.as_bytes()[..len - 4]);
            Self { bytes, len }
        }
    }

    impl core::ops::Deref for Path {
        type Target = str;
        fn deref(&self) -> &str {
            core::str::from_utf8(&self.bytes[..self.len]).unwrap_or("bin/")
        }
    }

    /// A path built from pieces, up to 256 bytes (a tar header's 255 fit).
    pub struct Long {
        bytes: [u8; 256],
        len: usize,
    }

    impl Long {
        pub fn new(start: &str) -> Self {
            let mut path = Self {
                bytes: [0; 256],
                len: 0,
            };
            path.push(start);
            path
        }

        pub fn push(&mut self, more: &str) {
            let end = (self.len + more.len()).min(self.bytes.len());
            self.bytes[self.len..end].copy_from_slice(&more.as_bytes()[..end - self.len]);
            self.len = end;
        }
    }

    impl core::fmt::Write for Long {
        fn write_str(&mut self, text: &str) -> core::fmt::Result {
            self.push(text);
            Ok(())
        }
    }

    impl core::ops::Deref for Long {
        type Target = str;
        fn deref(&self) -> &str {
            core::str::from_utf8(&self.bytes[..self.len]).unwrap_or("")
        }
    }
}

/// Runs `jarvis` with `args` and the capability to ask; returns whether it
/// exited with 0 and what it printed.
fn run_jarvis(
    buffer: &mut MessageBuffer,
    manager: jarvis_user::process::Manager,
    root: File,
    pipes: File,
    ask: CapId,
    args: &[&str],
) -> (bool, OutputText) {
    use jarvis_user::file::READ_ACCESS;
    use jarvis_user::process::{EXITED, SLOT_ASSISTANT, SLOT_PIPES, SLOT_ROOT};
    let mut text = OutputText::default();
    let Ok(frontend) = root.open(buffer, "bin/jarvis", READ_ACCESS, 0) else {
        return (false, text);
    };
    let (reader, writer) = require_file(pipes.pipe(buffer), 214);
    let files = [
        (1, writer.cap()),
        (2, writer.cap()),
        (SLOT_ROOT, root.cap()),
        (SLOT_PIPES, pipes.cap()),
        (SLOT_ASSISTANT, ask),
    ];
    let pid = manager.spawn(buffer, frontend, args, &[], "/", &files);
    frontend.close();
    writer.close();
    let n = reader.read_full(buffer, &mut text.bytes).unwrap_or(0);
    text.len = n;
    reader.close();
    let status = pid.and_then(|pid| manager.wait(buffer, pid as i64, 0));
    (status.is_ok_and(|s| s.how == EXITED && s.value == 0), text)
}

/// Output of a program, read into a fixed buffer.
struct OutputText {
    bytes: [u8; 2048],
    len: usize,
}

impl Default for OutputText {
    fn default() -> Self {
        Self {
            bytes: [0; 2048],
            len: 0,
        }
    }
}

impl core::ops::Deref for OutputText {
    type Target = str;
    fn deref(&self) -> &str {
        core::str::from_utf8(&self.bytes[..self.len]).unwrap_or("(not text)")
    }
}

/// The account files a system starts with: root, without a password
/// until one is set, and a group for ordinary users.
const ACCOUNT_FILES: [(&str, &str, u32); 3] = [
    ("etc/passwd", "root:x:0:0:root:/root:/bin/jsh\n", 0o644),
    ("etc/group", "root:x:0:\nusers:x:100:\n", 0o644),
    ("etc/shadow", "root::0:0:99999:7:::\n", 0o600),
];

/// Puts /etc, /home and /root on the data disk, mounted over the
/// directories in memory, so accounts and homes last; without a disk they
/// stay in memory. Writes the account files where there are none yet.
fn setup_accounts(buffer: &mut MessageBuffer, root: File, checks: &mut Checks) {
    use jarvis_user::file::{CREATE, DIRECTORY, EXCLUSIVE, READ_ACCESS, WRITE_ACCESS};
    let on_disk = root.stat_path(buffer, "mnt/data").is_ok();
    for (name, mode) in [("etc", 0o755), ("home", 0o755), ("root", 0o700)] {
        let _ = root.mkdir(buffer, name, mode);
        if !on_disk {
            continue;
        }
        let mut path = alloc_path::Long::new("mnt/data/");
        path.push(name);
        let _ = root.mkdir(buffer, &path, mode);
        let mounted = root
            .open(buffer, &path, DIRECTORY | READ_ACCESS, 0)
            .is_ok_and(|directory| {
                let ok = root.mount(buffer, name, directory).is_ok();
                directory.close();
                ok
            });
        checks.check(mounted, "mount a directory of the data disk for accounts");
    }
    for (path, text, mode) in ACCOUNT_FILES {
        // Only where there is none: the disk keeps what was set before.
        if let Ok(file) = root.open(buffer, path, CREATE | EXCLUSIVE | WRITE_ACCESS, mode) {
            let written = file.write(buffer, text.as_bytes()).is_ok();
            file.close();
            checks.check(written, "write an account file");
        }
    }
    let shadow = root.stat_path(buffer, "etc/shadow");
    checks.check(
        shadow.is_ok_and(|stat| stat.mode & 0o777 == 0o600 && stat.uid == 0),
        "/etc/shadow is root's alone",
    );
    let where_ = if on_disk {
        "on the data disk"
    } else {
        "in memory"
    };
    let _ = println!(checks.console, "accounts: /etc, /home and /root {where_}");
}

/// Builds the index of the manual pages (`mandoc.db`), as a package
/// manager's hook would after installing them: `man` finds pages through
/// it, and `apropos` searches it. Only if mandoc is installed.
fn index_manuals(
    buffer: &mut MessageBuffer,
    manager: jarvis_user::process::Manager,
    root: File,
    pipes: File,
    checks: &mut Checks,
) {
    if root.stat_path(buffer, "bin/makewhatis").is_err() {
        return;
    }
    let mut output = [0u8; 512];
    let (n, status) = run_program(
        buffer,
        manager,
        root,
        pipes,
        &["makewhatis", "/share/man"],
        b"",
        &mut output,
    );
    let indexed = status.is_ok_and(|s| s.how == jarvis_proto::process::EXITED && s.value == 0);
    if !indexed {
        let said = core::str::from_utf8(&output[..n]).unwrap_or("").trim();
        let _ = println!(checks.console, "makewhatis: {said}");
    }
    checks.check(indexed, "index the manual pages");
}

/// Programs linked dynamically, in C and in Rust: the dynamic linker
/// loads the C library and the program's library, runs their
/// constructors, makes thread-locals for each thread, and loads a plugin
/// with `dlopen`. And C++ (LLVM's libc++), linked both ways.
fn check_dynamic(
    buffer: &mut MessageBuffer,
    manager: jarvis_user::process::Manager,
    root: File,
    pipes: File,
    checks: &mut Checks,
) {
    for (program, what) in [
        (
            "dynamic-check",
            "a C program linked dynamically loads its libraries and a plugin",
        ),
        (
            "dynamic-rust",
            "a Rust program linked dynamically runs threads and loads a plugin",
        ),
        (
            "cxx-check",
            "a C++ program linked dynamically catches its library's exceptions",
        ),
        (
            "cxx-check-static",
            "a C++ program linked statically: exceptions, threads, iostreams",
        ),
    ] {
        let mut output = [0u8; 1024];
        let (n, status) = run_program(buffer, manager, root, pipes, &[program], b"", &mut output);
        let printed = core::str::from_utf8(&output[..n]).unwrap_or("(not text)");
        let passed = status
            .is_ok_and(|status| status.how == jarvis_user::process::EXITED && status.value == 0);
        if !passed {
            let _ = println!(checks.console, "{program}: {status:?}");
            for line in printed.lines() {
                let _ = println!(checks.console, "{line}");
            }
        }
        let mut done = alloc_path::Long::new(program);
        done.push(": ok\n");
        checks.check(passed && printed.ends_with(&*done), what);
    }
}

/// On a machine with the host's Vulkan (and an image with the test
/// programs): a C program asks the GPU to fill a buffer through the
/// Vulkan loader and its driver and finds it filled, and a Rust program
/// loads the loader at run time and finds the GPU.
fn check_vulkan(
    buffer: &mut MessageBuffer,
    manager: jarvis_user::process::Manager,
    root: File,
    pipes: File,
    checks: &mut Checks,
) {
    use jarvis_user::file::READ_ACCESS;
    if RENDER.load(core::sync::atomic::Ordering::Relaxed) == u64::MAX {
        return;
    }
    for (program, what) in [
        (
            "vulkan-check",
            "the host's GPU fills a buffer for a Vulkan program",
        ),
        (
            "vulkan-rust",
            "a Rust program loads the Vulkan loader and finds the GPU",
        ),
        ("wgpu-check", "wgpu runs a compute shader on the host's GPU"),
        (
            "gfx-check",
            "gfx draws a frame with vello on the host's GPU",
        ),
    ] {
        match root.open(buffer, &bin_path(program), READ_ACCESS, 0) {
            Ok(file) => file.close(),
            Err(_) => continue,
        }
        let mut output = [0u8; 4096];
        let (n, status) = run_program(buffer, manager, root, pipes, &[program], b"", &mut output);
        for line in core::str::from_utf8(&output[..n]).unwrap_or("").lines() {
            let _ = println!(checks.console, "{line}");
        }
        checks.check(
            status.is_ok_and(|status| {
                status.how == jarvis_user::process::EXITED && status.value == 0
            }),
            what,
        );
    }
}

/// With Vulkan-Tools in the image: vulkaninfo finds the mock driver (a
/// Vulkan driver that draws nothing) through the loader. Needs no GPU.
fn check_vulkan_tools(
    buffer: &mut MessageBuffer,
    manager: jarvis_user::process::Manager,
    root: File,
    pipes: File,
    checks: &mut Checks,
) {
    use jarvis_user::file::READ_ACCESS;
    match root.open(buffer, &bin_path("vulkaninfo"), READ_ACCESS, 0) {
        Ok(file) => file.close(),
        Err(_) => return,
    }
    let mut output = [0u8; 8192];
    let (n, status) = run_program_in(
        buffer,
        manager,
        root,
        pipes,
        &["vulkaninfo", "--summary"],
        &[
            "PATH=/bin",
            "HOME=/",
            "VK_DRIVER_FILES=/share/vulkan/mock/VkICD_mock_icd.json",
        ],
        b"",
        &mut output,
    );
    let printed = core::str::from_utf8(&output[..n]).unwrap_or("(not text)");
    let passed =
        status.is_ok_and(|status| status.how == jarvis_user::process::EXITED && status.value == 0);
    if !passed {
        let _ = println!(checks.console, "vulkaninfo: {status:?}");
        for line in printed.lines() {
            let _ = println!(checks.console, "{line}");
        }
    }
    checks.check(
        passed && printed.contains("Vulkan Mock Device"),
        "vulkaninfo finds the mock Vulkan driver",
    );
}

/// Runs `args` (a program in /bin and its arguments) as root with `input`
/// as its standard input, both outputs into `output`. Returns how many
/// bytes it printed and its exit status.
fn run_program(
    buffer: &mut MessageBuffer,
    manager: jarvis_user::process::Manager,
    root: File,
    pipes: File,
    args: &[&str],
    input: &[u8],
    output: &mut [u8],
) -> (
    usize,
    Result<jarvis_user::process::Status, jarvis_user::process::Error>,
) {
    run_program_in(
        buffer,
        manager,
        root,
        pipes,
        args,
        check_env(),
        input,
        output,
    )
}

/// [`run_program`] with the environment `env`.
#[allow(clippy::too_many_arguments)]
fn run_program_in(
    buffer: &mut MessageBuffer,
    manager: jarvis_user::process::Manager,
    root: File,
    pipes: File,
    args: &[&str],
    env: &[&str],
    input: &[u8],
    output: &mut [u8],
) -> (
    usize,
    Result<jarvis_user::process::Status, jarvis_user::process::Error>,
) {
    use jarvis_user::file::READ_ACCESS;
    use jarvis_user::process::{SLOT_PIPES, SLOT_ROOT};
    let program = require_file(root.open(buffer, &bin_path(args[0]), READ_ACCESS, 0), 230);
    let (in_reader, in_writer) = require_file(pipes.pipe(buffer), 231);
    let (out_reader, out_writer) = require_file(pipes.pipe(buffer), 232);
    let files = [
        (0, in_reader.cap()),
        (1, out_writer.cap()),
        (2, out_writer.cap()),
        (SLOT_ROOT, root.cap()),
        (SLOT_PIPES, pipes.cap()),
    ];
    let (files, count) = with_network(&files);
    let mut path = alloc_path::Long::new("/");
    path.push(&bin_path(args[0]));
    let started = manager.spawn_at(buffer, program, &path, args, env, "/", &files[..count], &[]);
    program.close();
    in_reader.close();
    out_writer.close();
    // The input fits in the pipe, so writing it all before reading cannot
    // stall.
    let _ = in_writer.write(buffer, input);
    in_writer.close();
    let n = out_reader.read_full(buffer, output).unwrap_or(0);
    out_reader.close();
    (
        n,
        started.and_then(|pid| manager.wait(buffer, pid as i64, 0)),
    )
}

/// What the accounts check runs, as root, and what it must print. The
/// account it makes has a name and id no person's would have.
const ACCOUNTS_SCRIPT: &str = "\
userdel -r boot-check 2>/dev/null
useradd -u 4242 -c 'Boot check' boot-check && echo added
id boot-check
cut -d: -f1,3,4,5,6,7 < /etc/passwd | tail -n 1
stat -c '%U %G %a' /home/boot-check
printf 'secret\\nsecret\\n' | passwd boot-check
su boot-check -c 'id; whoami; pwd; cat /etc/shadow 2>/dev/null || echo no shadow for users'
su - boot-check -c 'pwd; echo mine > note && stat -c %U note'
su boot-check -c 'su root -c id' 2>/dev/null || echo users cannot su
";
const ACCOUNTS_OUTPUT: &str = "\
added
uid=4242(boot-check) gid=4242(boot-check) groups=4242(boot-check)
boot-check:4242:4242:Boot check:/home/boot-check:/bin/jsh
boot-check boot-check 700
Changing the password of boot-check.
passwd: password updated for boot-check
uid=4242(boot-check) gid=4242(boot-check) groups=4242(boot-check)
boot-check
/
no shadow for users
/home/boot-check
boot-check
users cannot su
";

/// Accounts: adds a user, sets its password, runs things as it, logs in
/// as it (after a wrong password), and removes it again.
fn check_accounts(
    buffer: &mut MessageBuffer,
    manager: jarvis_user::process::Manager,
    root: File,
    pipes: File,
    checks: &mut Checks,
) {
    use jarvis_user::process::EXITED;
    let mut output = [0u8; 1024];
    let (n, status) = run_program(
        buffer,
        manager,
        root,
        pipes,
        &["jsh", "-c", ACCOUNTS_SCRIPT],
        b"",
        &mut output,
    );
    let printed = core::str::from_utf8(&output[..n]).unwrap_or("(not text)");
    if printed != ACCOUNTS_OUTPUT || !status.is_ok_and(|s| s.how == EXITED && s.value == 0) {
        let _ = println!(checks.console, "the accounts script printed ({status:?}):");
        for line in printed.lines() {
            let _ = println!(checks.console, "  {line}");
        }
    }
    checks.check(
        printed == ACCOUNTS_OUTPUT,
        "add a user, set its password, act as it",
    );

    // Logging in: a wrong password first, then the right one; the shell
    // it starts reads the rest.
    let input = b"boot-check\nwrong\nboot-check\nsecret\nid -un\npwd\nexit\n";
    let (n, status) = run_program(buffer, manager, root, pipes, &["login"], input, &mut output);
    let printed = core::str::from_utf8(&output[..n]).unwrap_or("(not text)");
    let logged_in = printed.matches("Login incorrect").count() == 1
        && printed.ends_with("boot-check\n/home/boot-check\n")
        && status.is_ok_and(|s| s.how == EXITED && s.value == 0);
    if !logged_in {
        let _ = println!(checks.console, "login printed ({status:?}):");
        for line in printed.lines() {
            let _ = println!(checks.console, "  {line}");
        }
    }
    checks.check(logged_in, "log in, after a wrong password");

    let (n, _) = run_program(
        buffer,
        manager,
        root,
        pipes,
        &[
            "jsh",
            "-c",
            "userdel -r boot-check; id boot-check 2>/dev/null || echo removed; ls /home/boot-check 2>/dev/null",
        ],
        b"",
        &mut output,
    );
    checks.check(&output[..n] == b"removed\n", "remove the user and its home");
    let _ = println!(
        checks.console,
        "accounts: useradd, passwd, su, login and userdel work"
    );
}

/// `login`'s exit code for the end of input at its prompt.
const LOGIN_END_OF_INPUT: u64 = 2;

/// The certificate authority of the test TLS server the host provides for
/// the checks (see tools/run-x86.sh and tools/test-tls).
const TEST_CA: &str = include_str!("../../../../tools/test-tls/ca.pem");

/// HTTPS with rustls: curl gets a page from the host's test server,
/// trusting the test CA, and must refuse it without that CA (it trusts
/// only the usual authorities then, /share/ssl/cert.pem).
fn check_tls(
    buffer: &mut MessageBuffer,
    manager: jarvis_user::process::Manager,
    root: File,
    pipes: File,
    checks: &mut Checks,
) {
    use jarvis_user::file::{CREATE, TRUNCATE_ON_OPEN, WRITE_ACCESS};
    let written = root
        .open(
            buffer,
            "tmp/test-ca.pem",
            CREATE | TRUNCATE_ON_OPEN | WRITE_ACCESS,
            0o644,
        )
        .is_ok_and(|file| {
            let ok = file.write(buffer, TEST_CA.as_bytes()).is_ok();
            file.close();
            ok
        });
    checks.check(written, "write the test CA");
    let mut output = [0u8; 512];
    let script = "curl -sS --cacert /tmp/test-ca.pem https://10.0.2.100/ && \
                  curl -s https://10.0.2.100/ || echo refused without the CA";
    let (n, status) = run_program(
        buffer,
        manager,
        root,
        pipes,
        &["jsh", "-c", script],
        b"",
        &mut output,
    );
    let printed = core::str::from_utf8(&output[..n]).unwrap_or("(not text)");
    let expected = "hello over TLS from the host\nrefused without the CA\n";
    if printed != expected {
        let _ = println!(checks.console, "curl printed ({status:?}):");
        for line in printed.lines() {
            let _ = println!(checks.console, "  {line}");
        }
    }
    checks.check(
        printed == expected,
        "HTTPS with rustls: a trusted server answers, an unknown one is refused",
    );
    let _ = root.unlink(buffer, "tmp/test-ca.pem", false);
    let _ = println!(
        checks.console,
        "network: TLS 1.3 with curl and rustls to the host's test server"
    );
}

/// Starts the desktop (/bin/desktop) on the framebuffer, with the input
/// devices, and `start` (a command line: the assistant's window) in it;
/// `menu` is typed into its programs menu at start. With `screenshot`,
/// the desktop writes its screen there after a few seconds and ends.
#[allow(clippy::too_many_arguments)]
fn start_desktop(
    table: &BootTable,
    buffer: &mut MessageBuffer,
    manager: jarvis_user::process::Manager,
    root: File,
    pipes: File,
    terminal: File,
    assistant: Option<CapId>,
    start: &str,
    menu: Option<&str>,
    screenshot: Option<&str>,
) -> Result<u64, jarvis_user::process::Error> {
    use core::fmt::Write as _;
    use jarvis_user::file::READ_ACCESS;
    use jarvis_user::process::{SLOT_ASSISTANT, SLOT_PIPES, SLOT_ROOT};
    let not_found =
        jarvis_user::process::Error::Process(jarvis_user::process::ProcessError::NotFound);
    let screen = table.framebuffer().ok_or(not_found)?;
    let (devices, _) = initial(table, boot::DEVICES);
    let offset = screen.address % PAGE;
    let framebuffer = jarvis_user::device_memory(
        devices,
        screen.address - offset,
        (offset + screen.size()).div_ceil(PAGE),
    )
    .map_err(|_| not_found)?;
    let mut geometry = alloc_path::Long::new("JARVIS_FRAMEBUFFER=");
    let _ = write!(
        geometry,
        "{},{},{},{}",
        screen.width, screen.height, screen.pitch, screen.bits_per_pixel
    );
    // The input devices go as descriptors 3 and up.
    let mut files = [(0u64, terminal.cap()); 12];
    let mut count = 0;
    let mut input = alloc_path::Long::new("JARVIS_INPUT=");
    for slot in &INPUTS {
        let Some(file) = CapId::from_raw(slot.load(core::sync::atomic::Ordering::Relaxed)) else {
            continue;
        };
        let info = buffer
            .call(file, [jarvis_proto::input::INFO, 0, 0, 0], None, 0)
            .ok()
            .filter(|reply| reply.words[0] == 0)
            .and_then(|_| jarvis_proto::input::Info::from_bytes(buffer.data()));
        let Some(info) = info else { continue };
        let fd = 3 + count;
        let kind = match info.kind {
            jarvis_proto::input::KEYBOARD => "keyboard",
            jarvis_proto::input::MOUSE => "mouse",
            _ => "tablet",
        };
        let separator = if count == 0 { "" } else { "," };
        let _ = write!(
            input,
            "{separator}{fd}:{kind}:{}:{}",
            info.max_x, info.max_y
        );
        files[count] = (fd as u64, file);
        count += 1;
    }
    let base = [
        (0, terminal.cap()),
        (1, terminal.cap()),
        (2, terminal.cap()),
        (SLOT_ROOT, root.cap()),
        (SLOT_PIPES, pipes.cap()),
    ];
    for entry in base {
        files[count] = entry;
        count += 1;
    }
    if let Some(assistant) = assistant {
        files[count] = (SLOT_ASSISTANT, assistant);
        count += 1;
    }
    let (with_net, with_count) = with_network(&files[..count]);
    let mut start_env = alloc_path::Long::new("DESKTOP_START=");
    start_env.push(start);
    let mut menu_env = alloc_path::Long::new("DESKTOP_MENU=");
    menu_env.push(menu.unwrap_or_default());
    let mut screenshot_env = alloc_path::Long::new("DESKTOP_SCREENSHOT=");
    if let Some(path) = screenshot {
        screenshot_env.push(path);
    }
    let debug = screenshot.is_some()
        || table
            .command_line()
            .split(' ')
            .any(|word| word == "desktop-debug");
    // `resolution=WIDTHxHEIGHT` on the command line: the screen's size,
    // where its driver can set one.
    let mut resolution = alloc_path::Long::new("JARVIS_RESOLUTION=");
    let wanted_resolution = table
        .command_line()
        .split(' ')
        .find_map(|word| word.strip_prefix("resolution="));
    if let Some(size) = wanted_resolution {
        resolution.push(size);
    }
    // `scale=NUMBER` on the command line: how many pixels a unit is when
    // the desktop starts (2 on a phone's screen, say).
    let mut scale = alloc_path::Long::new("JARVIS_SCALE=");
    let wanted_scale = table
        .command_line()
        .split(' ')
        .find_map(|word| word.strip_prefix("scale="));
    if let Some(number) = wanted_scale {
        scale.push(number);
    }
    let mut env: [&str; 16] = [""; 16];
    let mut env_count = 0;
    let wanted = [
        (true, "PATH=/bin"),
        (true, "HOME=/root"),
        (true, "TERM=vt100"),
        (true, "XDG_RUNTIME_DIR=/run/user/0"),
        (true, &start_env),
        (menu.is_some(), &menu_env),
        (true, "JARVIS_MEMORY_MB=256"),
        (true, &geometry),
        (true, &input),
        (wanted_resolution.is_some(), &resolution),
        (wanted_scale.is_some(), &scale),
        (screenshot.is_some(), &screenshot_env),
        (screenshot.is_some(), "DESKTOP_SCREENSHOT_AFTER=8"),
        (debug, "DESKTOP_DEBUG=1"),
        (debug, "UI_DEBUG=1"),
        (
            GFX_GPU.load(core::sync::atomic::Ordering::Relaxed),
            "GFX=gpu",
        ),
    ];
    for (on, entry) in wanted {
        if on {
            env[env_count] = entry;
            env_count += 1;
        }
    }
    let program = root
        .open(buffer, "bin/desktop", READ_ACCESS, 0)
        .map_err(|_| not_found)?;
    // The framebuffer, and the screen's driver if there is one: the
    // desktop then uses that.
    let mut special = [(
        jarvis_proto::process::SLOT_FRAMEBUFFER,
        framebuffer,
        Rights::READ | Rights::WRITE,
    ); 2];
    let mut special_count = 1;
    if let Some(gpu) = CapId::from_raw(GPU.load(core::sync::atomic::Ordering::Relaxed)) {
        special[1] = (jarvis_proto::process::SLOT_GPU, gpu, Rights::SEND);
        special_count = 2;
    }
    // From its path: it is linked dynamically (it draws on the GPU).
    let started = manager.spawn_at(
        buffer,
        program,
        "/bin/desktop",
        &["desktop"],
        &env[..env_count],
        "/",
        &with_net[..with_count],
        &special[..special_count],
    );
    program.close();
    let _ = cap_delete(framebuffer);
    started
}

/// The desktop runs with the assistant's window and shows it: the
/// screenshot it writes must hold the window (its accent-blue Ask button)
/// and the top bar.
#[allow(clippy::too_many_arguments)]
fn check_desktop(
    table: &BootTable,
    buffer: &mut MessageBuffer,
    manager: jarvis_user::process::Manager,
    root: File,
    pipes: File,
    terminal: File,
    assistant: Option<CapId>,
    checks: &mut Checks,
) {
    use jarvis_user::process::EXITED;
    let Some(screen) = table.framebuffer() else {
        return;
    };
    const SHOT: &str = "/tmp/desktop-check.rgba";
    let shown_before = frames_shown(buffer);
    let started = start_desktop(
        table,
        buffer,
        manager,
        root,
        pipes,
        terminal,
        assistant,
        "/bin/assistant",
        None,
        Some(SHOT),
    );
    let ended = started.and_then(|pid| manager.wait(buffer, pid as i64, 0));
    checks.check(
        ended.is_ok_and(|s| s.how == EXITED && s.value == 0),
        "the desktop ran with a window and ended",
    );
    // With a virtio GPU, its frames went to the screen through the driver.
    if let Some(before) = shown_before {
        let shown = frames_shown(buffer).unwrap_or(0).saturating_sub(before);
        let _ = println!(
            checks.console,
            "desktop: the screen's driver showed {shown} frames"
        );
        checks.check(
            shown > 0,
            "the desktop showed frames through the screen's driver",
        );
    }
    // Count the screenshot's accent-blue pixels and its top bar's black ones.
    let (mut blue, mut black_bar) = (0usize, 0usize);
    let width = screen.width as usize;
    let Some(total) = read_screenshot(buffer, root, SHOT, |index, pixel| {
        if *pixel == ACCENT_BLUE {
            blue += 1;
        }
        // A line in the middle of the top bar, away from its text.
        if index / width == 2 && *pixel == [0, 0, 0] {
            black_bar += 1;
        }
    }) else {
        checks.check(false, "the desktop wrote a screenshot");
        return;
    };
    let _ = println!(
        checks.console,
        "desktop: screenshot of {total} pixels, {blue} accent blue, top bar {black_bar} of {width}"
    );
    checks.check(
        total == width * screen.height as usize && blue > 200 && black_bar > width / 2,
        "the desktop showed the assistant's window under its top bar",
    );
}

/// On a machine with the host's GPU and an image with Vulkan-Tools: the
/// desktop runs vkcube, a Vulkan program drawing in a Wayland window
/// (Mesa's Wayland WSI), and its screenshot holds the cube's window: the
/// grey vkcube clears to (0.2 in a UNORM format).
#[allow(clippy::too_many_arguments)]
fn check_vkcube(
    table: &BootTable,
    buffer: &mut MessageBuffer,
    manager: jarvis_user::process::Manager,
    root: File,
    pipes: File,
    terminal: File,
    assistant: Option<CapId>,
    checks: &mut Checks,
) {
    use jarvis_user::file::READ_ACCESS;
    use jarvis_user::process::EXITED;
    if RENDER.load(core::sync::atomic::Ordering::Relaxed) == u64::MAX
        || table.framebuffer().is_none()
    {
        return;
    }
    match root.open(buffer, &bin_path("vkcube"), READ_ACCESS, 0) {
        Ok(file) => file.close(),
        Err(_) => return,
    }
    const SHOT: &str = "/tmp/vkcube-check.rgba";
    let started = start_desktop(
        table,
        buffer,
        manager,
        root,
        pipes,
        terminal,
        assistant,
        "/bin/vkcube",
        None,
        Some(SHOT),
    );
    let ended = started.and_then(|pid| manager.wait(buffer, pid as i64, 0));
    checks.check(
        ended.is_ok_and(|s| s.how == EXITED && s.value == 0),
        "the desktop ran with vkcube and ended",
    );
    let mut grey = 0usize;
    let read = read_screenshot(buffer, root, SHOT, |_, pixel| {
        if *pixel == [0x33, 0x33, 0x33] {
            grey += 1;
        }
    });
    if read.is_none() {
        checks.check(false, "the desktop wrote a screenshot with vkcube");
        return;
    }
    let _ = println!(
        checks.console,
        "vkcube: {grey} pixels of its grey on the screen"
    );
    checks.check(
        grey > 50_000,
        "vkcube draws with Vulkan in a window on the desktop",
    );
}

/// The accent blue of Jarvis's palette (buttons such as the assistant's
/// Ask and the calculator's =), as a screenshot has it.
const ACCENT_BLUE: [u8; 3] = [0x3b, 0x82, 0xf6];

/// Reads the desktop's screenshot at `path` (raw RGBA) and removes it,
/// calling `each` with every pixel's index and colour. Returns how many
/// pixels it had, `None` without one.
fn read_screenshot(
    buffer: &mut MessageBuffer,
    root: File,
    path: &str,
    mut each: impl FnMut(usize, &[u8; 3]),
) -> Option<usize> {
    use jarvis_user::file::READ_ACCESS;
    let file = root.open(buffer, &path[1..], READ_ACCESS, 0).ok()?;
    let mut total = 0usize;
    let mut chunk = [0u8; 4096];
    loop {
        let n = file.read(buffer, &mut chunk).unwrap_or(0);
        if n == 0 {
            break;
        }
        for pixel in chunk[..n].as_chunks::<4>().0 {
            each(total, &[pixel[0], pixel[1], pixel[2]]);
            total += 1;
        }
    }
    file.close();
    let _ = root.unlink(buffer, &path[1..], false);
    Some(total)
}

/// The desktop's programs menu opens a program without the assistant:
/// the desktop starts with nothing, "calculator" and Enter are typed in
/// its menu, and its screenshot must hold the calculator's window (the
/// accent-blue = button).
#[allow(clippy::too_many_arguments)]
fn check_menu(
    table: &BootTable,
    buffer: &mut MessageBuffer,
    manager: jarvis_user::process::Manager,
    root: File,
    pipes: File,
    terminal: File,
    assistant: Option<CapId>,
    checks: &mut Checks,
) {
    use jarvis_user::file::READ_ACCESS;
    use jarvis_user::process::EXITED;
    if table.framebuffer().is_none() {
        return;
    }
    match root.open(buffer, &bin_path("calculator"), READ_ACCESS, 0) {
        Ok(file) => file.close(),
        Err(_) => return,
    }
    const SHOT: &str = "/tmp/menu-check.rgba";
    let started = start_desktop(
        table,
        buffer,
        manager,
        root,
        pipes,
        terminal,
        assistant,
        "",
        Some("calculator\n"),
        Some(SHOT),
    );
    let ended = started.and_then(|pid| manager.wait(buffer, pid as i64, 0));
    checks.check(
        ended.is_ok_and(|s| s.how == EXITED && s.value == 0),
        "the desktop ran with its menu and ended",
    );
    let mut blue = 0usize;
    let read = read_screenshot(buffer, root, SHOT, |_, pixel| {
        if *pixel == ACCENT_BLUE {
            blue += 1;
        }
    });
    let _ = println!(
        checks.console,
        "menu: {blue} accent-blue pixels after opening the calculator"
    );
    checks.check(
        read.is_some() && blue > 200,
        "the desktop's menu opens the calculator",
    );
}

/// Runs `login` on the terminal, again each time the session it started
/// ends, as a getty does, until Ctrl-D at its prompt.
#[allow(clippy::too_many_arguments)]
fn interactive_shell(
    buffer: &mut MessageBuffer,
    manager: jarvis_user::process::Manager,
    root: File,
    pipes: File,
    terminal: File,
    assistant: Option<CapId>,
    checks: &mut Checks,
) {
    use jarvis_user::file::READ_ACCESS;
    use jarvis_user::process::{EXITED, SLOT_PIPES, SLOT_ROOT};
    let _ = terminal.write(
        buffer,
        b"\nJarvis. Log in; root has no password until you set one with passwd. \
          Ctrl-D at the login prompt powers off.\n\n",
    );
    let all = [
        (0, terminal.cap()),
        (1, terminal.cap()),
        (2, terminal.cap()),
        (SLOT_ROOT, root.cap()),
        (SLOT_PIPES, pipes.cap()),
        (
            jarvis_user::process::SLOT_ASSISTANT,
            assistant.unwrap_or(terminal.cap()),
        ),
    ];
    // The session, and what it starts, can ask the assistant if it runs.
    let files = &all[..if assistant.is_some() { 6 } else { 5 }];
    loop {
        let login = require_file(root.open(buffer, "bin/login", READ_ACCESS, 0), 180);
        let (files, count) = with_network(files);
        let started = manager.spawn(
            buffer,
            login,
            &["login"],
            &["TERM=vt100"],
            "/",
            &files[..count],
        );
        login.close();
        match started.and_then(|pid| manager.wait(buffer, pid as i64, 0)) {
            Ok(status) if status.how == EXITED && status.value == LOGIN_END_OF_INPUT => return,
            Ok(_) => {}
            Err(error) => {
                let _ = println!(checks.console, "login failed: {error:?}");
                checks.failures += 1;
                return;
            }
        }
    }
}

/// A shell script using coreutils, and what it must print.
const SCRIPT: &str = "\
cd /tmp
mkdir -p work && cd work
echo 'banana apple cherry' | tr ' ' '\\n' | sort > fruit
wc -l < fruit
head -n 1 fruit
cat fruit | uniq | tail -n 1
ls
cp fruit copy && mv copy moved && ls
rm moved fruit && ls | wc -l
seq 3 | tr '\\n' ' '
echo
printf '%s-%s\\n' a b
basename /a/b/c.txt .txt
false || echo 'false failed as it should'
true && echo 'true succeeded'
no-such-program 2>/dev/null || echo \"missing program: $?\"
X=42
echo \"X is $X\"
uname
ls /mnt
echo on disk > /mnt/data/shell.txt && cat /mnt/data/shell.txt && rm /mnt/data/shell.txt
cd / && rmdir /tmp/work && pwd
";
const SCRIPT_OUTPUT: &str = "\
3
apple
cherry
fruit
fruit
moved
0
1 2 3 
a-b
c
false failed as it should
true succeeded
missing program: 127
X is 42
Jarvis
data
on disk
/
";

/// Runs a script through the shell, with its output in a pipe, and
/// compares what it printed.
fn check_shell(
    buffer: &mut MessageBuffer,
    manager: jarvis_user::process::Manager,
    root: File,
    pipes: File,
    terminal: File,
    checks: &mut Checks,
) {
    use jarvis_user::file::READ_ACCESS;
    use jarvis_user::process::{EXITED, SLOT_PIPES, SLOT_ROOT};
    let shell = require_file(root.open(buffer, "bin/jsh", READ_ACCESS, 0), 170);
    let (reader, writer) = require_file(pipes.pipe(buffer), 171);
    let files = [
        (0, terminal.cap()),
        (1, writer.cap()),
        (2, terminal.cap()),
        (SLOT_ROOT, root.cap()),
        (SLOT_PIPES, pipes.cap()),
    ];
    let started = manager.spawn(
        buffer,
        shell,
        &["jsh", "-c", SCRIPT],
        &["PATH=/bin", "HOME=/"],
        "/",
        &files,
    );
    shell.close();
    writer.close();
    let mut output = [0u8; 1024];
    let n = reader.read_full(buffer, &mut output).unwrap_or(0);
    reader.close();
    let status = started.and_then(|pid| manager.wait(buffer, pid as i64, 0));
    let printed = core::str::from_utf8(&output[..n]).unwrap_or("(not text)");
    if printed != SCRIPT_OUTPUT {
        let _ = println!(checks.console, "the shell printed:");
        for line in printed.lines() {
            let _ = println!(checks.console, "  {line}");
        }
    }
    checks.check(
        printed == SCRIPT_OUTPUT,
        "a shell script with coreutils printed the right output",
    );
    checks.check(
        status.is_ok_and(|s| s.how == EXITED && s.value == 0),
        "the shell exited with 0",
    );
    let _ = println!(
        checks.console,
        "shell: a script with pipes, redirections and coreutils ran"
    );
}

/// Bytes the pipe client writes.
const PIPED: u64 = 300_000;

/// Free address range for mapping boot programs and images while copying.
const SCRATCH: u64 = 0x7000_0000;

/// Installs the system: the boot modules (servers and drivers) into /bin,
/// so programs can also be started from there, and every other file from
/// `root.tar`, which `tools/cook` assembles from the image's packages
/// (programs, links, the programs' descriptions, certificates).
fn install_programs(
    table: &BootTable,
    buffer: &mut MessageBuffer,
    root: File,
    checks: &mut Checks,
) {
    checks.check(root.mkdir(buffer, "bin", 0o755).is_ok(), "make /bin");
    let mut installed = 0;
    let mut archive = None;
    for entry in table
        .entries()
        .iter()
        .filter(|entry| entry.kind == jarvis_user::ObjectKind::Memory)
    {
        let Some(image) = entry.cap() else { continue };
        if entry.name() == ROOT_ARCHIVE {
            archive = Some((image, entry.size));
            continue;
        }
        let mut path = [0u8; 4 + boot::NAME_LEN];
        path[..4].copy_from_slice(b"bin/");
        let name = entry.name().as_bytes();
        path[4..4 + name.len()].copy_from_slice(name);
        let Ok(path) = core::str::from_utf8(&path[..4 + name.len()]) else {
            continue;
        };
        let copied = map(image, SCRATCH, 0).ok().and_then(|_| {
            // SAFETY: the image is mapped here read-only and is at least
            // `size` bytes long.
            let bytes =
                unsafe { core::slice::from_raw_parts(SCRATCH as *const u8, entry.size as usize) };
            write_file(buffer, root, path, 0o755, bytes)
        });
        let _ = unmap(SCRATCH);
        checks.check(copied.is_some(), "copy a boot program into /bin");
        installed += 1;
    }
    let Some((image, size)) = archive else {
        let _ = println!(
            checks.console,
            "installed {installed} boot programs; no {ROOT_ARCHIVE}"
        );
        checks.check(false, "find the root archive among the boot modules");
        return;
    };
    let unpacked = map(image, SCRATCH, 0).ok().map(|_| {
        // SAFETY: as above.
        let bytes = unsafe { core::slice::from_raw_parts(SCRATCH as *const u8, size as usize) };
        unpack(buffer, root, bytes)
    });
    let _ = unmap(SCRATCH);
    match unpacked {
        Some(Ok((files, links))) => {
            let _ = println!(
                checks.console,
                "installed {installed} boot programs in /bin; {files} files and {links} links from {ROOT_ARCHIVE}"
            );
            checks.check(files > 0, "unpack the root archive");
        }
        Some(Err(what)) => {
            let _ = println!(checks.console, "{ROOT_ARCHIVE}: {what}");
            checks.check(false, "unpack the root archive");
        }
        None => checks.check(false, "map the root archive"),
    }
}

/// The boot module holding the system's files (see `install_programs`).
const ROOT_ARCHIVE: &str = "root.tar";

/// Writes `bytes` to a new file at `path`.
fn write_file(
    buffer: &mut MessageBuffer,
    root: File,
    path: &str,
    mode: u32,
    bytes: &[u8],
) -> Option<usize> {
    use jarvis_user::file::{CREATE, TRUNCATE_ON_OPEN, WRITE_ACCESS};
    let file = root
        .open(buffer, path, CREATE | TRUNCATE_ON_OPEN | WRITE_ACCESS, mode)
        .ok()?;
    let written = file.write(buffer, bytes);
    file.close();
    written.ok()
}

/// Unpacks a ustar archive (as `tools/cook` writes it: directories,
/// files and hard links) into `root`. Returns the files and links made.
fn unpack(
    buffer: &mut MessageBuffer,
    root: File,
    archive: &[u8],
) -> Result<(usize, usize), &'static str> {
    const BLOCK: usize = 512;
    let octal = |field: &[u8]| -> Option<usize> {
        let mut value = 0usize;
        for &byte in field.iter().take_while(|&&b| b != 0 && b != b' ') {
            if !(b'0'..=b'7').contains(&byte) {
                return None;
            }
            value = value.checked_mul(8)?.checked_add((byte - b'0') as usize)?;
        }
        Some(value)
    };
    fn text(field: &[u8]) -> Result<&str, &'static str> {
        let end = field.iter().position(|&b| b == 0).unwrap_or(field.len());
        core::str::from_utf8(&field[..end]).map_err(|_| "a name that is not UTF-8")
    }
    let (mut files, mut links) = (0, 0);
    let mut at = 0;
    while at + BLOCK <= archive.len() {
        let header = &archive[at..at + BLOCK];
        if header.iter().all(|&b| b == 0) {
            return Ok((files, links)); // the end
        }
        if &header[257..262] != b"ustar" {
            return Err("not a ustar archive");
        }
        let size = octal(&header[124..136]).ok_or("a bad size")?;
        let mode = octal(&header[100..108]).ok_or("a bad mode")? as u32;
        let (name, prefix) = (text(&header[..100])?, text(&header[345..500])?);
        let mut path = alloc_path::Long::new(prefix);
        if !prefix.is_empty() {
            path.push("/");
        }
        path.push(name.trim_end_matches('/'));
        let data = archive
            .get(at + BLOCK..at + BLOCK + size)
            .ok_or("cut short")?;
        match header[156] {
            b'5' => {
                // Directories may be there already (/bin).
                let _ = root.mkdir(buffer, &path, mode);
            }
            b'0' | 0 => {
                write_file(buffer, root, &path, mode, data).ok_or("a file could not be written")?;
                files += 1;
            }
            b'1' => {
                let target = text(&header[157..257])?;
                root.link(buffer, target, &path)
                    .map_err(|_| "a link could not be made")?;
                links += 1;
            }
            _ => {
                return Err(
                    "an entry of a kind not supported (only files, directories, hard links)",
                );
            }
        }
        at += BLOCK + size.div_ceil(BLOCK) * BLOCK;
    }
    Err("no end marker")
}

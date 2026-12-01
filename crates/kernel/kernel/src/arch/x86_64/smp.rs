//! Several processors.
//!
//! The bootloader parks every processor but the first; [`start_others`]
//! releases them into [`secondary_entry`], which sets each up like the
//! first and hands it to the scheduler.
//!
//! Each processor has a block of its own data, which `KERNEL_GS_BASE`
//! points to: its index, its kernel stack for the `syscall` entry, and the
//! requests other processors posted for it.
//!
//! Requests: the processor holding the kernel lock may need others to drop
//! translations of an address space it changed (`FLUSH`), or to leave one
//! it is about to free (`EVICT`). It posts the request, interrupts them,
//! and waits until each has acted. A processor acts in the interrupt
//! handler if it was running in user mode or idle, and otherwise while it
//! waits for the kernel lock, so the wait always ends.

use core::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};

use super::trap::TrapFrame;
use super::{apic, fpu, gdt, limine, paging, syscall, trap};

/// Processors the kernel runs on, at most.
pub const MAX_CPUS: usize = 16;

/// Offsets into [`PerCpu`] for the `syscall` entry.
pub const PER_CPU_KERNEL_RSP: u64 = 0;
pub const PER_CPU_USER_RSP: u64 = 8;

const KERNEL_GS_BASE: u32 = 0xc000_0102;
const GS_BASE: u32 = 0xc000_0101;

const FLUSH: u32 = 1 << 0;
const EVICT: u32 = 1 << 1;

#[repr(C)]
struct PerCpu {
    kernel_rsp: AtomicU64,
    user_rsp: AtomicU64,
    index: AtomicU64,
    apic_id: AtomicU32,
    requests: AtomicU32,
    /// For an eviction: the root of the address space to leave.
    evict_root: AtomicU64,
}

static PER_CPU: [PerCpu; MAX_CPUS] = [const {
    PerCpu {
        kernel_rsp: AtomicU64::new(0),
        user_rsp: AtomicU64::new(0),
        index: AtomicU64::new(0),
        apic_id: AtomicU32::new(0),
        requests: AtomicU32::new(0),
        evict_root: AtomicU64::new(0),
    }
}; MAX_CPUS];

/// Processors in use; set once on the first one before the others start.
static COUNT: AtomicUsize = AtomicUsize::new(1);

/// How many processors the kernel runs on.
pub fn count() -> usize {
    COUNT.load(Ordering::Relaxed)
}

/// The index of the processor this runs on, from 0.
pub fn index() -> usize {
    // The kernel runs on the stack of the processor it runs on, so the
    // stack pointer tells which, much faster than an MSR.
    let rsp: u64;
    // SAFETY: reading the stack pointer has no side effects.
    unsafe {
        core::arch::asm!("mov {}, rsp", out(reg) rsp, options(nomem, nostack, preserves_flags))
    };
    if let Some(cpu) = gdt::stack_owner(rsp) {
        return cpu;
    }
    // On the stack the bootloader gave, while starting up.
    // SAFETY: reading the MSR has no side effects. It holds 0 or the
    // address of this processor's block, set in `init_cpu`.
    let block = unsafe { syscall::read_msr(KERNEL_GS_BASE) } as *const PerCpu;
    if block.is_null() {
        return 0;
    }
    // SAFETY: a non-null value points into `PER_CPU`.
    unsafe { (*block).index.load(Ordering::Relaxed) as usize }
}

/// Points this processor's `KERNEL_GS_BASE` at its block.
fn init_cpu(cpu: usize) {
    let block = &PER_CPU[cpu];
    block.index.store(cpu as u64, Ordering::Relaxed);
    block
        .kernel_rsp
        .store(gdt::kernel_stack_top(cpu), Ordering::Relaxed);
    // SAFETY: the block lives for good; user `gs` starts out zero.
    unsafe {
        syscall::write_msr(KERNEL_GS_BASE, block as *const PerCpu as u64);
        syscall::write_msr(GS_BASE, 0);
    }
}

/// Sets up the first processor's block. Runs before anything asks for
/// [`index`].
pub fn init_boot_cpu() {
    init_cpu(0);
}

/// Finds the other processors. They are used only where the bootloader
/// put every processor in x2APIC mode. Returns how many processors the
/// kernel will run on.
pub fn detect(tick_hz: u32) -> usize {
    let Some(mp) = limine::multiprocessor() else {
        return 1;
    };
    if !mp.x2apic {
        return 1;
    }
    apic::enable();
    apic::calibrate(tick_hz);
    PER_CPU[0].apic_id.store(mp.bsp_lapic_id, Ordering::Relaxed);
    let mut count = 1;
    for info in mp.cpus.iter() {
        if info.lapic_id == mp.bsp_lapic_id || count == MAX_CPUS {
            continue;
        }
        PER_CPU[count]
            .apic_id
            .store(info.lapic_id, Ordering::Relaxed);
        count += 1;
    }
    COUNT.store(count, Ordering::Relaxed);
    count
}

/// Releases the other processors into [`secondary_entry`]. Called once the
/// scheduler can take them.
pub fn start_others() {
    let Some(mp) = limine::multiprocessor() else {
        return;
    };
    let mut next = 1;
    for info in mp.cpus.iter() {
        if info.lapic_id == mp.bsp_lapic_id || next >= count() {
            continue;
        }
        info.start(secondary_entry, next as u64);
        next += 1;
    }
}

/// Where another processor starts, on a bootloader stack, interrupts off,
/// in the same paging and mode as the first one was.
extern "C" fn secondary_entry(info: *const limine::MpInfo) -> ! {
    // SAFETY: the bootloader passes this processor's own entry.
    let cpu = unsafe { (*info).argument() } as usize;
    gdt::init(cpu);
    trap::load();
    init_cpu(cpu);
    syscall::init();
    super::mmu::set_memory_types();
    fpu::init();
    super::harden();
    apic::enable();
    apic::start_timer();
    crate::sys::enter_secondary()
}

/// Wakes the processors in `cpus` (a bit mask) so they look for a thread
/// to run, with one interrupt
/// command per x2APIC cluster rather than one per processor: in a virtual
/// machine each command costs an exit to the hypervisor.
pub fn wake_many(cpus: u64) {
    let mut left = cpus;
    while left != 0 {
        let first = left.trailing_zeros() as usize;
        let cluster = PER_CPU[first].apic_id.load(Ordering::Relaxed) >> 4;
        let mut members = 0u16;
        let pending = left;
        for cpu in (0..count()).filter(|&cpu| pending & 1 << cpu != 0) {
            let id = PER_CPU[cpu].apic_id.load(Ordering::Relaxed);
            if id >> 4 == cluster {
                members |= 1 << (id & 0xf);
                left &= !(1 << cpu);
            }
        }
        apic::send_cluster(cluster, members, apic::WAKE_VECTOR);
    }
}

/// Has every processor in `cpus` (a bit mask; never this one) drop its
/// translations of the address space it runs in, and with `evict` (the
/// root of an address space), leave that space and stop running the thread
/// it had, if it still runs in it: by the time the request arrives, it may
/// have moved on to another, whose thread must not be touched. Returns
/// once all have.
pub fn shoot_down(cpus: u64, evict: Option<u64>) {
    let request = if evict.is_some() { EVICT } else { FLUSH };
    let targets = || (0..count()).filter(move |cpu| cpus & 1 << cpu != 0);
    for cpu in targets() {
        if let Some(root) = evict {
            PER_CPU[cpu].evict_root.store(root, Ordering::Relaxed);
        }
        PER_CPU[cpu].requests.fetch_or(request, Ordering::AcqRel);
        apic::send(
            PER_CPU[cpu].apic_id.load(Ordering::Relaxed),
            apic::REQUEST_VECTOR,
        );
    }
    for cpu in targets() {
        while PER_CPU[cpu].requests.load(Ordering::Acquire) != 0 {
            core::hint::spin_loop();
        }
    }
}

/// Acts on requests for this processor while it waits for the kernel lock.
/// A thread it was told to stop running is simply not resumed: the kernel
/// has already forgotten it.
pub fn poll_requests() {
    handle_requests(None);
}

/// Acts on requests for this processor. `frame` is the interrupted state
/// when called from the request interrupt; a user thread it was told to
/// stop is replaced by the idle loop.
pub(super) fn handle_requests(frame: Option<&mut TrapFrame>) {
    let block = &PER_CPU[index()];
    let requests = block.requests.load(Ordering::Acquire);
    if requests == 0 {
        return;
    }
    if requests & EVICT != 0 {
        // Only from the space being freed: this processor may have moved on
        // to another since the request was made.
        if paging::is_active(block.evict_root.load(Ordering::Relaxed)) {
            paging::activate_kernel_space();
            if let Some(frame) = frame
                && frame.is_from_user()
            {
                *frame = TrapFrame::idle();
            }
        }
    } else {
        paging::flush_user();
    }
    block.requests.fetch_and(!requests, Ordering::Release);
}

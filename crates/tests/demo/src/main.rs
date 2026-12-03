//! Test program init starts in many roles for the boot checks (`crates/servers/init`).
//!
//! The kernel starts this program once per role, and the launcher role
//! starts more copies of it. Each role checks what it observes and exits
//! with 0 (42 for the worker), or with the number of the check that failed.
#![no_std]
#![no_main]

use core::arch::asm;
use core::hint::black_box;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use jarvis_user::syscall::{MAP_EXECUTE, MAP_WRITE, PROCESS_CODE};
use jarvis_user::{
    CapId, Exit, Rights, SysError, call_endpoint, cap_delete, cap_derive, cap_revoke, debug_write,
    exit, futex_wait, futex_wake, irq_wait, map, memory_create, port_in, port_out, println,
    process_create_with, protect, raw_syscall, recv, reply_recv, send, set_name,
    set_thread_pointer, spawn, syscall, thread_create, thread_exit, unmap, wait, yield_now,
};

mod role {
    pub const CLIENT: u64 = 0;
    pub const SERVER: u64 = 1;
    pub const SPINNER: u64 = 2;
    pub const INTRUDER: u64 = 3;
    pub const LAUNCHER: u64 = 4;
    pub const WORKER: u64 = 5;
    pub const RTC: u64 = 6;
    pub const QUICK: u64 = 7;
    pub const OLD_ENTRY: u64 = 8;
    pub const SIGNALLER: u64 = 9;
    pub const PIPE_WRITER: u64 = 10;
    pub const FS_CLIENT: u64 = 11;
    pub const MESSENGER: u64 = 12;
    pub const BLOCKER: u64 = 13;
    pub const PIPE_CLIENT: u64 = 14;
    pub const EDGE: u64 = 15;
    pub const HOARDER: u64 = 16;
    pub const NO_CODE: u64 = 17;
}

const PAGE: u64 = 4096;
const CLIENT_BADGE: u64 = 7;
/// An address inside the kernel image.
const KERNEL_ADDRESS: u64 = 0xffff_ffff_8000_0000;

/// Exits with `code` unless `condition` holds.
fn check(condition: bool, code: u64) {
    if !condition {
        exit(code);
    }
}

/// The value inside `result`, or exit with `code`.
fn expect<T>(result: Result<T, SysError>, code: u64) -> T {
    result.unwrap_or_else(|_| exit(code))
}

#[unsafe(no_mangle)]
extern "C" fn _start(arg: u64, first: u64, second: u64) -> ! {
    let (first, second) = (CapId::from_raw(first), CapId::from_raw(second));
    if arg & jarvis_user::process::STARTED != 0 {
        unix_process(first)
    }
    let detail = arg >> 8;
    let name = match arg & 0xff {
        role::CLIENT => "client",
        role::SERVER => "server",
        role::SPINNER if detail == 0 => "spinner-a",
        role::SPINNER => "spinner-b",
        role::LAUNCHER => "launcher",
        role::WORKER => "worker",
        role::RTC => "rtc",
        role::QUICK => "quick",
        role::OLD_ENTRY => "old-entry",
        role::SIGNALLER => "signaller",
        role::PIPE_WRITER => "pipe-writer",
        role::FS_CLIENT => "fs-client",
        role::MESSENGER => "messenger",
        role::BLOCKER => "blocker",
        role::PIPE_CLIENT => "pipe-client",
        role::EDGE => "edge",
        role::HOARDER => "hoarder",
        role::NO_CODE => "no-code",
        _ => "intruder",
    };
    check(set_name(name).is_ok(), 99);
    match arg & 0xff {
        role::CLIENT => client(first, second),
        role::SERVER => server(first),
        role::SPINNER => spinner(detail),
        role::LAUNCHER => launcher(first, second, detail),
        role::WORKER => worker(first),
        role::RTC => rtc(first, second),
        role::QUICK => {}
        role::PIPE_WRITER => pipe_writer(first, detail),
        role::FS_CLIENT => fs_client(first, second),
        role::MESSENGER => messenger(first),
        role::BLOCKER => blocker(first),
        role::PIPE_CLIENT => pipe_client(first, detail),
        role::SIGNALLER => {
            let Some(notification) = first else { exit(1) };
            check(jarvis_user::signal(notification).is_ok(), 2);
        }
        role::OLD_ENTRY => {
            // The kernel is entered only through `syscall`; the old
            // interrupt gate is closed to user code.
            // SAFETY: deliberately not; this must fault.
            unsafe { asm!("int 0x80") };
            exit(2)
        }
        role::EDGE => edge(),
        role::HOARDER => hoarder(detail),
        role::NO_CODE => no_code(),
        _ => intruder(),
    }
    exit(0)
}

// ---- client and server: calls, capability transfer, revocation ----

/// Requests the server understands, as the first word of a call.
mod op {
    pub const ADD_ONE: u64 = 1;
    /// Comes with a console capability for the server to keep.
    pub const TAKE_CONSOLE: u64 = 2;
    /// The server prints with the console it was given, and replies with
    /// the status it got.
    pub const PRINT: u64 = 3;
    pub const QUIT: u64 = 4;
}

/// Holds a send-only endpoint and a console it may pass on.
fn client(endpoint: Option<CapId>, console: Option<CapId>) {
    let (Some(endpoint), Some(console)) = (endpoint, console) else {
        exit(1)
    };
    check(println!(console, "calling the server").is_ok(), 2);

    // The kernel refuses pointers into its own memory or into nothing.
    let write = |address: u64| {
        raw_syscall(
            syscall::DEBUG_WRITE,
            [console.to_raw(), address, 16, 0, 0, 0],
        )
        .0
    };
    check(
        SysError::check(write(KERNEL_ADDRESS)) == Err(SysError::BadAddress),
        3,
    );
    check(
        SysError::check(write(0x1000)) == Err(SysError::BadAddress),
        4,
    );
    // The endpoint is send-only, and it is not a console.
    check(recv(endpoint).err() == Some(SysError::Denied), 5);
    check(debug_write(endpoint, "x") == Err(SysError::WrongKind), 6);
    // Passing a capability on cannot add rights: the console is not readable.
    let too_much = Some((console, Rights::WRITE | Rights::READ));
    check(
        call_endpoint(endpoint, [op::ADD_ONE, 1, 0, 0], too_much) == Err(SysError::Denied),
        7,
    );
    // A badged capability keeps its badge: no posing as another client.
    check(
        cap_derive(endpoint, Rights::SEND, 99) == Err(SysError::Denied),
        8,
    );

    let answer = expect(call_endpoint(endpoint, [op::ADD_ONE, 41, 0, 0], None), 9);
    check(answer.words[0] == 42, 10);

    // Lend the server a console through a copy that can be revoked on its
    // own, without touching the client's original.
    let lent = expect(cap_derive(console, Rights::WRITE | Rights::GRANT, 0), 11);
    let lend = Some((lent, Rights::WRITE));
    expect(
        call_endpoint(endpoint, [op::TAKE_CONSOLE, 0, 0, 0], lend),
        12,
    );
    let printed = expect(call_endpoint(endpoint, [op::PRINT, 0, 0, 0], None), 13);
    check(printed.words[0] == 0, 14);

    // Revoking the lent copy reaches into the server's process.
    check(cap_revoke(lent) == Ok(1), 15);
    let printed = expect(call_endpoint(endpoint, [op::PRINT, 0, 0, 0], None), 16);
    check(printed.words[0] == SysError::InvalidCap as u64, 17);
    check(cap_delete(lent).is_ok(), 18);

    expect(call_endpoint(endpoint, [op::QUIT, 0, 0, 0], None), 19);
    check(
        println!(console, "the server lost the console when it was revoked").is_ok(),
        20,
    );
}

/// Holds a receive-only endpoint and nothing else.
fn server(endpoint: Option<CapId>) {
    let Some(endpoint) = endpoint else { exit(1) };
    // Without a console capability there is no way to print: guessing
    // handles does not work.
    for index in 0..64 {
        let forged = CapId {
            index,
            generation: 0,
        };
        if forged != endpoint {
            check(
                debug_write(forged, "forged") == Err(SysError::InvalidCap),
                2,
            );
        }
    }
    // The endpoint is receive-only.
    check(send(endpoint, [0; 4], None) == Err(SysError::Denied), 3);

    let mut console = None;
    let mut request = expect(jarvis_user::recv(endpoint), 4);
    loop {
        check(request.badge == CLIENT_BADGE, 5);
        let answer = match request.words[0] {
            op::ADD_ONE => request.words[1] + 1,
            op::TAKE_CONSOLE => {
                console = request.cap;
                check(console.is_some(), 6);
                0
            }
            op::PRINT => {
                let console = console.unwrap_or_else(|| exit(7));
                match println!(console, "printing with a borrowed console") {
                    Ok(()) => 0,
                    Err(error) => error as u64,
                }
            }
            op::QUIT => {
                check(jarvis_user::reply([0; 4], None).is_ok(), 8);
                return;
            }
            _ => exit(9),
        };
        request = expect(reply_recv(endpoint, [answer, 0, 0, 0], None), 10);
    }
}

// ---- spinners: preemption and floating-point state ----

/// Computes without ever calling the kernel, with its own values in two
/// vector registers. The other spinner uses different values, so if the
/// kernel did not save these registers across preemption, one would see
/// the other's.
fn spinner(variant: u64) {
    let value = 0x1111_1111_1111_1111_u64.wrapping_mul(variant + 1);
    // Long enough that the spinners, started one after another, all run
    // at once for several ticks: there are more of them than processors,
    // so the timer has to take turns.
    let (first, last) = hold_vector_registers(value, 200_000_000);
    check(first == value && last == value, 2);
    if avx_enabled() {
        // The upper halves of the AVX registers are saved too.
        let (first, last) = hold_avx_registers(value, 100_000_000);
        check(first == value && last == value, 3);
    }
}

/// Whether the CPU has AVX and the kernel turned it on for programs.
fn avx_enabled() -> bool {
    let features = core::arch::x86_64::__cpuid_count(1, 0);
    let os_saves = features.ecx & (1 << 27) != 0;
    let avx = features.ecx & (1 << 28) != 0;
    if !(os_saves && avx) {
        return false;
    }
    let enabled: u32;
    // SAFETY: `xgetbv` with ecx 0 is allowed once the OS set OSXSAVE.
    unsafe { asm!("xgetbv", in("ecx") 0, out("eax") enabled, out("edx") _) };
    enabled & 0b110 == 0b110
}

/// Like [`hold_vector_registers`], with the value in the upper 128 bits
/// of two AVX registers, which only `xsave` preserves.
fn hold_avx_registers(value: u64, iterations: u64) -> (u64, u64) {
    let (first, last): (u64, u64);
    // SAFETY: called only when AVX is enabled; the block restores both
    // registers it uses before it ends.
    unsafe {
        asm!(
            "sub rsp, 64",
            "vmovdqu [rsp], ymm0",
            "vmovdqu [rsp + 32], ymm15",
            "vmovq xmm0, {value}",
            "vinsertf128 ymm0, ymm0, xmm0, 1",
            "vmovq xmm15, {value}",
            "vinsertf128 ymm15, ymm15, xmm15, 1",
            "2:",
            "dec {count}",
            "jnz 2b",
            "vextractf128 xmm0, ymm0, 1",
            "vmovq {first}, xmm0",
            "vextractf128 xmm15, ymm15, 1",
            "vmovq {last}, xmm15",
            "vmovdqu ymm0, [rsp]",
            "vmovdqu ymm15, [rsp + 32]",
            "add rsp, 64",
            value = in(reg) value,
            count = inout(reg) iterations => _,
            first = lateout(reg) first,
            last = lateout(reg) last,
        );
    }
    (first, last)
}

/// Puts `value` in two vector registers, counts down `iterations`, and
/// returns what the registers hold afterwards.
///
/// This program is built without floating point, so the compiler cannot
/// be told that the registers are in use. Instead the block saves and
/// restores them itself, leaving them as it found them.
fn hold_vector_registers(value: u64, iterations: u64) -> (u64, u64) {
    let (first, last): (u64, u64);
    // SAFETY: the kernel enables SSE for user code; the block only touches
    // registers and its own stack space, and restores both vector
    // registers before it ends.
    unsafe {
        asm!(
            "sub rsp, 32",
            "movdqu [rsp], xmm0",
            "movdqu [rsp + 16], xmm15",
            "movq xmm0, {value}",
            "movq xmm15, {value}",
            "2:",
            "dec {count}",
            "jnz 2b",
            "movq {first}, xmm0",
            "movq {last}, xmm15",
            "movdqu xmm0, [rsp]",
            "movdqu xmm15, [rsp + 16]",
            "add rsp, 32",
            value = in(reg) value,
            count = inout(reg) iterations => _,
            first = lateout(reg) first,
            last = lateout(reg) last,
        );
    }
    (first, last)
}

/// Tries to read kernel memory. The kernel should stop it right there.
fn intruder() {
    // SAFETY: deliberately not; the read must fault.
    let stolen = unsafe { (KERNEL_ADDRESS as *const u8).read_volatile() };
    black_box(stolen);
    exit(2)
}

/// Makes a system call from the last two bytes of user memory, so that
/// the address to return to is the first one past it, which no processor
/// accepts. The kernel should stop the process, not trip over the return.
fn edge() {
    const TOP_PAGE: u64 = 0x0000_7fff_ffff_f000;
    const SYSCALL: [u8; 2] = [0x0f, 0x05];
    let page = expect(memory_create(1), 1);
    check(map(page, TOP_PAGE, MAP_WRITE).is_ok(), 2);
    let call = TOP_PAGE + PAGE - SYSCALL.len() as u64;
    // SAFETY: the page was just mapped writable, and the bytes fit it.
    unsafe { (call as *mut [u8; 2]).write_volatile(SYSCALL) };
    check(unmap(TOP_PAGE).is_ok(), 3);
    check(map(page, TOP_PAGE, MAP_EXECUTE).is_ok(), 4);
    // SAFETY: deliberately not; nothing may come back from this call.
    unsafe {
        asm!(
            "jmp {call}",
            call = in(reg) call,
            in("rax") jarvis_user::syscall::YIELD,
            options(noreturn)
        )
    }
}

/// Sleeps for good without ever touching a stack, so that any number of
/// threads can start here with none of their own.
#[unsafe(naked)]
extern "C" fn parked(_: u64) -> ! {
    core::arch::naked_asm!(
        "2:",
        "mov eax, {sleep}",
        "mov rdi, -1",
        "syscall",
        "jmp 2b",
        sleep = const jarvis_user::syscall::SLEEP,
    )
}

/// Makes the kernel keep as much on its behalf as it will: page tables,
/// threads or small records, by `kind`. Each comes out of the process's
/// budget, so the kernel must refuse for lack of it, long before any
/// fixed limit, and take nothing from anyone else.
fn hoarder(kind: u64) {
    let refusal = match kind {
        // One page mapped again and again, a gigabyte apart: each mapping
        // needs page tables of its own.
        0 => {
            let page = expect(memory_create(1), 1);
            (1..8192u64)
                .find_map(|n| map(page, n << 30, 0).err())
                .unwrap_or(SysError::LimitReached)
        }
        1 => (0..64)
            .find_map(|_| thread_create(parked, 16, 0).err())
            .unwrap_or(SysError::LimitReached),
        _ => (0..8192)
            .find_map(|_| jarvis_user::endpoint_create().err())
            .unwrap_or(SysError::LimitReached),
    };
    check(refusal == SysError::OutOfMemory, 2);
}

// ---- launcher: starting and waiting for processes ----

/// Holds the program image and a console. Starts copies of this program
/// and checks how they end.
fn launcher(image: Option<CapId>, console: Option<CapId>, image_pages: u64) {
    let (Some(image), Some(console)) = (image, console) else {
        exit(1)
    };
    let length = image_pages * PAGE;
    let budget = 64;

    // The worker's threads, mappings and their page tables come out of
    // its budget too.
    let worker = spawn(
        image,
        length,
        2 * budget,
        role::WORKER,
        [Some((console, Rights::WRITE)), None],
    );
    let worker = expect(worker, 2);
    check(wait(worker) == Ok(Exit::Code(42)), 3);

    let crasher = expect(
        spawn(image, length, budget, role::INTRUDER, [None, None]),
        4,
    );
    check(wait(crasher) == Ok(Exit::Fault(14)), 5);

    let old_entry = expect(
        spawn(image, length, budget, role::OLD_ENTRY, [None, None]),
        20,
    );
    check(wait(old_entry) == Ok(Exit::Fault(13)), 21);

    // It writes the instruction it runs: it needs the code permission.
    let edge = expect(
        jarvis_user::spawn_with_code(image, length, budget, role::EDGE, [None, None], true),
        22,
    );
    check(wait(edge) == Ok(Exit::Fault(13)), 23);

    for kind in 0..3 {
        let hoarder = spawn(
            image,
            length,
            budget,
            role::HOARDER | kind << 8,
            [None, None],
        );
        check(wait(expect(hoarder, 24)) == Ok(Exit::Code(0)), 25 + kind);
    }

    // These only fit in the launcher's budget if the budgets of the
    // finished children came back.
    for code in [6, 7] {
        let quick = expect(
            spawn(image, length, budget, role::QUICK, [None, None]),
            code,
        );
        check(wait(quick) == Ok(Exit::Code(0)), code + 10);
    }

    // Refusals: more budget than the launcher has, an image that is not a
    // program, and passing on a right the launcher lacks.
    check(
        spawn(image, length, 100_000, role::QUICK, [None, None]) == Err(SysError::OutOfMemory),
        8,
    );
    let blank = expect(memory_create(1), 9);
    check(
        spawn(blank, PAGE, budget, role::QUICK, [None, None]) == Err(SysError::InvalidArgument),
        10,
    );
    let read_console = Some((console, Rights::READ));
    check(
        spawn(image, length, budget, role::QUICK, [read_console, None]) == Err(SysError::Denied),
        11,
    );
    check(println!(console, "children ended as expected").is_ok(), 12);

    // The launcher may make code (it loads programs); its children may
    // not unless it says so.
    make_code();
    let plain = expect(
        spawn(image, length, budget, role::NO_CODE, [None, None]),
        30,
    );
    check(wait(plain) == Ok(Exit::Code(0)), 31);
    check(println!(console, "code made at run time ran").is_ok(), 32);
}

// ---- code made at run time ----

/// Where code is written and run.
const CODE: u64 = 0x5000_0000;
/// Where the same memory is mapped a second time.
const CODE_AGAIN: u64 = 0x5100_0000;

/// Writes a function, makes it executable and calls it, the way a
/// dynamic linker or a compiler does; then changes it and runs it again.
fn make_code() {
    let memory = expect(memory_create(1), 40);
    check(map(memory, CODE, MAP_WRITE).is_ok(), 41);
    // mov eax, 42; ret
    let function = [0xb8u8, 42, 0, 0, 0, 0xc3];
    // SAFETY: the page was just mapped writable.
    unsafe { core::ptr::copy_nonoverlapping(function.as_ptr(), CODE as *mut u8, function.len()) };
    // Never writable and executable at once.
    check(
        protect(CODE, 1, MAP_WRITE | MAP_EXECUTE) == Err(SysError::InvalidArgument),
        42,
    );
    check(protect(CODE, 1, MAP_EXECUTE).is_ok(), 43);
    // Nor writable through another mapping while it runs here.
    check(
        map(memory, CODE_AGAIN, MAP_WRITE) == Err(SysError::Denied),
        44,
    );
    // SAFETY: the page holds a complete function with this signature.
    let run: extern "C" fn() -> u32 = unsafe { core::mem::transmute(CODE as usize) };
    check(black_box(run)() == 42, 45);
    // Back to writable (and so not executable), changed, and run again.
    check(protect(CODE, 1, MAP_WRITE).is_ok(), 46);
    // SAFETY: writable again.
    unsafe { ((CODE + 1) as *mut u8).write_volatile(43) };
    check(protect(CODE, 1, MAP_EXECUTE).is_ok(), 47);
    check(black_box(run)() == 43, 48);
    check(unmap(CODE).is_ok(), 49);
    check(cap_delete(memory).is_ok(), 50);
}

/// A process without the code permission: nothing it can map or change
/// becomes executable, and it cannot give the permission either.
fn no_code() {
    let memory = expect(memory_create(1), 1);
    check(map(memory, CODE, MAP_EXECUTE) == Err(SysError::Denied), 2);
    check(map(memory, CODE, MAP_WRITE).is_ok(), 3);
    check(protect(CODE, 1, MAP_EXECUTE) == Err(SysError::Denied), 4);
    check(protect(CODE, 1, 0).is_ok(), 5);
    check(
        process_create_with(64, PROCESS_CODE) == Err(SysError::Denied),
        6,
    );
}

// ---- worker: threads, futexes, thread pointers, memory ----

const STACKS: u64 = 0x1000_0000;
const STACK_PAGES: u64 = 4;
const TLS: u64 = 0x2000_0000;
const SPARE: u64 = 0x3000_0000;
const THREADS: usize = 3;
const INCREMENTS: u32 = 1000;

/// Threads wait here until the main thread opens it.
static GATE: AtomicU32 = AtomicU32::new(0);
/// Set to 0 by the kernel when the thread is gone.
static RUNNING: [AtomicU32; THREADS] = [const { AtomicU32::new(1) }; THREADS];
static COUNTER: AtomicU32 = AtomicU32::new(0);
static TLS_ERRORS: AtomicU64 = AtomicU64::new(0);

/// Reads the first word of the thread's own block.
fn thread_word() -> u64 {
    let value;
    // SAFETY: every thread that calls this has set its thread pointer to a
    // mapped, readable block.
    unsafe { asm!("mov {}, qword ptr fs:[0]", out(reg) value, options(nostack, readonly)) };
    value
}

/// Gives the calling thread its own block at `TLS + 64 * index`, holding
/// `value`.
fn claim_thread_block(index: u64, value: u64) {
    let block = TLS + 64 * index;
    // SAFETY: the TLS page is mapped writable and each thread uses its own
    // block.
    unsafe { (block as *mut u64).write_volatile(value) };
    check(set_thread_pointer(block).is_ok(), 30);
}

fn worker(console: Option<CapId>) {
    let Some(console) = console else { exit(1) };

    let stacks = expect(memory_create(THREADS as u64 * STACK_PAGES), 3);
    check(map(stacks, STACKS, MAP_WRITE).is_ok(), 4);
    let tls = expect(memory_create(1), 5);
    check(map(tls, TLS, MAP_WRITE).is_ok(), 6);

    // Refusals: writing through a read-only copy, memory that would be
    // writable and executable, overlapping or kernel addresses, more than
    // the budget.
    let read_only = expect(cap_derive(stacks, Rights::READ, 0), 7);
    check(map(read_only, SPARE, MAP_WRITE) == Err(SysError::Denied), 8);
    check(
        map(stacks, SPARE, MAP_WRITE | MAP_EXECUTE) == Err(SysError::InvalidArgument),
        9,
    );
    check(map(stacks, STACKS, 0) == Err(SysError::InvalidArgument), 10);
    check(
        map(stacks, KERNEL_ADDRESS, 0) == Err(SysError::BadAddress),
        11,
    );
    check(memory_create(10_000) == Err(SysError::OutOfMemory), 12);
    // A mapping lives only as long as the capability it was made with.
    check(map(read_only, SPARE, 0).is_ok(), 13);
    check(cap_delete(read_only).is_ok(), 14);
    check(
        jarvis_user::unmap(SPARE) == Err(SysError::InvalidArgument),
        15,
    );

    claim_thread_block(0, 0xabc);
    for index in 1..=THREADS as u64 {
        let stack_top = STACKS + index * STACK_PAGES * PAGE;
        check(thread_create(thread_main, stack_top, index).is_ok(), 16);
    }
    // Let the threads reach the gate, then open it.
    for _ in 0..10 {
        yield_now();
    }
    GATE.store(1, Ordering::Release);
    check(futex_wake(GATE.as_ptr(), u64::MAX).is_ok(), 17);
    for running in &RUNNING {
        while running.load(Ordering::Acquire) != 0 {
            let _ = futex_wait(running.as_ptr(), 1);
        }
    }

    check(
        COUNTER.load(Ordering::Relaxed) == THREADS as u32 * INCREMENTS,
        18,
    );
    check(TLS_ERRORS.load(Ordering::Relaxed) == 0, 19);
    check(thread_word() == 0xabc, 20);
    check(
        println!(
            console,
            "{THREADS} threads joined, counter and thread pointers intact"
        )
        .is_ok(),
        21,
    );
    exit(42)
}

extern "C" fn thread_main(index: u64) -> ! {
    claim_thread_block(index, index);
    while GATE.load(Ordering::Acquire) == 0 {
        let _ = futex_wait(GATE.as_ptr(), 0);
    }
    for step in 0..INCREMENTS {
        COUNTER.fetch_add(1, Ordering::Relaxed);
        if step % 100 == 0 {
            yield_now();
        }
    }
    if thread_word() != index {
        TLS_ERRORS.fetch_add(1, Ordering::Relaxed);
    }
    thread_exit(RUNNING[index as usize - 1].as_ptr())
}

// ---- rtc: a userspace driver ----

const RTC_INDEX: u16 = 0x70;
const RTC_DATA: u16 = 0x71;
const RTC_INTERRUPTS: u32 = 8;

/// Drives the real-time clock's periodic interrupt through an interrupt
/// capability and a port range of two ports.
fn rtc(irq: Option<CapId>, ports: Option<CapId>) {
    let (Some(irq), Some(ports)) = (irq, ports) else {
        exit(1)
    };
    // Only the two ports granted are reachable.
    check(port_in(ports, 0x72, 1) == Err(SysError::Denied), 2);
    check(port_in(ports, RTC_DATA, 2) == Err(SysError::Denied), 3);

    // Register indices with bit 7 set keep non-maskable interrupts off
    // while the clock is reprogrammed.
    let read = |register: u32| {
        expect(port_out(ports, RTC_INDEX, 1, 0x80 | register), 4);
        expect(port_in(ports, RTC_DATA, 1), 5)
    };
    let write = |register: u32, value: u32| {
        expect(port_out(ports, RTC_INDEX, 1, 0x80 | register), 6);
        expect(port_out(ports, RTC_DATA, 1, value), 7);
    };
    // 16 interrupts a second: rate 12 divides 32768 Hz by 2^11.
    let rate = read(0x0a);
    write(0x0a, (rate & 0xf0) | 12);
    let control = read(0x0b);
    write(0x0b, control | 0x40);
    // Reading register C acknowledges an interrupt; the clock sends no more
    // until it is read.
    read(0x0c);
    for _ in 0..RTC_INTERRUPTS {
        expect(irq_wait(irq), 8);
        check(read(0x0c) & 0x40 != 0, 9);
    }
    write(0x0b, control & !0x40);
}

// ---- pipe writer: streaming through shared memory ----

/// Where the writer maps the pipe's memory.
const PIPE_AT: u64 = 0x4000_0000;

/// Streams `total` bytes of a known pattern through the pipe in `memory`,
/// then closes its end.
fn pipe_writer(memory: Option<CapId>, total: u64) {
    let Some(memory) = memory else { exit(1) };
    check(map(memory, PIPE_AT, MAP_WRITE).is_ok(), 2);
    // SAFETY: the memory is mapped here and holds a pipe the reader set up.
    let pipe = unsafe { jarvis_user::ipc::Pipe::attach(PIPE_AT as *mut u8, PAGE as usize) };
    let Some(pipe) = pipe else { exit(3) };
    let mut chunk = [0u8; 300];
    let mut sent = 0;
    while sent < total {
        let len = chunk.len().min((total - sent) as usize);
        for (i, byte) in chunk[..len].iter_mut().enumerate() {
            *byte = pipe_pattern(sent + i as u64);
        }
        check(pipe.write(&chunk[..len], &jarvis_user::Futex).is_ok(), 4);
        sent += len as u64;
    }
    pipe.close_write(&jarvis_user::Futex);
}

/// The byte at `position` in the stream the writer sends.
fn pipe_pattern(position: u64) -> u8 {
    (position * 31 % 253) as u8
}

// ---- fs client: a confined view of the file system ----

/// Holds a connect capability for one directory and a console. Works in
/// that directory and checks it can reach nothing outside it.
fn fs_client(home: Option<CapId>, console: Option<CapId>) {
    use jarvis_user::file::{
        CREATE, Error, File, FileError, READ_ACCESS, TRUNCATE_ON_OPEN, WRITE_ACCESS,
    };
    let (Some(home), Some(console)) = (home, console) else {
        exit(1)
    };
    let home = File::from_cap(home);
    let mut buffer = expect(jarvis_user::MessageBuffer::install(MESSAGE_BUFFER), 2);
    let flags = CREATE | TRUNCATE_ON_OPEN | WRITE_ACCESS;
    let note = expect_file(home.open(&mut buffer, "note", flags, 0o644), 3);
    check(
        note.write(&mut buffer, b"written by a confined child")
            .is_ok(),
        4,
    );
    note.close();
    check(home.mkdir(&mut buffer, "docs", 0o755).is_ok(), 6);
    // What lies outside the shared directory cannot be named.
    let not_found = Err(Error::File(FileError::NotFound));
    check(
        home.open(&mut buffer, "etc/greeting", READ_ACCESS, 0) == not_found,
        7,
    );
    check(
        home.open(&mut buffer, "/etc/greeting", READ_ACCESS, 0) == not_found,
        8,
    );
    check(
        home.open(&mut buffer, "../etc/greeting", READ_ACCESS, 0)
            == Err(Error::File(FileError::InvalidPath)),
        9,
    );
    check(
        println!(console, "wrote a note in the only directory it can see").is_ok(),
        10,
    );
}

fn expect_file<T>(result: Result<T, jarvis_user::file::Error>, code: u64) -> T {
    result.unwrap_or_else(|_| exit(code))
}

/// Writes `total` bytes of a pattern into a pipe, then exits; the reader
/// sees the end of the data once this process is gone.
fn pipe_client(writer: Option<CapId>, total: u64) {
    let Some(writer) = writer else { exit(1) };
    let writer = jarvis_user::file::File::from_cap(writer);
    let mut buffer = expect(jarvis_user::MessageBuffer::install(MESSAGE_BUFFER), 2);
    let mut chunk = [0u8; 3000];
    let mut written = 0u64;
    while written < total {
        let n = (total - written).min(chunk.len() as u64) as usize;
        for (i, byte) in chunk[..n].iter_mut().enumerate() {
            *byte = (((written + i as u64) * 13) % 256) as u8;
        }
        check(writer.write(&mut buffer, &chunk[..n]).is_ok(), 3);
        written += n as u64;
    }
}

// ---- messenger and blocker: data in messages, saved replies, kill ----

/// Where these roles keep their message buffer.
const MESSAGE_BUFFER: u64 = 0x5000_0000;
/// Requests init answers in its message check.
mod message_op {
    /// Init replies with the data reversed.
    pub const ECHO: u64 = 1;
    /// Init answers later, from a saved reply.
    pub const LATER: u64 = 2;
}

/// Sends data to init, gets it back reversed, then a full page in a
/// saved reply. Exits without cleaning up: init must learn its badge is
/// gone.
fn messenger(endpoint: Option<CapId>) {
    let Some(endpoint) = endpoint else { exit(1) };
    let mut buffer = expect(jarvis_user::MessageBuffer::install(MESSAGE_BUFFER), 2);
    let text = b"hello, jarvis";
    let length = expect(buffer.put(text), 3);
    let answer = expect(
        buffer.call(endpoint, [message_op::ECHO, 0, 0, 0], None, length),
        4,
    );
    check(answer.length == text.len(), 5);
    let mut reversed = *text;
    reversed.reverse();
    check(buffer.data()[..answer.length] == reversed, 6);

    let answer = expect(
        buffer.call(endpoint, [message_op::LATER, 0, 0, 0], None, 0),
        7,
    );
    check(answer.words[0] == 99, 8);
    check(answer.length == syscall::MESSAGE_DATA_MAX, 9);
    let pattern = |i: usize| (i * 7 % 251) as u8;
    check(
        buffer
            .data()
            .iter()
            .enumerate()
            .all(|(i, &byte)| byte == pattern(i)),
        10,
    );
}

/// Calls init and waits for an answer that never comes: init kills it.
fn blocker(endpoint: Option<CapId>) {
    let Some(endpoint) = endpoint else { exit(1) };
    let _ = call_endpoint(endpoint, [message_op::LATER, 0, 0, 0], None);
    exit(2)
}

// ---- started by the process manager ----

/// Runs as a Unix process: fetches arguments and files from the process
/// manager, then does what the first argument says.
fn unix_process(manager: Option<CapId>) -> ! {
    use jarvis_user::file::{File, READ_ACCESS};
    use jarvis_user::process::{Manager, SLOT_ROOT};
    let Some(manager) = manager else { exit(80) };
    let manager = Manager::from_cap(manager);
    let mut buffer = expect(jarvis_user::MessageBuffer::install(MESSAGE_BUFFER), 81);
    let mut block = [0u8; 4096];
    let length = manager
        .startup_block(&mut buffer, &mut block)
        .unwrap_or_else(|_| exit(82));
    let Some(parsed) = jarvis_proto::process::Block::parse(&block[..length]) else {
        exit(83)
    };
    let mut args: [&[u8]; 4] = [b""; 4];
    for (slot, arg) in args.iter_mut().zip(parsed.arguments()) {
        *slot = arg;
    }
    let mut files = [(0u64, None); 8];
    for (index, slot) in files.iter_mut().enumerate() {
        match manager.startup_file(&mut buffer, index as u64) {
            Ok(Some((number, cap))) => *slot = (number, Some(cap)),
            Ok(None) => break,
            Err(_) => exit(84),
        }
    }
    check(manager.startup_done(&mut buffer).is_ok(), 85);
    let _ = set_name("unix-demo");
    let file = |wanted: u64| {
        files
            .iter()
            .find(|(number, cap)| *number == wanted && cap.is_some())
            .and_then(|(_, cap)| *cap)
            .map(File::from_cap)
    };
    let number = |text: &[u8]| {
        text.iter()
            .fold(0u64, |n, &digit| n * 10 + (digit - b'0') as u64)
    };
    match args[1] {
        b"exit" => exit(number(args[2])),
        b"exec" => {
            let Some(root) = file(SLOT_ROOT) else {
                exit(86)
            };
            let program = root
                .open(&mut buffer, "bin/jarvis-demo", READ_ACCESS, 0)
                .unwrap_or_else(|_| exit(87));
            manager.exec(&mut buffer, program, &["demo", "exit", "5"], &[], "/", &[]);
            exit(88)
        }
        b"write" => {
            let Some(out) = file(1) else { exit(89) };
            check(
                out.write(&mut buffer, b"hello through an inherited pipe")
                    .is_ok(),
                90,
            );
            exit(0)
        }
        b"sleep" => {
            let never = AtomicU32::new(0);
            loop {
                let _ = futex_wait(never.as_ptr(), 0);
            }
        }
        _ => exit(91),
    }
}

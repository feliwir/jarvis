//! Test program for the kernel's boot scenario (`crates/kernel/src/demo.rs`).
//!
//! The kernel starts this program once per role. Each role checks what it
//! observes and exits with 0, or with the number of the check that failed.
#![no_std]
#![no_main]

use core::hint::black_box;

use jarvis_user::{
    CapId, Rights, SysError, debug_write, exit, println, raw_syscall, recv, send, syscall,
};

const CLIENT_BADGE: u64 = 7;
const FIRST: [u64; 4] = [1, 2, 3, 4];
const SECOND: [u64; 4] = [5, 6, 7, 8];
/// An address inside the kernel image.
const KERNEL_ADDRESS: u64 = 0xffff_ffff_8000_0000;

/// Exits with `code` unless `condition` holds.
fn check(condition: bool, code: u64) {
    if !condition {
        exit(code);
    }
}

#[unsafe(no_mangle)]
extern "C" fn _start(role: u64, first_cap: u64, second_cap: u64) -> ! {
    match role {
        0 => client(CapId::from_raw(first_cap), CapId::from_raw(second_cap)),
        1 => server(CapId::from_raw(first_cap)),
        2 => spinner(),
        _ => intruder(),
    }
    exit(0)
}

/// Holds a send-only endpoint and a console it may pass on.
fn client(endpoint: Option<CapId>, console: Option<CapId>) {
    let (Some(endpoint), Some(console)) = (endpoint, console) else {
        exit(1)
    };
    check(println!(console, "sending two messages").is_ok(), 2);

    // The kernel must refuse pointers into its own memory or into nothing.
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

    // The endpoint is send-only.
    check(recv(endpoint).err() == Some(SysError::Denied), 5);
    // Passing on a capability cannot add rights: the console is not readable.
    let too_much = Rights::WRITE | Rights::READ;
    check(
        send(endpoint, FIRST, Some((console, too_much))) == Err(SysError::Denied),
        6,
    );
    // An endpoint is not a console.
    check(debug_write(endpoint, "x") == Err(SysError::WrongKind), 7);

    // Pass the console on write-only, so the server cannot hand it further.
    check(
        send(endpoint, FIRST, Some((console, Rights::WRITE))).is_ok(),
        8,
    );
    check(send(endpoint, SECOND, None).is_ok(), 9);
    check(println!(console, "both messages were received").is_ok(), 10);
}

/// Holds a receive-only endpoint and nothing else.
fn server(endpoint: Option<CapId>) {
    let Some(endpoint) = endpoint else { exit(1) };
    // Without a console capability there is no way to print: guessing
    // handles does not work.
    for guess in 0..8 {
        let forged = CapId {
            index: guess,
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
    check(send(endpoint, FIRST, None) == Err(SysError::Denied), 3);

    let Ok(first) = recv(endpoint) else { exit(4) };
    check(first.badge == CLIENT_BADGE && first.words == FIRST, 5);
    let Some(console) = first.cap else { exit(6) };
    check(
        println!(
            console,
            "got {:?} from badge {}, and a console", first.words, first.badge
        )
        .is_ok(),
        7,
    );

    // The console arrived without the grant right.
    check(
        send(endpoint, FIRST, Some((console, Rights::WRITE))) == Err(SysError::Denied),
        8,
    );

    let Ok(second) = recv(endpoint) else { exit(9) };
    check(
        second.badge == CLIENT_BADGE && second.words == SECOND && second.cap.is_none(),
        10,
    );
    check(println!(console, "got {:?}", second.words).is_ok(), 11);
}

/// Computes without ever calling the kernel. The others only get to run
/// alongside it if the kernel takes the CPU away.
fn spinner() {
    let mut sum = 0u64;
    for i in 0..100_000_000u64 {
        sum = black_box(sum.wrapping_add(i));
    }
    check(sum == 4_999_999_950_000_000, 2);
}

/// Tries to read kernel memory. The kernel should stop it right there.
fn intruder() {
    // SAFETY: deliberately not; the read must fault.
    let stolen = unsafe { (KERNEL_ADDRESS as *const u8).read_volatile() };
    black_box(stolen);
    exit(2)
}

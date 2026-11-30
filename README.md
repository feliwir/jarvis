# Jarvis

An operating system in Rust: a capability-based microkernel with an AI daemon
as a first-class part of the system.

Status: milestone 3. The kernel boots on x86_64 and provides what real
userspace needs: processes that start other processes, threads with their
own floating-point state and thread pointers, futexes, shared memory,
call/reply messaging, capability revocation that reaches every copy, and
interrupts and I/O ports for userspace drivers. Every boot runs a scenario
that exercises this and checks the result. There are no servers, no
filesystem and no AI code yet.

## Design in brief

- **Microkernel.** The kernel handles address spaces, threads, IPC,
  capabilities and the audit stream. Everything else, drivers included, runs
  in userspace.
- **Capabilities.** A process can only reach a kernel object through a
  capability it holds. Capabilities are copied with equal or fewer rights,
  and revoking one removes every copy made from it, in every process, along
  with any memory mapped through those copies.
- **Resource budgets.** Each process has a memory budget, handed down from
  the process that started it and returned when it ends, so no process can
  exhaust memory for the others.
- **Audit stream.** The kernel records every security-relevant operation
  itself, so processes cannot opt out or forge records. The AI daemon is the
  process holding the capability to read that stream; it observes and
  proposes, and acts only through capabilities the user granted it.
- **Unix compatibility** is source-level: programs are recompiled for Jarvis
  against a POSIX layer (a port of relibc plus userspace servers) that maps
  files, pipes and processes onto capabilities. A process sees only the file
  namespace it was handed. Linux binaries are not supported.
- **Apps** come in two forms. Native processes run system services and Unix
  programs such as the uutils coreutils. WebAssembly components run untrusted
  apps, including ones the AI daemon generates on the device, each started
  with exactly the capabilities the user approved.
- **Graphics are optional.** The display server is an ordinary userspace
  server and nothing depends on it, so the system runs headless. The AI
  daemon's user channel is a protocol with a text frontend and, later, a
  graphical one.

## Layout

| Path | Contents |
|------|----------|
| `crates/abi` | Types shared by kernel and userspace |
| `crates/kcore` | Hardware-independent kernel logic, unit-tested on the host |
| `crates/kernel` | The kernel binary; `src/arch/<name>` holds per-architecture code |
| `crates/user` | Runtime for native userspace programs: system calls, panic handling |
| `crates/demo` | Test program the kernel runs at boot, in several roles |
| `tools/run-x86.sh` | Boots a kernel image in QEMU via Limine and UEFI |

## Build and run

Needs the Rust toolchain from `rust-toolchain.toml` (installed automatically by
rustup), `git`, and for running:

```
sudo apt install qemu-system-x86 ovmf
```

| Command | Does |
|---------|------|
| `cargo test` | Host unit tests for `abi` and `kcore` |
| `cargo build-x86` | Builds the kernel and the test program for `x86_64-unknown-none` |
| `cargo lint-x86` | Runs clippy on both |
| `cargo run-x86` | Boots them in QEMU; exits 0 if every check passes |

The first run downloads a pinned Limine bootloader release into `target/`.

## What a boot checks

The kernel starts `jarvis-demo` seven times in different roles and verifies
the outcome when nothing is left to run:

- **client** calls **server** over an endpoint. It lends the server a
  console, then revokes it; the server's next attempt to print must fail.
  Both also try things they hold no right for (guessed handles, the wrong
  direction on the endpoint, adding rights or changing a badge when copying a
  capability, pointers into kernel memory) and must be refused.
- **spinner-a** and **spinner-b** compute without calling the kernel, each
  with its own values in vector registers. Both finish only if the timer
  preempts them, and both fail if the kernel mixes up their floating-point
  state.
- **intruder** reads kernel memory and must be stopped without affecting
  anything else.
- **launcher** starts copies of the program: a **worker** that runs three
  threads with futexes, thread pointers and shared memory; one that crashes;
  and two that only fit in its budget if the earlier ones' budgets came back.
  Spawns with too much budget, a bad image or extra rights must be refused.
- **rtc** is a userspace driver for the real-time clock: it programs it
  through two granted I/O ports and waits for eight of its interrupts. Ports
  outside its grant must be refused. While it waits, the CPU must idle.
- Every start, exit, fault, message, capability copy, revocation and refusal
  must appear in the audit stream, and every frame must be returned.

## Known limits

- One CPU, with the legacy timer and interrupt controller. Interrupts reach
  drivers only through the legacy controller's lines.
- System calls use a software interrupt rather than `syscall`/`sysret`.
  Only SSE state is saved; AVX stays disabled.
- Page tables are not charged to a process's budget; the number of mappings
  per process is capped instead.
- Drivers reach device registers only through I/O-port system calls; mapping
  device memory is not possible yet.
- The kernel ends the run when no thread can continue and no driver is
  waiting for an interrupt, which suits the boot checks but not a real
  system.

## Roadmap

| # | Milestone |
|---|-----------|
| 0 | Kernel foundation: boot, console, capabilities, audit ring (done) |
| 1 | Memory and traps: frame allocator, paging, heap, exceptions, timer (done) |
| 2 | Tasks and IPC: userspace, scheduler, syscalls, capability transfer (done) |
| 3 | Kernel for real userspace: system-wide revocation, call/reply IPC, memory objects, threads, floating-point state, interrupts to userspace, spawn (done) |
| 4 | Core servers: init, process manager, console/TTY, in-memory filesystem, pipes, virtio block |
| 5 | POSIX layer: relibc port, Rust `std` target, a shell, a first subset of uutils coreutils |
| 6 | Networking and a WebAssembly runtime with WASI |
| 7 | AI daemon with a text frontend: audit consumer, model providers, data policy |
| 8 | Just-in-time apps: generate, review, approve, launch |
| 9 | Graphics: display server, input, UI toolkit, graphical AI frontend |
| 10 | aarch64 and riscv64, real hardware |

The kernel builds on stable Rust. From milestone 5, userspace programs that
use `std` need a nightly toolchain, because `std` has to be built for the
Jarvis target.

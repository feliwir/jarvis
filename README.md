# Jarvis

An operating system in Rust: a capability-based microkernel with an AI daemon
as a first-class part of the system.

Status: milestone 2. The kernel boots on x86_64, loads a program into
isolated user-mode tasks, schedules them preemptively, and lets them talk
through capability-checked system calls and message passing. Every boot runs
a scenario that exercises this and checks the result. There are no drivers,
no filesystem and no AI code yet.

## Design in brief

- **Microkernel.** The kernel handles address spaces, threads, IPC,
  capabilities and the audit stream. Everything else runs in userspace.
- **Capabilities.** A task can only reach a kernel object through a capability
  it holds. Capabilities are derived with equal or fewer rights, and revoking
  one revokes everything derived from it.
- **Audit stream.** The kernel records every security-relevant operation
  itself, so tasks cannot opt out or forge records. The AI daemon is the task
  holding the capability to read that stream; it observes and proposes, and
  acts only through capabilities the user granted it.
- **Apps** are WebAssembly components, including ones the AI daemon generates
  on the device, each started with exactly the capabilities the user approved.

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

The kernel starts `jarvis-demo` four times and verifies the outcome when all
have finished:

- **client** and **server** exchange two messages over an endpoint. The
  server starts without a console and can only print after the client passes
  it one, reduced to write-only.
- Both try things they hold no right for (guessed handles, the wrong
  direction on the endpoint, adding rights while passing a capability on,
  pointers into kernel memory) and must be refused.
- **spinner** computes without ever calling the kernel, so the others only
  finish if the timer preempts it.
- **intruder** reads kernel memory and must be stopped without affecting
  anything else.
- Every refusal, message, capability transfer, start and exit must appear in
  the audit stream, and all memory of exited tasks must be returned.

## Known limits

- A capability passed to another task is an independent copy: revoking the
  original does not yet revoke it.
- System calls use a software interrupt, and the kernel saves no
  floating-point state; userspace is built without it.
- One CPU, legacy timer and interrupt controller.
- Nothing wakes a waiting task except another task, so the kernel ends the
  run when no task can continue.

## Roadmap

| # | Milestone |
|---|-----------|
| 0 | Kernel foundation: boot, console, capabilities, audit ring (done) |
| 1 | Memory and traps: frame allocator, paging, heap, exceptions, timer (done) |
| 2 | Tasks and IPC: userspace, scheduler, syscalls, capability transfer (done) |
| 3 | Core servers: init, process manager, virtio drivers, filesystem |
| 4 | WebAssembly runtime with capability-mapped imports |
| 5 | AI daemon: audit consumer, model providers, data policy, user channel |
| 6 | Just-in-time apps: generate, review, approve, launch |
| 7 | aarch64 and riscv64, real hardware |

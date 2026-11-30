# Jarvis

An operating system in Rust: a capability-based microkernel with an AI daemon
as a first-class part of the system.

Status: milestone 4. The kernel boots on x86_64 and starts one process,
init, which brings up the first system servers: a file system and a
terminal. Programs run as isolated processes with threads, shared memory and
pipes, talk to servers through capability-checked messages, and can be
started from files. Every boot runs a set of checks from init and powers off
with the result. There is no POSIX layer and no AI code yet.

## Design in brief

- **Microkernel.** The kernel handles address spaces, threads, IPC,
  capabilities and the audit stream. Everything else, drivers and servers
  included, runs in userspace.
- **Capabilities.** A process can only reach a kernel object through a
  capability it holds. Capabilities are copied with equal or fewer rights,
  and revoking one removes every copy made from it, in every process, along
  with any memory mapped through those copies.
- **Init holds the keys.** The kernel starts only init and hands it every
  capability the system starts with: the console, the audit stream, all I/O
  ports the kernel does not use, interrupt control, and the boot programs.
  Init passes on narrower pieces of these, such as one interrupt line or a
  few ports for a driver. When init exits, the system shuts down.
- **Resource budgets.** Each process has a memory budget, handed down from
  the process that started it and returned when it ends, so no process can
  exhaust memory for the others.
- **Audit stream.** The kernel records every security-relevant operation
  itself, so processes cannot opt out or forge records. The AI daemon will be
  the process holding the capability to read that stream; it observes and
  proposes, and acts only through capabilities the user granted it.
- **Talking to servers.** Requests are synchronous calls on an endpoint,
  with a page of memory shared per session for paths and data. Streams use
  queues in shared memory instead, so data flows without entering the kernel
  until one side has to wait. Pipes work this way already; device queues
  will too.
- **Confined file system views.** A file system session sees only the
  directory it was connected to. A process can hand a child a connect
  capability for a subdirectory, and the child cannot name anything outside
  it.
- **Unix compatibility** is source-level: programs are recompiled for Jarvis
  against a POSIX layer (a port of relibc plus userspace servers) that maps
  files, pipes and processes onto capabilities. Linux binaries are not
  supported.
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
| `crates/abi` | Types shared by kernel and userspace: system calls, boot table, information page |
| `crates/kcore` | Hardware-independent kernel logic: capability store, allocators, ELF parsing |
| `crates/kernel` | The kernel binary; `src/arch/<name>` holds per-architecture code |
| `crates/ipc` | Queues and pipes in shared memory |
| `crates/tmpfs` | The in-memory file system tree |
| `crates/tty` | The terminal line discipline |
| `crates/proto` | Protocols of the system servers |
| `crates/user` | Runtime for userspace programs: system calls, heap, server clients |
| `crates/init` | The first process; for now it runs the boot checks |
| `crates/fs` | The file system server |
| `crates/console` | The terminal server |
| `crates/demo` | Test program init starts in many roles |
| `tools/run-x86.sh` | Builds the programs and boots everything in QEMU via Limine and UEFI |

The libraries without hardware or system-call dependencies (`abi`, `kcore`,
`ipc`, `tmpfs`, `tty`, `proto`) are tested on the host.

## Build and run

Needs the Rust toolchain from `rust-toolchain.toml` (installed automatically by
rustup), `git`, and for running:

```
sudo apt install qemu-system-x86 ovmf
```

| Command | Does |
|---------|------|
| `cargo test` | Host unit tests for the libraries |
| `cargo build-x86` | Builds the kernel and all programs for `x86_64-unknown-none` |
| `cargo lint-x86` | Runs clippy on them |
| `cargo run-x86` | Boots them in QEMU; exits 0 if every check passes |

The first run downloads a pinned Limine bootloader release into `target/`.

## What a boot checks

Init starts `jarvis-demo` in different roles, hands each only the
capabilities it needs, and verifies the outcome:

- **client** calls **server** over an endpoint. It lends the server a
  console, then revokes it; the server's next attempt to print must fail.
  Both also try things they hold no right for (guessed handles, the wrong
  direction on the endpoint, adding rights or changing a badge when copying a
  capability, pointers into kernel memory) and must be refused.
- **spinner-a** and **spinner-b** compute without calling the kernel, each
  with its own values in vector registers. Both finish only if the timer
  preempts them, and both fail if the kernel mixes up their floating-point
  state.
- **intruder** reads kernel memory, and **old-entry** tries the closed
  `int 0x80` gate; both must be stopped without affecting anything else.
- **launcher** starts copies of the program: a **worker** that runs three
  threads with futexes, thread pointers and shared memory; one that crashes;
  and two that only fit in its budget if the earlier ones' budgets came back.
  Spawns with too much budget, a bad image or extra rights must be refused.
- **rtc** is a userspace driver for the real-time clock: it programs it
  through two ports carved out of init's port range and waits for eight of
  its interrupts. Ports outside its grant, and the kernel's own ports, must
  be refused. While it waits, the CPU must idle.
- The audit stream must hold every start, exit, fault, message, capability
  copy, revocation and refusal, without gaps; a blocking read must wake on
  the next event. Every frame the roles used must come back.
- Notifications must combine the badges of different signallers, also
  across processes.
- A child streams 256 KiB to init through a 2 KiB pipe in shared memory.
- Init starts the **file system server**, works with files and directories,
  transfers data larger than the shared page, and gives a child a view of
  `/home` only; the child must not reach anything else. Init then copies the
  boot programs into `/bin` and starts one from there.
- Init starts the **terminal server** and writes through it.

Typed input needs a person, so it is not part of the boot checks; the line
editing itself is tested on the host.

## Known limits

- One CPU, with the legacy timer and interrupt controller.
- System calls enter through `syscall` but return through `iretq`. Only SSE
  state is saved; AVX stays disabled.
- Page tables are not charged to a process's budget; the number of mappings
  per process is capped instead.
- Drivers reach device registers only through I/O-port system calls; mapping
  device memory and DMA are not possible yet.
- Servers are not told when a client process ends, so its session stays
  until the client disconnects.
- The file system server keeps serving when a request needs more memory than
  it has left, but its tree itself can still run out of memory.
- The kernel ends the run when no thread can continue and nothing is waiting
  for an interrupt or input, which suits the boot checks but not a real
  system.

## Roadmap

| # | Milestone |
|---|-----------|
| 0 | Kernel foundation: boot, console, capabilities, audit ring (done) |
| 1 | Memory and traps: frame allocator, paging, heap, exceptions, timer (done) |
| 2 | Tasks and IPC: userspace, scheduler, syscalls, capability transfer (done) |
| 3 | Kernel for real userspace: system-wide revocation, call/reply IPC, memory objects, threads, floating-point state, interrupts to userspace, spawn (done) |
| 4 | Core servers: init, syscall entry, information page, notifications, shared-memory queues and pipes, file system, terminal, programs from files (done) |
| 5 | POSIX layer: process manager, relibc port, Rust `std` target, a shell, a first subset of uutils coreutils |
| 6 | Devices and networking: PCI, DMA, virtio block and network, a WebAssembly runtime with WASI |
| 7 | AI daemon with a text frontend: audit consumer, model providers, data policy |
| 8 | Just-in-time apps: generate, review, approve, launch |
| 9 | Graphics: display server, input, UI toolkit, graphical AI frontend |
| 10 | aarch64 and riscv64, real hardware |

The process manager moved to milestone 5 because its interface follows from
what the POSIX layer needs. Virtio block moved to milestone 6, next to
virtio networking, since both need DMA and PCI and nothing before then needs
a disk.

The kernel builds on stable Rust. From milestone 5, userspace programs that
use `std` need a nightly toolchain, because `std` has to be built for the
Jarvis target.

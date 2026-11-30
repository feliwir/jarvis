# Jarvis

An operating system in Rust: a capability-based microkernel with an AI daemon
as a first-class part of the system.

Status: milestone 1. The kernel boots on x86_64, manages physical memory and
its own heap, handles CPU exceptions, and runs a periodic timer interrupt. On
every boot it runs a self-check of all of that and powers off. There is no
userspace and no AI code yet.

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
| `cargo build-x86` | Builds the kernel for `x86_64-unknown-none` |
| `cargo run-x86` | Boots it in QEMU; exits 0 if the kernel self-check passes |

The first run downloads a pinned Limine bootloader release into `target/`.

## Roadmap

| # | Milestone |
|---|-----------|
| 0 | Kernel foundation: boot, console, capabilities, audit ring (done) |
| 1 | Memory and traps: frame allocator, paging, heap, exceptions, timer (done) |
| 2 | Tasks and IPC: userspace, scheduler, syscalls, capability transfer |
| 3 | Core servers: init, process manager, virtio drivers, filesystem |
| 4 | WebAssembly runtime with capability-mapped imports |
| 5 | AI daemon: audit consumer, model providers, data policy, user channel |
| 6 | Just-in-time apps: generate, review, approve, launch |
| 7 | aarch64 and riscv64, real hardware |

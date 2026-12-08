# Jarvis

An operating system in Rust: a capability-based microkernel with an AI daemon
as a first-class part of the system.

Status: milestone 5. The kernel boots on x86_64 and starts one process,
init, which brings up the system servers: a file system, a terminal, pipes
and a process manager. On top of them runs a Unix layer: relibc, the C
library of Redox OS, ported to Jarvis, so Rust programs using `std` run
unchanged, among them a shell and a set of the uutils coreutils. Every boot
runs a set of checks; started from a terminal, it then leaves you at a
shell prompt. There is no AI code yet.

## Design in brief

- **Microkernel.** The kernel handles address spaces, threads, IPC,
  capabilities and the audit stream. Everything else, drivers and servers
  included, runs in userspace. So does loading programs: the kernel makes
  an empty process, hands out memory for it and starts it, and the
  runtime library decides what goes where from the program's image. Only
  init is loaded by the kernel.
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
  exhaust memory for the others. What the kernel keeps on a process's
  behalf comes out of the same budget: its page tables, its threads, and
  the records behind its mappings, memory objects and endpoints. Unix programs start with 64 MiB and ask
  the process manager for more when they run out; it gives up to a limit
  per process.
- **Audit stream.** The kernel records every security-relevant operation
  itself, so processes cannot opt out or forge records. The AI daemon will be
  the process holding the capability to read that stream; it observes and
  proposes, and acts only through capabilities the user granted it.
- **Several processors.** Threads run on up to 16 processors at once.
  System calls that work on capabilities, memory or messages hold one
  system lock, as in seL4: that work is short, and the code stays as simple
  to reason about as on one processor. Scheduling has locks of its own,
  per thread, per processor and per group of futexes, so the calls
  parallel programs make most (waiting on and waking a futex, yielding,
  sleeping) do not take the system lock and rarely wait for each other.
  Each processor has a run queue. A thread woken by a message runs on the
  processor that sent it, as the sender usually waits for the answer next;
  one woken by a futex goes to an idle processor, which is woken by an
  interrupt (one per cluster of processors, not per processor). An idle
  processor takes waiting threads from the others. Processors ask each
  other to flush translations before memory is unmapped, and to leave an
  address space before it is freed. Yielding with nothing else to run
  never enters the kernel: the information page says when that is so.
- **Talking to servers.** Requests are synchronous calls on an endpoint;
  a message carries four words, optionally a capability, and up to a page
  of data that the kernel copies between the threads' message buffers. A
  server can keep a call and answer it later, which is how reads wait for
  input. Bulk streams between two processes can use queues in shared
  memory instead.
- **Files are capabilities.** Every open file, directory, pipe end and
  terminal is a capability badged for that one open file, and all servers
  speak the same file protocol. A file descriptor is such a capability;
  inheriting it means passing the capability. When the last copy is gone,
  the kernel tells the server, which closes the file: a pipe's reader sees
  the end once every writer has exited, crashed or not.
- **Mount points.** Any directory of the root file system can stand for
  a directory of another server. A path that crosses one is answered with
  a redirect to the mounted directory and the rest of the path, which the
  C library and the runtime follow. Every ext2 disk gets a driver and a
  file system server of its own and appears at `/mnt/<label>`.
- **Read-only directories.** A directory opened read-only lets nothing in
  or below it change, not even through what is opened from it or across a
  mount point. The assistant and its skills get such a view of the whole
  tree: they can read every file and change none.
- **Large reads and writes** go through a 256 KiB buffer the file server
  lends the open file, instead of a message per 4 KiB. The server owns the
  buffer, so a client cannot pull it away while the server copies.
- **Drivers in userspace.** A driver gets a device's registers as a memory
  object and the physical addresses of its own memory for DMA, both
  through a device authority that only init holds and hands on.
- **Code is a permission.** Only a process given the code permission at
  creation can map memory executable or make it so (`PROTECT`); it gets
  it only from a process that has it. Init has it and hands it to the
  process manager, which gives it on to Unix programs unless told not to
  (`NO_CODE`). A page is never writable and executable at once, and a
  memory object never writable through one mapping while executable
  through another. Making written memory executable (a dynamic linker or
  a compiler at run time) is audited. `mmap` and `mprotect` map to this.
- **Confined file system views.** An open directory reaches only what is
  below it, so a process given a directory cannot name anything outside it.
  The C library resolves `..` itself before asking.
- **Unix compatibility** is source-level. relibc, the C library of Redox
  OS, has a Jarvis platform layer (`recipes/relibc`): descriptors are file
  capabilities, processes are started through the process manager, memory
  comes from memory objects. It keeps Redox's C ABI, so Rust's prebuilt
  `std` for `x86_64-unknown-redox` links against it as it is, and Rust
  programs build for Jarvis with stable Rust. Programs link statically or
  dynamically: relibc's `libc.so` is also the dynamic linker
  (`/lib/ld64.so.1`), as upstream builds it, so a process has one copy of
  the C library. There is no real `fork`; it
  works for the pattern programs use it for, fork then exec, by running the
  child's branch in the parent until the exec. Linux binaries are not
  supported.
- **Apps** come in two forms. Native processes run system services and Unix
  programs such as the uutils coreutils. WebAssembly components run untrusted
  apps, including ones the AI daemon generates on the device, each started
  with exactly the capabilities the user approved.
- **The AI daemon** (`jarvisd`) keeps a local model loaded and answers
  questions over IPC; `jarvis QUESTION` asks it from the shell, and
  follow-up questions from the same shell continue the conversation
  (`jarvis --new` starts over). What it knows about the system it learns
  by calling tools. Tools come from **skills**: separate processes, each
  holding only the capabilities its tools need, which init starts and
  registers with the daemon through a capability only init holds.
  `skill-system` lists programs and reports memory and uptime;
  `skill-files` lists and reads files on the data disk, which is all it
  can reach; `skill-programs` finds the installed programs, opens them
  in windows, and runs command-line programs (`run_program`: one program
  with its arguments, no shell; it can read files and use the network
  but change nothing, and is stopped after 30 seconds); `skill-manuals`
  searches and reads the manual pages, rendered by mandoc as Markdown. Nothing lists the programs: each describes itself in
  the `[app]` section of its recipe, installed as `/share/apps/<name>.toml`,
  and the desktop opens only described programs that open a window or run
  in a terminal: when the assistant asks, or from the desktop's menu (the
  button in the top bar, or the Super key), which finds programs by name,
  keyword and description as you type. A program can also declare tools
  in its `[app.tools.*]`, which `skill-programs` offers the assistant as
  tools of their own: `weather_forecast` runs `weather --report` for a
  place and answers with what it prints. A tool that names an action to
  `show` brings the program itself into the assistant's window: the
  answer shows Weather live, in a compact view, on a Wayland server of
  the window's own (`ui::host`); "Open in Weather" moves that same
  program onto the desktop as an ordinary window (the toolkit reconnects
  to the desktop when told to, through `jarvis_embedding_v1`). The daemon itself offers a summary of the audit stream it
  follows. Conversations stay in memory; nothing is stored, and nothing
  leaves the machine.
- **Graphics are optional.** The display server is an ordinary userspace
  server and nothing depends on it, so the system runs headless. The AI
  daemon's user channel is a protocol with a text frontend and, later, a
  graphical one.

## Layout

The folders follow the architecture: the kernel, the libraries everything
builds on, the system servers that run in userspace, the drivers, and the
programs on top.

| Path | Contents |
|------|----------|
| **`crates/kernel/`** | **The microkernel** |
| `crates/kernel/kernel` | The kernel binary; `src/arch/<name>` holds per-architecture code |
| `crates/kernel/kcore` | Hardware-independent kernel logic: capability store, allocators, audit ring |
| **`crates/lib/`** | **Libraries shared by kernel, servers and programs** |
| `crates/lib/abi` | What kernel and userspace share: system calls, boot table, information page, the ELF parser |
| `crates/lib/proto` | Protocols of the system servers |
| `crates/lib/user` | Runtime for userspace programs: system calls, the program loader, heap, server clients |
| `crates/lib/ipc` | Queues and pipes in shared memory |
| `crates/lib/tmpfs` | The in-memory file system tree |
| `crates/lib/tty` | The terminal line discipline, and pseudo-terminals' state |
| `crates/lib/ext2` | The ext2 file system, over any byte-addressed device |
| **`crates/servers/`** | **System servers, each a userspace process** |
| `crates/servers/init` | The first process: starts the servers and runs the boot checks |
| `crates/servers/procmgr` | The process manager: Unix processes, users, exits and signals |
| `crates/servers/fs` | The file system server: the root tree, mount points |
| `crates/servers/ext2fs` | The ext2 file system server |
| `crates/servers/console` | The terminal server |
| `crates/servers/pipe` | Pipes, pseudo-terminals, the null device and random bytes |
| `crates/servers/net` | The network server: TCP/IP (smoltcp) with DHCP, TCP and UDP sockets as files |
| `crates/servers/local` | The local socket server: Unix domain stream sockets, with descriptors passed along |
| **`crates/drivers/`** | **Device drivers, in userspace** |
| `crates/drivers/pci` | PCI configuration space: devices, BARs, capabilities |
| `crates/drivers/virtio` | Modern virtio over PCI: device setup and virtqueues, shared by the virtio drivers |
| `crates/drivers/virtio-blk` | The virtio block driver: a disk as a file |
| `crates/drivers/virtio-net` | The virtio network driver: Ethernet frames in and out (a library of the network server) |
| `crates/drivers/virtio-input` | The virtio input driver: keyboards and pointers as files of evdev events |
| `crates/drivers/virtio-gpu` | The virtio GPU driver: the screen as a frame of memory shared with the display server, the pointer's picture, the host's Vulkan for programs (Venus), and frames the host's GPU drew shown as they are (blob scanout) |
| **`crates/tests/`** | |
| `crates/tests/demo` | Test program init starts in many roles |
| `recipes/relibc` | The Jarvis port of relibc: a patch and the platform layer, next to its recipe |
| **`apps/`** | **Unix programs in Rust, built with `std` against relibc (a workspace of their own)** |
| `apps/lib` | Libraries for programs, one per folder: `gfx`, drawing on the GPU (vello on wgpu) or the CPU (vello_cpu), with parley and bundled fonts; `ui`, the toolkit (declarative views, Wayland client; `ui::host` shows other programs live inside a window and moves them to the desktop as they are); `appinfo`, the programs' descriptions (from their recipes' `[app]`); `tensor`, the inference library (GGUF weights, a CPU backend whose SIMD kernels are chosen at run time); `models`, language models built on it (Llama, Qwen2, Qwen3); `llm`, the model library with conversations, on `models`; `native`, native calls for `std` programs |
| `apps/bin` | Programs, one per folder: `jarvisd`, the AI daemon; `jarvis`, its frontend; `skills`, the skill services; `infer`, one-off inference; `jsh`, the shell; `accounts` (`login`, `passwd`, `useradd`, `userdel`, `su`, `id`); `desktop`, the Wayland compositor and shell; `assistant`, the assistant in a window; `terminal`, a terminal emulator (alacritty_terminal); `calculator`, `clock`, `files`; `processes`, a process manager (the running programs, ending one); `weather`, the weather from Open-Meteo; `archives`, an archive manager (zip, 7z and tar with gzip, bzip2, xz or zstd: browse, extract, pack); `editor`, a text and hex editor for files of any size; `images`, an image viewer (EXIF orientation, folders, animations; turn, mirror, crop); `hello`, a test of `std`; `bench`, benchmarks; and the check programs the boot runs (`*-check`, `dynamic-rust`, `vulkan-rust`) |
| `fuzz` | Fuzz targets: the capability store (`kcore`) and the ELF parser (`abi`) |
| `recipes/` | One directory per package, with its `recipe.toml`: Jarvis's own programs and servers (pointing at their sources), programs and libraries from elsewhere (curl, rustls-ffi, zlib, coreutils, CA certificates), and the meta packages `base` and `desktop-session` |
| `images/` | Images: which packages a system boots with (`default`, `minimal`) |
| `tools/cook` | Builds packages from recipes and images from packages (see below) |
| `tools/run-x86.sh` | Has cook build the image, then boots it with the kernel in QEMU via Limine and UEFI |
| `tools/build-relibc.sh` | Fetches relibc at a pinned commit and builds it for Jarvis, with its C headers (needs `cbindgen`) |
| `tools/jarvis-ld.sh` | Links a Rust program against relibc for Jarvis: statically, or dynamically when rustc asks for a PIE |
| `tools/jarvis-cc.sh` | A C compiler for Jarvis (clang with relibc's headers, position-independent code; linking statically, dynamically with `JARVIS_LINK=dynamic`, or a library with `-shared`): cook's C templates use it, and it works as `CC` for any C program (`--host=x86_64-unknown-redox`) |
| `tools/jarvis-c++.sh` | The C++ compiler for Jarvis: clang++ as `jarvis-cc.sh` sets up clang, with LLVM's libc++, libc++abi and libunwind (`recipes/llvm-runtimes`); programs link them statically, or with `JARVIS_LINK=dynamic` against `libc++.so.1` |
| `tools/cook/jarvis-meson.ini` | Meson's cross file for Jarvis (with `jarvis-meson-native.ini` for what runs on the build machine) |
| `tools/test-tls` | The host side of the TLS check: a test-only certificate and a server QEMU starts per connection |
| `tools/fetch-model.sh` | Downloads the pinned language models into `disk/models`: Qwen3-4B-Instruct-2507 and Qwen2.5-1.5B-Instruct for the assistant, SmolLM2-135M for quick tests |
| `tools/make-samples.sh` | Makes sample files of common formats (pictures, a PDF, texts, sound, video, archives) in `disk/samples`, for `/mnt/data/samples` |

The libraries without hardware or system-call dependencies (`abi`, `kcore`,
`ipc`, `tmpfs`, `tty`, `proto`) are tested on the host, and so is the
shell's parser (`cd apps && cargo test --target x86_64-unknown-linux-gnu`).

## Packages: recipes, cook and images

Everything on a Jarvis system besides the kernel is a package, built
from a recipe by `tools/cook` (in the spirit of Redox's cookbook, with
its own format):

- **A recipe** (`recipe.toml`) says where the source comes from (a
  tarball or single file with its SHA-256, a git commit, or a directory
  of this repository), how to build it (a template: `configure`, `cmake`,
  `make`, `cargo`, a `script`, or `none` for meta packages), what it
  needs to build (`[build] dependencies`: their headers and libraries are
  in its sysroot) and what it needs at run time (`[package]
  dependencies`: installed along with it). Programs with a window add an
  `[app]` description. All recipes are in `recipes/<name>/`; Jarvis's
  own name their sources with `[source] path`.
- **cook** resolves the dependencies (one version per recipe; cycles
  and missing recipes are errors), fetches and checks sources, builds in
  `target/cook/recipes/<name>` and stages the result in Jarvis's layout
  (`/bin`, `/lib`, `/include`, `/share`, `/etc`, and `/boot` for boot
  modules). It splits each package into what a system gets and the dev
  part (headers, static libraries, pkg-config) only builds see, and
  writes both as signed `pkgar` archives into `target/packages`. A
  recipe is built again only when it, its source, the packages in its
  sysroot or the toolchain changed; Jarvis's own programs always go
  through cargo, which knows what changed.
- **Manual pages** go onto the system in `/share/man`, except library
  pages (section 3), which are in the dev part. mandoc provides `man`,
  `apropos` and `whatis`; init builds the index (`makewhatis`) at boot.
  coreutils' pages are generated by uutils' `uudoc`, curl's from its
  Markdown sources, and those of Jarvis's own programs from their clap
  definitions: a cargo recipe's build script writes them to
  `$OUT_DIR/man`, and cook installs them.
- **An image** (`images/<name>.toml`) names packages; `cook image` adds
  their runtime dependencies and writes the boot modules and `root.tar`,
  which init unpacks into the root file system. `cargo run-x86` boots
  `images/default.toml`; `JARVIS_IMAGE=minimal` the base system only.

```
cd tools/cook
cargo run --release -- list               # the recipes
cargo run --release -- tree curl          # what curl needs
cargo run --release -- build curl         # build it (and rustls-ffi, zlib, ...)
cargo run --release -- image ../../images/default.toml ../../target/image/default
```

Jarvis's own programs are built with cargo's dev profile: their own
code lightly optimised and incremental, so a change rebuilds in
seconds, their dependencies (vello, tokenizers, ...) fully optimised.
`JARVIS_DIST=1` builds them with the release profile, link-time
optimised for distribution (smaller, minutes to build).

Programs link statically unless their recipe says `linking = "dynamic"`:
then C programs link against `libc.so` (cook passes `JARVIS_LINK` to the
compiler), Rust programs are built without `crt-static` in a target
directory of their own, and CMake builds may make shared libraries
(cook's toolchain file describes Jarvis to CMake as a Unix with ELF
shared libraries; libraries stay static unless a recipe asks). A
program linked dynamically needs the `relibc` package, which puts
`libc.so` into `/lib`. A package's runtime part has its shared
libraries and plugins; the `lib*.so` link a linker looks for goes into
the dev part.

How a program linked dynamically starts: the process manager reads the
program, sees its interpreter (`PT_INTERP`), opens it below the
program's root directory, and the loader places the program at
`0x1000_0000_0000` and the interpreter at `0x1800_0000_0000`, with a Unix
start stack (the program's path, the auxiliary vector). The dynamic
linker gets the program's root as the second start capability and
loads libraries from `/lib` (or a library's `RUNPATH`) below it; `dlopen`
works the same way. The kernel loads only init, which stays linked
statically. The boot checks run a C program (`dynamic-check`: its
library, constructors, thread-locals in threads, a plugin loaded with
`dlopen`) and a Rust one (`dynamic-rust`) linked so.

**C++.** The C++ library is LLVM's, the same version as the host's
clang (`recipes/llvm-runtimes`): libc++, with libc++abi for exceptions
and RTTI and libunwind to unwind. `libc++.so.1` holds all three; a
program linked statically takes their archives. A recipe that builds
C++ depends on `llvm-runtimes` and gets `tools/jarvis-c++.sh` as `CXX`
(and in cook's CMake and meson cross files). The patch makes Jarvis a
platform libc++ knows: POSIX threads, and the locale functions relibc
lacks over the ones it has (relibc knows the C locale and UTF-8). A
program linked statically finds its unwind tables through relibc's
`dl_iterate_phdr`, which reports the program itself when there is no
dynamic linker. The boot checks run `cxx-check`, linked both ways:
exceptions through destructors, across a shared library and out of
threads, RTTI, containers, `std::format`, streams and threads.

## Vulkan on the host's GPU

With `JARVIS_GPU=venus`, programs on Jarvis have a Vulkan driver: Mesa's
Venus (`recipes/mesa`), which encodes a program's Vulkan commands for the
host's renderer to run on the host's GPU.

- **The loader** is Khronos's (`recipes/vulkan-loader`,
  `libvulkan.so.1`): programs link against it, or load it at run time as
  wgpu does. It finds drivers through their manifests in
  `/share/vulkan/icd.d` and loads them with `dlopen`.
- **The driver** is `libvulkan_virtio.so`. Only this driver of Mesa is
  built, with Jarvis's patch: Jarvis as a system Mesa knows, and a
  renderer backend (`vn_renderer_jarvis.c`) that talks to the
  screen's driver instead of Linux's DRM. Building it needs `meson`,
  `ninja` and Python's `mako`, `yaml` and `packaging` modules on the host
  (missing modules are installed into the build directory with pip).
- **The screen's driver** (`jarvis-gpu`) carries it: every program
  init starts gets a capability (`SLOT_RENDER`) with which it opens a
  rendering context of its own. Through it the program submits commands,
  creates memory shared with the host (which it maps cached,
  `MAP_CACHED`, since it is the host's RAM) and waits for the host's GPU
  at sync points. A context's resources go when the program's last
  capability to it does. The protocol is in `crates/lib/proto/src/gpu.rs`.
- **`vulkan-check`** (in the default image) has the host's GPU fill a
  buffer and reads it back; a boot with `JARVIS_GPU=venus` runs it as a
  check. `VULKAN_CHECK_DEBUG=1 vulkan-check` prints each step and the
  driver's log. **`vulkan-rust`** loads the loader from Rust
  (`ash::Entry::load`) and names the GPUs.

**Drawing and the screen.** `gfx` draws with vello on the GPU when
there is one (`GFX=cpu` forces the CPU, `GFX=gpu` takes a Vulkan device on
the CPU too) and with vello_cpu otherwise;
programs do not know which. The desktop also shows its frames through
the GPU, without reading them back:

- Mesa's patch adds a display WSI for Jarvis (`wsi_common_jarvis.c`):
  `VK_KHR_display` with one screen, one mode (the screen's current size)
  and a FIFO swapchain. It replaces Linux's DRM/KMS backend; the rest is
  Mesa's common WSI code. Each image is copied into a linear buffer of
  memory shared with the host, and presenting it asks the screen's
  driver to show that memory (`RENDER_SCANOUT`, virtio-gpu's
  `SET_SCANOUT_BLOB`): the host shows the GPU's buffer itself.
- Only a context opened with the screen's capability (`SLOT_GPU`, the
  desktop's) sees the screen; other programs' contexts have none.
- `gfx::Display` makes that swapchain and shows canvases on it: a
  region's frame is copied into the screen's frame on the GPU, which then
  goes to the swapchain. When it cannot be opened, or stops working, the
  desktop renders into the driver's frame in memory as before.

**Vulkan in Wayland windows.** Mesa is built with its Wayland platform
over libwayland's client library (`recipes/wayland`, without the server
side, whose event loop needs Linux's signalfd and timerfd). The desktop
takes no dma-bufs, so on Jarvis every device presents as software
rasterizers do: each image is copied on the GPU into a buffer in the
host's memory, and presenting copies that into the window's `wl_shm`
buffer. Khronos's Vulkan-Tools (`recipes/vulkan-tools`, in the default
image) run this way: `vkcube` and `vkcubepp` open a window on the
desktop (`--wsi display` takes the whole screen), and `vulkaninfo`
lists what the drivers offer. Their mock driver, which draws nothing, is
only used when named: `VK_DRIVER_FILES=/share/vulkan/mock/VkICD_mock_icd.json`.

Not there yet: client windows on the GPU without the copies (a Wayland
buffer protocol for GPU memory would let the desktop compose them there),
sharing the host's memory or sync points between programs. Waits with a timeout
poll; only one without a limit sleeps until the host is done. Memory
shared with the host cannot be the buffer of a system call (a program
reads a file into memory of its own and copies).

## Build and run

Needs the Rust toolchain from `rust-toolchain.toml` (installed automatically by
rustup), `git`, `clang`, `cmake`, `perl`, `cbindgen` (`cargo install cbindgen`,
for relibc's C headers), compiler-rt's builtins for clang (`libclang-rt-dev`),
`meson` (1.5 or newer), `ninja`, `pkg-config`, expat (`libexpat1-dev`) and
`wayland-scanner` (`libwayland-dev`) for Mesa and Wayland,
and for running:

```
sudo apt install qemu-system-x86 ovmf
```

| Command | Does |
|---------|------|
| `cargo test` | Host unit tests for the libraries |
| `cargo test -p jarvis-kernel` | Runs the kernel's own logic on the host, on simulated memory: 200000 random system calls, with the kernel's invariants checked after each |
| `cargo build-x86` | Builds the kernel and all programs for `x86_64-unknown-none` |
| `cargo lint-x86` | Runs clippy on them |
| `cargo run-x86` | Boots them in QEMU and runs the boot checks; from a terminal, then a login prompt (root has no password until set with `passwd`; Ctrl-D at the prompt powers off) |
| `cargo run-x86 -- checks` | Only the checks; exits 0 if every one passes |
| `cargo run-x86 -- shell` | Brings the system up and opens the shell, without the checks (`-- checks shell` runs them first) |
| `cargo run-x86 -- desktop` | Brings the system up with the graphical desktop in a QEMU window: the assistant in a window (ask it to open a terminal, or pick a program from the menu: the top bar's button or the Super key); the terminal's login once it ends (`desktop-debug` adds its logs) |
| `cd fuzz && cargo +nightly fuzz run cspace` | Fuzzes the capability store against a model; `elf` fuzzes the program loader's parser. Needs `cargo install cargo-fuzz` and a nightly toolchain |
| `MIRIFLAGS=-Zmiri-ignore-leaks cargo +nightly miri test -p jarvis-kcore --lib` | Runs the tests of the kernel's portable logic under Miri, which checks their unsafe code. Needs `rustup +nightly component add miri` |
| `cargo kani -p jarvis-abi -p jarvis-kcore` | Checks the proofs: the packing of system-call arguments, the frame allocator, the kernel heap and the audit ring. Needs `cargo install --locked kani-verifier && cargo kani setup` |

Where this user may use `/dev/kvm`, QEMU runs with hardware
virtualisation and the host's CPU (set `JARVIS_KVM=0` to emulate instead),
with as many processors as the host has, up to 16 (`JARVIS_CPUS`; 2 when
emulating); the machine gets 12 GiB (`JARVIS_MEMORY`).

`JARVIS_GPU=venus` gives the virtio GPU the host's Vulkan (see
[Vulkan](#vulkan-on-the-hosts-gpu)): it needs a QEMU built with
virglrenderer's Venus (QEMU 9.2 or newer) and a Vulkan driver on the
host. `JARVIS_HOSTMEM` sets how much of the host's GPU memory programs
can map (4G). `cargo run-x86 -- desktop` uses Venus by itself where QEMU
has it and the host has a Vulkan driver (`JARVIS_GPU=2d` for the GPU
without 3D). `JARVIS_GPU=none` boots without a screen: the console only,
and the desktop's check is skipped.

Without a GPU on the host, Mesa's lavapipe serves as the host's Vulkan
(`VK_DRIVER_FILES=/usr/share/vulkan/icd.d/lvp_icd.json`), and QEMU's
OpenGL display can be GTK on Xvfb (`JARVIS_DISPLAY=gtk` under
`xvfb-run`). gfx passes over such a device as a CPU unless `gfx=gpu` is
on the kernel command line (programs then get `GFX=gpu`). CI boots three
ways: without a screen, with the desktop on the CPU, and with Venus on
lavapipe (`checks gfx=gpu resolution=1280x800`).

The machine has two virtio disks in `target/`. `disk-x86.img` holds an
ext2 file system labelled `data`, 8 GiB and sparse, made once from the
files in `disk/`
(which git ignores) and mounted at `/mnt/data`; it keeps what is written
to it. Delete it to make a fresh one. `scratch-x86.img` has no file
system; the boot checks write to it. With the e2fsprogs tools you can
look inside the data disk from the host: `debugfs target/disk-x86.img`.

The first run downloads pinned releases of Limine, relibc and the uutils
coreutils into `target/`, and rustup fetches the nightly toolchain relibc
is pinned to. Everything else, Unix programs included, builds with stable
Rust.

## What a boot checks

Init starts `jarvis-demo` in different roles, hands each only the
capabilities it needs, and verifies the outcome:

- **client** calls **server** over an endpoint. It lends the server a
  console, then revokes it; the server's next attempt to print must fail.
  Both also try things they hold no right for (guessed handles, the wrong
  direction on the endpoint, adding rights or changing a badge when copying a
  capability, pointers into kernel memory) and must be refused.
- **spinner-a**, **spinner-b**, and one more spinner for each processor,
  compute without calling the kernel, each with its own values in vector
  registers, the upper halves of the AVX registers included where the CPU
  has AVX. There are two more of them than there are processors, so
  the timer must preempt them, and they fail if the kernel mixes up their
  floating-point state, also when a thread moves between processors.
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
- Init starts the **pipe server**; a child streams 300 KB through a pipe,
  and the reader sees the end once the child is gone. Writing to a pipe
  with no reader fails.
- Init starts the **process manager** and runs Unix processes through it:
  exit codes reach the parent, exec keeps the process id, a child writes to
  a file it inherited, kill ends a process and wait reports the signal.
- **hello**, a Rust `std` program, checks arguments, environment, files and
  directories, threads and a mutex, sleep, the clock, `fork`, and starting
  a child with `std::process::Command` and reading its output.
- Init lists the **PCI devices**, maps a virtio register through device
  memory, and checks that RAM cannot be mapped as a device and that DMA
  addresses need the device authority.
- Init starts a **disk driver** for each disk, writes and reads the raw
  scratch disk across sector and request boundaries, and mounts the data
  disk: files are written, read back, renamed and removed through
  `/mnt/data`, and a rename across file systems is refused.
- If the model is on the data disk, init starts **jarvisd** after the
  other checks, starts and registers the two skills, and checks that the
  daemon offers their tools and answers a question (which it does by
  calling `list_programs`). The interactive shell can then ask it.
- If the model is on the data disk (`tools/fetch-model.sh`; the next run
  copies it there), **infer** answers a short prompt with SmolLM2-135M, a
  small quantised model, on the CPU through the `models` crate. The
  assistant uses
  Qwen3-4B-Instruct-2507, or Qwen2.5-1.5B-Instruct (about twice as fast)
  if it is the only one there or `model=qwen2.5-1.5b` is on the kernel
  command line (`cargo run-x86 -- shell model=qwen2.5-1.5b`); `infer
  --model NAME` takes the same names.
- **jsh** runs a script of coreutils commands with pipes, redirections,
  `/dev/null` and `$?`, and its output must match exactly.
- **Desktop.** The framebuffer is drawn on, uncached and write-combining;
  the keyboard and tablet answer through their drivers, and the screen's
  driver (virtio GPU) says what size it would like. The desktop runs
  with the assistant's window (a Wayland client over a Unix socket, its
  pixels in a memory file) and writes its screen out: the window and the
  top bar must be on it, and its frames must have gone to the screen
  through the driver. With `JARVIS_GPU=venus`, `vulkan-check` has the
  host's GPU fill a buffer through Vulkan, and `vulkan-rust` finds it;
  in every mode `vulkaninfo` finds the mock Vulkan driver through the
  loader, and with the host's GPU the desktop runs `vkcube`, whose window
  (drawn with Vulkan, shown through `wl_shm`) must be on the screen. The
  desktop's menu is typed into (`DESKTOP_MENU`): "calculator" and Enter
  must open the calculator's window. `hello` checks poll and epoll, memory files and
  Unix sockets with a descriptor passed between two processes.
- **Network.** The network server gets an address from QEMU by DHCP.
  **hello** connects over TCP to an echo service QEMU provides from the
  host at 10.0.2.100 and gets its bytes back, and a refused connection
  fails. curl gets a page over HTTPS (TLS 1.3, rustls) from a test
  server on the host, trusting its test CA, and must refuse the server
  without it. None of this needs a network beyond the machine.
- **Users.** The file servers check owners and permission bits for two
  users, in memory and on the disk. **hello** forks a child that becomes
  user 1000 and checks what it may and may not do, and lends itself a
  user's rights with `seteuid` and takes them back. A script adds a user
  with `useradd`, sets its password with `passwd`, runs commands as it
  with `su`, and must not let it read `/etc/shadow` or `su` itself;
  `login` then refuses a wrong password and accepts the right one, and
  `userdel` removes the user and its home.

Typed input needs a person, so it is not part of the boot checks; the line
editing itself is tested on the host.

## Known limits

- Device interrupts go through the legacy interrupt controller, to the
  first processor only; the others take only their own timer and
  interrupts from other processors. Processors are used only where the
  bootloader can put them in x2APIC mode; otherwise the system runs on one.
- Threads that synchronise very often wait longer for each other than on
  Linux on the same machine: 16 threads meet at a barrier in 26 µs, against
  Linux's 10 µs, and 8 threads in 9 µs against 2.4 µs. In a virtual
  machine every wake-up interrupt costs an exit to the hypervisor.
  Inference is not held back by this: Qwen2.5-1.5B generates as fast with 2 to 8 threads (38 tokens/s)
  as memory allows; the assistant uses 8, which read prompts fastest.
- The clock programs read moves in timer ticks of 10 ms. (Mesa's Venus
  driver is patched for it: by such a clock it would at times not wake
  the host's renderer.)
- Idle processors halt and are woken by an interrupt; there is no
  power management.
- System calls enter through `syscall` but return through `iretq`.
- Page tables are not charged to a process's budget; the number of mappings
  per process is capped instead.
- A driver's memory for DMA is single pages wherever they lie: nothing
  allocates pages that follow each other in physical memory, and there is
  no IOMMU, so a driver with the device authority is trusted with memory.
- The file system server keeps serving when a request needs more memory than
  it has left, but its tree itself can still run out of memory.
- The disk driver polls for completions instead of taking interrupts. The
  ext2 server writes each 4 KiB block through to the disk at once, which
  makes writing slow (some 18 MB/s), and keeps no journal: a crash mid-write can leave the disk needing
  `e2fsck`. ext2 images must be made without directory indexes
  (`mke2fs -O ^dir_index`).
- Signals are not delivered asynchronously: `kill` ends the target, and
  handlers only run for signals a process raises itself. Ctrl-C ends the
  foreground program in the desktop's terminal (jsh gives each pipeline a
  process group of its own), not yet on the serial console; there is no
  SIGWINCH, so a program learns a terminal's size when it asks.
- `fork` only supports fork-then-exec. While a child's branch runs, other
  threads of the parent see its file descriptor table.
- Graphics are drawn on the CPU (the desktop's frames on up to 8 more
  threads). With a virtio GPU the screen's driver shows them, at the size
  the screen would like or `resolution=WIDTHxHEIGHT` on the kernel command
  line asks for (`cargo run-x86 -- desktop resolution=1920x1080`), and the
  host draws the pointer; the size does not follow the host's window.
  Everything is sized in units, and the screen says how many pixels a
  unit is: `scale=NUMBER` on the kernel command line sets it at start
  (`cargo run-x86 -- desktop resolution=720x1440 scale=2` is a phone's
  screen), and the Super key with `=`, `-` or `0` changes it while the
  desktop runs, in quarters; windows draw again as fine as the screen.
  On a screen less than 840 units wide or 480 high a window fills the
  screen instead of floating ([docs/design.md](docs/design.md) has the
  rules for how programs look, [docs/behaviour.md](docs/behaviour.md) for
  how they behave). A floating window is resized by dragging its edge or corner
  from just outside it; its title bar's buttons put it away, make it
  fill the screen (and float again), and close it. The top bar names the
  open windows: a click there brings one to the front or back from
  where it was put away, and puts away the one in front. The
  desktop and its programs draw nothing on a GPU yet, though programs can
  use the host's through Vulkan (`JARVIS_GPU=venus`). Without one the desktop uses the
  firmware's framebuffer at the size it set. The desktop has no
  popups or clipboard yet, and the keyboard is read with a US layout.
  Wayland clients get pointer and keyboard; there is no login screen yet
  (the desktop runs as root). A memory file cannot grow once shared, and
  memory files do not pass to children at exec.
- Networking is IPv4 only, without a loopback interface (127.0.0.1);
  Unix domain sockets are stream sockets only. The network server's
  clock is the 10 ms timer
  tick. Name lookups use `/etc/resolv.conf`, or else the name server DHCP
  gave. Every process may use the network.
- `poll` reports every descriptor as ready; programs that wait on several
  files at once block in the first read instead.
- Each process gets a fixed 64 MiB budget from the process manager, and
  every exec reads the whole program file into memory first.
- Shared libraries are not shared between processes: each process has
  its own copy of every library it loads, read from its file. The
  dynamic linker sees no environment (`LD_LIBRARY_PATH`, `LD_DEBUG`):
  the process manager hands it over only once the program runs, so
  constructors of libraries do not see it either. `dlclose` keeps a
  library loaded, as musl does. Programs started by native processes
  need their path passed along (`Manager::spawn_at`) to link
  dynamically.
- The assistant's answers are only as good as the model. Qwen3-4B
  answers from the facts it is given; it still decodes greedily, without a
  penalty for repeating itself.
- Users work as on Unix, with limits. Files have owners and permission
  bits, which the file servers check against the credentials carried by
  the caller's directory capability. Processes have real, effective and
  saved ids (the process manager keeps them; `setuid` and the like swap
  the process's root directory for a view as the new user). Accounts are
  in `/etc/passwd`, `/etc/group` and `/etc/shadow` (SHA-512 crypt), which
  with `/home` and `/root` live on the data disk. Set-user-id bits on
  programs are not honoured, since the process manager cannot tell a
  genuine file server's answer from a forged one; so only root can use
  `passwd` and `su`, and users cannot change their own passwords. A
  process whose real id is root but whose effective and saved ids are not
  cannot become root again after `exec`. The assistant runs as root and
  answers anyone who can reach it.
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
| 5 | POSIX layer: data in messages, files as capabilities, pipe server, process manager, relibc port, Rust `std` programs, a shell, a first subset of uutils coreutils, dynamic linking and executable memory as a permission (done) |
| 6 | Devices, storage and local inference: PCI, DMA, AVX, virtio block, ext2 and mount points, candle running a quantised model (done) |
| 7 | AI daemon with a text frontend: local model, conversations, skills as services with tool calls, Unix users and login (done so far); next: approvals for skills that act, long-term memory |
| 7b | Networking: virtio network, TCP/IP with DHCP, TCP and UDP sockets, TLS with rustls (done so far); next: remote model providers, a WebAssembly runtime with WASI |
| 8 | Just-in-time apps: generate, review, approve, launch |
| 9 | Graphics: framebuffer, input, Unix sockets and memory files, a Wayland compositor (toplevel windows and subsurfaces), a UI toolkit (with programs shown live inside other windows), the assistant in a window, a terminal on pseudo-terminals, the screen through virtio-gpu (2D), Vulkan on the host's GPU through virtio-gpu (the Khronos loader and Mesa's Venus driver), drawing on the GPU (vello on wgpu) and the desktop shown from it (done so far); next: a login screen, PS/2, client windows on the GPU |
| 10 | aarch64 and riscv64, real hardware |

Virtio block is in milestone 6, next to virtio networking, since both need
DMA and PCI and nothing before then needs a disk. Sockets in the C library
come with the network server there.

The kernel and all programs build on stable Rust; only relibc itself needs
the nightly toolchain it is pinned to.

#!/usr/bin/env bash
# Boots a kernel ELF in QEMU through Limine and UEFI. Used as the cargo runner:
#   cargo run-x86              run the boot checks, then a shell if run
#                              from a terminal (otherwise power off)
#   cargo run-x86 -- shell     bring the system up and open the shell,
#                              without the checks
#   cargo run-x86 -- checks    only run the checks
#   cargo run-x86 -- checks shell   the checks, then the shell
#   cargo run-x86 -- desktop   like shell, in a QEMU window with the
#                              graphical desktop
# Arguments after the kernel become the kernel command line, which init
# reads.
#
# Environment overrides:
#   QEMU        qemu-system-x86_64 binary
#   OVMF_CODE   UEFI firmware image
#   QEMU_ARGS   extra arguments appended to the QEMU command line
#   JARVIS_KVM  0 to emulate the CPU even where KVM is available
#   JARVIS_MEMORY  guest memory (default 12G: the assistant with Qwen3-4B
#               needs about 6)
#   JARVIS_CPUS  processors (default: the host's, at most 16, the kernel's
#               limit; 2 without KVM)
#   JARVIS_DISK_SIZE  size of a newly made data disk (default 8G, sparse)
#   JARVIS_DISK, JARVIS_SCRATCH  other image files for the data and scratch
#               disks. A second machine next to one in use needs none:
#               it sees the data disk as it is and keeps no changes to
#               it, and gets a scratch disk of its own
#   JARVIS_DISPLAY  QEMU's display (default: none, or gtk for the desktop)
#   JARVIS_GPU  the screen: 2d for virtio-gpu without 3D, venus for one
#               with the host's Vulkan, none for no screen at all (the
#               console only; the desktop is not started). Unset: venus
#               for the desktop where QEMU and the host have it, else 2d
#   JARVIS_IMAGE  the image to boot: images/<name>.toml (default: default)
#   JARVIS_DIST  1 to build Jarvis's programs for distribution (link-time
#               optimised: smaller, slower to build)
#   JARVIS_EXTRA  more programs (paths, space-separated) to put on the boot
#               image; init installs them in /bin like the boot modules
set -euo pipefail

kernel=$(realpath "$1")
shift
command_line="$*"
# Started by hand in a terminal, open the shell after the checks; from a
# script or CI, only run the checks.
if [ -z "$command_line" ] && [ -t 0 ] && [ -t 1 ]; then
    command_line="checks shell"
fi
root=$(cd "$(dirname "$0")/.." && pwd)

# Everything besides the kernel comes from tools/cook: it builds the
# packages an image names (images/<name>.toml; JARVIS_IMAGE picks one,
# default "default") from their recipes, with what they depend on, and
# assembles the image: the boot modules (servers and drivers) and
# root.tar, the other files, which init unpacks. The servers are built
# with the kernel's profile.
profile=$(basename "$(dirname "$kernel")")
image_name=${JARVIS_IMAGE:-default}
image=$root/target/image/$image_name
JARVIS_PROFILE=$([ "$profile" = release ] && echo release || echo dev) \
    cargo run --quiet --release --manifest-path "$root/tools/cook/Cargo.toml" -- \
    image "$root/images/$image_name.toml" "$image"

# Limine binary release, pinned to a commit so a moved tag cannot swap the
# bootloader underneath us.
limine_tag=v11.4.1-binary
limine_commit=5be26a73d7b7b4d4477d18be94e1d16e615adf56
limine=$root/target/limine-$limine_tag

if [ ! -f "$limine/BOOTX64.EFI" ]; then
    rm -rf "$limine"
    git -c advice.detachedHead=false clone --quiet --depth 1 --branch "$limine_tag" \
        https://github.com/limine-bootloader/limine.git "$limine"
    actual=$(git -C "$limine" rev-parse HEAD)
    if [ "$actual" != "$limine_commit" ]; then
        rm -rf "$limine"
        echo "limine $limine_tag is at $actual, expected $limine_commit" >&2
        exit 1
    fi
fi

qemu=${QEMU:-qemu-system-x86_64}
if ! command -v "$qemu" >/dev/null; then
    echo "$qemu not found. Install it with: sudo apt install qemu-system-x86 ovmf" >&2
    exit 1
fi

ovmf=${OVMF_CODE:-}
if [ -z "$ovmf" ]; then
    for candidate in /usr/share/OVMF/OVMF_CODE_4M.fd /usr/share/OVMF/OVMF_CODE.fd \
                     /usr/share/edk2/ovmf/OVMF_CODE.fd /usr/share/edk2/x64/OVMF_CODE.4m.fd; do
        if [ -f "$candidate" ]; then ovmf=$candidate; break; fi
    done
fi
if [ -z "$ovmf" ]; then
    echo "UEFI firmware not found. Install it with: sudo apt install ovmf, or set OVMF_CODE" >&2
    exit 1
fi

# QEMU serves this directory as a FAT volume, which stands in for the EFI
# system partition.
# One directory per run, so a machine already running from its own is
# left alone; removed when QEMU exits.
mkdir -p "$root/target/esp"
esp=$(mktemp -d "$root/target/esp/run.XXXXXX")
trap 'rm -rf "$esp"' EXIT
mkdir -p "$esp/EFI/BOOT" "$esp/boot"
cp "$limine/BOOTX64.EFI" "$esp/EFI/BOOT/"
cp "$kernel" "$esp/boot/jarvis-kernel"
{
    printf 'timeout: 0\n\n/Jarvis\n    protocol: limine\n    path: boot():/boot/jarvis-kernel\n'
    if [ -n "$command_line" ]; then
        printf '    cmdline: %s\n' "$command_line"
    fi
    while read -r module; do
        [ -n "$module" ] || continue
        cp "$image/boot/$module" "$esp/boot/$module"
        printf '    module_path: boot():/boot/%s\n' "$module"
    done < "$image/modules.txt"
    cp "$image/root.tar" "$esp/boot/root.tar"
    printf '    module_path: boot():/boot/root.tar\n'
    for extra in ${JARVIS_EXTRA:-}; do
        cp "$extra" "$esp/boot/$(basename "$extra")"
        printf '    module_path: boot():/boot/%s\n' "$(basename "$extra")"
    done
} > "$esp/limine.conf"

status=0
# shellcheck disable=SC2086
# Two disks. The data disk holds an ext2 file system, labelled "data",
# made once from the files in disk/ and kept from boot to boot; it is
# mounted at /mnt/data. Delete the image to make it again. The scratch
# disk has no file system; the boot checks write to it.
disk=${JARVIS_DISK:-$root/target/disk-x86.img}
magic=$( (od -An -tx2 -j1080 -N2 "$disk" 2>/dev/null || true) | tr -d ' ')
if [ "$magic" != "ef53" ]; then
    rm -f "$disk"
    mkdir -p "$root/disk"
    "$(command -v mke2fs || echo /usr/sbin/mke2fs)" -q -F -t ext2 -O ^dir_index,^resize_inode -b 4096 -L data \
        -d "$root/disk" "$disk" "${JARVIS_DISK_SIZE:-8G}"
fi
# An existing data disk is brought up to date, unless another machine has
# it open: it grows to the configured size, and files in disk/ that it
# lacks are copied onto it. Nothing on it is overwritten or removed.
#
# One that another machine has open (it holds QEMU's write lock) is used
# as a snapshot: read without the lock, and this machine's writes go to
# a temporary file in target/ (TMPDIR) that QEMU deletes when it ends.
tool() { command -v "$1" || echo "/usr/sbin/$1"; }
in_use() { find /proc/[0-9]*/fd -lname "$(realpath "$1")" -print -quit 2>/dev/null || true; }
disk_options=
if [ -n "$(in_use "$disk")" ]; then
    echo "run-x86: the data disk is in use by another machine; this one sees it as it is and keeps no changes to it" >&2
    disk_options=,snapshot=on,file.locking=off
    export TMPDIR="$root/target"
else
    want=$(numfmt --from=iec "${JARVIS_DISK_SIZE:-8G}")
    if [ "$(stat -c %s "$disk")" -lt "$want" ]; then
        echo "run-x86: growing the data disk to ${JARVIS_DISK_SIZE:-8G}" >&2
        truncate -s "$want" "$disk"
        "$(tool e2fsck)" -fy "$disk" >/dev/null 2>&1 || true
        "$(tool resize2fs)" "$disk" >/dev/null 2>&1
    fi
    # Repaired first: debugfs writing into an inconsistent file system
    # once left a directory entry without its file.
    "$(tool e2fsck)" -fp "$disk" >/dev/null 2>&1 || "$(tool e2fsck)" -fy "$disk" >/dev/null 2>&1 || true
    debugfs=$(tool debugfs)
    (cd "$root/disk" && find . -mindepth 1 | sort) | while read -r entry; do
        path=${entry#./}
        if ! "$debugfs" -R "stat \"/$path\"" "$disk" 2>&1 | grep -q "File not found"; then
            continue
        fi
        if [ -d "$root/disk/$path" ]; then
            "$debugfs" -w -R "mkdir \"/$path\"" "$disk" 2>&1 | grep -v '^debugfs ' >&2 || true
        else
            echo "run-x86: copying $path onto the data disk" >&2
            "$debugfs" -w -R "write \"$root/disk/$path\" \"/$path\"" "$disk" 2>&1 \
                | grep -vE '^(debugfs |Allocated inode)' >&2 || true
            want_size=$(stat -c %s "$root/disk/$path")
            got_size=$("$debugfs" -R "stat \"/$path\"" "$disk" 2>/dev/null \
                | sed -n 's/.*Size: \([0-9]*\).*/\1/p' | head -1)
            if [ "$got_size" != "$want_size" ]; then
                echo "run-x86: copying $path failed ($got_size of $want_size bytes)" >&2
                exit 1
            fi
        fi
    done
fi

scratch=${JARVIS_SCRATCH:-$root/target/scratch-x86.img}
if [ -f "$scratch" ] && [ -n "$(in_use "$scratch")" ]; then
    # Another machine writes to it: this one gets its own for this run.
    scratch=$root/target/scratch-x86.$$.img
    trap 'rm -rf "$esp"; rm -f "$scratch"' EXIT
fi
if [ ! -f "$scratch" ]; then
    truncate -s 64M "$scratch"
fi

# Hardware virtualisation where this user may use it: the host CPU, at
# native speed. Otherwise QEMU emulates a CPU with every feature it knows.
accel=(-cpu max)
cpus=2
if [ "${JARVIS_KVM:-1}" != 0 ] && [ -r /dev/kvm ] && [ -w /dev/kvm ]; then
    accel=(-enable-kvm -cpu host)
    cpus=$(nproc)
    if [ "$cpus" -gt 16 ]; then cpus=16; fi
fi
cpus=${JARVIS_CPUS:-$cpus}

# The network checks talk to this address, which QEMU answers from the
# host: port 7 echoes (cat), port 443 is a TLS server with a test
# certificate (tools/test-tls). No network beyond the machine is needed.
CHECK_HOST=10.0.2.100

# The screen: virtio-vga, which the firmware sets up as a plain
# framebuffer (a virtio-gpu-pci device would give it none). Shown in a
# window only for the desktop; otherwise it is there, unseen.
display=(-display none)
case " $command_line " in
    *" desktop "*) display=(-display gtk,zoom-to-fit=off) ;;
esac
# JARVIS_DISPLAY overrides it: `none` to drive the desktop through QEMU's
# monitor (screendump, sendkey), say.
if [ -n "${JARVIS_DISPLAY:-}" ]; then display=(-display "$JARVIS_DISPLAY"); fi

# JARVIS_GPU=venus gives the virtio GPU the host's Vulkan (Venus, through
# virglrenderer): programs' Vulkan commands run on the host's GPU. The
# device then needs the guest's memory shared with the renderer (a memfd),
# a window of host memory for what the GPU maps (hostmem), and a display
# with OpenGL.
memory=${JARVIS_MEMORY:-12G}
gpu_mode=${JARVIS_GPU:-}
if [ -z "$gpu_mode" ]; then
    gpu_mode=2d
    # The desktop draws on the GPU where it can: QEMU has Venus and the
    # host a Vulkan driver.
    case " $command_line " in
        *" desktop "*)
            if "$qemu" -device virtio-vga-gl,help 2>/dev/null | grep -q 'venus=' \
                && { compgen -G '/usr/share/vulkan/icd.d/*.json' >/dev/null \
                    || compgen -G '/etc/vulkan/icd.d/*.json' >/dev/null; }; then
                gpu_mode=venus
                echo "run-x86: the desktop on the host's GPU (Venus); JARVIS_GPU=2d for without" >&2
            fi
            ;;
    esac
fi
machine=(-machine q35)
gpu=(-device virtio-vga)
if [ "$gpu_mode" = venus ]; then
    machine=(-object "memory-backend-memfd,id=ram,size=$memory" -machine q35,memory-backend=ram)
    gpu=(-device "virtio-vga-gl,blob=on,venus=on,hostmem=${JARVIS_HOSTMEM:-4G}")
    case "${display[1]}" in
        none) display=(-display egl-headless) ;;
        gtk*) display=(-display "${display[1]},gl=on") ;;
    esac
elif [ "$gpu_mode" = none ]; then
    gpu=()
fi

echo "run-x86: booting; the checks take a little while before the shell appears" >&2
"$qemu" \
    "${machine[@]}" "${accel[@]}" -smp "$cpus" -m "$memory" \
    -drive if=pflash,format=raw,readonly=on,file="$ovmf" \
    -drive format=raw,file=fat:rw:"$esp" \
    -device isa-debug-exit,iobase=0xf4,iosize=0x04 \
    -drive if=none,id=disk,format=raw,file="$disk"$disk_options \
    -device virtio-blk-pci,drive=disk,disable-legacy=on \
    -drive if=none,id=scratch,format=raw,file="$scratch" \
    -device virtio-blk-pci,drive=scratch,disable-legacy=on \
    -netdev "user,id=net,guestfwd=tcp:$CHECK_HOST:7-cmd:cat,guestfwd=tcp:$CHECK_HOST:443-cmd:python3 $root/tools/test-tls/server.py" \
    -device virtio-net-pci,netdev=net,disable-legacy=on \
    -vga none "${gpu[@]}" \
    -device virtio-keyboard-pci -device virtio-tablet-pci \
    "${display[@]}" -serial stdio -no-reboot \
    ${QEMU_ARGS:-} || status=$?

# The kernel reports through isa-debug-exit: 33 means success.
if [ "$status" -eq 33 ]; then exit 0; fi
echo "kernel run failed (QEMU exit status $status)" >&2
exit 1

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
#   JARVIS_MEMORY  guest memory (default 8G)
#   JARVIS_CPUS  processors (default: the host's, at most 16, the kernel's
#               limit; 2 without KVM)
#   JARVIS_DISK_SIZE  size of a newly made data disk (default 8G, sparse)
#   JARVIS_DISK, JARVIS_SCRATCH  other image files for the data and scratch
#               disks, e.g. to run a second machine next to one in use
#   JARVIS_DISPLAY  QEMU's display (default: none, or gtk for the desktop)
#   JARVIS_EXTRA  more programs (paths, space-separated) to put on the boot
#               image; init installs them in /bin like the others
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

# The programs loaded alongside the kernel, built with the kernel's
# profile. The kernel starts jarvis-init; the rest are for init to use.
programs="jarvis-init jarvis-fs jarvis-console jarvis-pipe jarvis-procmgr jarvis-blk jarvis-net jarvis-input jarvis-local jarvis-ext2fs jarvis-demo"
profile=$(basename "$(dirname "$kernel")")
profile_flag=
if [ "$profile" = release ]; then profile_flag=--release; fi
packages=
for program in $programs; do packages="$packages -p $program"; done
# shellcheck disable=SC2086
(cd "$root" && cargo build --quiet $packages --target x86_64-unknown-none $profile_flag)

# Unix programs: Rust `std` programs linked against relibc for Jarvis. They
# are always release builds, which are far smaller.
apps="hello jsh jarvis skill-system skill-files skill-programs bench login passwd useradd userdel su id fetch desktop assistant"
"$root/tools/build-relibc.sh" >/dev/null
apps_dir=$root/apps/target/x86_64-unknown-redox/release
# Cargo does not see the C library change; a program older than it is
# removed so that it is linked again.
for app in $apps; do
    if [ "$root/target/sysroot/lib/libc.a" -nt "$apps_dir/$app" ]; then
        # The skills, and the account programs, are binaries of one package each.
        package=$app
        case $app in skill-*) package=skills ;; login|passwd|useradd|userdel|su|id) package=accounts ;; esac
        (cd "$root/apps" && cargo clean --quiet --release -p "$package")
    fi
done
(cd "$root/apps" && cargo build --quiet --release)
# Inference (infer, and jarvisd, the AI daemon) is built for CPUs with AVX2
# and FMA, which its numeric kernels
# only use when compiled for them; Jarvis enables AVX for programs, and
# KVM passes the host CPU's features through.
infer_dir=$root/apps/target/avx2/x86_64-unknown-redox/release
if [ "$root/target/sysroot/lib/libc.a" -nt "$infer_dir/infer" ]; then
    (cd "$root/apps" && cargo clean --quiet --release -p infer -p jarvisd --target-dir target/avx2 2>/dev/null || true)
fi
(cd "$root/apps" && RUSTFLAGS="-C relocation-model=static -C target-feature=+crt-static,+avx,+avx2,+fma,+f16c" \
    cargo build --quiet --release -p infer -p jarvisd --target-dir target/avx2)
coreutils_dir=$root/target/ports/coreutils/target/x86_64-unknown-redox/release
"$root/tools/build-coreutils.sh"
# C programs, built unchanged with tools/jarvis-cc.sh: curl (with OpenSSL),
# and the CA certificates it checks servers against.
curl_dir=$root/target/ports/curl/out
"$root/tools/build-curl.sh"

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
    for program in $programs; do
        cp "$(dirname "$kernel")/$program" "$esp/boot/$program"
        printf '    module_path: boot():/boot/%s\n' "$program"
    done
    for app in $apps; do
        cp "$apps_dir/$app" "$esp/boot/$app"
        printf '    module_path: boot():/boot/%s\n' "$app"
    done
    # Program descriptions (app.toml next to a program's sources), named
    # after the program's directory; init installs them in /share/apps.
    for description in "$root"/apps/*/*/app.toml; do
        [ -f "$description" ] || continue
        id=$(basename "$(dirname "$description")")
        cp "$description" "$esp/boot/$id.toml"
        printf '    module_path: boot():/boot/%s.toml\n' "$id"
    done
    cp "$coreutils_dir/coreutils" "$esp/boot/coreutils"
    for program in infer jarvisd; do
        cp "$infer_dir/$program" "$esp/boot/$program"
        printf '    module_path: boot():/boot/%s\n' "$program"
    done
    printf '    module_path: boot():/boot/coreutils\n'
    for file in curl cert.pem; do
        cp "$curl_dir/$file" "$esp/boot/$file"
        printf '    module_path: boot():/boot/%s\n' "$file"
    done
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
tool() { command -v "$1" || echo "/usr/sbin/$1"; }
in_use=$(find /proc/[0-9]*/fd -lname "$(realpath "$disk")" -print -quit 2>/dev/null || true)
if [ -n "$in_use" ]; then
    echo "run-x86: the data disk is in use by another machine; not updating it" >&2
else
    want=$(numfmt --from=iec "${JARVIS_DISK_SIZE:-8G}")
    if [ "$(stat -c %s "$disk")" -lt "$want" ]; then
        echo "run-x86: growing the data disk to ${JARVIS_DISK_SIZE:-8G}" >&2
        truncate -s "$want" "$disk"
        "$(tool e2fsck)" -fy "$disk" >/dev/null 2>&1 || true
        "$(tool resize2fs)" "$disk" >/dev/null 2>&1
    fi
    debugfs=$(tool debugfs)
    (cd "$root/disk" && find . -mindepth 1 | sort) | while read -r entry; do
        path=${entry#./}
        if ! "$debugfs" -R "stat \"/$path\"" "$disk" 2>&1 | grep -q "File not found"; then
            continue
        fi
        if [ -d "$root/disk/$path" ]; then
            "$debugfs" -w -R "mkdir \"/$path\"" "$disk" >/dev/null 2>&1
        else
            echo "run-x86: copying $path onto the data disk" >&2
            "$debugfs" -w -R "write \"$root/disk/$path\" \"/$path\"" "$disk" >/dev/null 2>&1
        fi
    done
fi

scratch=${JARVIS_SCRATCH:-$root/target/scratch-x86.img}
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

echo "run-x86: booting; the checks take a little while before the shell appears" >&2
"$qemu" \
    -machine q35 "${accel[@]}" -smp "$cpus" -m "${JARVIS_MEMORY:-8G}" \
    -drive if=pflash,format=raw,readonly=on,file="$ovmf" \
    -drive format=raw,file=fat:rw:"$esp" \
    -device isa-debug-exit,iobase=0xf4,iosize=0x04 \
    -drive if=none,id=disk,format=raw,file="$disk" \
    -device virtio-blk-pci,drive=disk,disable-legacy=on \
    -drive if=none,id=scratch,format=raw,file="$scratch" \
    -device virtio-blk-pci,drive=scratch,disable-legacy=on \
    -netdev "user,id=net,guestfwd=tcp:$CHECK_HOST:7-cmd:cat,guestfwd=tcp:$CHECK_HOST:443-cmd:python3 $root/tools/test-tls/server.py" \
    -device virtio-net-pci,netdev=net,disable-legacy=on \
    -vga none -device virtio-vga \
    -device virtio-keyboard-pci -device virtio-tablet-pci \
    "${display[@]}" -serial stdio -no-reboot \
    ${QEMU_ARGS:-} || status=$?

# The kernel reports through isa-debug-exit: 33 means success.
if [ "$status" -eq 33 ]; then exit 0; fi
echo "kernel run failed (QEMU exit status $status)" >&2
exit 1

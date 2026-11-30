#!/usr/bin/env bash
# Boots a kernel ELF in QEMU through Limine and UEFI. Used as the cargo runner:
#   cargo run-x86
#
# Environment overrides:
#   QEMU        qemu-system-x86_64 binary
#   OVMF_CODE   UEFI firmware image
#   QEMU_ARGS   extra arguments appended to the QEMU command line
set -euo pipefail

kernel=$(realpath "$1")
root=$(cd "$(dirname "$0")/.." && pwd)

# The program the kernel runs at boot, built with the kernel's profile.
profile=$(basename "$(dirname "$kernel")")
profile_flag=
if [ "$profile" = release ]; then profile_flag=--release; fi
(cd "$root" && cargo build --quiet -p jarvis-demo --target x86_64-unknown-none $profile_flag)
demo=$(dirname "$kernel")/jarvis-demo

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
esp=$root/target/esp-x86
rm -rf "$esp"
mkdir -p "$esp/EFI/BOOT" "$esp/boot"
cp "$limine/BOOTX64.EFI" "$esp/EFI/BOOT/"
cp "$kernel" "$esp/boot/jarvis-kernel"
cp "$demo" "$esp/boot/jarvis-demo"
cat > "$esp/limine.conf" <<CONF
timeout: 0

/Jarvis
    protocol: limine
    path: boot():/boot/jarvis-kernel
    module_path: boot():/boot/jarvis-demo
CONF

status=0
# shellcheck disable=SC2086
"$qemu" \
    -machine q35 -cpu max -m 256M \
    -drive if=pflash,format=raw,readonly=on,file="$ovmf" \
    -drive format=raw,file=fat:rw:"$esp" \
    -device isa-debug-exit,iobase=0xf4,iosize=0x04 \
    -display none -serial stdio -no-reboot \
    ${QEMU_ARGS:-} || status=$?

# The kernel reports through isa-debug-exit: 33 means success.
if [ "$status" -eq 33 ]; then exit 0; fi
echo "kernel run failed (QEMU exit status $status)" >&2
exit 1

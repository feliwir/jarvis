#!/usr/bin/env bash
# A C compiler for Jarvis: clang with relibc's headers and libraries from
# target/sysroot (tools/build-relibc.sh). Use it as CC for unmodified C
# programs (CC=tools/jarvis-cc.sh ./configure --host=...).
#
# Programs link statically, or with JARVIS_LINK=dynamic against libc.so,
# loaded by /lib/ld64.so.1. `-shared` makes a shared library. Code is
# always position-independent, so any object can go into either.
#
# Programs see a Redox-like system (__redox__, not __linux__): relibc keeps
# Redox's C ABI.
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
sysroot="$root/target/sysroot"
if [ ! -f "$sysroot/include/stdio.h" ]; then
    echo "jarvis-cc: no C headers in $sysroot/include; run tools/build-relibc.sh" >&2
    exit 1
fi
# The compiler's own headers (stdatomic.h, stdarg.h, ...) come first, as
# with any C library; the rest are relibc's.
resource="$(clang -print-resource-dir)"
compile=(--target=x86_64-unknown-linux-gnu -nostdinc
    -isystem "$resource/include" -isystem "$sysroot/include"
    -U__linux__ -U__linux -Ulinux -U__gnu_linux__ -D__redox__
    -fno-stack-protector -fPIC)
link=(-nostdlib -fuse-ld=bfd -L"$sysroot/lib" -Wl,-z,noexecstack)
shared=no
# Only compiling (or preprocessing): no start files or libraries.
for arg in "$@"; do
    case $arg in
        -c|-E|-S|-M|-MM) exec clang "${compile[@]}" "$@" ;;
        -shared) shared=yes ;;
    esac
done
if [ $shared = yes ]; then
    # A library: the program's start files are not its own.
    exec clang "${compile[@]}" "${link[@]}" "$@" -lc
fi
case ${JARVIS_LINK:-static} in
    static) link+=(-static) ;;
    dynamic) link+=(-pie -Wl,--dynamic-linker=/lib/ld64.so.1) ;;
    *) echo "jarvis-cc: JARVIS_LINK is static or dynamic, not $JARVIS_LINK" >&2; exit 1 ;;
esac
exec clang "${compile[@]}" "${link[@]}" "$sysroot/lib/crt0.o" "$sysroot/lib/crti.o" \
    "$@" -lc -lgcc_eh "$sysroot/lib/crtn.o"

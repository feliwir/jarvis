#!/usr/bin/env bash
# Links a program for Jarvis with relibc's start files and C library from
# target/sysroot (built by tools/build-relibc.sh). Rust passes GNU ld
# arguments, including `-lc`: `-static` for a program linked statically,
# `-pie` for one linked dynamically (against libc.so, loaded by
# /lib/ld64.so.1), `-shared` for a library.
set -euo pipefail
lib="$(cd "$(dirname "$0")/.." && pwd)/target/sysroot/lib"
if [ ! -f "$lib/libc.a" ]; then
    echo "jarvis-ld: no C library in $lib; run tools/build-relibc.sh" >&2
    exit 1
fi
mode=static
for arg in "$@"; do
    case $arg in
        -pie) mode=dynamic ;;
        -shared) mode=shared ;;
    esac
done
case $mode in
    static)
        exec ld -static -nostdlib --no-dynamic-linker -z noexecstack \
            -L"$lib" "$lib/crt0.o" "$lib/crti.o" "$@" "$lib/crtn.o" ;;
    dynamic)
        exec ld -nostdlib --dynamic-linker=/lib/ld64.so.1 -z noexecstack \
            -L"$lib" "$lib/crt0.o" "$lib/crti.o" "$@" "$lib/crtn.o" ;;
    shared)
        exec ld -nostdlib -z noexecstack -L"$lib" "$@" ;;
esac

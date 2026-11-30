#!/usr/bin/env bash
# Links a program for Jarvis: static, with relibc's start files and C
# library from target/sysroot (built by tools/build-relibc.sh). Rust passes
# GNU ld arguments, including `-lc`.
set -euo pipefail
lib="$(cd "$(dirname "$0")/.." && pwd)/target/sysroot/lib"
if [ ! -f "$lib/libc.a" ]; then
    echo "jarvis-ld: no C library in $lib; run tools/build-relibc.sh" >&2
    exit 1
fi
exec ld -static -nostdlib --no-dynamic-linker -z noexecstack \
    -L"$lib" "$lib/crt0.o" "$lib/crti.o" "$@" "$lib/crtn.o"

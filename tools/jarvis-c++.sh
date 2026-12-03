#!/usr/bin/env bash
# A C++ compiler for Jarvis: clang++ as tools/jarvis-cc.sh sets up clang,
# with LLVM's C++ library (libc++, libc++abi and libunwind, from
# recipes/llvm-runtimes). Use it as CXX; its headers and libraries come
# from the recipe's sysroot ($SYSROOT, where a recipe's dependencies are),
# so a recipe that builds C++ depends on llvm-runtimes.
#
# Programs link the C++ library statically, or with JARVIS_LINK=dynamic
# against libc++.so.1 (which holds libc++abi and the unwinder).
# JARVIS_CXX_RUNTIME=none leaves the C++ library out: for building it.
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
sysroot="$root/target/sysroot"
cxx="${SYSROOT:-$sysroot}"
if [ ! -f "$sysroot/include/stdio.h" ]; then
    echo "jarvis-c++: no C headers in $sysroot/include; run tools/build-relibc.sh" >&2
    exit 1
fi
runtime=${JARVIS_CXX_RUNTIME:-libc++}
# Without llvm-runtimes among the recipe's dependencies there is no C++
# library: enough for build systems that only try the compiler (CMake
# projects that name C++ but build C); C++ code fails at its headers.
if [ "$runtime" = libc++ ] && [ ! -f "$cxx/include/c++/v1/vector" ]; then
    runtime=none
fi
case $runtime in
    libc++) headers=(-isystem "$cxx/include/c++/v1") ;;
    none) headers=() ;;
    *) echo "jarvis-c++: JARVIS_CXX_RUNTIME is libc++ or none, not $runtime" >&2; exit 1 ;;
esac
# libc++'s headers first, then the compiler's own and relibc's (libc++
# wraps the C headers with its own of the same names).
resource="$(clang -print-resource-dir)"
compile=(--target=x86_64-unknown-linux-gnu -nostdinc -nostdinc++
    "${headers[@]}" -isystem "$resource/include" -isystem "$sysroot/include"
    -U__linux__ -U__linux -Ulinux -U__gnu_linux__ -D__redox__
    -fno-stack-protector -fPIC)
link=(-nostdlib -fuse-ld=bfd -L"$cxx/lib" -L"$sysroot/lib" -Wl,-z,noexecstack)
# Compiler support routines (128-bit division, ...): compiler-rt's, which
# relibc's libc does not export. Not exported by shared libraries.
builtins="$(clang --target=x86_64-unknown-linux-gnu -rtlib=compiler-rt -print-libgcc-file-name)"
link+=(-Wl,--exclude-libs,"$(basename "$builtins")")
shared=no
for arg in "$@"; do
    case $arg in
        -c|-E|-S|-M|-MM) exec clang++ "${compile[@]}" "$@" ;;
        -shared) shared=yes ;;
    esac
done
mode=${JARVIS_LINK:-static}
case $mode in
    static|dynamic) ;;
    *) echo "jarvis-c++: JARVIS_LINK is static or dynamic, not $mode" >&2; exit 1 ;;
esac
# The C++ library: shared where the program links dynamically, else its
# archives (libc++abi and the unwinder are separate there). The unwinder
# is libunwind's, not the stubs in relibc's libgcc_eh, which trap: those
# are left out. Every object gets its own __dso_handle.
libraries=()
unwinder=(-lgcc_eh)
if [ "$runtime" = libc++ ]; then
    unwinder=()
    if [ $shared = yes ] || [ "$mode" = dynamic ]; then
        libraries=(-lc++)
    else
        libraries=(-l:libc++.a -l:libc++abi.a -l:libunwind.a)
    fi
fi
if [ $shared = yes ]; then
    exec clang++ "${compile[@]}" "${link[@]}" "$sysroot/lib/dso_handle.o" "$@" \
        "${libraries[@]}" -lc "$builtins"
fi
case $mode in
    static) link+=(-static) ;;
    dynamic) link+=(-pie -Wl,--dynamic-linker=/lib/ld64.so.1) ;;
esac
exec clang++ "${compile[@]}" "${link[@]}" "$sysroot/lib/crt0.o" "$sysroot/lib/crti.o" \
    "$sysroot/lib/dso_handle.o" "$@" "${libraries[@]}" -lc "$builtins" "${unwinder[@]}" "$sysroot/lib/crtn.o"

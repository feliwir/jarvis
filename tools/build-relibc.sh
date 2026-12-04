#!/usr/bin/env bash
# Builds relibc, the C library, for Jarvis and installs it with the start
# files and C headers into target/sysroot, where the Jarvis linker wrapper
# and C compiler wrapper (tools/jarvis-cc.sh) find them.
#
# relibc is fetched at a pinned commit into target/ports/relibc. The
# Jarvis port lives in its recipe, recipes/relibc: jarvis.patch changes
# upstream files,
# platform/ is the Jarvis platform layer, sys_ioctl.rs the terminal
# controls. Edit those, not the checkout; each run brings the checkout in
# line with them.
#
# relibc builds with its own pinned nightly toolchain (rustup fetches it)
# for x86_64-unknown-jarvis: the Redox target, so the C ABI is the one
# Rust's prebuilt `std` for Redox expects, but with the Jarvis platform.
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
port="$root/recipes/relibc"
src="$root/target/ports/relibc"
sysroot="$root/target/sysroot"
lib="$sysroot/lib"
repo="https://gitlab.redox-os.org/redox-os/relibc.git"
commit="fb9c8eb0a7d1cccffa6ba0e541f08e0113091e3a"
spec="$port/x86_64-unknown-jarvis.json"

# Nothing to do if the installed library is newer than everything it is
# built from: the port, the Jarvis crates it uses, and of jarvis-proto
# only the modules it uses (other protocols change often, and relibc
# takes minutes to build). Name a module here when the port starts using
# it.
proto="$root/crates/lib/proto"
if [ -f "$lib/libc.a" ] && [ -f "$sysroot/include/stdio.h" ] && [ -z "$(find "$port" "$root/crates/lib/abi" \
        "$proto/Cargo.toml" "$proto/src/lib.rs" "$proto/src/file.rs" "$proto/src/process.rs" \
        "$proto/src/net.rs" "$proto/src/local.rs" \
        "$0" -newer "$lib/libc.a" -type f -print -quit)" ]; then
    exit 0
fi

echo "build-relibc: building the C library" >&2
if [ ! -d "$src/.git" ]; then
    mkdir -p "$(dirname "$src")"
    git clone --quiet "$repo" "$src"
fi
cd "$src"

# The patch is applied to a clean checkout of the pinned commit; a stamp
# remembers which patch is in, so unchanged sources are not touched (and
# not rebuilt).
stamp="$src/.jarvis-patch"
want="$commit $(sha256sum "$port/jarvis.patch" | cut -d' ' -f1)"
if [ "$(cat "$stamp" 2>/dev/null)" != "$want" ]; then
    git fetch --quiet origin "$commit" 2>/dev/null || true
    git checkout --quiet --force "$commit"
    git clean --quiet -fd -- src
    git submodule --quiet update --init dlmalloc-rs openlibm
    if [ "$(git rev-parse HEAD)" != "$commit" ]; then
        echo "relibc: expected commit $commit" >&2
        exit 1
    fi
    git apply "$port/jarvis.patch"
    echo "$want" > "$stamp"
fi

# Jarvis's own files, copied only when they changed.
copy() {
    if ! cmp -s "$1" "$2"; then
        mkdir -p "$(dirname "$2")"
        cp "$1" "$2"
    fi
}
for file in "$port"/platform/*.rs; do
    copy "$file" "src/platform/jarvis/$(basename "$file")"
done
copy "$port/sys_ioctl.rs" src/header/sys_ioctl/jarvis.rs

# relibc's own pinned toolchain, also when run from inside another cargo.
unset RUSTUP_TOOLCHAIN RUSTFLAGS CARGO_TARGET_DIR CARGO_BUILD_TARGET
toolchain="$(sed -n 's/^channel = "\(.*\)"/\1/p' rust-toolchain.toml)"
# rustup installs a toolchain a directory asks for by itself, but not one
# named on the command line, as below.
if ! rustup component list --toolchain "$toolchain" --installed 2>/dev/null | grep -q '^rust-src'; then
    rustup toolchain install "$toolchain" --profile minimal --component rust-src
fi
cargo() { command cargo "+$toolchain" "$@"; }

flags=(-Z build-std=core,alloc,compiler_builtins -Z json-target-spec --target "$spec")
out="$src/target/x86_64-unknown-jarvis/release"
mkdir -p "$out" "$lib"

cargo rustc --quiet --release --no-default-features --features "no_trace math_libm" \
    "${flags[@]}" -- --emit link="$out/librelibc.a"
# relibc carries its own copies of core and alloc; their symbols are
# renamed so they cannot clash with those of the program linked against it.
NM=nm OBJCOPY=objcopy ./renamesyms.sh "$out/librelibc.a" "$out/deps/"
# compiler-builtins defines some of C's math functions too (ceilf, sqrt,
# ...; rust-lang/rust#142119). relibc's stripcore.sh takes those names
# out of the whole library, as its own build then gets them from
# openlibm; here they are relibc's (the math_libm feature), so only
# compiler-builtins' copies go.
members="$(mktemp -d)"
(
    cd "$members"
    ar t "$out/librelibc.a" | grep '^compiler_builtins-' | sort -u > names
    xargs ar x "$out/librelibc.a" < names
    while read -r member; do OBJCOPY=objcopy "$src/stripcore.sh" "$member"; done < names
    xargs ar r "$out/librelibc.a" < names 2>/dev/null
)
rm -rf "$members"

for object in crt0 crti crtn; do
    cargo rustc --quiet --release --manifest-path "src/$object/Cargo.toml" "${flags[@]}" \
        -- --emit obj="$lib/$object.o" -C panic=abort
done

cp "$out/librelibc.a" "$lib/libc.a"
# The shared C library, which is also the dynamic linker (as upstream
# builds it): its ld.so part runs first, loads the program's libraries,
# and counts itself as the libc.so.6 they need. Only the names in
# dynlst.txt may be taken over by a program or another library. The
# dynamic linker runs each object's initialisers, the program's too, so
# the start code finds none of its own to run (it does, linked
# statically).
cargo rustc --quiet --release --manifest-path ld_so/Cargo.toml "${flags[@]}" \
    -- --emit obj="$out/ld_so.o" -C panic=abort
ld -shared -nostdlib -e _start --gc-sections -z noexecstack -z pack-relative-relocs \
    --dynamic-list=dynlst.txt --sort-common \
    --defsym=__preinit_array_start=0 --defsym=__preinit_array_end=0 \
    --defsym=__init_array_start=0 --defsym=__init_array_end=0 \
    --defsym=__fini_array_start=0 --defsym=__fini_array_end=0 \
    --whole-archive "$out/ld_so.o" "$out/librelibc.a" --no-whole-archive \
    -soname libc.so.6 -o "$lib/libc.so"
ln -sfn libc.so "$lib/libc.so.6"
ln -sfn libc.so "$lib/ld64.so.1"
# Panics abort, so nothing unwinds: the unwinder is a set of stubs.
cc -c -O2 -ffreestanding -fno-stack-protector -o "$out/unwind.o" "$port/unwind.c"
rm -f "$lib/libgcc_eh.a"
ar rcs "$lib/libgcc_eh.a" "$out/unwind.o"
# Rust programs linked dynamically ask for libgcc_s instead.
ln -sfn libgcc_eh.a "$lib/libgcc_s.a"
# Each C++ program and shared library has its own __dso_handle
# (tools/jarvis-c++.sh links it in).
cc -c -O2 -fPIC -ffreestanding -fno-stack-protector -o "$lib/dso_handle.o" "$port/dso_handle.c"
# Compiler support routines come from Rust's compiler-builtins; math is in
# libc. These are empty so that `-lgcc`, `-lm` and friends resolve.
for empty in gcc m pthread dl rt; do
    rm -f "$lib/lib$empty.a"
    ar rcs "$lib/lib$empty.a"
done
# The C headers, for C programs (tools/jarvis-cc.sh), made as relibc's
# Makefile makes them: its fixed headers, openlibm's math headers, and
# the rest generated from the Rust sources with cbindgen.
if ! command -v cbindgen >/dev/null; then
    echo "build-relibc: cbindgen is needed for the C headers: cargo install cbindgen" >&2
    exit 1
fi
include="$sysroot/include"
rm -rf "$include"
mkdir -p "$include"
cp -r include/* "$include"
cp openlibm/include/*.h openlibm/src/*.h "$include"
for header in $(find src/header -mindepth 1 -maxdepth 1 -type d -not -name "_*" -not -name math -printf "%f\n"); do
    [ -f "src/header/$header/cbindgen.toml" ] || continue
    out="$include/$(echo "$header" | sed 's/_/\//g').h"
    mkdir -p "$(dirname "$out")"
    cat "src/header/$header/cbindgen.toml" cbindgen.globdefs.toml |
        cbindgen "src/header/$header/mod.rs" --config=/dev/stdin --output "$out" 2>/dev/null
done
# The compiler brings its own, which work with _Atomic types; relibc's
# does not.
rm -f "$include/stdatomic.h"
echo "relibc for Jarvis installed in $sysroot"

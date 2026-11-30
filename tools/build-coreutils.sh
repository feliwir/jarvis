#!/usr/bin/env bash
# Builds a subset of the uutils coreutils for Jarvis as one multi-call
# binary, target/ports/coreutils/.../coreutils. Each utility is reached
# through a link named after it; init makes those links in /bin.
#
# uutils is fetched at a pinned release and built unchanged, with Rust's
# std for x86_64-unknown-redox, linked against relibc for Jarvis.
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
src="$root/target/ports/coreutils"
tag=0.13.0
commit=07b76df463390fd56856725201ae52df5df0a063

# uutils' build script asks to rerun for a file its release lacks, so cargo
# would rebuild every time; skip it when the binary is newer than what it
# depends on.
binary="$src/target/x86_64-unknown-redox/release/coreutils"
if [ -f "$binary" ] && [ -z "$(find "$root/target/sysroot/lib/libc.a" \
        "$root/tools/coreutils.txt" "$0" -newer "$binary" -print -quit)" ]; then
    exit 0
fi

# The utilities to build, as listed in tools/coreutils.txt.
utils="$(grep -v '^#' "$root/tools/coreutils.txt" | tr '\n' ' ')"

if [ ! -d "$src/.git" ]; then
    mkdir -p "$(dirname "$src")"
    git -c advice.detachedHead=false clone --quiet --depth 1 --branch "$tag" \
        https://github.com/uutils/coreutils.git "$src"
fi
if [ "$(git -C "$src" rev-parse HEAD)" != "$commit" ]; then
    echo "coreutils $tag is at $(git -C "$src" rev-parse HEAD), expected $commit" >&2
    exit 1
fi

unset RUSTUP_TOOLCHAIN RUSTFLAGS CARGO_TARGET_DIR CARGO_BUILD_TARGET
echo "build-coreutils: building the coreutils" >&2
cd "$src"
CARGO_TARGET_X86_64_UNKNOWN_REDOX_LINKER="$root/tools/jarvis-ld.sh" \
RUSTFLAGS="-C relocation-model=static -C target-feature=+crt-static" \
CARGO_PROFILE_RELEASE_STRIP=true \
CARGO_PROFILE_RELEASE_PANIC=abort \
    cargo +stable build --quiet --release --target x86_64-unknown-redox \
        --no-default-features --features "$(echo $utils | tr ' ' ',')"

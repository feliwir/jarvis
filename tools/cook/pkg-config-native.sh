#!/bin/sh
# pkg-config for the build machine (meson's native dependencies, such as
# wayland-scanner): the host's own .pc files, not the recipe's sysroot
# that cook points pkg-config at. JARVIS_NATIVE_PKG_CONFIG_PATH adds
# directories (tools a recipe builds for the host first).
exec env -u PKG_CONFIG_SYSROOT_DIR -u PKG_CONFIG_LIBDIR \
    PKG_CONFIG_PATH="${JARVIS_NATIVE_PKG_CONFIG_PATH:-}" pkg-config "$@"

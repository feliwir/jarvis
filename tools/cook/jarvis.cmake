# CMake toolchain file for Jarvis (cook's cmake template): cross-compiling
# with tools/jarvis-cc.sh, static libraries, the recipe's sysroot first.
set(CMAKE_SYSTEM_NAME Generic)
set(CMAKE_SYSTEM_PROCESSOR x86_64)
# A Unix all the same: CMake's Unix defaults (lib prefixes, paths).
set(UNIX 1)
get_filename_component(_jarvis_root "${CMAKE_CURRENT_LIST_DIR}/../.." ABSOLUTE)
set(CMAKE_C_COMPILER "${_jarvis_root}/tools/jarvis-cc.sh")
set(CMAKE_AR ar)
set(CMAKE_RANLIB ranlib)
set(CMAKE_FIND_ROOT_PATH "$ENV{SYSROOT}" "${_jarvis_root}/target/sysroot")
set(CMAKE_FIND_ROOT_PATH_MODE_PROGRAM NEVER)
set(CMAKE_FIND_ROOT_PATH_MODE_LIBRARY ONLY)
set(CMAKE_FIND_ROOT_PATH_MODE_INCLUDE ONLY)
set(CMAKE_FIND_ROOT_PATH_MODE_PACKAGE ONLY)
set(BUILD_SHARED_LIBS OFF CACHE BOOL "Jarvis links statically for now")

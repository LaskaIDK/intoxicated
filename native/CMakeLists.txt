cmake_minimum_required(VERSION 3.16)
project(cordial_native LANGUAGES C CXX)

set(CMAKE_CXX_STANDARD 17)
set(CMAKE_CXX_STANDARD_REQUIRED ON)
set(CMAKE_POSITION_INDEPENDENT_CODE ON)

# Clang is not a preference. AOSP bionic uses C11 _Atomic inside C++ headers
# (bionic_elf_tls.h, bionic_fdsan.h) — a Clang extension GCC rejects, producing
# 144 errors on an otherwise clean tree. See docs/base-evaluation.md §2.1.
if(NOT CMAKE_CXX_COMPILER_ID MATCHES "Clang")
  message(FATAL_ERROR
    "The native subtree requires Clang (found ${CMAKE_CXX_COMPILER_ID}). "
    "AOSP bionic does not build with GCC.")
endif()

# The AOSP bionic linker, via minecraft-linux's host wrapper. Target: `linker`.
add_subdirectory(${CMAKE_CURRENT_SOURCE_DIR}/../third_party/mcpelauncher-linker
                 ${CMAKE_CURRENT_BINARY_DIR}/mcpelauncher-linker)

# Undo the upstream `-DPATH_MAX=256`, which is a stack overflow waiting for a
# long enough path.
#
# third_party/mcpelauncher-linker/CMakeLists.txt does:
#
#     target_compile_definitions(linker PRIVATE PATH_MAX=256 _GNU_SOURCE)
#
# so every `char buf[PATH_MAX]` in the linker port is 256 bytes — seven of them,
# in linker.cpp, linker_utils.cpp, linker_main.cpp and linker_config.cpp — while
# the `realpath`, `readlink` and `snprintf` those buffers are handed to are the
# *host's*, which are entitled to write up to the real PATH_MAX of 4096.
#
# glibc caught it. Inside the Flatpak, whose runtime fortifies these calls, the
# client aborted at linker init with `*** buffer overflow detected ***`, and the
# check reads exactly this:
#
#     lea    -0x130(%rbp),%rsi
#     mov    $0x100,%edx          ; 256, the buffer this define created
#     call   __realpath_chk@plt   ; refuses anything under PATH_MAX
#
# The host build makes the same calls through plain `realpath@plt` with no
# `__realpath_chk` anywhere in the binary, so it has carried the same undersized
# buffers unchecked for as long as this has existed. **The host build working is
# the less trustworthy of the two results**, not the baseline the Flatpak
# departed from: a resolved path over 256 bytes smashes that stack frame there
# today and nothing reports it.
#
# Corrected to 4096 rather than deleted, and the difference was measured. The
# first attempt removed the define outright on the theory that `<limits.h>`
# would then supply the real value; the build failed immediately with
#
#     linker_utils.cpp:216:22: error: use of undeclared identifier 'PATH_MAX'
#
# because these translation units are compiled with `-include compat.h` against
# `include/`, and never see a `<limits.h>` that defines it. Supplying the macro
# is exactly why upstream's line exists. Only its value was wrong.
#
# 4096 is what the kernel uapi header in this same submodule says
# (bionic/libc/kernel/uapi/linux/limits.h), and what both this host and the
# Flatpak SDK report from `<limits.h>` — checked, not assumed.
#
# Kept on our side rather than patched into the submodule because the Flatpak
# manifest pins that repository by commit and clones it fresh: a local edit
# there would fix `cargo build` and leave the package broken, which is the
# worse half to get right by accident.
get_target_property(_linker_defs linker COMPILE_DEFINITIONS)
list(REMOVE_ITEM _linker_defs "PATH_MAX=256")
list(APPEND _linker_defs "PATH_MAX=4096")
set_target_properties(linker PROPERTIES COMPILE_DEFINITIONS "${_linker_defs}")

# Thin extern "C" surface over the linker's C++ API, so Rust can drive it.
#
# `freebsd_abi.c` sits in this archive rather than beside freebsd_libc_compat.c
# because system_paths.cpp and netdb_compat.cpp call into it: the Linux flag,
# sockaddr and errno translation the engine needs on FreeBSD. It compiles to
# nothing anywhere else.
#
# Android liblog. Roblox narrates its own startup through it, so this is the
# runtime layer's most valuable diagnostic. It is not the source of
# onLogLine/onJoin: neither event exists, see the header of liblog.cpp.
#
# Audio is FreeBSD sound(4) only: `oss_device.cpp` opens and negotiates
# /dev/dsp*, `aaudio_oss.cpp` is the engine's libaaudio.so over it and
# `opensl_refusal.cpp` the link-time libOpenSLES.so symbols. Nothing is found,
# linked or dlopen'd for any of it: <sys/soundcard.h> is part of base.
add_library(cordial_liblog STATIC
  liblog.cpp system_paths.cpp netdb_compat.cpp oss_device.cpp aaudio_oss.cpp
  opensl_refusal.cpp thread_trace.cpp freebsd_abi.c)

# The /proc/self/maps rewrite system_paths.cpp serves the engine, checked on
# every build, because a check that only runs when asked for silently stops
# running. A wrong rewrite
# produces a plausible map and nothing fails until the anticheat reads it, so
# this pins the launcher layout's output byte for byte and checks that another
# HOME, APK and executable produce the same map.
add_executable(cordial_maps_rewrite_test EXCLUDE_FROM_ALL maps_rewrite_test.cpp)
add_custom_command(TARGET cordial_maps_rewrite_test POST_BUILD
  COMMAND cordial_maps_rewrite_test
  COMMENT "Running the /proc/self/maps rewrite checks")
add_dependencies(cordial_liblog cordial_maps_rewrite_test)

add_library(cordial_linker_shim STATIC shim.cpp freebsd_libc_compat.c fortify_chk.c syscall_trap.c)
target_link_libraries(cordial_linker_shim PUBLIC linker)

install(TARGETS cordial_linker_shim cordial_liblog linker ARCHIVE DESTINATION lib)

# Vendored x86-64 CPU feature emulator (see third_party/libbadcpu/README.md).
# Independent of the bionic subtree; built here so there is one native build.
#
# **Only on x86-64, and this is a build break rather than a nicety.**
# `cpuid.cpp` includes `<cpuid.h>` and calls `__get_cpuid`, neither of which
# exists on aarch64, so an ARM build fails at compile time here -- the first
# thing that breaks, before anything interesting has been attempted.
# `docs/multiarch.md` already says an ARM64 host "needs no feature emulator",
# and it also claims this is gated in the build; it was not, and the claim was
# written against a Meson build this project does not use.
#
# Nothing links it today: `crates/cordial-linker-sys/build.rs` names six
# archives and `badcpu` is not among them. So gating it costs exactly nothing
# and removes the first obstacle on a port nobody has started.
if(CMAKE_SYSTEM_PROCESSOR MATCHES "^(x86_64|amd64|AMD64)$")
  add_library(badcpu STATIC
    ../third_party/libbadcpu/src/badcpu.cpp
    ../third_party/libbadcpu/src/cpuid.cpp
    ../third_party/libbadcpu/src/decoder.cpp
    ../third_party/libbadcpu/src/emulator.cpp
    ../third_party/libbadcpu/src/signal_handler.cpp
  )
  target_include_directories(badcpu PUBLIC ../third_party/libbadcpu/include)
  install(TARGETS badcpu ARCHIVE DESTINATION lib)
endif()

# JNI virtual machine. Roblox's native code calls into Java through 518 statically
# registered natives and expects a JavaVM to call back into; libjnivm supplies both
# sides without a JVM. Debug mode is what makes VM::GenerateClassDump available —
# it records the Java classes and methods Roblox actually reaches for, which is the
# only reliable way to turn the framework-API inventory into a work queue.
set(JNIVM_ENABLE_DEBUG ON CACHE BOOL "" FORCE)

# JNIVM_ENABLE_TRACE printfs *every* JNI call libjnivm handles. That is
# genuinely how most of the framework surface was discovered — `String.getBytes`
# being unresolved on the text-entry path was found in exactly this output, and
# nothing else would have shown it.
#
# It is also ruinous to leave on. The engine polls `MotionEvent.getRawX`,
# `getRawY` and `getAxisValue` per pointer per frame, so this writes several
# thousand unbuffered lines a second, forever, on the hot path. It was on
# unconditionally and it made the whole machine lag, not just Cordial.
#
# So: off by default, and one flag to get it back when diagnosing.
#
#     cmake -DCORDIAL_JNI_TRACE=ON ...
#
# `--dump-classes` remains available without it (that is JNIVM_ENABLE_DEBUG,
# above, which costs nothing per call) and answers "what did Roblox reach for"
# for most purposes. Reach for the trace when the question is "and what happened
# when it did".
option(CORDIAL_JNI_TRACE "Log every JNI call libjnivm handles (very slow)" OFF)
set(JNIVM_ENABLE_TRACE ${CORDIAL_JNI_TRACE} CACHE BOOL "" FORCE)
set(JNIVM_ENABLE_TESTS OFF CACHE BOOL "" FORCE)
set(JNIVM_BUILD_EXAMPLES OFF CACHE BOOL "" FORCE)

# libjnivm's own seam, taken rather than patched. Its CMakeLists says
#
#     if(TARGET logger)
#         target_compile_definitions(jnivm PRIVATE HAVE_LOGGER)
#         target_link_libraries(jnivm PRIVATE logger)
#     endif()
#
# so defining a target with that name before the `add_subdirectory` below is the
# entire integration. Nothing in `third_party/` changes, which matters because
# the JNI surface is the part of this tree most likely to want a newer libjnivm
# and a vendored dependency carrying local edits is one nobody updates.
#
# What it captures is `Constructed Unresolved symbol` — the only notice Cordial
# gets that the engine asked for a Java class, method or field nobody has
# written. See `jnivm_logger/log.cpp`.
add_library(logger STATIC jnivm_logger/log.cpp)
target_include_directories(logger PUBLIC ${CMAKE_CURRENT_SOURCE_DIR}/jnivm_logger)
set_target_properties(logger PROPERTIES POSITION_INDEPENDENT_CODE ON)

add_subdirectory(${CMAKE_CURRENT_SOURCE_DIR}/../third_party/libjnivm
                 ${CMAKE_CURRENT_BINARY_DIR}/libjnivm EXCLUDE_FROM_ALL)

# `fmod_java.cpp` is the org.fmod Java side; it calls into oss_device.cpp in
# cordial_liblog for the device probe and the AudioDevice fallback.
add_library(cordial_jni_shim STATIC jni_shim.cpp android_classes.cpp game_activity.cpp init_params.cpp cookies.cpp fmod_java.cpp deeplink.cpp message_bus.cpp secure_values.cpp legacy_stdio.cpp platform_classes.cpp battery_status.cpp unanswered_classes.cpp)
target_link_libraries(cordial_jni_shim PUBLIC jnivm)

install(TARGETS cordial_jni_shim jnivm logger ARCHIVE DESTINATION lib)

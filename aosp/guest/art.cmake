# Stage art: ART and the libraries it opens at start-up, as Android ELF
# shared objects linked against the guest bionic and libc++, plus the
# dalvikvm and dex2oat executables. andruna-app runs these with
# andruna-linker (docs/plan/phase1/art-on-linker.md).
#
# The static parts come from aosp/CMakeLists.txt with
# ANDRUNA_AOSP_RUNTIME=ON (libart.cmake, art_elf.cmake, icu.cmake,
# libcore_natives.cmake, dex2oat.cmake). The library split is Android's
# where it matters at run time (one liblog, libbase, libnativehelper and
# libsigchain in front of libc and libart; libartpalette, libartbase,
# libdexfile and libprofile beside libart, ADR 0281); ART's other static
# libraries are folded into libart.so.

set(_empty "${CMAKE_CURRENT_BINARY_DIR}/empty.c")
file(WRITE "${_empty}" "")

# A shared object made of whole static libraries.
function(art_so target soname)
  add_library(${target} SHARED "${_empty}")
  set(wl)
  foreach(a ${ARGN})
    list(APPEND wl "$<LINK_LIBRARY:WHOLE_ARCHIVE,${a}>")
  endforeach()
  target_link_libraries(${target} PRIVATE ${wl})
  set_target_properties(${target} PROPERTIES OUTPUT_NAME "${soname}")
  guest_shared(${target} ${soname})
  # As Soong links shared objects: every reference resolved at link time.
  if(NOT target IN_LIST ART_UNDEFINED_OK)
    target_link_options(${target} PRIVATE -Wl,--no-undefined)
  endif()
endfunction()

set(ART_UNDEFINED_OK)

# libunwindstack.so: an Andruna stand-in that reports every unwind as
# unsupported (unwindstack_unavailable.cpp) until AOSP's libunwindstack is
# built. Only ART's native stack dumps use it.
add_library(unwindstack_so SHARED "${CMAKE_CURRENT_SOURCE_DIR}/unwindstack_unavailable.cpp")
target_include_directories(unwindstack_so PRIVATE
  "${AOSP}/system/unwinding/libunwindstack/include")
target_link_libraries(unwindstack_so PRIVATE aosp_android)
set_target_properties(unwindstack_so PROPERTIES OUTPUT_NAME libunwindstack.so)
guest_shared(unwindstack_so libunwindstack.so)
target_link_options(unwindstack_so PRIVATE -Wl,--no-undefined)

art_so(log_so liblog.so liblog)

art_so(base_so libbase.so libbase fmtlib)
target_link_libraries(base_so PRIVATE log_so)

art_so(nativehelper_so libnativehelper.so libnativehelper)
target_link_libraries(nativehelper_so PRIVATE log_so)

art_so(sigchain_so libsigchain.so libsigchain_static art_async_safe)
target_link_libraries(sigchain_so PRIVATE unwindstack_so base_so log_so)
# DF_1_GLOBAL (-z global), as Android links it: libsigchain joins the global
# group, so an app library in a class loader namespace (and the arm64
# translator's guest sigaction) finds its sigaction before libc's, and
# ART's fault handler sees implicit null and stack checks before a crash
# reporter's handler does.
target_link_options(sigchain_so PRIVATE -Wl,-z,global)

# ART's libraries beside libart.so, as in Android's ART APEX (ADR 0281). A
# shared library is named before anything that links its archive too: the
# linker then takes nothing from the archive.
art_so(artpalette_so libartpalette.so libartpalette)
target_link_libraries(artpalette_so PRIVATE base_so log_so)

art_so(artbase_so libartbase.so libartbase libtinyxml2)
target_link_libraries(artbase_so PRIVATE artpalette_so base_so log_so libziparchive libz)

art_so(dexfile_so libdexfile.so libdexfile)
target_link_libraries(dexfile_so PRIVATE
  artbase_so artpalette_so base_so log_so libziparchive libz)

art_so(profile_so libprofile.so libprofile)
target_link_libraries(profile_so PRIVATE
  dexfile_so artbase_so artpalette_so base_so log_so libziparchive libz)

set(ART_SPLIT profile_so dexfile_so artbase_so artpalette_so)

# libart.so: the runtime with the optimizing compiler, libelffile and the
# smaller libraries folded in.
art_so(art_so libart.so
  libart_runtime libart_compiler libelffile
  libnativebridge libnativeloader libcpu_features libprocinfo liblzma)
target_link_libraries(art_so PRIVATE
  ${ART_SPLIT}
  libziparchive liblz4 libz libcutils libutils
  sigchain_so nativehelper_so base_so log_so unwindstack_so "${SYSLIB}/libdl_android.so")

# dalvikvm (art/dalvikvm): finds libart.so through libnativehelper's
# JniInvocation, as on Android.
add_executable(dalvikvm "${AOSP}/art/dalvikvm/dalvikvm.cc")
target_include_directories(dalvikvm PRIVATE "${AOSP}/art/libartbase" "${AOSP}/bionic/libc/platform")
target_include_directories(dalvikvm PRIVATE $<TARGET_PROPERTY:libbase,INTERFACE_INCLUDE_DIRECTORIES>)
target_link_libraries(dalvikvm PRIVATE aosp_android art_defaults libnativehelper_headers
  nativehelper_so base_so log_so "${SYSLIB}/libdl_android.so")
guest_executable(dalvikvm)

# dex2oat (art/dex2oat), linked against libart.so (which holds the runtime,
# the compiler and libelffile), the libraries beside it and libart-dex2oat. The archive
# is named by file, not as a target, so that its static dependencies
# already in libart.so are not linked again.
add_executable(dex2oat $<TARGET_OBJECTS:dex2oat_main>)
add_dependencies(dex2oat dex2oat_main libart_dex2oat)
target_link_libraries(dex2oat PRIVATE
  -Wl,--whole-archive "$<TARGET_FILE:libart_dex2oat>" -Wl,--no-whole-archive
  art_so ${ART_SPLIT} sigchain_so nativehelper_so base_so log_so)
guest_executable(dex2oat)

# --- The JNI libraries ART loads at start-up (Runtime::InitNativeMethods) ----
#
#   libicuuc.so libicui18n.so libicu.so   ICU4C, and the NDK ICU API shim
#   libicu_jni.so                         ICU's JNI natives (android.icu)
#   libexpat.so                           XML parser
#   libandroidio.so                       AsynchronousCloseMonitor
#   libjavacore.so                        libcore's luni natives
#   libopenjdkjvm.so                      the JVM_* interface over libart.so
#   libopenjdk.so                         libcore's ojluni natives

art_so(icuuc_so libicuuc.so libicuuc)
target_link_libraries(icuuc_so PRIVATE libandroidicuinit libicuuc_stubdata base_so log_so)

art_so(icui18n_so libicui18n.so libicui18n)
target_link_libraries(icui18n_so PRIVATE icuuc_so)

art_so(icu_so libicu.so libicu_static)
target_link_libraries(icu_so PRIVATE icui18n_so icuuc_so)
target_link_options(icu_so PRIVATE "-Wl,--version-script,${AOSP}/external/icu/libicu/libicu.map.txt")

art_so(icu_jni_so libicu_jni.so libicu_jni)
target_link_libraries(icu_jni_so PRIVATE libcutils icui18n_so icuuc_so nativehelper_so base_so log_so)

art_so(expat_so libexpat.so libexpat)

art_so(androidio_so libandroidio.so libandroidio)
target_link_libraries(androidio_so PRIVATE log_so)
target_link_options(androidio_so PRIVATE "-Wl,--version-script,${AOSP}/libcore/libandroidio.map.txt")

art_so(javacore_so libjavacore.so libjavacore)
target_link_libraries(javacore_so PRIVATE libziparchive libz
  androidio_so icu_so expat_so nativehelper_so base_so log_so)
target_link_options(javacore_so PRIVATE "-Wl,--version-script,${AOSP}/libcore/libjavacore.map")

art_so(openjdkjvm_so libopenjdkjvm.so libopenjdkjvm)
target_link_libraries(openjdkjvm_so PRIVATE art_so ${ART_SPLIT} base_so log_so)

art_so(openjdk_so libopenjdk.so libopenjdk)
target_link_libraries(openjdk_so PRIVATE libfdlibm libz
  openjdkjvm_so androidio_so icu_so nativehelper_so base_so log_so "${SYSLIB}/libdl_android.so")

# --- Conscrypt (the com.android.conscrypt APEX's libraries) ------------------
#
#   libcrypto.so libssl.so   BoringSSL (boringssl.cmake)
#   libjavacrypto.so         Conscrypt's JNI natives (conscrypt.cmake)

art_so(crypto_so libcrypto.so libcrypto_static)
target_link_options(crypto_so PRIVATE -Wl,-Bsymbolic)

art_so(ssl_so libssl.so libssl)
target_link_libraries(ssl_so PRIVATE crypto_so)

art_so(javacrypto_so libjavacrypto.so libjavacrypto)
target_link_libraries(javacrypto_so PRIVATE ssl_so crypto_so log_so)

# libz.so: zlib as Android ships it to apps, one of the public libraries of
# their linker namespaces (ADR 0112), with zlib's symbol versions. The
# runtime's own libraries keep their static copies, as Soong links them.
art_so(z_so libz.so libz)
target_link_options(z_so PRIVATE
  "-Wl,--version-script,${AOSP}/external/zlib/libz.map.txt" -Wl,--undefined-version)

# libstdc++.so: bionic's (operator new and delete, __cxa_guard_*,
# __cxa_pure_virtual), another public library: NDK code built for the old
# "system" C++ runtime needs it. Built as bionic's Android.bp builds it,
# with bionic's <new> and its symbol versions.
set(_bl "${AOSP}/bionic/libc")
add_library(stdcxx_so SHARED "${_bl}/bionic/new.cpp" "${_bl}/bionic/__cxa_guard.cpp"
  "${_bl}/bionic/__cxa_pure_virtual.cpp")
target_include_directories(stdcxx_so BEFORE PRIVATE "${AOSP}/bionic/libstdc++/include" "${_bl}"
  $<TARGET_PROPERTY:liblog,INTERFACE_INCLUDE_DIRECTORIES>)
target_compile_options(stdcxx_so PRIVATE -nostdinc++ -fno-exceptions -fno-rtti)
target_link_libraries(stdcxx_so PRIVATE art_async_safe)
set_target_properties(stdcxx_so PROPERTIES OUTPUT_NAME libstdc++.so)
guest_shared(stdcxx_so libstdc++.so)
target_link_options(stdcxx_so PRIVATE -Wl,--no-undefined
  "-Wl,--version-script,${_bl}/libstdc++.map.txt" -Wl,--undefined-version)

# Everything the stage produces, in one directory (what andruna-app mounts
# as the ART module's library directory).
set(ART_OUT "${CMAKE_BINARY_DIR}/out")
add_custom_target(art_install ALL
  COMMAND "${CMAKE_COMMAND}" -E make_directory "${ART_OUT}"
  COMMAND "${CMAKE_COMMAND}" -E copy_if_different
    $<TARGET_FILE:log_so> $<TARGET_FILE:base_so> $<TARGET_FILE:nativehelper_so>
    $<TARGET_FILE:sigchain_so> $<TARGET_FILE:art_so> $<TARGET_FILE:dalvikvm>
    $<TARGET_FILE:artpalette_so> $<TARGET_FILE:artbase_so>
    $<TARGET_FILE:dexfile_so> $<TARGET_FILE:profile_so>
    $<TARGET_FILE:dex2oat> $<TARGET_FILE:icuuc_so> $<TARGET_FILE:icui18n_so>
    $<TARGET_FILE:icu_so> $<TARGET_FILE:icu_jni_so> $<TARGET_FILE:expat_so>
    $<TARGET_FILE:androidio_so> $<TARGET_FILE:javacore_so>
    $<TARGET_FILE:openjdkjvm_so> $<TARGET_FILE:openjdk_so> $<TARGET_FILE:unwindstack_so>
    $<TARGET_FILE:crypto_so> $<TARGET_FILE:ssl_so> $<TARGET_FILE:javacrypto_so>
    $<TARGET_FILE:z_so> $<TARGET_FILE:stdcxx_so>
    "${ART_OUT}"
  DEPENDS log_so base_so nativehelper_so sigchain_so art_so dalvikvm dex2oat ${ART_SPLIT}
    icuuc_so icui18n_so icu_so icu_jni_so expat_so androidio_so javacore_so
    openjdkjvm_so openjdk_so unwindstack_so crypto_so ssl_so javacrypto_so z_so stdcxx_so
  VERBATIM)

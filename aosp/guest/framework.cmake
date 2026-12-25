# Stage framework: the framework's native libraries built so far, as Android
# ELF shared objects, and andruna_app_process (docs/plan/phase2/
# framework-build.md). They link against the ART root's libraries
# (ANDRUNA_ART_ROOT, made by the art stage: liblog, libbase,
# libnativehelper and libc++ are the ones already in the process) and the
# binder stage's (ANDRUNA_SYSTEM_ROOT: libutils, libcutils, libbinder).
#
#   libandroidfw.so         resources (AssetManager2, ApkAssets, ResTable)
#   libandroid_runtime.so   AndroidRuntime and the JNI natives listed in
#                           aosp/modules/framework_natives.cmake, with
#                           libcutils and server_configurable_flags folded in
#   andruna_app_process     AndroidRuntime::start() for one main class
#   getprop                 the guest's /system/bin/getprop (ADR 0225)
#   mksh                    the guest's /system/bin/sh (ADR 0226)
#   toybox                  the other commands of /system/bin (ADR 0276)
#   libandroid.so           the NDK's libandroid (with the input natives;
#                           ADR 0113)
#   libframework-connectivity-jni.so
#                           NetworkUtils' natives without netd
#   libnetd_client.so       bionic's way to netd's DNS proxy, which lx
#                           answers (netd_client_proxy.cpp)
#   libstats_jni.so         StatsLog.writeImpl (framework-statsd): no
#                           statsd, atoms are dropped
#   libmediaparser-jni.so   MediaParser's one native (its metrics): no
#                           media.metrics service, the record is dropped
#   libframework-connectivity-tiramisu-jni.so
#                           TrafficStats' natives (Connectivity framework-t/jni,
#                           fetched by aosp/framework/build.py), socket
#                           tagging without netd
#   libsoundpool.so         SoundPool's natives on the host's decoders and
#                           WASAPI output (jni/soundpool.cpp, ADR 0114)
#   libmedia_jni.so         MediaPlayer's, MediaCodec's, MediaCodecList's
#                           and MediaExtractor's natives on the host's
#                           extractors, decoders and output (jni/media_*.cpp,
#                           ADR 0150)
#   libaudioeffect_jni.so   AudioEffect's and Visualizer's natives: no
#                           effects (jni/audioeffect_none.cpp)
#   libaaudio.so            the NDK's AAudio on the host's WASAPI streams
#   libOpenSLES.so          and its OpenSL ES (media/aaudio.cpp,
#                           media/opensles.cpp, ADR 0114)
#   libmediandk.so          the NDK's media library (mediandk.cmake, ADR 0198)
#   libcamera2ndk.so, libsync.so, libamidi.so
#                           the NDK's camera, fence and MIDI libraries (same
#                           file)
#   libpdfclient.so         PdfRenderer's natives on PDFium (ADR 0168)
#   librs_jni.so, libRS.so, libRS_internal.so, libRSDriver.so,
#   libRSCpuRef.so, libRSCacheDir.so
#                           RenderScript on the CPU reference driver, its
#                           intrinsics without a script compiler
#                           (renderscript.cmake, ADR 0222)

set(ANDRUNA_ART_ROOT "" CACHE PATH "The ART root of the art stage (out/guest/<arch>/art-root)")
if(NOT EXISTS "${ANDRUNA_ART_ROOT}/lib64/libnativehelper.so")
  message(FATAL_ERROR "ANDRUNA_ART_ROOT (${ANDRUNA_ART_ROOT}) has no lib64/libnativehelper.so; build the art stage first")
endif()

# ICU (libicuuc, libicui18n) for libandroid_runtime's SQLite.
foreach(n log base nativehelper icuuc icui18n icu sigchain)
  add_library(art_root_${n} SHARED IMPORTED)
  set_target_properties(art_root_${n} PROPERTIES IMPORTED_LOCATION "${ANDRUNA_ART_ROOT}/lib64/lib${n}.so")
endforeach()

# libutils, libcutils and libbinder of the binder stage (aosp/guest/binder).
set(ANDRUNA_SYSTEM_ROOT "" CACHE PATH "The system root of the binder stage (out/guest/<arch>/system-root)")
if(NOT EXISTS "${ANDRUNA_SYSTEM_ROOT}/lib64/libbinder.so")
  message(FATAL_ERROR "ANDRUNA_SYSTEM_ROOT (${ANDRUNA_SYSTEM_ROOT}) has no lib64/libbinder.so; build the binder stage first")
endif()
foreach(n utils cutils binder)
  add_library(system_root_${n} SHARED IMPORTED)
  set_target_properties(system_root_${n} PROPERTIES IMPORTED_LOCATION "${ANDRUNA_SYSTEM_ROOT}/lib64/lib${n}.so")
endforeach()

set(_empty "${CMAKE_CURRENT_BINARY_DIR}/empty.c")
file(WRITE "${_empty}" "")

# A shared object of whole static libraries (after WHOLE), linked like
# Soong links them, against the shared objects before WHOLE.
function(fw_so target soname)
  add_library(${target} SHARED "${_empty}")
  set(shared)
  set(wl)
  set(whole OFF)
  foreach(a ${ARGN})
    if(a STREQUAL "WHOLE")
      set(whole ON)
    elseif(whole)
      list(APPEND wl "$<LINK_LIBRARY:WHOLE_ARCHIVE,${a}>")
    else()
      list(APPEND shared ${a})
    endif()
  endforeach()
  # The shared objects first, so that the static libbase, liblog and
  # libandroidfw the AOSP targets carry are not linked in again.
  target_link_libraries(${target} PRIVATE art_root_log art_root_base art_root_nativehelper
    system_root_utils system_root_cutils ${shared} ${wl})
  set_target_properties(${target} PROPERTIES OUTPUT_NAME "${soname}")
  guest_shared(${target} ${soname})
  target_link_options(${target} PRIVATE -Wl,--no-undefined)
endfunction()

fw_so(androidfw_so libandroidfw.so system_root_binder WHOLE libandroidfw libincfs_utils)
target_link_libraries(androidfw_so PRIVATE libziparchive libz)

fw_so(android_runtime_so libandroid_runtime.so androidfw_so system_root_binder "${SYSLIB}/libdl_android.so"
  art_root_icuuc art_root_icui18n
  WHOLE libandroid_runtime_jni libserver_configurable_flags)
# dlopen of libhwui.so (aosp/guest/graphics/graphics_jni_loader.cpp).
target_link_libraries(android_runtime_so PRIVATE -ldl)
# The input natives link stage input's libinput.so when the system root
# has it (the same condition as in aosp/modules/framework_natives.cmake).
set(_fw_input OFF)
if(EXISTS "${ANDRUNA_SYSTEM_ROOT}/lib64/libinput.so" AND EXISTS "${ANDRUNA_INPUT_HEADERS}/android/os/InputChannelCore.h")
  set(_fw_input ON)
  add_library(system_root_input SHARED IMPORTED)
  set_target_properties(system_root_input PROPERTIES IMPORTED_LOCATION "${ANDRUNA_SYSTEM_ROOT}/lib64/libinput.so")
  target_link_libraries(android_runtime_so PRIVATE system_root_input)
endif()

# --- libandroid.so: the NDK's libandroid (ADR 0113) ----------------------------
# AOSP's sources for the native activity (ANativeActivity_*), input
# (AInputQueue, AInputEvent, AKeyEvent, AMotionEvent), the looper
# (ALooper), assets (AAssetManager, AAsset), configuration (AConfiguration),
# tracing (ATrace), shared memory (ASharedMemory) and OBB files (AObb*,
# AStorageManager), on libandroid_runtime, libinput and libandroidfw as
# on Android; Andruna's window conversions (on the view natives),
# sensors (on the sensor service client in libandroid_runtime, ADR 0167),
# and networks, thermal status and performance hints without netd and those
# HALs (jni/libandroid_services.cpp, ADR 0198).
# Exported through AOSP's libandroid.map.txt; the functions not built yet are not defined (--undefined-version). On Android
# libandroid.so holds libnativewindow, so the NDK's ANativeWindow_*
# functions are found through it: here it needs the hwui stage's
# libnativewindow.so, named by a link-only placeholder with that soname, and
# likewise libhwui.so for the system fonts (aosp/guest/hwui.cmake).
if(_fw_input)
  set(_na "${AOSP}/frameworks/base/native/android")
  set(_storage "${AOSP}/frameworks/base/libs/storage")
  add_library(nativewindow_link_only SHARED "${_empty}")
  set_target_properties(nativewindow_link_only PROPERTIES OUTPUT_NAME "libnativewindow.so"
    LIBRARY_OUTPUT_DIRECTORY "${CMAKE_CURRENT_BINARY_DIR}/link-only")
  guest_shared(nativewindow_link_only libnativewindow.so)
  # Likewise libnativedisplay.so (the hwui stage's): the NDK's
  # AChoreographer_* and ASurfaceTexture_* are its own exports, found
  # through libandroid.so as on Android (docs/decisions/0121).
  add_library(nativedisplay_link_only SHARED "${_empty}")
  set_target_properties(nativedisplay_link_only PROPERTIES OUTPUT_NAME "libnativedisplay.so"
    LIBRARY_OUTPUT_DIRECTORY "${CMAKE_CURRENT_BINARY_DIR}/link-only")
  guest_shared(nativedisplay_link_only libnativedisplay.so)

  add_library(android_ndk_so SHARED
    "${_na}/asset_manager.cpp" "${_na}/configuration.cpp" "${_na}/input.cpp"
    "${_na}/looper.cpp" "${_na}/native_activity.cpp" "${_na}/trace.cpp"
    "${_na}/sharedmem.cpp" "${_na}/obb.cpp" "${_na}/storage_manager.cpp"
    "${_storage}/IMountService.cpp" "${_storage}/IMountServiceListener.cpp"
    "${_storage}/IMountShutdownObserver.cpp" "${_storage}/IObbActionListener.cpp"
    "${_storage}/ObbInfo.cpp"
    "${CMAKE_CURRENT_SOURCE_DIR}/jni/libandroid_services.cpp"
    "${CMAKE_CURRENT_SOURCE_DIR}/jni/libandroid_window.cpp"
    "${CMAKE_CURRENT_SOURCE_DIR}/jni/libandroid_surface_control.cpp"
    "${CMAKE_CURRENT_SOURCE_DIR}/jni/sensor_ndk.cpp")
  foreach(lib libandroid_runtime_jni libutils_framework)
    target_include_directories(android_ndk_so PRIVATE
      $<TARGET_PROPERTY:${lib},INCLUDE_DIRECTORIES>)
  endforeach()
  # Makes sp<> from raw pointers, as Android builds it.
  set_source_files_properties("${_na}/storage_manager.cpp" PROPERTIES
    COMPILE_OPTIONS "-UANDROID_UTILS_REF_BASE_DISABLE_IMPLICIT_CONSTRUCTION")
  target_include_directories(android_ndk_so PRIVATE "${_na}/include_platform"
    "${_storage}/include")
  target_compile_definitions(android_ndk_so PRIVATE
    $<TARGET_PROPERTY:libandroid_runtime_jni,COMPILE_DEFINITIONS>)
  target_compile_options(android_ndk_so PRIVATE $<$<COMPILE_LANGUAGE:CXX>:-fno-rtti>
    "$<$<COMPILE_LANGUAGE:CXX>:SHELL:-include andruna/libcxx_compat.h>")
  set_target_properties(android_ndk_so PROPERTIES CXX_STANDARD 23 OUTPUT_NAME libandroid.so)
  target_link_libraries(android_ndk_so PRIVATE aosp_android android_runtime_so androidfw_so
    system_root_input system_root_binder system_root_utils system_root_cutils
    art_root_log art_root_nativehelper nativewindow_link_only nativedisplay_link_only
    hwui_link_only netd_client -ldl)
  target_link_options(android_ndk_so PRIVATE -Wl,--no-as-needed -Wl,--no-undefined
    "-Wl,--version-script,${_na}/libandroid.map.txt" -Wl,--undefined-version)
  guest_shared(android_ndk_so libandroid.so)
  set(_fw_ndk $<TARGET_FILE:android_ndk_so>)
  set(_fw_ndk_target android_ndk_so)
else()
  set(_fw_ndk)
  set(_fw_ndk_target)
endif()

# --- libjnigraphics.so: the NDK's bitmap functions (docs/decisions/0121) ------
# AOSP's bitmap.cpp (AndroidBitmap_getInfo, lockPixels, unlockPixels,
# getDataSpace, compress, getHardwareBuffer) on libhwui's ABitmap API, as on
# Android. libhwui.so is the hwui stage's, named here by a link-only
# placeholder with its soname; its ABitmap_* functions are bound when the
# library loads (libhwui is already in every app process). AImageDecoder
# (imagedecoder.cpp, on libhwui's ImageDecoder and Skia) needs HWUI's
# headers: it is built into the hwui stage's libandruna_view.so, and these
# AImageDecoder_* functions forward to it (jni/jnigraphics_decoder.cpp).
add_library(hwui_link_only SHARED "${_empty}")
set_target_properties(hwui_link_only PROPERTIES OUTPUT_NAME "libhwui.so"
  LIBRARY_OUTPUT_DIRECTORY "${CMAKE_CURRENT_BINARY_DIR}/link-only")
guest_shared(hwui_link_only libhwui.so)
set(_ng "${AOSP}/frameworks/base/native/graphics/jni")
add_library(jnigraphics_so SHARED "${_ng}/bitmap.cpp"
  "${CMAKE_CURRENT_SOURCE_DIR}/jni/jnigraphics_decoder.cpp")
target_include_directories(jnigraphics_so PRIVATE
  "${AOSP}/frameworks/base/libs/hwui/apex/include" "${AOSP}/frameworks/native/include"
  "${AOSP}/frameworks/native/libs/arect/include"
  "${AOSP}/frameworks/native/libs/nativewindow/include"
  "${AOSP}/frameworks/native/libs/nativebase/include" "${AOSP}/libnativehelper/include_jni"
  "${AOSP}/system/core/libcutils/include" "${AOSP}/system/core/libutils/include"
  "${AOSP}/system/logging/liblog/include")
target_link_libraries(jnigraphics_so PRIVATE aosp_android hwui_link_only art_root_log -ldl)
set_target_properties(jnigraphics_so PROPERTIES OUTPUT_NAME libjnigraphics.so)
guest_shared(jnigraphics_so libjnigraphics.so)
# Not --no-undefined: libhwui's ABitmap_* come from the placeholder's soname.
target_link_options(jnigraphics_so PRIVATE -Wl,--no-as-needed
  "-Wl,--version-script,${_ng}/libjnigraphics.map.txt" -Wl,--undefined-version)
list(APPEND _fw_ndk $<TARGET_FILE:jnigraphics_so>)
list(APPEND _fw_ndk_target jnigraphics_so)

# TrafficStats' natives, loaded by framework-connectivity-t.jar.
set(ANDRUNA_FRAMEWORK_OUT "${ANDRUNA_ROOT}/out/framework" CACHE PATH "aosp/framework/build.py's output")
set(_ctj "${ANDRUNA_FRAMEWORK_OUT}/deps/packages/modules/Connectivity/framework-t/jni")
if(NOT EXISTS "${_ctj}/android_net_TrafficStats.cpp")
  message(FATAL_ERROR "${_ctj} is missing; run aosp/framework/build.py first")
endif()
add_library(connectivity_t_jni SHARED "${_ctj}/android_net_TrafficStats.cpp" "${_ctj}/onload.cpp"
  "${CMAKE_CURRENT_SOURCE_DIR}/socket_tagging_unavailable.cpp")
target_include_directories(connectivity_t_jni PRIVATE
  "${AOSP}/libnativehelper/include" "${AOSP}/libnativehelper/include_jni"
  "${AOSP}/frameworks/native/include")
target_link_libraries(connectivity_t_jni PRIVATE aosp_android art_root_log art_root_nativehelper)
target_include_directories(connectivity_t_jni PRIVATE
  $<TARGET_PROPERTY:liblog,INTERFACE_INCLUDE_DIRECTORIES>)
set_target_properties(connectivity_t_jni PROPERTIES OUTPUT_NAME "libframework-connectivity-tiramisu-jni.so")
guest_shared(connectivity_t_jni libframework-connectivity-tiramisu-jni.so)
target_link_options(connectivity_t_jni PRIVATE -Wl,--no-undefined)

# NetworkUtils' natives (libframework-connectivity-jni.so, loaded by
# framework-connectivity's android.net.NetworkUtils): no netd; one network,
# Windows' default (ADR 0095).
add_library(connectivity_jni SHARED "${CMAKE_CURRENT_SOURCE_DIR}/connectivity_jni_no_netd.cpp")
target_link_libraries(connectivity_jni PRIVATE aosp_android art_root_log art_root_nativehelper
  netd_client)
target_include_directories(connectivity_jni PRIVATE
  "${AOSP}/libnativehelper/include" "${AOSP}/libnativehelper/include_jni"
  "${AOSP}/libnativehelper/header_only_include"
  $<TARGET_PROPERTY:liblog,INTERFACE_INCLUDE_DIRECTORIES>)
set_target_properties(connectivity_jni PROPERTIES OUTPUT_NAME "libframework-connectivity-jni.so")
guest_shared(connectivity_jni libframework-connectivity-jni.so)
target_link_options(connectivity_jni PRIVATE -Wl,--no-undefined)

# netd's client (libnetd_client.so, loaded by libc at start): name lookups
# go to the DNS proxy lx answers at /dev/socket/dnsproxyd, and so do the raw
# queries of libandroid.so and libframework-connectivity-jni.so (ADR 0065).
add_library(netd_client SHARED "${CMAKE_CURRENT_SOURCE_DIR}/netd_client_proxy.cpp")
target_link_libraries(netd_client PRIVATE aosp_android)
target_compile_options(netd_client PRIVATE -fvisibility=hidden)
set_target_properties(netd_client PROPERTIES OUTPUT_NAME "libnetd_client.so")
guest_shared(netd_client libnetd_client.so)
target_link_options(netd_client PRIVATE -Wl,--no-undefined)

# StatsLog's natives (libstats_jni.so, loaded by framework-statsd's
# android.util.StatsLog): no statsd, atoms are dropped.
add_library(stats_jni SHARED "${CMAKE_CURRENT_SOURCE_DIR}/stats_jni_dropped.cpp")
target_link_libraries(stats_jni PRIVATE aosp_android art_root_log)
target_include_directories(stats_jni PRIVATE
  "${AOSP}/libnativehelper/include_jni"
  $<TARGET_PROPERTY:liblog,INTERFACE_INCLUDE_DIRECTORIES>)
set_target_properties(stats_jni PROPERTIES OUTPUT_NAME "libstats_jni.so")
guest_shared(stats_jni libstats_jni.so)
target_link_options(stats_jni PRIVATE -Wl,--no-undefined)

# MediaParser's native (libmediaparser-jni.so, loaded by its static
# initializer): no media.metrics service, the record is dropped.
add_library(mediaparser_jni SHARED "${CMAKE_CURRENT_SOURCE_DIR}/mediaparser_jni_dropped.cpp")
target_link_libraries(mediaparser_jni PRIVATE aosp_android)
target_include_directories(mediaparser_jni PRIVATE "${AOSP}/libnativehelper/include_jni")
set_target_properties(mediaparser_jni PROPERTIES OUTPUT_NAME "libmediaparser-jni.so")
guest_shared(mediaparser_jni libmediaparser-jni.so)
target_link_options(mediaparser_jni PRIVATE -Wl,--no-undefined)

# SoundPool's natives, and MediaPlayer's, MediaCodec's, MediaExtractor's and
# MediaMetadataRetriever's, on the host's decoders and output (ADR 0114,
# ADR 0150, ADR 0277; aosp/guest/jni/soundpool.cpp, media_*.cpp), and
# AudioEffect's and Visualizer's without effects (audioeffect_none.cpp).
foreach(t soundpool audioeffect_jni media_jni)
  if(t STREQUAL "soundpool")
    set(_src "${CMAKE_CURRENT_SOURCE_DIR}/jni/soundpool.cpp")
  elseif(t STREQUAL "audioeffect_jni")
    set(_src "${CMAKE_CURRENT_SOURCE_DIR}/jni/audioeffect_none.cpp")
  else()
    set(_src "${CMAKE_CURRENT_SOURCE_DIR}/jni/media_player.cpp"
      "${CMAKE_CURRENT_SOURCE_DIR}/jni/media_common.cpp"
      "${CMAKE_CURRENT_SOURCE_DIR}/jni/media_codec.cpp"
      "${CMAKE_CURRENT_SOURCE_DIR}/jni/media_extractor.cpp"
      "${CMAKE_CURRENT_SOURCE_DIR}/jni/media_retriever.cpp"
      "${CMAKE_CURRENT_SOURCE_DIR}/jni/media_descrambler.cpp"
      "${CMAKE_CURRENT_SOURCE_DIR}/jni/media_muxer.cpp"
      "${CMAKE_CURRENT_SOURCE_DIR}/media/input_surface.cpp"
      "${CMAKE_CURRENT_SOURCE_DIR}/jni/media_recorder.cpp")
  endif()
  add_library(${t}_none SHARED ${_src})
  target_link_libraries(${t}_none PRIVATE aosp_android art_root_log art_root_nativehelper -ldl)
  target_include_directories(${t}_none PRIVATE
    "${AOSP}/libnativehelper/include_jni" "${AOSP}/libnativehelper/include"
    "${AOSP}/libnativehelper/include_platform_header_only"
    "${CMAKE_CURRENT_SOURCE_DIR}/media"
    $<TARGET_PROPERTY:liblog,INTERFACE_INCLUDE_DIRECTORIES>)
  set_target_properties(${t}_none PROPERTIES OUTPUT_NAME "lib${t}.so")
  guest_shared(${t}_none lib${t}.so)
  target_link_options(${t}_none PRIVATE -Wl,--no-undefined)
endforeach()

# The NDK's audio libraries on the host's WASAPI streams (ADR 0114;
# aosp/guest/media/andruna_audio.h). Their host functions are weak: the
# libraries load without the host and report no audio service.
foreach(t aaudio OpenSLES)
  if(t STREQUAL "aaudio")
    set(_src "${CMAKE_CURRENT_SOURCE_DIR}/media/aaudio.cpp")
  else()
    set(_src "${CMAKE_CURRENT_SOURCE_DIR}/media/opensles.cpp")
  endif()
  # native_player.cpp: the players register with the audio service over
  # Binder (ADR 0115), with the binder stage's libbinder.
  add_library(${t} SHARED "${_src}" "${CMAKE_CURRENT_SOURCE_DIR}/media/native_player.cpp")
  target_include_directories(${t} PRIVATE "${CMAKE_CURRENT_SOURCE_DIR}/media"
    "${AOSP}/frameworks/native/libs/binder/include"
    $<TARGET_PROPERTY:libandroid_runtime_jni,INTERFACE_INCLUDE_DIRECTORIES>)
  target_compile_definitions(${t} PRIVATE ANDROID_UTILS_REF_BASE_DISABLE_IMPLICIT_CONSTRUCTION)
  # libbinder is built without RTTI.
  target_compile_options(${t} PRIVATE -fno-rtti)
  target_link_libraries(${t} PRIVATE aosp_android system_root_binder system_root_utils
    art_root_log)
  target_compile_options(${t} PRIVATE -fvisibility=hidden)
  set_target_properties(${t} PROPERTIES OUTPUT_NAME "lib${t}.so")
  guest_shared(${t} lib${t}.so)
  target_link_options(${t} PRIVATE -Wl,--no-undefined)
endforeach()

# --- libpdfclient.so: PdfRenderer's natives (ADR 0168) -------------------------
# MediaProvider's pdf/framework/libs/pdfClient (fetched by
# aosp/framework/build.py, its test data left out) on PDFium
# (aosp/modules/pdfium.cmake), as Android builds it: libpdfium_static,
# libjnigraphics for the bitmaps, liblog, libbase's logging, libicu
# (the ART root's libicu.so, the NDK's ICU), libz; only Java_* and JNI_* exported
# (jni.lds). android.graphics.pdf.PdfDocumentProxy loads it with
# System.loadLibrary("pdfclient").
include("${ANDRUNA_ROOT}/aosp/modules/pdfium.cmake")
set(_pdfc "${ANDRUNA_FRAMEWORK_OUT}/deps/packages/providers/MediaProvider/pdf/framework/libs/pdfClient")
if(NOT EXISTS "${_pdfc}/pdf_document_jni.cc")
  message(FATAL_ERROR "${_pdfc} is missing; run aosp/framework/build.py first")
endif()
file(GLOB _pdfc_srcs "${_pdfc}/*.cc" "${_pdfc}/utils/*.cc")
list(FILTER _pdfc_srcs EXCLUDE REGEX "_test\\.cc$")
add_library(pdfclient SHARED ${_pdfc_srcs})
target_include_directories(pdfclient PRIVATE "${_pdfc}"
  "${AOSP}/libnativehelper/include_jni"
  "${AOSP}/frameworks/base/native/graphics/jni/include"
  "${AOSP}/frameworks/native/include"
  "${AOSP}/system/libbase/include"
  $<TARGET_PROPERTY:liblog,INTERFACE_INCLUDE_DIRECTORIES>)
target_link_libraries(pdfclient PRIVATE aosp_android libpdfium_static libft2_pdf libpng_pdf
  libjpeg_pdf libz jnigraphics_so art_root_log art_root_base art_root_icu -ldl)
target_compile_options(pdfclient PRIVATE -w -Wno-error)
set_target_properties(pdfclient PROPERTIES CXX_STANDARD 20 CXX_EXTENSIONS ON
  OUTPUT_NAME "libpdfclient.so")
guest_shared(pdfclient libpdfclient.so)
target_link_options(pdfclient PRIVATE -Wl,--no-undefined -Wl,--icf=all
  "-Wl,--version-script,${_pdfc}/jni.lds")

include("${CMAKE_CURRENT_SOURCE_DIR}/mediandk.cmake")
include("${CMAKE_CURRENT_SOURCE_DIR}/renderscript.cmake")

add_executable(andruna_app_process "${CMAKE_CURRENT_SOURCE_DIR}/andruna_app_process.cpp")
# Only the headers of the static libraries: their code is in the .so files.
foreach(lib libandroid_runtime_jni libutils_framework)
  target_include_directories(andruna_app_process PRIVATE
    $<TARGET_PROPERTY:${lib},INTERFACE_INCLUDE_DIRECTORIES>)
endforeach()
target_compile_definitions(andruna_app_process PRIVATE ANDROID_UTILS_REF_BASE_DISABLE_IMPLICIT_CONSTRUCTION)
target_compile_options(andruna_app_process PRIVATE -fno-rtti)
target_link_libraries(andruna_app_process PRIVATE aosp_android android_runtime_so androidfw_so
  system_root_utils system_root_cutils art_root_log art_root_base art_root_nativehelper)
# libsigchain in app_process's DT_NEEDED, as Android's app_process has it:
# every library of the process (an app's native code and the translator's
# guest sigaction included) then finds libsigchain's sigaction before
# libc's, so ART's fault handler sees the faults of its implicit null and
# stack checks before an app's handler does. app_process calls none of
# its functions; the link keeps it (the guest link does not use
# --as-needed).
target_link_libraries(andruna_app_process PRIVATE art_root_sigchain)
# Andruna: --application starts the Binder thread pool of framework
# processes (the system server, ActivityThread) with the binder stage's
# libbinder.
target_link_libraries(andruna_app_process PRIVATE system_root_binder)
target_include_directories(andruna_app_process PRIVATE "${AOSP}/frameworks/native/libs/binder/include")
target_compile_definitions(andruna_app_process PRIVATE ANDRUNA_APP_PROCESS_BINDER=1)
guest_executable(andruna_app_process)

# The guest's /system/bin (ADR 0225): programs apps run with
# Runtime.exec or posix_spawn. Staged apart from the libraries, into the
# ART root's system-bin directory, which andruna-app mounts read-only.
add_executable(getprop "${CMAKE_CURRENT_SOURCE_DIR}/system_bin/getprop.cpp")
target_compile_options(getprop PRIVATE -fno-rtti -fno-exceptions)
guest_executable(getprop)
# mksh, Android's /system/bin/sh (ADR 0226), with the sources and the
# definitions of external/mksh's Android.bp (the android target's
# configuration of its Build.sh run), and ANDRUNA defined for its patch
# (external commands start with vfork). Installed as sh and as mksh.
set(MKSH "${AOSP}/external/mksh")
add_executable(mksh
  "${MKSH}/src/lalloc.c" "${MKSH}/src/edit.c" "${MKSH}/src/eval.c" "${MKSH}/src/exec.c"
  "${MKSH}/src/expr.c" "${MKSH}/src/funcs.c" "${MKSH}/src/histrap.c" "${MKSH}/src/jobs.c"
  "${MKSH}/src/lex.c" "${MKSH}/src/main.c" "${MKSH}/src/misc.c" "${MKSH}/src/shf.c"
  "${MKSH}/src/syn.c" "${MKSH}/src/tree.c" "${MKSH}/src/ulimit.c" "${MKSH}/src/var.c")
target_include_directories(mksh PRIVATE "${MKSH}/src")
target_link_libraries(mksh PRIVATE aosp_android)
target_compile_options(mksh PRIVATE -fno-asynchronous-unwind-tables -fno-strict-aliasing -fwrapv
  -Wno-deprecated-declarations)
target_compile_definitions(mksh PRIVATE
  ANDRUNA DEBUG_LEAKS MKSH_ASSUME_UTF8 MKSH_DONT_EMIT_IDSTRING "KSH_VERSIONNAME_VENDOR_EXT=\" Android\""
  MKSH_BUILDSH SETUID_CAN_FAIL_WITH_EAGAIN
  HAVE_STRING_POOLING=2 HAVE_ATTRIBUTE_BOUNDED=1 HAVE_ATTRIBUTE_FORMAT=1
  HAVE_ATTRIBUTE_NORETURN=1 HAVE_ATTRIBUTE_PURE=1 HAVE_ATTRIBUTE_UNUSED=1 HAVE_ATTRIBUTE_USED=1
  HAVE_SYS_TIME_H=1 HAVE_TIME_H=1 HAVE_BOTH_TIME_H=1 HAVE_SYS_BSDTYPES_H=0 HAVE_SYS_FILE_H=1
  HAVE_SYS_MKDEV_H=0 HAVE_SYS_MMAN_H=1 HAVE_SYS_PARAM_H=1 HAVE_SYS_RESOURCE_H=1
  HAVE_SYS_SELECT_H=1 HAVE_SYS_SYSMACROS_H=1 HAVE_BSTRING_H=0 HAVE_GRP_H=1 HAVE_IO_H=0
  HAVE_LIBGEN_H=1 HAVE_LIBUTIL_H=0 HAVE_PATHS_H=1 HAVE_STDINT_H=1 HAVE_STRINGS_H=1
  HAVE_TERMIOS_H=1 HAVE_ULIMIT_H=0 HAVE_VALUES_H=0 HAVE_CAN_INTTYPES=1 HAVE_CAN_UCBINTS=1
  HAVE_CAN_INT8TYPE=1 HAVE_CAN_UCBINT8=1 HAVE_SIG_T=1 HAVE_SYS_ERRLIST=0 HAVE_SYS_SIGNAME=1
  HAVE_SYS_SIGLIST=1 HAVE_FLOCK=1 HAVE_LOCK_FCNTL=1 HAVE_RLIMIT=1 HAVE_RLIM_T=1
  HAVE_GETRUSAGE=1 HAVE_GETSID=1 HAVE_GETTIMEOFDAY=1 HAVE_KILLPG=1 HAVE_MEMMOVE=1 HAVE_MKNOD=0
  HAVE_MMAP=1 HAVE_FTRUNCATE=1 HAVE_NICE=1 HAVE_REVOKE=0 HAVE_SETLOCALE_CTYPE=1
  HAVE_LANGINFO_CODESET=1 HAVE_SELECT=1 HAVE_SETRESUGID=1 HAVE_SETGROUPS=1 HAVE_STRERROR=1
  HAVE_STRSIGNAL=1 HAVE_STRLCPY=1 HAVE_FLOCK_DECL=1 HAVE_REVOKE_DECL=1
  HAVE_SYS_ERRLIST_DECL=0 HAVE_SYS_SIGLIST_DECL=1 HAVE_ST_MTIM=1 HAVE_ST_MTIMENSEC=0
  HAVE_PERSISTENT_HISTORY=0 MKSH_BUILD_R=593
  "MKSH_DEFAULT_PROFILEDIR=\"/system/etc\"" "MKSHRC_PATH=\"/system/etc/mkshrc\""
  "MKSH_DEFAULT_EXECSHELL=\"/system/bin/sh\"" "MKSH_DEFAULT_TMPDIR=\"/data/local\"")
guest_executable(mksh)
# toybox, Android's other commands (ADR 0276): the sources and options of
# external/toybox's Android.bp for a device, with Andruna's configuration
# (system_bin/toybox/generated/config.h). It is one library, and the program
# `toybox` has nothing but the library's main: build_guest.py installs a copy
# of it under the name of every command, which main looks at.
set(TOYBOX "${AOSP}/external/toybox")
file(READ "${TOYBOX}/Android.bp" _toybox_bp)
set(_toybox_sources)
foreach(n all_srcs linux_srcs device_srcs)
  if(NOT _toybox_bp MATCHES "\n${n} = \\[([^]]*)\\]")
    message(FATAL_ERROR "${TOYBOX}/Android.bp has no list ${n}")
  endif()
  string(REGEX MATCHALL "[A-Za-z0-9_/]+\\.c" _srcs "${CMAKE_MATCH_1}")
  list(APPEND _toybox_sources ${_srcs})
endforeach()
# SELinux's commands.
list(REMOVE_ITEM _toybox_sources toys/android/getenforce.c toys/android/load_policy.c
  toys/android/restorecon.c toys/android/runcon.c toys/android/setenforce.c toys/other/chcon.c)
list(TRANSFORM _toybox_sources PREPEND "${TOYBOX}/")
add_library(toybox_so SHARED ${_toybox_sources})
target_include_directories(toybox_so PRIVATE "${CMAKE_CURRENT_SOURCE_DIR}/system_bin/toybox"
  "${TOYBOX}/android/device" "${TOYBOX}"
  $<TARGET_PROPERTY:liblog,INTERFACE_INCLUDE_DIRECTORIES>)
target_compile_options(toybox_so PRIVATE -Os -funsigned-char -fno-asynchronous-unwind-tables)
target_compile_definitions(toybox_so PRIVATE "TOYBOX_VENDOR=\"-android\"")
target_link_libraries(toybox_so PRIVATE aosp_android libz art_root_log)
file(WRITE "${CMAKE_CURRENT_BINARY_DIR}/toybox.map" "{ global: main; local: *; };\n")
target_link_options(toybox_so PRIVATE -Wl,--no-undefined -Wl,--gc-sections
  "-Wl,--version-script,${CMAKE_CURRENT_BINARY_DIR}/toybox.map")
set_target_properties(toybox_so PROPERTIES OUTPUT_NAME "libtoybox.so")
guest_shared(toybox_so libtoybox.so)
add_executable(toybox "${_empty}")
target_link_libraries(toybox PRIVATE toybox_so)
guest_executable(toybox)
set(SYSTEM_BIN_OUT "${CMAKE_BINARY_DIR}/out-system-bin")
add_custom_target(system_bin_install ALL
  COMMAND "${CMAKE_COMMAND}" -E make_directory "${SYSTEM_BIN_OUT}"
  COMMAND "${CMAKE_COMMAND}" -E copy_if_different $<TARGET_FILE:getprop> "${SYSTEM_BIN_OUT}"
  COMMAND "${CMAKE_COMMAND}" -E copy_if_different $<TARGET_FILE:mksh> "${SYSTEM_BIN_OUT}/mksh"
  COMMAND "${CMAKE_COMMAND}" -E copy_if_different $<TARGET_FILE:mksh> "${SYSTEM_BIN_OUT}/sh"
  COMMAND "${CMAKE_COMMAND}" -E copy_if_different $<TARGET_FILE:toybox> "${SYSTEM_BIN_OUT}"
  DEPENDS getprop mksh toybox
  VERBATIM)

set(FW_OUT "${CMAKE_BINARY_DIR}/out")
add_custom_target(framework_install ALL
  COMMAND "${CMAKE_COMMAND}" -E make_directory "${FW_OUT}"
  COMMAND "${CMAKE_COMMAND}" -E copy_if_different
    $<TARGET_FILE:androidfw_so> $<TARGET_FILE:android_runtime_so> $<TARGET_FILE:toybox_so>
    $<TARGET_FILE:andruna_app_process> $<TARGET_FILE:connectivity_t_jni>
    $<TARGET_FILE:stats_jni> $<TARGET_FILE:mediaparser_jni> $<TARGET_FILE:connectivity_jni> $<TARGET_FILE:soundpool_none>
    $<TARGET_FILE:audioeffect_jni_none>
    $<TARGET_FILE:media_jni_none> $<TARGET_FILE:aaudio> $<TARGET_FILE:OpenSLES>
    $<TARGET_FILE:netd_client> $<TARGET_FILE:pdfclient> $<TARGET_FILE:mediandk>
    $<TARGET_FILE:camera2ndk> $<TARGET_FILE:sync_so> $<TARGET_FILE:amidi> ${_fw_ndk} ${_rs_files} "${FW_OUT}"
  DEPENDS androidfw_so android_runtime_so andruna_app_process connectivity_t_jni stats_jni mediaparser_jni
    connectivity_jni soundpool_none audioeffect_jni_none media_jni_none aaudio OpenSLES netd_client pdfclient mediandk
    camera2ndk sync_so amidi ${_fw_ndk_target} ${_rs_targets}
  VERBATIM)

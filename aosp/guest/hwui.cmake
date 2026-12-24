# Stage hwui: Skia and HWUI as guest libraries (docs/plan/phase3/hwui.md).
#
# Outputs (in this build directory, collected in hwui/out by build_guest.py):
#   skia_scene          tests/skia/skia_scene.cpp: a Skia scene (paths, codecs,
#                       HarfBuzz text with bidi) on the CPU raster back end and,
#                       when the GLES libraries are given, on Ganesh GL
#   libui.so            frameworks/native libui with Andruna's gralloc back end
#                       (Direct3D 11 textures, ADR 0062, ADR 0072)
#   libnativewindow.so  ANativeWindow_* and AHardwareBuffer_*
#   libgui.so           libgui (Surface, BufferQueue, consumers)
#   libnativedisplay.so AChoreographer, ASurfaceTexture
#   libhwui.so          libhwui_defaults with Skia and the android.graphics
#                       JNI, as Android links it (version script
#                       libhwui.map.txt, ADR 0072, ADR 0076)
#   libandroidfw.so     what the graphics JNI links (aosp/modules/libandroidfw.cmake)
#   libandruna_view.so  Andruna's view natives (Surface, SurfaceControl,
#                       BLASTBufferQueue) (aosp/guest/view/view.cmake);
#                       libandroid.so, which the graphics JNI looks up, is
#                       built with the framework's natives (ADR 0113)
#   hwui_scene          tests/hwui/hwui_scene.cpp: a RenderNode display list
#                       drawn by HWUI's render thread with SkiaOpenGLPipeline,
#                       linked with HWUI's objects as HWUI's own benchmark
#                       programs link libhwui statically
#   hwui_load           tests/hwui/hwui_load.cpp: loads libhwui.so with
#                       dlopen (every library it needs, every relocation)
#   and the binder stage's shared libraries (aosp/guest/binder/binder.cmake).
#
# GLES: ANDRUNA_GLES_DIR is the directory of andruna-gles' guest libraries
# (libEGL.so, libGLESv2.so, libandruna_gralloc.so:
# crates/andruna-gles/tools/build_guest.py, which writes out/gles/<arch>/guest).
# They are linked by soname, so programs find them on the guest library path
# at run time; their functions bind to the host's (__andruna_gles_resolve),
# which the loader provides, so executables link with --allow-shlib-undefined.

set(ANDRUNA_GLES_DIR "" CACHE PATH "andruna-gles guest libraries (libEGL.so, libGLESv2.so)")
set(_gles FALSE)
if(EXISTS "${ANDRUNA_GLES_DIR}/libEGL.so" AND EXISTS "${ANDRUNA_GLES_DIR}/libGLESv2.so")
  set(_gles TRUE)
else()
  message(STATUS "hwui: no GLES libraries in '${ANDRUNA_GLES_DIR}'; skia_scene is raster only")
endif()

# Skia's sources use exceptions in one place (SkRawCodec, not built) and
# otherwise follow Android's defaults.
add_executable(skia_scene "${ANDRUNA_ROOT}/tests/skia/skia_scene.cpp")
target_link_libraries(skia_scene PRIVATE libskia_shaper libskia)
target_link_options(skia_scene PRIVATE -Wl,--gc-sections)
if(_gles)
  target_compile_definitions(skia_scene PRIVATE SKIA_SCENE_GL)
  target_link_libraries(skia_scene PRIVATE
    "${ANDRUNA_GLES_DIR}/libEGL.so" "${ANDRUNA_GLES_DIR}/libGLESv2.so")
  # The GLES libraries call the host's __andruna_gles_resolve, which the
  # loader provides at run time (andruna-gles' own demo links the same way).
  target_link_options(skia_scene PRIVATE -Wl,--allow-shlib-undefined)
endif()
target_link_libraries(skia_scene PRIVATE liblog)
guest_executable(skia_scene)

if(NOT _gles)
  message(STATUS "hwui: libui, libgui and libhwui need the GLES libraries; not built")
  return()
endif()
if(NOT EXISTS "${ANDRUNA_GLES_DIR}/libandruna_gralloc.so")
  message(FATAL_ERROR "hwui: ${ANDRUNA_GLES_DIR}/libandruna_gralloc.so is missing "
    "(crates/andruna-gles/tools/build_guest.py)")
endif()

set(_fn "${AOSP}/frameworks/native")
set(_egl "${ANDRUNA_GLES_DIR}/libEGL.so")
set(_gles2 "${ANDRUNA_GLES_DIR}/libGLESv2.so")

# A shared library of the graphics stack: every symbol resolved at link time
# (-z defs), names in its version script that it does not define allowed
# (the parts of the map Andruna does not build yet).
function(graphics_shared target soname)
  if(ARGN)
    target_link_options(${target} PRIVATE "-Wl,--version-script=${ARGN}" -Wl,--undefined-version)
  endif()
  target_link_options(${target} PRIVATE -Wl,-z,defs)
  set_target_properties(${target} PROPERTIES OUTPUT_NAME ${soname})
  guest_shared(${target} ${soname})
endfunction()

# The AIDL code libgui and libnativewindow link (libgui_aidl_static).
add_library(graphics_gui_aidl INTERFACE)
target_link_libraries(graphics_gui_aidl INTERFACE
  gui_aidl_a gui_aidl_b gui_aidl_input gui_aidl_view binder_so)

# --- libui.so -----------------------------------------------------------------
add_library(graphics_ui_so SHARED)
target_link_libraries(graphics_ui_so PRIVATE libui_objects graphics_common_ndk
  composer3_ndk binder_ndk_so graphics_core "${ANDRUNA_GLES_DIR}/libandruna_gralloc.so")
graphics_shared(graphics_ui_so libui.so)

# --- libnativewindow.so ---------------------------------------------------------
add_library(graphics_nativewindow_so SHARED)
target_link_libraries(graphics_nativewindow_so PRIVATE libnativewindow_objects graphics_ui_so
  graphics_gui_aidl graphics_common_ndk binder_ndk_so graphics_core)
graphics_shared(graphics_nativewindow_so libnativewindow.so
  "${_fn}/libs/nativewindow/libnativewindow.map.txt")

# --- libgui.so -------------------------------------------------------------------
add_library(graphics_gui_so SHARED)
target_link_libraries(graphics_gui_so PRIVATE libgui_objects graphics_gui_aidl
  graphics_ui_so graphics_nativewindow_so graphics_common_ndk binder_ndk_so graphics_core
  "${_egl}" "${_gles2}")
graphics_shared(graphics_gui_so libgui.so)

# --- libnativedisplay.so -----------------------------------------------------------
add_library(graphics_nativedisplay_so SHARED)
target_link_libraries(graphics_nativedisplay_so PRIVATE libnativedisplay_objects
  graphics_gui_so graphics_ui_so graphics_nativewindow_so graphics_gui_aidl graphics_core
  "${_egl}" "${_gles2}")
graphics_shared(graphics_nativedisplay_so libnativedisplay.so
  "${_fn}/libs/nativedisplay/libnativedisplay.map.txt")

# The libraries libhwui's objects need besides its static ones.
add_library(graphics_hwui_deps INTERFACE)
target_link_libraries(graphics_hwui_deps INTERFACE graphics_gui_so graphics_ui_so
  graphics_nativewindow_so graphics_nativedisplay_so graphics_gui_aidl
  graphics_common_ndk binder_ndk_so binder_so graphics_core "${_egl}" "${_gles2}")

# --- libandroidfw.so ------------------------------------------------------------------
# What the graphics JNI links for assets and nine-patch chunks: the same
# library (aosp/modules/libandroidfw.cmake) as the framework stage's
# libandroidfw.so, which app processes load.
file(WRITE "${CMAKE_CURRENT_BINARY_DIR}/androidfw_so.c" "")
add_library(graphics_androidfw_so SHARED "${CMAKE_CURRENT_BINARY_DIR}/androidfw_so.c")
target_link_libraries(graphics_androidfw_so PRIVATE "$<LINK_LIBRARY:WHOLE_ARCHIVE,libandroidfw>"
  libincfs_utils libziparchive libz binder_so graphics_core)
graphics_shared(graphics_androidfw_so libandroidfw.so)

# --- libhwui.so ----------------------------------------------------------------------
# Skia is whole-archived, as Android's whole_static_libs: libhwui.so exports
# Skia's codec API to its platform users (libhwui.map.txt), and the
# android.graphics JNI (register_android_graphics_classes).
#
# The system fonts of the NDK's libandroid (ASystemFontIterator, AFontMatcher,
# AFont: frameworks/base/native/android/system_fonts.cpp) are in this library
# too: they read minikin's fonts of the process, and minikin is a static part
# of libhwui here. libandroid.so needs libhwui.so, so an app finds them through
# it (ADR 0113).
add_library(system_fonts_objects OBJECT
  "${AOSP}/frameworks/base/native/android/system_fonts.cpp")
hwui_target(system_fonts_objects)
target_compile_options(system_fonts_objects PRIVATE -fvisibility=default
  -fvisibility-inlines-hidden)
file(READ "${AOSP}/frameworks/base/libs/hwui/libhwui.map.txt" _hwui_map)
file(CONFIGURE OUTPUT "${CMAKE_CURRENT_BINARY_DIR}/libhwui.map.txt" CONTENT "${_hwui_map}
LIBANDROID_FONTS {
  global:
    ASystemFontIterator_*;
    AFontMatcher_*;
    AFont_*;
};
" @ONLY)
add_library(hwui_so SHARED)
target_link_libraries(hwui_so PRIVATE libhwui_objects libhwui_jni_objects system_fonts_objects
  "$<LINK_LIBRARY:WHOLE_ARCHIVE,libskia>" graphics_hwui_deps graphics_androidfw_so
  binder_ndk_so)
graphics_shared(hwui_so libhwui.so "${CMAKE_CURRENT_BINARY_DIR}/libhwui.map.txt")

# --- libandruna_view.so (docs/decisions/0085) -----------------------------------------
include("${CMAKE_CURRENT_LIST_DIR}/view/view.cmake")

# --- libandruna_overlay.so ----------------------------------------------------------
include("${CMAKE_CURRENT_LIST_DIR}/view/overlay.cmake")

# --- tests -------------------------------------------------------------------------
add_executable(hwui_scene "${ANDRUNA_ROOT}/tests/hwui/hwui_scene.cpp")
hwui_target(hwui_scene)
target_link_libraries(hwui_scene PRIVATE libhwui_objects libskia graphics_hwui_deps
  "${ANDRUNA_GLES_DIR}/libandruna_window.so")
target_link_options(hwui_scene PRIVATE -Wl,--allow-shlib-undefined)
guest_executable(hwui_scene)

add_executable(hwui_load "${ANDRUNA_ROOT}/tests/hwui/hwui_load.cpp")
target_link_libraries(hwui_load PRIVATE aosp_android -ldl)
guest_executable(hwui_load)
add_dependencies(hwui_load hwui_so)

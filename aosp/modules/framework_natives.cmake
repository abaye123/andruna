# The framework's native side, the part built so far (Android ELF only;
# docs/plan/phase2/framework-build.md). Static libraries, linked into the
# shared objects of aosp/guest/framework.cmake:
#
#   libutils_framework      libutils' and libcutils' headers (the code is
#                           the binder stage's libutils.so and libcutils.so)
#   libserver_configurable_flags
#   libincfs_utils          system/incremental_delivery incfs/util (map_ptr)
#   libandroidfw            frameworks/base/libs/androidfw, without the PNG
#                           sources (aapt2's crunching), BackupData /
#                           BackupHelpers (backup natives) and CursorWindow
#                           (database natives, needs libbinder's Parcel)
#   libmeminfo_framework    system/memory/libmeminfo's ProcMemInfo and
#                           Andruna's SysMemInfo::ReadMemInfo (sysmeminfo_proc.cpp)
#   libprocessgroup_unavailable
#                           libprocessgroup's API without cgroups
#                           (processgroup_unavailable.cpp)
#   libandroid_runtime_jni  frameworks/base/core/jni: AndroidRuntime and the
#                           JNI sources listed below
#   libsqlite               external/sqlite (sqlite.cmake), for the
#                           database natives
#
# Needs art_elf.cmake (libnativehelper_headers) and libartbase.cmake
# (aconfig_cc_library).

set(_fw "${AOSP}/frameworks/base")
set(_cu "${AOSP}/system/core/libutils")

# libutils_framework, libincfs_utils, framework_defaults and libandroidfw.
include("${CMAKE_CURRENT_LIST_DIR}/libandroidfw.cmake")

# --- server_configurable_flags ------------------------------------------------
add_library(libserver_configurable_flags STATIC
  "${AOSP}/system/server_configurable_flags/libflags/server_configurable_flags.cc")
target_include_directories(libserver_configurable_flags PUBLIC
  "${AOSP}/system/server_configurable_flags/libflags/include")
target_link_libraries(libserver_configurable_flags PUBLIC aosp_android libutils_framework)
target_link_libraries(libserver_configurable_flags PRIVATE framework_defaults)

# --- libmeminfo, libprocessgroup (android.os.Process) --------------------------
set(_mi "${AOSP}/system/memory/libmeminfo")
add_library(libmeminfo_framework STATIC
  "${_mi}/procmeminfo.cpp" "${_mi}/pageacct.cpp" "${_mi}/androidprocheaps.cpp"
  # Andruna: SysMemInfo::ReadMemInfo without the BPF and dmabuf readers of
  # sysmeminfo.cpp.
  "${CMAKE_CURRENT_LIST_DIR}/../guest/sysmeminfo_proc.cpp")
target_include_directories(libmeminfo_framework PUBLIC "${_mi}/include"
  "${_mi}/libdmabufinfo/include")
target_link_libraries(libmeminfo_framework PUBLIC aosp_android libbase libprocinfo)
set(_pg "${AOSP}/system/core/libprocessgroup")
# Andruna: no cgroups in the guest; every cgroup operation reports failure.
add_library(libprocessgroup_unavailable STATIC
  "${CMAKE_CURRENT_LIST_DIR}/../guest/processgroup_unavailable.cpp")
target_include_directories(libprocessgroup_unavailable PUBLIC "${_pg}/include"
  "${_pg}/include_platform")
target_link_libraries(libprocessgroup_unavailable PUBLIC aosp_android)
set_target_properties(libmeminfo_framework libprocessgroup_unavailable PROPERTIES CXX_STANDARD 23)
target_link_libraries(libmeminfo_framework PRIVATE framework_defaults)
target_link_libraries(libprocessgroup_unavailable PRIVATE framework_defaults)
# Headers AOSP's older libc++ included transitively (sysmeminfo.h uses
# std::vector without including it).
target_compile_options(libmeminfo_framework PRIVATE
  "$<$<COMPILE_LANGUAGE:CXX>:SHELL:-include andruna/libcxx_compat.h>")

# --- aconfig flag headers (all flags disabled, aosp/tools/aconfig_cc.py) ------
aconfig_cc_library(android_os_flags_lib "${_fw}/core/java/android/os/flags.aconfig")

# --- libandroid_runtime: the JNI sources built so far --------------------------
set(_jni "${_fw}/core/jni")
set(ANDRUNA_BINDER_HEADERS "" CACHE PATH "The binder stage's generated AIDL headers (out/guest/<arch>/binder/gen/binder/h)")
set(ANDRUNA_FRAMEWORK_JNI
  # source                                registration function
  "android_os_SystemClock.cpp"            register_android_os_SystemClock
  "android_util_CharsetUtils.cpp"         register_android_util_CharsetUtils
  "android_util_EventLog.cpp"             register_android_util_EventLog
  "android_util_Log.cpp"                  register_android_util_Log
  "android_util_AssetManager.cpp"         register_android_content_AssetManager
  "android_util_StringBlock.cpp"          register_android_content_StringBlock
  "android_util_XmlBlock.cpp"             register_android_content_XmlBlock
  # android.text.AndroidCharacter (mirrored characters, directionality,
  # East Asian widths) on ICU.
  "android_text_AndroidCharacter.cpp"     register_android_text_AndroidCharacter
  "android_content_res_ApkAssets.cpp"     register_android_content_res_ApkAssets
  "android_content_res_ResourceTimer.cpp" register_android_content_res_ResourceTimer
  "android_os_SystemProperties.cpp"       register_android_os_SystemProperties
  "android_os_MessageQueue.cpp"           register_android_os_MessageQueue
  "android_os_Trace.cpp"                  register_android_os_Trace
  "android_content_res_Configuration.cpp" register_android_content_res_Configuration
  # Binder, Parcel and ServiceManager on the binder stage's libbinder.
  "android_util_Binder.cpp"               register_android_os_Binder
  "android_os_Parcel.cpp"                 register_android_os_Parcel
  "android_os_ServiceManager.cpp"         register_android_os_ServiceManager
  "android_os_ServiceManagerNative.cpp"   register_android_os_ServiceManagerNative
  # The application shared memory and the property cache nonces
  # (ActivityThread.bindApplication, the system server).
  "com_android_internal_os_ApplicationSharedMemory.cpp" register_com_android_internal_os_ApplicationSharedMemory
  "android_app_PropertyInvalidatedCache.cpp" register_android_app_PropertyInvalidatedCache
  # android.os.Process (setArgV0, thread priorities, uids, memory): cgroup
  # operations fail (no cgroups), memory from /proc when the guest has it.
  "android_util_Process.cpp"              register_android_os_Process
  # android.os.GraphicsEnvironment (layers, ANGLE, the GPU stats sent to
  # the gpu service when it runs), on libgraphicsenv below.
  "android_os_GraphicsEnvironment.cpp"    register_android_os_GraphicsEnvironment
  # Activity.getDlWarning (performStart), ActivityThread's malloc controls.
  "android_app_Activity.cpp"              register_android_app_Activity
  "android_app_ActivityThread.cpp"        register_android_app_ActivityThread
  # The application's class loader (LoadedApk, ApplicationLoaders): no
  # linker namespace (patch 0006 of frameworks/base).
  "com_android_internal_os_ClassLoaderFactory.cpp" register_com_android_internal_os_ClassLoaderFactory
  # android.os.SharedMemory and MemoryIntArray on ashmem (memfd), the jar
  # verifier's StrictJarFile on libziparchive, property animation and
  # VirtualRefBasePtr: the remaining JNI of the start path that needs
  # nothing Andruna does not build.
  "android_os_SharedMemory.cpp"           register_android_os_SharedMemory
  "android_util_MemoryIntArray.cpp"       register_android_util_MemoryIntArray
  "android_util_jar_StrictJarFile.cpp"    register_android_util_jar_StrictJarFile
  "android_animation_PropertyValuesHolder.cpp" register_android_animation_PropertyValuesHolder
  "com_android_internal_util_VirtualRefBasePtr.cpp" register_com_android_internal_util_VirtualRefBasePtr
  # android.os.FileObserver on inotify (lx's), which editors and file
  # managers use to follow their folders.
  "android_util_FileObserver.cpp"         register_android_os_FileObserver
  # android.net.LocalSocket and LocalServerSocket on lx's AF_UNIX sockets
  # (libcutils' socket_local_* below), android.os.MemoryFile on ashmem and
  # android.hardware.SyncFence on libui's Fence (below).
  "android_net_LocalSocketImpl.cpp"       register_android_net_LocalSocketImpl
  "android_os_MemoryFile.cpp"             register_android_os_MemoryFile
  "android_hardware_SyncFence.cpp"        register_android_hardware_SyncFence
  # android.database: SQLite (aosp/modules/sqlite.cmake) and CursorWindow
  # (androidfw's, on ashmem and libbinder's Parcel).
  "android_database_CursorWindow.cpp"     register_android_database_CursorWindow
  "android_database_SQLiteConnection.cpp" register_android_database_SQLiteConnection
  "android_database_SQLiteGlobal.cpp"     register_android_database_SQLiteGlobal
  "android_database_SQLiteDebug.cpp"      register_android_database_SQLiteDebug
  "android_database_SQLiteRawStatement.cpp" register_android_database_SQLiteRawStatement
)
include("${CMAKE_CURRENT_LIST_DIR}/sqlite.cmake")
# The input natives (InputChannel, InputEventReceiver and InputEventSender
# on the app's Looper, KeyEvent, MotionEvent, KeyCharacterMap, InputDevice,
# VelocityTracker) on stage input's libinput.so (ADR 0053), when the
# system root has it (docs/plan/phase3/input-framework.md).
set(ANDRUNA_INPUT_HEADERS "" CACHE PATH "Stage input's generated AIDL headers (out/guest/<arch>/input/gen/input/h)")
set(_input_jni OFF)
if(EXISTS "${ANDRUNA_SYSTEM_ROOT}/lib64/libinput.so" AND EXISTS "${ANDRUNA_INPUT_HEADERS}/android/os/InputChannelCore.h")
  set(_input_jni ON)
  list(APPEND ANDRUNA_FRAMEWORK_JNI
    "android_view_InputChannel.cpp"       register_android_view_InputChannel
    "android_view_InputEventReceiver.cpp" register_android_view_InputEventReceiver
    "android_view_InputEventSender.cpp"   register_android_view_InputEventSender
    "android_view_KeyEvent.cpp"           register_android_view_KeyEvent
    "android_view_MotionEvent.cpp"        register_android_view_MotionEvent
    "android_view_KeyCharacterMap.cpp"    register_android_view_KeyCharacterMap
    "android_view_InputDevice.cpp"        register_android_view_InputDevice
    "android_view_VelocityTracker.cpp"    register_android_view_VelocityTracker
    # Made from the window's input channel (getInputTransferToken); of
    # libgui it takes only the header.
    "android_window_InputTransferToken.cpp" register_android_window_InputTransferToken
    # android.app.NativeActivity and the android.view.InputQueue it hands
    # to native code (ADR 0113); the window from Andruna's view natives
    # (aosp/guest/jni/native_activity_surface.cpp).
    "android_view_InputQueue.cpp"         register_android_view_InputQueue
    "android_app_NativeActivity.cpp"      register_android_app_NativeActivity)
else()
  message(STATUS "input natives not built: no libinput.so in ${ANDRUNA_SYSTEM_ROOT}/lib64 or no ANDRUNA_INPUT_HEADERS (build stage input)")
endif()
set(_srcs)
set(_inc "${CMAKE_CURRENT_BINARY_DIR}/gen/andruna_reg_jni")
file(MAKE_DIRECTORY "${_inc}")
set(_reg "// Generated by aosp/modules/framework_natives.cmake.\n")
string(APPEND _reg "        REG_JNI(register_com_android_internal_os_RuntimeInit),\n")
string(APPEND _reg "        REG_JNI(register_com_android_internal_os_ZygoteInit_nativeZygoteInit),\n")
# android.graphics, from libhwui.so (aosp/guest/graphics/graphics_jni_loader.cpp).
string(APPEND _reg "        REG_JNI(register_android_graphics_from_hwui),\n")
# android.view.DisplayEventReceiver on the compositor's display events
# (aosp/guest/view/display_event_receiver.cpp, ADR 0087).
string(APPEND _reg "        REG_JNI(register_android_view_DisplayEventReceiver),\n")
list(LENGTH ANDRUNA_FRAMEWORK_JNI _n)
math(EXPR _last "${_n} - 1")
foreach(i RANGE 0 ${_last} 2)
  math(EXPR j "${i} + 1")
  list(GET ANDRUNA_FRAMEWORK_JNI ${i} _s)
  list(GET ANDRUNA_FRAMEWORK_JNI ${j} _r)
  list(APPEND _srcs "${_jni}/${_s}")
  string(APPEND _reg "        REG_JNI(${_r}),\n")
endforeach()
# Natives whose AOSP sources need what Andruna does not build, answering as
# a device without the feature (aosp/guest/jni/andruna_jni.h).
set(_aj "${CMAKE_CURRENT_LIST_DIR}/../guest/jni")
set(ANDRUNA_LOCAL_JNI
  "perfetto_sdk_disabled.cpp"   register_andruna_perfetto_sdk
  "debug_partial.cpp"           register_andruna_os_Debug
  "features_unavailable.cpp"    register_andruna_features_unavailable
  "audio_none.cpp"              register_andruna_audio_none
  # After audio_none.cpp: replaces its output natives when the host has
  # audio (WASAPI, ADR 0114).
  "audio_wasapi.cpp"            register_andruna_audio_wasapi
  # android.hardware.Camera on the PC's cameras through the host (ADR 0151).
  "camera_legacy.cpp"           register_andruna_camera_legacy
  # Camera2 on the same cameras (ADR 0156): CameraMetadataNative on
  # libcamera_metadata, SurfaceUtils and the in-process camera device's
  # natives; PublicFormatUtils.
  "camera2_metadata.cpp"        register_andruna_camera2_metadata
  "public_format.cpp"           register_andruna_public_format
  "camera2_device.cpp"          register_andruna_camera2
  # SystemSensorManager on the PC's sensors through the system server's
  # sensorservice (ADR 0167).
  "sensor_jni.cpp"              register_andruna_sensors
)
list(LENGTH ANDRUNA_LOCAL_JNI _n)
math(EXPR _last "${_n} - 1")
foreach(i RANGE 0 ${_last} 2)
  math(EXPR j "${i} + 1")
  list(GET ANDRUNA_LOCAL_JNI ${i} _s)
  list(GET ANDRUNA_LOCAL_JNI ${j} _r)
  list(APPEND _srcs "${_aj}/${_s}")
  string(APPEND _reg "        REG_JNI(${_r}),\n")
endforeach()
# The sensor service's client, shared with libandroid's ASensor functions
# (aosp/guest/jni/andruna_sensors.h).
list(APPEND _srcs "${_aj}/sensor_client.cpp")
file(WRITE "${_inc}/andruna_reg_jni.inc.tmp" "${_reg}")
configure_file("${_inc}/andruna_reg_jni.inc.tmp" "${_inc}/andruna_reg_jni.inc" COPYONLY)

set(_local_socket_srcs
  "${AOSP}/system/core/libcutils/socket_local_client_unix.cpp"
  "${AOSP}/system/core/libcutils/socket_local_server_unix.cpp"
  "${AOSP}/system/core/libcutils/sockets_utils.cpp")
set(_fence_srcs
  "${AOSP}/frameworks/native/libs/ui/Fence.cpp"
  "${AOSP}/system/core/libsync/sync.c")
set_source_files_properties(${_local_socket_srcs} PROPERTIES
  COMPILE_OPTIONS -fvisibility=hidden)
# As libui is built: it makes strong pointers from new objects.
set_source_files_properties(${_fence_srcs} PROPERTIES COMPILE_OPTIONS
  "-fvisibility=hidden;-UANDROID_UTILS_REF_BASE_DISABLE_IMPLICIT_CONSTRUCTION")
add_library(libandroid_runtime_jni STATIC
  "${_jni}/AndroidRuntime.cpp" "${_jni}/core_jni_helpers.cpp" ${_srcs}
  # Andruna: tracing_perfetto's API on cutils' atrace (the perfetto SDK is
  # not built).
  "${CMAKE_CURRENT_LIST_DIR}/../guest/tracing_atrace.cpp"
  # The database natives' helpers and androidfw's CursorWindow (left out of
  # libandroidfw, which the hwui stage shares).
  "${_jni}/android_database_SQLiteCommon.cpp"
  "${_fw}/libs/androidfw/CursorWindow.cpp"
  # libcutils' local sockets, which LocalSocketImpl's natives call
  # (libcutils.so is built without them, aosp/modules/libcutils.cmake).
  ${_local_socket_srcs}
  # libui's Fence and libsync, which SyncFence's natives call; libui.so (the
  # hwui stage's) has its own, so these are not exported.
  ${_fence_srcs}
  # Andruna: the two hwbinder functions the Binder JNI reaches (no HIDL).
  "${CMAKE_CURRENT_LIST_DIR}/../guest/hwbinder_minimal.cpp"
  # Andruna: the android.graphics natives from libhwui.so (ADR 0076).
  "${CMAKE_CURRENT_LIST_DIR}/../guest/graphics/graphics_jni_loader.cpp"
  # libgraphicsenv (frameworks/native/libs/graphicsenv), which
  # GraphicsEnvironment's natives call; Android links it as a shared library.
  "${AOSP}/frameworks/native/libs/graphicsenv/FeatureOverrides.cpp"
  "${AOSP}/frameworks/native/libs/graphicsenv/GpuStatsInfo.cpp"
  "${AOSP}/frameworks/native/libs/graphicsenv/GraphicsEnv.cpp"
  "${AOSP}/frameworks/native/libs/graphicsenv/IGpuService.cpp"
  # Andruna: DisplayEventReceiver's natives on the compositor's display
  # event channel instead of libgui's SurfaceFlinger connection (ADR 0087).
  "${CMAKE_CURRENT_LIST_DIR}/../guest/view/display_event_receiver.cpp")
set_source_files_properties("${_jni}/AndroidRuntime.cpp" PROPERTIES COMPILE_OPTIONS
  "-include;${CMAKE_CURRENT_LIST_DIR}/../guest/graphics/graphics_jni_loader.h;-include;${_aj}/andruna_jni.h")
aconfig_cc_library(android_core_jni_flags_lib "${_jni}/flags.aconfig")
target_include_directories(libandroid_runtime_jni PUBLIC "${_jni}" "${_jni}/include")
target_include_directories(libandroid_runtime_jni PRIVATE
  "${_inc}" "${_aj}"
  # andruna_audio.h, the host's audio interface (ADR 0114).
  "${CMAKE_CURRENT_LIST_DIR}/../guest/media"
  "${AOSP}/frameworks/native/libs/tracing_perfetto/include"
  "${AOSP}/frameworks/native/libs/graphicsenv/include"
  "${AOSP}/frameworks/native/libs/ui/include"
  "${AOSP}/system/core/libsync/include"
  "${AOSP}/art/libnativeloader/include"
  "${AOSP}/art/libnativebridge/include"
  "${AOSP}/frameworks/native/include"
  "${AOSP}/bionic/libc/platform"
  "${AOSP}/libnativehelper/header_only_include"
  "${AOSP}/libnativehelper/include_platform"
  "${AOSP}/libnativehelper/include_platform_header_only"
  "${AOSP}/frameworks/native/libs/binder/include"
  "${AOSP}/frameworks/native/libs/binder/include_private"
  # libbinder's AIDL-generated headers (IServiceManager.h, ...), from the
  # binder stage's build.
  "${ANDRUNA_BINDER_HEADERS}"
  "${AOSP}/frameworks/native/libs/binder/ndk/include_platform"
  "${AOSP}/frameworks/native/libs/binder/ndk/include_ndk"
  "${AOSP}/frameworks/native/libs/binder/ndk/include_cpp"
  "${AOSP}/frameworks/native/libs/binderthreadstate/include"
  "${AOSP}/system/libhwbinder/include")
target_compile_definitions(libandroid_runtime_jni PRIVATE
  ANDROID_UTILS_REF_BASE_DISABLE_IMPLICIT_CONSTRUCTION
  ANDRUNA=1 U_USING_ICU_NAMESPACE=0 GL_GLEXT_PROTOTYPES EGL_EGLEXT_PROTOTYPES)
target_compile_options(libandroid_runtime_jni PRIVATE $<$<COMPILE_LANGUAGE:CXX>:-fno-rtti>)
set_target_properties(libandroid_runtime_jni PROPERTIES CXX_STANDARD 23)
target_link_libraries(libandroid_runtime_jni PUBLIC aosp_android libnativehelper_headers
  libandroidfw libutils_framework libserver_configurable_flags
  libmeminfo_framework libprocessgroup_unavailable
  android_os_flags_lib android_content_res_flags_lib android_core_jni_flags_lib
  libsqlite)
# android_text_AndroidCharacter.cpp; libandroid_runtime.so links libicuuc.so.
target_link_libraries(libandroid_runtime_jni PRIVATE libicuuc_headers icu4c_defaults)
# Headers AOSP's older libc++ included transitively (as the binder stage).
target_compile_options(libandroid_runtime_jni PRIVATE
  "$<$<COMPILE_LANGUAGE:CXX>:SHELL:-include andruna/libcxx_compat.h>")

# The camera natives' helpers (ADR 0151): windows of Java Surfaces through
# libandruna_view.so, NV12 conversions. They draw into ANativeWindows, so
# they see the window headers (searched last, shadowing nothing).
target_sources(libandroid_runtime_jni PRIVATE "${_aj}/camera_common.cpp")
set(_camera_window_headers
  "-idirafter;${AOSP}/frameworks/native/libs/nativewindow/include"
  "-idirafter;${AOSP}/frameworks/native/libs/nativebase/include"
  "-idirafter;${AOSP}/frameworks/native/libs/arect/include"
  "-idirafter;${AOSP}/system/core/libsystem/include")
set_source_files_properties("${_aj}/camera_common.cpp" "${_aj}/camera_legacy.cpp"
  "${_aj}/camera2_device.cpp" "${_aj}/public_format.cpp"
  PROPERTIES COMPILE_OPTIONS "${_camera_window_headers}")

# libcamera_metadata (system/media/camera): the metadata buffers and tag
# tables of CameraMetadataNative's natives (camera2_metadata.cpp, ADR 0156).
set(_cm "${AOSP}/system/media/camera")
add_library(libcamera_metadata STATIC "${_cm}/src/camera_metadata.c")
target_include_directories(libcamera_metadata PUBLIC "${_cm}/include"
  "${AOSP}/system/media/private/camera/include")
target_link_libraries(libcamera_metadata PUBLIC aosp_android libutils_framework)
target_link_libraries(libcamera_metadata PRIVATE framework_defaults)
target_link_libraries(libandroid_runtime_jni PUBLIC libcamera_metadata)

# --- the input natives' headers (see ANDRUNA_FRAMEWORK_JNI) --------------------
if(_input_jni)
  set(_fnat "${AOSP}/frameworks/native")
  aconfig_cc_library(android_input_flags_lib "${_fnat}/libs/input/input_flags.aconfig")
  aconfig_cc_library(android_libgui_flags_lib "${_fnat}/libs/gui/libgui_flags.aconfig")
  target_link_libraries(libandroid_runtime_jni PUBLIC android_input_flags_lib
    android_libgui_flags_lib)
  # libinput's public headers as stage input builds it (aosp/guest/input/
  # input.cmake): its own, libui-types', and the generated AIDL types
  # (InputChannelCore, IInputConstants).
  target_include_directories(libandroid_runtime_jni PRIVATE
    "${ANDRUNA_INPUT_HEADERS}"
    "${CMAKE_CURRENT_LIST_DIR}/../guest/input/include"
    "${_fnat}/libs/ui/include" "${_fnat}/libs/ui/include_types"
    "${_fnat}/libs/math/include" "${_fnat}/libs/arect/include"
    "${_fnat}/libs/nativewindow/include" "${_fnat}/libs/nativebase/include"
    "${_fnat}/libs/attestation/include")
  # InputEventReceiver reads HWUI's frame metrics (FrameInfo.h,
  # FrameMetricsObserver.h, header-only use) and libgui's trace helpers;
  # searched after everything else, so their utils/ and gui/ directories
  # shadow nothing.
  set_source_files_properties("${_jni}/android_view_InputEventReceiver.cpp" PROPERTIES
    COMPILE_OPTIONS "-idirafter;${_fw}/libs/hwui;-idirafter;${_fnat}/libs/gui/include")
  set_source_files_properties("${_jni}/android_window_InputTransferToken.cpp" PROPERTIES
    COMPILE_OPTIONS "-idirafter;${_fnat}/libs/gui/include")
  # MotionEvent.transform reads an android.graphics.Matrix with
  # AMatrix_getContents, which is libhwui's (ADR 0076): renamed to the
  # loader's lazy copy (aosp/guest/graphics/input_jni_matrix.cpp), since
  # libandroid_runtime does not link libhwui.
  set_source_files_properties("${_jni}/android_view_MotionEvent.cpp" PROPERTIES
    COMPILE_OPTIONS "-idirafter;${_fw}/libs/hwui/apex/include;-DAMatrix_getContents=andruna_AMatrix_getContents")
  target_sources(libandroid_runtime_jni PRIVATE
    "${CMAKE_CURRENT_LIST_DIR}/../guest/graphics/input_jni_matrix.cpp"
    "${CMAKE_CURRENT_LIST_DIR}/../guest/jni/native_activity_surface.cpp")
  # It makes an sp<ANativeWindow> of the window the view natives return.
  set_source_files_properties("${CMAKE_CURRENT_LIST_DIR}/../guest/jni/native_activity_surface.cpp"
    PROPERTIES COMPILE_OPTIONS "-UANDROID_UTILS_REF_BASE_DISABLE_IMPLICIT_CONSTRUCTION")
endif()

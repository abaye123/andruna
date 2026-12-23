# libmediandk.so: the NDK's media library (ADR 0198), part of stage
# framework (included by framework.cmake).
#
# AOSP's own sources (frameworks/av, fetched by aosp/framework/build.py):
# AMediaFormat and AMediaCodecInfo/AMediaCodecStore, the codec capabilities
# of libmedia they use and libstagefright_foundation's messages. Andruna's
# (media/mediandk_*.cpp): the codec list, AMediaCodec, AMediaExtractor and
# AMediaDataSource on the host's decoders and extractors (ADR 0150),
# AImageReader on libandroid_runtime's image queues (ADR 0156), and the
# answers of a device without DRM plugins or muxers.
#
# Linked with AOSP's libmediandk.map.txt without --undefined-version: a
# symbol of the list that nothing defines fails the link.

set(_av "${ANDRUNA_FRAMEWORK_OUT}/deps/frameworks/av")
if(NOT EXISTS "${_av}/media/ndk/libmediandk.map.txt" OR NOT EXISTS "${_av}/include/media/NdkMediaFormatPriv.h")
  message(FATAL_ERROR "${_av} is missing; run aosp/framework/build.py first")
endif()
set(_fnd "${_av}/media/module/foundation")
add_library(mediandk SHARED
  "${_av}/media/ndk/NdkMediaFormat.cpp" "${_av}/media/ndk/NdkMediaCodecInfo.cpp"
  "${_av}/media/ndk/NdkMediaCodecStore.cpp"
  "${_av}/media/libmedia/NdkMediaFormatPriv.cpp" "${_av}/media/libmedia/IMediaCodecList.cpp"
  "${_av}/media/libmedia/MediaCodecInfo.cpp" "${_av}/media/libmedia/CodecCapabilities.cpp"
  "${_av}/media/libmedia/CodecCapabilitiesUtils.cpp" "${_av}/media/libmedia/AudioCapabilities.cpp"
  "${_av}/media/libmedia/VideoCapabilities.cpp" "${_av}/media/libmedia/EncoderCapabilities.cpp"
  "${_fnd}/AAtomizer.cpp" "${_fnd}/ABuffer.cpp" "${_fnd}/ADebug.cpp" "${_fnd}/AHandler.cpp"
  "${_fnd}/ALooper.cpp" "${_fnd}/ALooperRoster.cpp" "${_fnd}/AMessage.cpp" "${_fnd}/AString.cpp"
  "${_fnd}/AStringUtils.cpp" "${_fnd}/hexdump.cpp"
  "${CMAKE_CURRENT_SOURCE_DIR}/media/input_surface.cpp"
  "${CMAKE_CURRENT_SOURCE_DIR}/media/mediandk_codec.cpp"
  "${CMAKE_CURRENT_SOURCE_DIR}/media/mediandk_codec_list.cpp"
  "${CMAKE_CURRENT_SOURCE_DIR}/media/mediandk_extractor.cpp"
  "${CMAKE_CURRENT_SOURCE_DIR}/media/mediandk_image.cpp"
  "${CMAKE_CURRENT_SOURCE_DIR}/media/mediandk_muxer.cpp"
  "${CMAKE_CURRENT_SOURCE_DIR}/media/mediandk_unavailable.cpp"
  "${CMAKE_CURRENT_SOURCE_DIR}/jni/media_common.cpp")
target_include_directories(mediandk PRIVATE
  "${CMAKE_CURRENT_SOURCE_DIR}/media/flags" "${CMAKE_CURRENT_SOURCE_DIR}/media"
  "${_av}/media/ndk/include" "${_av}/media/ndk" "${_av}/include"
  "${_av}/media/libmedia/include" "${_av}/media/libstagefright/include"
  "${_fnd}/include" "${_fnd}/include/media/stagefright/foundation"
  "${AOSP}/system/media/audio/include"
  "${AOSP}/frameworks/native/libs/binder/include"
  "${AOSP}/frameworks/native/libs/nativewindow/include"
  "${AOSP}/frameworks/native/libs/arect/include"
  "${AOSP}/frameworks/native/libs/nativebase/include"
  $<TARGET_PROPERTY:libandroid_runtime_jni,INCLUDE_DIRECTORIES>)
target_compile_definitions(mediandk PRIVATE
  "EXPORT=__attribute__((visibility(\"default\")))" ANDRUNA)
target_compile_options(mediandk PRIVATE $<$<COMPILE_LANGUAGE:CXX>:-fno-rtti>
  -Wno-error "$<$<COMPILE_LANGUAGE:CXX>:SHELL:-include andruna/libcxx_compat.h -include new>")
set_target_properties(mediandk PROPERTIES CXX_STANDARD 23 OUTPUT_NAME "libmediandk.so")
target_link_libraries(mediandk PRIVATE aosp_android android_runtime_so system_root_binder
  system_root_utils system_root_cutils art_root_log art_root_base art_root_nativehelper -ldl)
target_link_options(mediandk PRIVATE -Wl,--no-undefined
  "-Wl,--version-script,${_av}/media/ndk/libmediandk.map.txt" -Wl,--no-undefined-version)
guest_shared(mediandk libmediandk.so)

# --- libcamera2ndk.so: the NDK's camera functions ------------------------------
# AOSP's headers and symbol list with Andruna's own source: the NDK lists no
# camera of hardware level LEGACY (ADR 0156), so there is no device to open
# (media/camera2ndk.cpp).
set(_camera "${_av}/camera/ndk")
if(NOT EXISTS "${_camera}/libcamera2ndk.map.txt")
  message(FATAL_ERROR "${_camera} is missing; run aosp/framework/build.py first")
endif()
add_library(camera2ndk SHARED "${CMAKE_CURRENT_SOURCE_DIR}/media/camera2ndk.cpp")
target_include_directories(camera2ndk PRIVATE "${CMAKE_CURRENT_SOURCE_DIR}/jni"
  "${_camera}/include" "${_av}/media/ndk/include" "${AOSP}/libnativehelper/include_jni"
  "${AOSP}/frameworks/native/libs/nativewindow/include"
  "${AOSP}/frameworks/native/libs/arect/include")
target_compile_options(camera2ndk PRIVATE -fno-rtti
  "SHELL:-include andruna/libcxx_compat.h -include new")
set_target_properties(camera2ndk PROPERTIES CXX_STANDARD 23 OUTPUT_NAME "libcamera2ndk.so")
target_link_libraries(camera2ndk PRIVATE aosp_android android_runtime_so libcamera_metadata)
target_link_options(camera2ndk PRIVATE -Wl,--no-undefined
  "-Wl,--version-script,${_camera}/libcamera2ndk.map.txt" -Wl,--no-undefined-version)
guest_shared(camera2ndk libcamera2ndk.so)

# --- libsync.so: the NDK's fence functions (AOSP's sync.c) -------------------
# Fences come from drivers; Andruna's are none, so an app has no descriptor
# to pass, and one that is not a fence fails as on Android.
add_library(sync_so SHARED "${AOSP}/system/core/libsync/sync.c")
target_include_directories(sync_so PRIVATE "${AOSP}/system/core/libsync/include")
set_target_properties(sync_so PROPERTIES OUTPUT_NAME "libsync.so")
target_link_libraries(sync_so PRIVATE aosp_android)
target_link_options(sync_so PRIVATE -Wl,--no-undefined
  "-Wl,--version-script,${AOSP}/system/core/libsync/libsync.map.txt" -Wl,--no-undefined-version)
guest_shared(sync_so libsync.so)

# --- libamidi.so: the NDK's MIDI functions ------------------------------------
# Andruna has no MIDI service, so there is never a MidiDevice to open
# (media/amidi_unavailable.cpp).
set(_midi "${AOSP}/frameworks/base/media/native/midi")
add_library(amidi SHARED "${CMAKE_CURRENT_SOURCE_DIR}/media/amidi_unavailable.cpp")
target_include_directories(amidi PRIVATE "${_midi}/include" "${_av}/media/ndk/include"
  "${AOSP}/libnativehelper/include_jni")
set_target_properties(amidi PROPERTIES OUTPUT_NAME "libamidi.so")
target_link_libraries(amidi PRIVATE aosp_android)
target_link_options(amidi PRIVATE -Wl,--no-undefined
  "-Wl,--version-script,${_midi}/libamidi.map.txt" -Wl,--no-undefined-version)
guest_shared(amidi libamidi.so)

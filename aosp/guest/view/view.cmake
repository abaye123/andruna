# Andruna's view natives (docs/decisions/0085), part of the hwui stage
# (included from aosp/guest/hwui.cmake, which defines the graphics libraries
# they link):
#
#   libandruna_view.so  the natives of android.view.Surface, SurfaceControl,
#                       SurfaceSession and android.graphics.BLASTBufferQueue
#                       over sysd's compositor surfaces (andruna_view.cpp);
#                       libandroid_runtime registers them before the graphics
#                       natives (aosp/guest/graphics/graphics_jni_loader.cpp);
#                       and the natives of android.opengl and
#                       com.google.android.gles_jni (the framework's JNI
#                       sources, opengl_register.cpp), linking andruna-gles'
#                       guest EGL and GLES libraries (docs/decisions/0120);
#                       the natives of HardwareBuffer, GraphicBuffer,
#                       ImageReader and ImageWriter (the framework's too,
#                       image_buffers.cpp, docs/decisions/0278);
#                       and the NDK's ASurfaceControl, ASurfaceTransaction
#                       and AImageDecoder, which libandroid.so and
#                       libjnigraphics.so forward here (docs/decisions/0121)
#
# libandroid.so, the NDK's libandroid, is built with the framework's natives
# (aosp/guest/framework.cmake, ADR 0113); its window conversions call
# andruna_view_surface_window and andruna_view_surface_object.

add_library(andruna_view_so SHARED "${CMAKE_CURRENT_LIST_DIR}/andruna_view.cpp"
  "${CMAKE_CURRENT_LIST_DIR}/opengl_register.cpp" "${CMAKE_CURRENT_LIST_DIR}/opengl_es1.cpp"
  "${CMAKE_CURRENT_LIST_DIR}/input_surface.cpp" "${CMAKE_CURRENT_LIST_DIR}/image_buffers.cpp")
aosp_sources(andruna_view_so "${AOSP}/frameworks/base/core/jni"
  android_opengl_EGL14.cpp android_opengl_EGL15.cpp android_opengl_EGLExt.cpp
  android_opengl_GLES10.cpp android_opengl_GLES10Ext.cpp android_opengl_GLES11.cpp
  android_opengl_GLES11Ext.cpp android_opengl_GLES20.cpp android_opengl_GLES30.cpp
  android_opengl_GLES31.cpp android_opengl_GLES31Ext.cpp android_opengl_GLES32.cpp
  com_google_android_gles_jni_EGLImpl.cpp com_google_android_gles_jni_GLImpl.cpp
  android_graphics_SurfaceTexture.cpp android_view_TextureView.cpp
  android_graphics_GraphicBuffer.cpp android_hardware_HardwareBuffer.cpp
  android_media_ImageReader.cpp android_media_ImageWriter.cpp android_media_Utils.cpp
  android/opengl/util.cpp android/opengl/poly_clip.cpp)
# android.opengl.GLUtils' ETC1 functions (and the ETC1 class).
target_sources(andruna_view_so PRIVATE "${AOSP}/frameworks/native/opengl/libs/ETC1/etc1.cpp")
# libnativehelper's platform functions (jniThrowException, the NIO buffer
# helpers) looked up in libnativehelper.so when first called, as libhwui
# does.
target_sources(andruna_view_so PRIVATE "${AOSP}/libnativehelper/libnativehelper_lazy.c")
libgui_target(andruna_view_so)
target_compile_options(andruna_view_so PRIVATE -fvisibility=hidden -Wno-unused-parameter
  -Wno-unused-variable -Wno-unused-function -Wno-sign-compare)
target_compile_definitions(andruna_view_so PRIVATE GL_GLEXT_PROTOTYPES EGL_EGLEXT_PROTOTYPES)
target_include_directories(andruna_view_so PRIVATE "${CMAKE_CURRENT_LIST_DIR}"
  "${AOSP}/frameworks/base/core/jni" "${AOSP}/frameworks/base/core/jni/include"
  "${AOSP}/frameworks/native/opengl/include"
  "${AOSP}/frameworks/native/opengl/libs/EGL/include"
  "${AOSP}/frameworks/base/libs/hwui/apex/include"
  "${AOSP}/libnativehelper/include" "${AOSP}/libnativehelper/include_platform"
  "${AOSP}/libnativehelper/include_platform_header_only")
target_link_libraries(andruna_view_so PRIVATE graphics_gui_so graphics_ui_so graphics_gui_aidl
  graphics_nativedisplay_so graphics_nativewindow_so hwui_so
  binder_so graphics_core -ldl "${ANDRUNA_GLES_DIR}/libEGL.so"
  "${ANDRUNA_GLES_DIR}/libGLESv1_CM.so" "${ANDRUNA_GLES_DIR}/libGLESv2.so"
  "${ANDRUNA_GLES_DIR}/libGLESv3.so")
graphics_shared(andruna_view_so libandruna_view.so)

# The NDK's AImageDecoder (libjnigraphics' imagedecoder.cpp, on libhwui's
# ImageDecoder and Skia) needs HWUI's headers, which only this stage has;
# libjnigraphics.so is built with the framework's natives and forwards its
# AImageDecoder_* functions here (docs/decisions/0121). The functions are
# exported under their own names; the AAsset_* functions the asset stream
# reads are libandroid.so's, found when first called (asset_forward.cpp).
add_library(jnigraphics_decoder_objects OBJECT
  "${AOSP}/frameworks/base/native/graphics/jni/imagedecoder.cpp"
  "${AOSP}/frameworks/base/native/graphics/jni/aassetstreamadaptor.cpp")
hwui_target(jnigraphics_decoder_objects)
target_compile_options(jnigraphics_decoder_objects PRIVATE -fvisibility=default
  -fvisibility-inlines-hidden)
target_compile_definitions(jnigraphics_decoder_objects PRIVATE "LOG_TAG=\"ImageDecoder\"")
target_include_directories(jnigraphics_decoder_objects PRIVATE
  "${AOSP}/frameworks/base/libs/hwui/apex/include" "${AOSP}/libnativehelper/include_jni")
target_sources(andruna_view_so PRIVATE $<TARGET_OBJECTS:jnigraphics_decoder_objects>
  "${CMAKE_CURRENT_LIST_DIR}/asset_forward.cpp")

# frameworks/base/libs/hwui: libhwui for the guest (ANDRUNA_AOSP_GRAPHICS).
#
# Android's libhwui (Android.bp libhwui_defaults, the android target) is the
# rendering library behind android.graphics and View: display lists,
# RenderNode, the Skia canvas, text through minikin, and the render thread
# with the SkiaOpenGL and SkiaVulkan pipelines. Skia is linked in
# (whole_static_libs: libskia), as on Android.
#
# Targets:
#   libhwui_headers  include directories of libhwui and the platform headers
#                    it uses (frameworks/native, Skia's private headers)
#   libhwui_objects  libhwui_defaults' sources (android target) and
#                    Andruna's statsd atoms (ADR 0071), without the sources
#                    in _hwui_excluded below; aosp/guest/hwui.cmake links
#                    them into libhwui.so and libhwui.a (ADR 0072)

include("${CMAKE_CURRENT_LIST_DIR}/hwui_deps.cmake")
include("${CMAKE_CURRENT_LIST_DIR}/hwui_gen.cmake")
include("${CMAKE_CURRENT_LIST_DIR}/libgui.cmake")

set(_h "${AOSP}/frameworks/base/libs/hwui")
set(_fn "${AOSP}/frameworks/native")
set(_sk "${AOSP}/external/skia")

add_library(libhwui_headers INTERFACE)
target_include_directories(libhwui_headers INTERFACE
  "${_h}" "${_h}/platform/android" "${_h}/apex/include" "${_h}/jni"
  "${_sk}/include/private" "${_sk}/src/core" "${_sk}/src/utils"
  "${_sk}/src/image" "${_sk}/src/gpu" "${_sk}/src/shaders"
  "${_fn}/libs/gui/include" "${_fn}/libs/ui/include" "${_fn}/libs/ui/include_types"
  "${_fn}/libs/nativedisplay/include" "${_fn}/libs/nativedisplay/include-private"
  "${_fn}/libs/math/include" "${_fn}/include" "${_fn}/include/private"
  "${_fn}/libs/nativewindow/include-private" "${_fn}/libs/shaders/include"
  "${_fn}/opengl/libs/EGL"
  "${_fn}/libs/nativewindow/include" "${_fn}/libs/nativebase/include"
  "${_fn}/libs/arect/include" "${_fn}/libs/input/include"
  "${AOSP}/hardware/libhardware/include"
  "${_fn}/libs/graphicsenv/include" "${_fn}/libs/tonemap/include"
  "${_fn}/libs/ipcrenderbuffer/include" "${AOSP}/system/core/libsync/include"
  "${AOSP}/external/boringssl/src/include"
  "${AOSP}/frameworks/base/libs/androidfw/include"
  "${AOSP}/system/incremental_delivery/incfs/util/include"
  "${AOSP}/frameworks/base/libs/hostgraphics"
  "${AOSP}/external/vulkan-headers/include"
  "${AOSP}/libnativehelper/include_jni" "${AOSP}/libnativehelper/header_only_include"
  "${AOSP}/external/googletest/googletest/include"
  # Andruna's statslog_hwui.h and statssocket_lazy.h (ADR 0071).
  "${CMAKE_CURRENT_LIST_DIR}/../guest/graphics/statsd")
# ANDRUNA selects the patches of frameworks/native and frameworks/base.
target_compile_definitions(libhwui_headers INTERFACE ANDRUNA
  EGL_EGLEXT_PROTOTYPES GL_GLEXT_PROTOTYPES ATRACE_TAG=ATRACE_TAG_VIEW
  "LOG_TAG=\"HWUI\"")
target_link_libraries(libhwui_headers INTERFACE libskia libminikin graphics_core
  libui_gui_headers hwui_flags_aconfig libgui_flags_aconfig surfaceflinger_flags_aconfig
  text_flags_aconfig view_accessibility_flags_aconfig
  # Generated graphics headers (hwui_gen.cmake, ADR 0061).
  graphics_common_ndk_headers composer3_ndk_headers gui_aidl_cpp_headers
  graphics_common_hidl)

# libhwui_defaults: common sources, then the android target's.
set(_hwui_common
  canvas/CanvasFrontend.cpp canvas/CanvasOpBuffer.cpp canvas/CanvasOpRasterizer.cpp
  effects/StretchEffect.cpp effects/GainmapRenderer.cpp
  pipeline/skia/BackdropFilterDrawable.cpp pipeline/skia/HolePunch.cpp
  pipeline/skia/SkiaCpuPipeline.cpp pipeline/skia/SkiaDisplayList.cpp
  pipeline/skia/SkiaPipeline.cpp pipeline/skia/SkiaRecordingCanvas.cpp
  pipeline/skia/StretchMask.cpp pipeline/skia/RenderNodeDrawable.cpp
  pipeline/skia/ReorderBarrierDrawables.cpp pipeline/skia/TransformCanvas.cpp
  renderstate/RenderState.cpp renderthread/CanvasContext.cpp
  renderthread/DrawFrameTask.cpp renderthread/Frame.cpp
  renderthread/RenderEffectCapabilityQuery.cpp renderthread/RenderProxy.cpp
  renderthread/RenderTask.cpp renderthread/TimeLord.cpp
  hwui/AnimatedImageDrawable.cpp hwui/AnimatedImageThread.cpp hwui/Bitmap.cpp
  hwui/BlurDrawLooper.cpp hwui/Canvas.cpp hwui/ImageDecoder.cpp hwui/MinikinSkia.cpp
  hwui/OutOfProcessRendering.cpp hwui/MinikinUtils.cpp hwui/PaintImpl.cpp
  hwui/Typeface.cpp thread/CommonPool.cpp utils/Blur.cpp utils/Color.cpp
  utils/LinearAllocator.cpp utils/StringUtils.cpp utils/StatsUtils.cpp
  utils/TypefaceUtils.cpp utils/VectorDrawableUtils.cpp
  AnimationContext.cpp Animator.cpp AnimatorManager.cpp CanvasTransform.cpp
  ColorArea.cpp DamageAccumulator.cpp DeviceInfo.cpp FrameInfo.cpp
  FrameInfoVisualizer.cpp FrameMetricsReporter.cpp Gainmap.cpp Interpolator.cpp
  JankTracker.cpp Layer.cpp LayerUpdateQueue.cpp LightingInfo.cpp Matrix.cpp
  Mesh.cpp MemoryPolicy.cpp PathParser.cpp ProfileData.cpp Properties.cpp
  PropertyValuesAnimatorSet.cpp PropertyValuesHolder.cpp RecordingCanvas.cpp
  RenderNode.cpp RenderProperties.cpp RootRenderNode.cpp SkiaCanvas.cpp
  SkiaInterpolator.cpp Tonemapper.cpp TreeInfo.cpp VectorDrawable.cpp)
set(_hwui_android
  pipeline/skia/ATraceMemoryDump.cpp pipeline/skia/GLFunctorDrawable.cpp
  pipeline/skia/LayerDrawable.cpp pipeline/skia/PersistentGraphicsCache.cpp
  pipeline/skia/PipelineCache.cpp pipeline/skia/ShaderCache.cpp
  pipeline/skia/SkiaGpuPipeline.cpp pipeline/skia/SkiaIpcPipeline.cpp
  pipeline/skia/SkiaMemoryTracer.cpp pipeline/skia/SkiaOpenGLPipeline.cpp
  pipeline/skia/SkiaProfileRenderer.cpp pipeline/skia/SkiaVulkanPipeline.cpp
  pipeline/skia/VkFunctorDrawable.cpp pipeline/skia/VkInteropFunctorDrawable.cpp
  renderthread/CacheManager.cpp renderthread/EglManager.cpp
  renderthread/ReliableSurface.cpp renderthread/VulkanManager.cpp
  renderthread/VulkanSurface.cpp renderthread/RenderThread.cpp
  renderthread/HintSessionWrapper.cpp service/GraphicsStatsService.cpp
  utils/GLUtils.cpp utils/NdkUtils.cpp AutoBackendTextureRelease.cpp
  DeferredLayerUpdater.cpp HardwareBitmapUploader.cpp ProfileDataContainer.cpp
  Readback.cpp WebViewFunctorManager.cpp)

# HWUIProperties.sysprop (a source of libhwui_defaults): C++ accessors for
# ro.hwui.use_vulkan and ro.hwui.render_ahead, as Soong's sysprop_library.
set(_sysprop_out "${CMAKE_CURRENT_BINARY_DIR}/gen/hwui_sysprop")
add_custom_command(
  OUTPUT "${_sysprop_out}/HWUIProperties.sysprop.h" "${_sysprop_out}/HWUIProperties.sysprop.cpp"
  COMMAND "${Python3_EXECUTABLE}" "${CMAKE_CURRENT_LIST_DIR}/../tools/sysprop_cc.py"
          "${_h}/HWUIProperties.sysprop" "${_sysprop_out}"
  DEPENDS "${_h}/HWUIProperties.sysprop" "${CMAKE_CURRENT_LIST_DIR}/../tools/sysprop_cc.py"
  COMMENT "Generating HWUIProperties.sysprop accessors"
  VERBATIM)
target_include_directories(libhwui_headers INTERFACE "${_sysprop_out}")

function(hwui_target target)
  target_link_libraries(${target} PUBLIC aosp_android libhwui_headers)
  set_target_properties(${target} PROPERTIES CXX_STANDARD 23)
  target_compile_options(${target} PRIVATE -fvisibility=hidden
    "$<$<COMPILE_LANGUAGE:CXX>:SHELL:-include andruna/libcxx_compat.h>"
    # <utils/StrongPointer.h> uses std::nothrow without including <new>.
    "$<$<COMPILE_LANGUAGE:CXX>:SHELL:-include new>"
    # <ui/Rect.h> uses std::round without including <cmath>.
    "$<$<COMPILE_LANGUAGE:CXX>:SHELL:-include cmath>"
    # <math/half.h> specializes std::is_floating_point, which the newer
    # libc++ diagnoses as an error by default.
    -Wno-invalid-specialization)
endfunction()

# Left out of libhwui under ANDRUNA:
#   service/GraphicsStatsService.cpp  the system server's graphics stats
#                    service: it keeps jank histograms in protobuf files and
#                    reports them to statsd, neither of which Andruna has
#                    (ADR 0071); its JNI is not part of this libhwui either
#   the Vulkan pipeline (no libvulkan, Skia without Vulkan, ADR 0045;
#                    patches/frameworks/base/0002 compiles out its uses)
set(_hwui_excluded
  service/GraphicsStatsService.cpp
  pipeline/skia/SkiaVulkanPipeline.cpp pipeline/skia/VkFunctorDrawable.cpp
  pipeline/skia/VkInteropFunctorDrawable.cpp renderthread/VulkanManager.cpp
  renderthread/VulkanSurface.cpp)

set(_hwui_srcs ${_hwui_common} ${_hwui_android})
list(REMOVE_ITEM _hwui_srcs ${_hwui_excluded})
add_library(libhwui_objects OBJECT)
aosp_sources(libhwui_objects "${_h}" ${_hwui_srcs})
target_sources(libhwui_objects PRIVATE "${_sysprop_out}/HWUIProperties.sysprop.cpp"
  "${CMAKE_CURRENT_LIST_DIR}/../guest/graphics/statsd/statslog_hwui.cpp")
hwui_target(libhwui_objects)
# HWUI's own cflags (hwui_defaults) and what it links statically on Android
# (libEGL_blobCache, libshaders, libtonemap; libcrypto for the shader cache
# keys and libsync, shared there, are static here).
target_compile_options(libhwui_objects PRIVATE -Wno-implicit-fallthrough)
target_link_libraries(libhwui_objects PUBLIC graphics_blobcache graphics_shaders
  graphics_tonemap graphics_sync graphics_ipcrenderbuffer libcrypto_static libz
  # ICU's data comes from the file libandroidicuinit maps; the stub data
  # library defines the symbol the common library refers to.
  libicuuc_stubdata)

# --- android.graphics JNI (android_graphics_jni, android_graphics_apex) ------
# The natives of android.graphics and of HardwareRenderer, RenderNode and
# DisplayListCanvas, which libhwui.so exports as
# register_android_graphics_classes (libhwui.map.txt); libandroid_runtime
# calls it from its registration table (aosp/guest/graphics_jni_loader.cpp).
# Left out under ANDRUNA (patches/frameworks/base/0003): Movie and GIFMovie
# (libgif), YuvImage's JPEG/R (libultrahdr), PdfEditor (pdfium)
# and the graphics stats service's natives (system server only, ADR 0071).
include("${CMAKE_CURRENT_LIST_DIR}/libandroidfw.cmake")
set(_hwui_jni
  jni/android_graphics_animation_NativeInterpolatorFactory.cpp
  jni/android_graphics_animation_RenderNodeAnimator.cpp
  jni/android_graphics_Canvas.cpp jni/android_graphics_Color.cpp
  jni/android_graphics_ColorSpace.cpp
  jni/android_graphics_drawable_AnimatedVectorDrawable.cpp
  jni/android_graphics_drawable_VectorDrawable.cpp
  jni/android_graphics_HardwareRenderer.cpp jni/android_graphics_HardwareBufferRenderer.cpp
  jni/android_graphics_HardwareRendererObserver.cpp jni/android_graphics_Matrix.cpp
  jni/android_graphics_Picture.cpp jni/android_graphics_DisplayListCanvas.cpp
  jni/android_graphics_Mesh.cpp jni/android_graphics_RenderNode.cpp
  jni/android_nio_utils.cpp jni/android_util_PathParser.cpp
  jni/AnimatedImageDrawable.cpp jni/Bitmap.cpp jni/BitmapRegionDecoder.cpp
  jni/RuntimeXfermode.cpp jni/BufferUtils.cpp jni/HardwareBufferHelpers.cpp
  jni/BitmapFactory.cpp jni/ByteBufferStreamAdaptor.cpp jni/Camera.cpp
  jni/CanvasProperty.cpp jni/ColorFilter.cpp jni/CreateJavaOutputStreamAdaptor.cpp
  jni/FontFamily.cpp jni/FontUtils.cpp jni/Gainmap.cpp jni/Graphics.cpp
  jni/ImageDecoder.cpp jni/Interpolator.cpp jni/MeshSpecification.cpp
  jni/MaskFilter.cpp jni/NinePatch.cpp jni/NinePatchPeeker.cpp jni/Paint.cpp
  jni/PaintFilter.cpp jni/Path.cpp jni/PathEffect.cpp jni/PathIterator.cpp
  jni/PathMeasure.cpp jni/Picture.cpp jni/Region.cpp jni/ScopedParcel.cpp
  jni/Shader.cpp jni/RenderEffect.cpp jni/RuntimeEffectUtils.cpp jni/Typeface.cpp
  jni/Utils.cpp jni/YuvToJpegEncoder.cpp jni/pdf/PdfDocument.cpp jni/fonts/Font.cpp jni/fonts/FontFamily.cpp
  jni/text/LineBreaker.cpp jni/text/MeasuredText.cpp jni/text/TextShaper.cpp
  jni/text/GraphemeBreak.cpp
  # The linux target's (Android included).
  platform/linux/utils/SharedLib.cpp
  # The android target's.
  jni/android_graphics_TextureLayer.cpp
  # android_graphics_apex.
  apex/android_canvas.cpp apex/android_matrix.cpp apex/android_paint.cpp
  apex/android_region.cpp apex/properties.cpp apex/android_bitmap.cpp
  apex/jni_runtime.cpp)
add_library(libhwui_jni_objects OBJECT)
aosp_sources(libhwui_jni_objects "${_h}" ${_hwui_jni})
hwui_target(libhwui_jni_objects)
# android_graphics_jni's cflags.
target_compile_definitions(libhwui_jni_objects PRIVATE U_USING_ICU_NAMESPACE=0)
target_compile_options(libhwui_jni_objects PRIVATE -Wno-implicit-fallthrough
  -Wno-unused-parameter -Wno-non-virtual-dtor -Wno-parentheses
  "$<$<COMPILE_LANGUAGE:CXX>:-Wno-conversion-null>")
target_include_directories(libhwui_jni_objects PRIVATE "${_h}/apex"
  "${_sk}/src/codec" "${_sk}/include/private"
  "${AOSP}/libnativehelper/include" "${AOSP}/libnativehelper/include_platform"
  "${AOSP}/libnativehelper/include_platform_header_only"
  "${AOSP}/frameworks/native/libs/binder/include"
  # YuvToJpegEncoder; the library itself comes with Skia.
  "${AOSP}/external/libjpeg-turbo")
target_link_libraries(libhwui_jni_objects PUBLIC libandroidfw libziparchive libz
  binder_ndk_so binder_so)
# libnativehelper_lazy, as Android links it: libnativehelper's functions
# looked up in libnativehelper.so (the ART root's, already in the process)
# when first called.
target_sources(libhwui_jni_objects PRIVATE "${AOSP}/libnativehelper/libnativehelper_lazy.c")

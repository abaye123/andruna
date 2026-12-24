# 0121 - The NDK's graphics for native games; Vulkan not yet

**Status:** proposed, 2026-12-02; the Vulkan part is carried out by ADR 0265

## Context
Native games draw through the NDK: `ANativeWindow` (EGL, or the CPU with
`ANativeWindow_lock`, often with `ANativeWindow_setBuffersGeometry` to
render below the window's resolution), `AChoreographer` to pace frames,
`libjnigraphics` (`AndroidBitmap_*`) to share pixels with Java bitmaps,
`ASurfaceControl` for their own layers, and on newer engines Vulkan.
Andruna's window was drawable only through EGL, libandroid had no
`AChoreographer` (ADR 0113), libjnigraphics and libvulkan were not
shipped, and the Java GL utility natives (`GLUtils`) were missing.

The specification says apps that use Vulkan directly run on the real
driver. This machine (Intel Arc 140V, driver 101.8132) has the Windows
Vulkan loader (`vulkan-1.dll`, instance 1.4.313) with `VK_KHR_surface`,
`VK_KHR_win32_surface`, the external memory and semaphore capability
extensions, and a device with `VK_KHR_external_memory_win32`,
`VK_KHR_external_semaphore_win32`, `VK_KHR_win32_keyed_mutex` and
`VK_KHR_swapchain` (vulkaninfo); the other desktop vendors' drivers have
the same set.

## Decision
- **ANativeWindow** (andruna-gles `native_window.rs`, `cpu.rs`): the
  producer's buffer size (`SET_BUFFERS_USER_DIMENSIONS`, what
  `ANativeWindow_setBuffersGeometry` sets), format (RGBA_8888, RGBX_8888,
  RGB_565) and scaling mode are kept per window; EGL swap chains and CPU
  buffers take that size. `perform(LOCK)` and `perform(UNLOCK_AND_POST)`
  are the window's CPU buffer (ADR 0120), RGB_565 and RGBX converted at
  post. A producer-sized buffer with a scaling mode other than freeze is
  stretched by the compositor to the surface (the window channel's
  `Presented` gains a scale-to-window bit), as SurfaceFlinger does.
  Frame rate, transform, timestamp, crop and frame timeline hints are
  accepted without effect (the display keeps its mode).
- **AChoreographer and ASurfaceTexture** in libandroid: the NDK functions
  are libnativedisplay's own exports (the hwui stage), found through
  libandroid.so's dependency on it, as on Android where libandroid holds
  libnativedisplay. AChoreographer runs on the compositor's display events
  (ADR 0087) on the caller's looper.
- **libjnigraphics.so** (framework stage, a public library): AOSP's
  `bitmap.cpp` on libhwui's ABitmap API, linked against libhwui.so by
  soname. AImageDecoder (on libhwui's ImageDecoder and Skia) is not built
  yet; its functions are absent.
- **EGL initialization is counted per display** (andruna-gles), as
  Android's libEGL counts it: `eglTerminate` of a library that shares the
  process's display with HWUI (GLSurfaceView's EglHelper, libGDX) drops
  its count instead of terminating ANGLE's display under HWUI.
- **GLUtils, Visibility, ETC1** natives in libandruna_view.so with the
  other OpenGL natives (ADR 0120).
- **Vulkan: not yet; the design when it comes.** A guest `libvulkan.so`
  generated from the Khronos registry (`vk.xml`, Apache-2.0) like
  andruna-gles' stubs, whose entry points go to host functions that call
  the Windows loader (`vulkan-1.dll`). Vulkan's ABI is the same on Linux
  and Windows x64 except the calling convention (the API avoids `long`),
  so every call needs a System V to Microsoft x64 thunk, and every
  function pointer that crosses (from `vkGet*ProcAddr`, allocation
  callbacks, debug messengers, `pNext` chains with callbacks) a thunk in
  the other direction. The app's window is a composition surface, not a
  window handle, so `VK_KHR_android_surface` and `VK_KHR_swapchain` are
  implemented by the stub over the driver: swapchain images are
  allocated as Direct3D 11 shared textures and imported with
  `VK_KHR_external_memory_win32`, acquire and present are fenced with
  `VK_KHR_external_semaphore_win32` (or keyed mutexes), and present copies
  into the surface's composition swap chain. Android-only extensions
  (`VK_ANDROID_external_memory_android_hardware_buffer`) stay absent.
  Why not now: the generated thunks (several hundred entry points and
  their callback types), the swapchain emulation with cross-API
  synchronization, the loader and ICD loading inside an AppContainer
  (driver store reads, registry), and arm64 guests on x64 (translated
  code calling host functions) each need their own work and tests; none
  is a small step. Until then `libvulkan.so` is not shipped, so an app
  that requires it fails to load and one that probes for it
  (`dlopen`, `PackageManager.FEATURE_VULKAN_*`, which the system does not
  report) falls back to GLES, which is what Android does on a device
  without Vulkan.

## Consequences
- NativeActivity games draw through EGL or the CPU at their own buffer
  size, pace frames with AChoreographer and use bitmaps through
  libjnigraphics (`crates/andruna-sysd/tests/native_graphics.rs`). GLXY
  (libGDX, `tests/app-sweep/native-apps.toml`) reaches its first frame and
  survives the native sweep's window stage.
- Not done: Vulkan. Recorded in docs/plan/quality-debt.md.
- The window channel's `Presented` message changes; both sides ship
  together.

## Amendment of 2026-12-02: ASurfaceControl and AImageDecoder
- **ASurfaceControl and ASurfaceTransaction** (libandroid) work on the
  layer tree of Andruna's view natives (ADR 0120), not on libgui's
  SurfaceComposerClient, which needs SurfaceFlinger. An `ASurfaceControl`
  is a libgui SurfaceControl of that tree (as `SurfaceControl.Builder`
  makes one), under a window's surface (`createFromWindow`) or another
  control; an `ASurfaceTransaction` is a libgui Transaction whose setters
  are recorded as the Java ones are, so `ASurfaceTransaction_fromJava` and
  `ASurfaceControl_fromJava` work in both directions. Position, z order,
  visibility, crop, scale, alpha, opacity, reparenting and `setGeometry`
  are shown. A control gets its child surface of the window's compositor
  surface when its first buffer is applied (the NDK gives no size before).
  `setBuffer` copies the `AHardwareBuffer` (RGBA_8888, RGBX_8888, RGB_565)
  into the child surface's window through the CPU when the transaction is
  applied, so the buffer is free at once: release fences and the present
  fence are -1, the release callback follows the completion callback, and
  `OnCommit` and `OnComplete` run on a thread of their own after the apply.
  Color layers, buffer transforms other than identity, other formats and
  HDR metadata are not shown (logged once); frame rate, present time,
  damage and back pressure are hints that change nothing here.
- **AImageDecoder** (libjnigraphics) is AOSP's `imagedecoder.cpp` on
  libhwui's ImageDecoder and Skia, as on Android.
- **Where the code lives.** Both need the hwui stage's headers (libgui,
  HWUI, Skia), while libandroid.so and libjnigraphics.so are built with
  the framework's natives. The implementations are in the hwui stage's
  `libandruna_view.so` (`aosp/guest/view`), exported under the NDK's
  names; the framework stage's libraries forward each function to it,
  looked up when first called (`aosp/guest/jni/view_forward.h`).
  AImageDecoder's asset stream calls libandroid's `AAsset_*` the same way
  in the other direction. A quality-debt entry records the proper place.
- **Test:** `native-graphics-sc.apk` (`tests/native-graphics`) decodes a
  PNG asset with AImageDecoder into an AHardwareBuffer and shows it in a
  layer of its own above its window's content;
  `crates/andruna-sysd/tests/native_graphics.rs` checks the four colors in
  a screenshot and the completion callback.

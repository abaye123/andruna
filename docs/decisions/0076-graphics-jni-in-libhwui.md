# 0076 - The android.graphics JNI in libhwui, registered from libandroid_runtime

**Status:** accepted by the maintainer, 2026-12-01 (proposed 2026-11-29)

## Context
`ActivityThread.handleBindApplication` calls graphics natives before any
application code runs (`HardwareRenderer.setDebuggingEnabled`,
`setPackageName`, `setupDiskCache`, `Typeface`'s system font map,
`Bitmap.setDefaultDensity`), and every View creates a RenderNode. On Android
these natives (android_graphics_jni, android_graphics_apex) are compiled
into libhwui.so, which exports `init_android_graphics` and
`register_android_graphics_classes`; libandroid_runtime links libhwui and
calls both. Andruna builds libhwui in the hwui guest stage (ADR 0072) and
libandroid_runtime in the framework stage, which does not depend on it.
HWUI part 3 left the JNI out.

## Decision
- **The JNI is part of libhwui.so,** as on Android: Android.bp's
  android_graphics_jni and android_graphics_apex sources (android target)
  in `libhwui_jni_objects` (aosp/modules/hwui.cmake), linked into
  libhwui.so with `-z defs` and libhwui.map.txt.
- **Left out** (patches/frameworks/base/0003, under `ANDRUNA`): Movie and
  GIFMovie (libgif), YuvImage (libultrahdr's JPEG encoder), `PdfEditor`
  (`PdfRenderer` came back with pdfium, `PdfDocument` with ADR 0242) and the
  graphics stats service's natives (system server only,
  ADR 0071). Their classes are not registered, so their native methods throw
  UnsatisfiedLinkError. `createHardwareBitmapFromRenderNode` answers null
  (its ImageReader is libmediandk's), as it does off Android; Bitmap records
  no perfetto track events (no perfetto SDK, so no session can enable them);
  no Vulkan driver is preloaded (SkiaGL only). Until libandroid.so and the
  Surface and SurfaceControl natives are built, Java HardwareBuffer objects
  cannot be wrapped or made (the helpers answer null), a Java Surface has
  no native window for HardwareRenderer, and SurfaceControl.Transaction is
  not required at registration; on Android these abort the process when
  missing, which would end every framework process here.
- **libandroidfw** (assets, nine-patch chunks) becomes a module file
  (aosp/modules/libandroidfw.cmake) that both stages build from; the hwui
  stage links its graphics JNI against its libandroidfw.so, the framework
  stage ships its own from the same sources.
- **libandroid_runtime loads libhwui.so** when its registration table runs
  (aosp/guest/graphics/graphics_jni_loader.cpp: `dlopen`, then
  `init_android_graphics` and `register_android_graphics_classes`), instead
  of linking it, so the framework stage stays independent of the hwui
  stage. Without libhwui.so on the library path the graphics classes are not
  registered and the process goes on; with it, a failed registration fails
  the runtime's start as any other.
- libhwui.so and the graphics libraries it links (libgui, libui,
  libnativewindow, libnativedisplay) belong in the system root's `lib64`,
  which framework processes search first; andruna-gles' guest GLES
  libraries are in `gles` beside andruna-app (ADR 0048), which framework
  processes search too. The headless test stages both from the hwui and
  gles stages' outputs.

## Consequences
- Apps get Android's own android.graphics, Typeface and HardwareRenderer
  behavior in the processes that run them; drawing still needs a surface
  from the compositor and Choreographer's display events (phase 3).
- Loading libhwui.so in every framework process brings Skia and the GLES
  libraries in, as zygote's preload does on Android.
- Movie and YuvImage come back when their libraries are
  built.

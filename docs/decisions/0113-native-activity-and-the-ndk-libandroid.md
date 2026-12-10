# 0113 - NativeActivity and the NDK's libandroid

**Status:** proposed, 2026-12-02

## Context
NDK games and engines run as a NativeActivity (`android.app.NativeActivity`
with `android.app.lib_name`, often through android_native_app_glue): the
framework loads the app's library, calls `ANativeActivity_onCreate`, and
hands native code its window (ANativeWindow), an input queue (AInputQueue)
and the main thread's looper, and the NDK's libandroid gives them assets,
configuration, input events and sensors. Andruna's libandroid.so held only
the four window and hardware buffer conversions HWUI looks up, and was a
hwui stage library; libandroid_runtime registered neither NativeActivity
nor InputQueue.

## Decision
- **libandroid.so is the NDK's libandroid, built with the framework's
  natives** (the framework stage, where libandroid_runtime, libinput and
  libandroidfw are): AOSP's `native_activity.cpp`, `input.cpp`,
  `looper.cpp`, `asset_manager.cpp`, `configuration.cpp` and `trace.cpp`,
  exported through AOSP's `libandroid.map.txt` (functions not built yet are
  absent, not stubbed). Andruna's parts: the window conversions call the
  view natives of libandruna_view.so at run time (the hwui stage, ADR
  0085), and the sensor manager reports no sensors (rule 3 of the
  compatibility policy; sensors arrive in phase 6). As on Android, where
  libandroid holds libnativewindow, the NDK's ANativeWindow functions are
  found through it: libandroid.so needs the hwui stage's
  libnativewindow.so. The hwui stage no longer builds libandroid.so.
- **NativeActivity and InputQueue natives** are registered with the input
  natives. NativeActivity gets its window from the view natives
  (`android_view_Surface_getNativeWindow` in
  `aosp/guest/jni/native_activity_surface.cpp`) and opens the app's
  library with libnativeloader's `OpenNativeLibrary` (ADR 0112), which is
  in libart.so: hidden forwarders look it up there, so libandroid_runtime
  does not need libart.so. patches/frameworks/base/0008 drops the libgui
  headers NativeActivity includes but does not use.

- **libOpenSLES.so.** Superseded by ADR 0114: libOpenSLES.so and
  libaaudio.so play through WASAPI. (This ADR first shipped a
  libOpenSLES.so whose `slCreateEngine` failed; it was dropped when the
  WASAPI one merged.)

## Consequences
- A NativeActivity app gets its callbacks, assets, window (drawn with EGL
  and GLES through the guest GLES libraries), input queue and looper.
- Not built yet (absent from libandroid.so, so an app that needs them
  fails to load with the linker's error): AChoreographer, ASurfaceControl,
  ASurfaceTexture, AStorageManager, AObb, AThermal, APerformanceHint,
  ASharedMemory, AFont, AActivityManager, APermissionManager. Recorded in
  docs/plan/quality-debt.md.
- A change of libandroid is a framework stage change; tests that staged
  libandroid.so from the hwui outputs take it from the ART root.
- Tests: `crates/andruna-sysd/tests/native_app.rs` (the NativeActivity of
  `tests/native-app`: onCreate with an asset, the window drawn with EGL and
  checked in a screenshot, the input queue attached to the looper, a key
  read from it).

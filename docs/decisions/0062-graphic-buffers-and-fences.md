# 0062 - Graphic buffers on Direct3D 11 textures, fences without sync files

**Status:** accepted, 2026-11-29

## Context
libui's `GraphicBuffer` and libnativewindow's `AHardwareBuffer` are the
buffers of Android's graphics stack: HWUI allocates them for hardware
bitmaps (`HardwareBitmapUploader`), readback and layers, and imports them
into EGL with `eglGetNativeClientBufferANDROID`; libgui's buffer queues
pass them between producer and consumer. On a device they come from the
gralloc allocator HAL (`GraphicBufferAllocator` over the AIDL or HIDL
allocator, `GraphicBufferMapper` over the mapper), are `native_handle_t`s
of dma-buf file descriptors, and are synchronized with sync files
(`Fence`, `EGL_ANDROID_native_fence_sync`).

In Andruna, OpenGL ES is ANGLE on one Direct3D 11 device per process
(ADR 0029, ADR 0030) and window surfaces are composition swap chains on
the compositor's DirectComposition surface (ADR 0030, ADR 0047). There is
no gralloc HAL and no sync file driver.

## Decision
- **Allocation.** `GraphicBufferAllocator` and `GraphicBufferMapper` get
  an Andruna back end (selected under `ANDRUNA` in libui's allocator and
  mapper front ends, in place of the Gralloc2 to Gralloc5 classes) that
  asks the host (andruna-gles) for a Direct3D 11 texture on ANGLE's
  device: format from the `PixelFormat` (RGBA_8888, RGBX_8888, BGRA_8888,
  RGB_565, RGBA_FP16, RGBA_1010102, R_8; others fail with `BAD_VALUE`; ADR 0278:
  YCbCr, BLOB, RAW and gray formats are kept in memory),
  bind flags from the usage bits (`GPU_SAMPLED_IMAGE` -> shader resource,
  `GPU_RENDER_TARGET` -> render target, `COMPOSER_OVERLAY` -> shared with
  an NT handle), CPU usage through a staging texture.
- **Handle.** The buffer's `native_handle_t` carries no file descriptor:
  its ints are an id of the host's buffer table, the width, height,
  format, usage and stride, so `GraphicBuffer` flattening, `AHardwareBuffer`
  ids and `isSameBuffer` work. Cross-process sharing (to the compositor,
  later to other apps) duplicates the texture's NT handle through the
  window channel; a handle never travels as a file descriptor.
- **EGL.** `eglGetNativeClientBufferANDROID` returns the host buffer, and
  `eglCreateImageKHR(EGL_NATIVE_BUFFER_ANDROID)` becomes ANGLE's
  `EGL_D3D11_TEXTURE_ANGLE` image of that texture, so Skia and HWUI sample
  and render into it as on a device.
- **CPU access.** `lock`/`lockAsync` copy into the staging texture and map
  it; `unlock` copies back for write usages. Frequent CPU locks are slower
  than on a device with unified memory; they are rare in HWUI.
- **Fences.** Andruna does not offer `EGL_ANDROID_native_fence_sync` or
  sync files. Every `Fence` produced in-process is `Fence::NO_FENCE`
  (fd -1), which Android code treats as already signalled. Ordering is
  kept because producer and consumer of an in-process buffer use the same
  Direct3D 11 device and immediate context. HWUI then takes its documented
  fallback: `EGL_KHR_fence_sync` from ANGLE for release fences and a CPU
  wait where a fence must be waited on. Buffers shared with another
  process are synchronized by the compositor's protocol (present and
  frame latency), not by fences.
- **Window surfaces** stay composition swap chains (ADR 0030): the
  `ANativeWindow` HWUI renders into is andruna-gles' window, not a libgui
  `Surface` over a buffer queue, until a design needs `dequeueBuffer`
  (media, CPU rendering into a window).

## Consequences
- HWUI's hardware bitmaps, readback and layers become Direct3D textures
  with no copy through the CPU.
- Code that reads the file descriptors of a buffer handle (rare outside
  gralloc implementations) gets none and fails honestly.
- The CPU cost of a missing native fence: none for in-process buffers;
  across processes, presents are paced by the swap chain.
- Correction (ADR 0072): ANGLE's Direct3D 11 back end does not offer
  `EGL_KHR_fence_sync`; andruna-gles implements it on Direct3D 11 event
  queries. ADR 0072 implements the allocator back end and the buffer table.
- Not implemented in this round: the allocator back end and the host
  buffer table. Until then `GraphicBufferAllocator::allocate` reports
  `NO_INIT` and HWUI falls back to software bitmaps where it can.

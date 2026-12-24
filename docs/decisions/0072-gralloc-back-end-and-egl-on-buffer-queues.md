# 0072 - The gralloc back end on andruna-gles, EGL on buffer queues, native buffer images

**Status:** accepted by the maintainer, 2026-12-01 (proposed 2026-11-29)

## Context
ADR 0062 decided that graphic buffers are Direct3D 11 textures on ANGLE's
device, that their handles carry ids instead of file descriptors and that
EGL images of them are ANGLE's `EGL_D3D11_TEXTURE_ANGLE` images; it left the
allocator back end, the host's buffer table and the guest API open. HWUI
needs them for hardware bitmaps (`HardwareBitmapUploader`: an
`AHardwareBuffer`, `eglGetNativeClientBufferANDROID`, an EGL image, a GL
upload) and its offscreen rendering renders into a libgui `Surface` over a
`BufferQueue` (HWUI's own benchmarks do), which EGL on Android drives
through `dequeueBuffer` and `queueBuffer`. andruna-gles' EGL only accepted
its own windows (composition swap chains, ADR 0030).

## Decision
- **Host API.** andruna-gles keeps the buffer table
  (`crates/andruna-gles/src/buffer.rs`) and offers six functions through a
  generated stub library, `libandruna_gralloc.so`, like
  `libandruna_window.so`: allocate, check, retain, release, lock, unlock
  (`aosp/guest/graphics/include/andruna/gralloc.h`). Textures are created on
  the device of ANGLE's default display (initialized on first use), with
  shader resource and render target bind flags, `SHARED_NTHANDLE` for
  `COMPOSER_OVERLAY` usage, formats as ADR 0062 lists them; `PROTECTED`
  usage, YCbCr and other formats fail with `BAD_VALUE`. The stride is the
  width padded to 64 bytes. Amended 2026-12-24 (ADR 0278): YCbCr, BLOB, RAW
  and gray buffers exist, in memory; protected ones still fail.
- **libui back end.** `AndrunaGrallocMapper` and `AndrunaGrallocAllocator`
  (`aosp/guest/graphics/gralloc`) implement libui's `GrallocMapper` and
  `GrallocAllocator`; under `ANDRUNA` (`patches/frameworks/native/0002`)
  `GraphicBufferMapper` and `GraphicBufferAllocator` use them and report
  mapper version 3, whose libui behavior matches (bytes per pixel and stride
  from `lock`, no plane layout metadata). A handle is a `native_handle_t`
  with no file descriptor and ten ints (magic, id, width, height, format,
  usage, stride, layers; ADR 0278 adds the size in bytes). Allocation holds one reference, every import
  one more, every `freeBuffer` drops one. The metadata getters libui uses
  (id, size, format, usage, stride, allocation size) answer from the handle.
- **CPU access** copies the locked rectangle through a staging texture
  into a system memory copy with the allocation's stride (read usages) and
  back with `UpdateSubresource` at unlock (write usages). No fence is ever
  produced; one handed in is closed (ADR 0062).
- **Native buffer images.** `eglGetNativeClientBufferANDROID` returns the
  buffer's `ANativeWindowBuffer` (inside a `GraphicBuffer` it follows the
  polymorphic `RefBase`, found by its magic and size) when it is one of
  Andruna's; `eglCreateImage[KHR]` with `EGL_NATIVE_BUFFER_ANDROID` becomes
  ANGLE's `EGL_D3D11_TEXTURE_ANGLE` image of its texture.
- **Fence syncs.** ANGLE's Direct3D 11 back end has no
  `EGL_KHR_fence_sync`, which ADR 0062 counted on and HWUI's hardware
  bitmap upload needs. andruna-gles implements `EGL_KHR_fence_sync` and
  `EGL_KHR_wait_sync` (and EGL 1.5's sync functions) on Direct3D 11 event
  queries ended on ANGLE's immediate context: a client wait polls the query
  (flushing when asked), a server wait returns at once because every
  context of the display executes in order on that one context.
- **Extensions.** `eglQueryString(EGL_EXTENSIONS)` adds
  `EGL_ANDROID_get_native_client_buffer`, `EGL_ANDROID_image_native_buffer`,
  the two sync extensions and `EGL_KHR_swap_buffers_with_damage` (HWUI
  requires it; andruna-gles' swap with damage presents the whole buffer on
  every surface). `libEGL.so` also exports Android's platform-only
  `eglBeginFrame` (C++ linkage, as Android's libEGL), which has nothing to
  tell ANGLE.
- **EGL on buffer queues.** `eglCreateWindowSurface` on an `ANativeWindow`
  that is not one of andruna-gles' windows (checked by its magic) drives it
  as Android's EGL does: `NATIVE_WINDOW_API_EGL` connect, the config's
  format, `GPU_TEXTURE | GPU_RENDER_TARGET` usage, dequeue; each buffer is
  rendered through an ANGLE pbuffer on its texture (cached per buffer
  id); `eglSwapBuffers` flushes, queues and dequeues the next buffer, and
  the guest's surface handle follows to the new pbuffer, also as the
  calling thread's current surface.
- **Row order.** ANGLE renders in OpenGL's row order, so the first row of
  a buffer is the bottom of the image, where Android's EGL fills buffers
  top-down. Every buffer is queued with `NATIVE_WINDOW_TRANSFORM_FLIP_V`,
  which Android's consumers apply (`BufferItem::mTransform`, `GLConsumer`'s
  transform matrix, composition). An app's own buffer transform on a GL
  window surface is replaced. Amended 2026-12-24 (ADR 0278): a consumer that
  ignores the transform says so with a usage bit and gets the rows in
  Android's order, for one copy per frame.
- andruna-gles' own windows accept what HWUI's `ReliableSurface` and
  `CanvasContext` ask of a window (interceptors, buffer count, scaling mode,
  dequeue timeout, buffer allocation) and report the last dequeue start,
  dequeue and queue durations of their swap chain.

## Consequences
- HWUI's hardware bitmaps, offscreen rendering into buffer queues and
  CPU consumers work on Direct3D textures with no copy between GL and the
  queue (`ImageReader`: one, ADR 0278); a CPU lock costs a GPU to system
  memory copy.
- Buffers are in-process objects until sharing is implemented: a buffer
  sent to another process (flattened `GraphicBuffer`) carries an id the
  other process cannot import, and the import fails with `BAD_VALUE`.
  Cross-process sharing will duplicate the texture's NT handle through the
  window channel (ADR 0062).
- If the guest terminates ANGLE's default display, its buffers belong to
  a device that is gone; HWUI never terminates it.
- A fence wait spins (yielding) until the GPU reaches the query; HWUI waits
  on one per hardware bitmap upload.
- Consumers that ignore the buffer transform see EGL content upside down.

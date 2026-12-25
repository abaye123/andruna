# 0278 - HardwareBuffer, ImageReader and ImageWriter on buffer queues

**Status:** accepted, 2026-12-25

## Context
Graphic buffers were Direct3D 11 textures only (ADR 0062, ADR 0072), so
none could hold YCbCr planes or a JPEG. `ImageReader` was therefore a queue
of images in CPU memory of Andruna's own (ADR 0156). Only the camera, the
video decoders and `lockCanvas` could fill it: EGL, a hardware canvas and
`ImageWriter` could not, and `Image.getHardwareBuffer()` was null.
`android.hardware.HardwareBuffer`, `android.graphics.GraphicBuffer` and
`android.media.ImageWriter` had no natives at all, so
`HardwareBuffer.create` threw `UnsatisfiedLinkError`.

## Decision
- **Buffers in memory.** The host's buffer table (ADR 0072) keeps a buffer
  whose format Direct3D has no texture for as plain memory: YCBCR_420_888
  (as NV12), NV21, YV12, YCBCR_P010, Y8, Y16, RAW10, RAW12, RAW16,
  RGB_888 and BLOB. They are for the CPU: with GPU usage alone the
  allocation fails, with CPU usage as well it succeeds and an EGL image of
  the buffer fails. `isSupported` answers no to any GPU usage of theirs, so
  an app that asks takes another way. Protected content is refused as before. Several readers
  may lock a buffer at a time; one that writes is alone. IMPLEMENTATION_DEFINED
  (`ImageFormat.PRIVATE`) is RGBA_8888. A handle has an eleventh int, the
  size of the pixels in bytes.
- **The framework's natives.** The four classes have AOSP's JNI sources, on
  libgui's queues. They are built into `libandruna_view.so`, which is linked
  to libgui and libui, not into `libandroid_runtime.so` as on Android; it
  registers them. `ImageReader` and `ImageWriter` then behave as Android's:
  limits, listeners, attaching and detaching images, discarded buffers.
- **Rows from the top.** Andruna's EGL renders with the last row first and
  queues its buffers with `FLIP_V` (ADR 0072), which `ImageReader` ignores,
  as on Android. An image reader's queue therefore has a private usage bit,
  `ANDRUNA_GRALLOC_USAGE_TOP_DOWN` (patches/frameworks/base/0016). For such a
  consumer EGL renders into a pbuffer of its own and every swap copies it,
  flipped, into a buffer. `SurfaceTexture` and the windows keep the path
  without a copy.
- **The camera and the video decoders** have their pictures in memory. They
  connect to a reader's queue as a camera or a codec does and write NV12 or
  JPEG into dequeued buffers, through functions `libandruna_view.so`
  exports (`andruna_pictures.h`): the libraries they are in are not linked
  to libgui. Readers of other formats are drawn into. When no buffer is free,
  the camera drops the frame of a stream and waits up to a second with a
  JPEG; a decoder waits up to 100 ms.
- **The NDK's AImageReader** is on the same queues (`andruna_images.h`),
  so `AImage_getHardwareBuffer`, crop, transform and the listener for
  removed buffers work. Andruna's queue in CPU memory is removed.
- **What cannot be done fails.** A buffer from another process has no table
  entry here: reading it from a parcel throws `BadParcelableException`. An
  `ImageWriter` on a window of the screen, which has no queue, throws
  `IllegalArgumentException`.

## Consequences
- Everything that draws into a `Surface` can draw into an image reader, and
  an app can hand an image to HWUI, OpenGL ES or its native code as a
  `HardwareBuffer`.
- OpenGL ES into an image reader costs one copy on the GPU per frame.
- The GPU cannot sample a YCbCr buffer: Direct3D 11 has NV12 textures, but
  ANGLE's EGL image of one was not tried. An app that needs it converts, or
  asks its reader for `PRIVATE`.
- `tests/image-buffers-app` with
  `crates/andruna-sysd/tests/image_buffers_app.rs` draws the same picture
  with each kind of producer and checks where its colors are, in memory, as a
  Bitmap and as a texture. `crates/andruna-gles/tests/buffers.rs` checks the
  buffers and the row order.

# 0156 - Camera2 on the PC's cameras

**Status:** proposed, 2026-12-03

## Context
The PC's cameras reached apps through the legacy `android.hardware.Camera`
API only (ADR 0151). `CameraManager` asks the camera service process
(`media.camera`) for its cameras; Andruna has none, so Camera2 and CameraX
apps found no camera. The camera service and a camera HAL would need
native processes, gralloc buffers in YCbCr and BLOB formats (ADR 0072 has
RGBA only) and libcameraservice's dependencies. `CameraMetadataNative`
(every characteristic, request and result) has natives on
libcamera_metadata, and `ImageReader` has natives on libgui's
BufferQueue; neither was registered.

## Decision
- **An in-process camera service.** When `ServiceManager` has no
  `media.camera`, `CameraManager` connects to
  `AndrunaCameraService` (a frameworks/base patch, hidden classes in
  `android.hardware.camera2.impl`), a local `ICameraService.Stub` on the
  cameras the host lists (the same ids, panels and Media Foundation modes
  as the legacy API). `connectDevice` returns `AndrunaCameraDevice`, a
  local `ICameraDeviceUser.Stub` that opens the camera through sysd, so
  the `CAMERA` check and "only this time" are ADR 0151's. The binder is
  local: nothing is parceled. When the host lists no camera the service
  is absent and Camera2 lists none, as before.
- **Honest characteristics.** Hardware level LEGACY, capability
  BACKWARD_COMPATIBLE only. Stream configurations: every Media Foundation
  size as PRIVATE, YUV_420_888 and JPEG, minimum frame durations from its
  best rate, a JPEG stalls for one frame. Frame rate ranges: each rate as a
  fixed range and the camera's whole range. Lens facing from the panel
  (ADR 0151), orientation 0. Auto exposure and white balance run in
  Windows and cannot be changed (AE ON, AWB AUTO, no compensation or
  locks); fixed focus (AF OFF, minimum focus distance 0; ADR 0253: autofocus where
  the camera has it); no flash, zoom,
  face detection, manual sensor, RAW, reprocessing or ZSL; the optics are a
  typical webcam's, as the legacy API reports them. The timestamp source is
  UNKNOWN (frames carry CLOCK_MONOTONIC time). The available request,
  result and characteristics keys list exactly what is set.
- **The device.** Single requests come before the repeating request, as
  in the camera service. Each request takes the camera's next frame and
  delivers it to its targets with `onCaptureStarted` (the frame's time)
  and one final result (the request's settings with what the device did:
  AF state INACTIVE; no AE or AWB state, since Windows does not report
  it). The camera opens at the smallest Media Foundation size that covers
  every stream; each output gets the frame cropped to its aspect ratio
  around the centre and scaled. A window output (`SurfaceTexture`,
  `SurfaceView`) is drawn into; a YUV_420_888 `ImageReader` gets NV12;
  a JPEG `ImageReader` gets the host's JPEG encoding at `JPEG_QUALITY`. A
  full reader loses the frame and the app gets `ERROR_CAMERA_BUFFER`; a
  camera that stops giving frames is `ERROR_CAMERA_DEVICE` (or
  `DISCONNECTED` when it is gone). What a LEGACY device cannot do fails
  with the camera service's errors: input streams, offline sessions,
  surface sharing changes, shared mode, torch.
- **The natives.** `CameraMetadataNative`'s natives on libcamera_metadata
  (platform/system/media, Apache-2.0, built into libandroid_runtime), with
  no vendor tags. `ImageReader` and `SurfaceImage` natives on a queue of
  images in CPU memory that is itself an `ANativeWindow`, so the framework
  sees an ordinary Surface; `PublicFormatUtils` maps formats itself (libui is
  not linked into libandroid_runtime). `SurfaceUtils` answers from the window's
  queries. Amended 2026-12-24 (ADR 0278): the readers have the framework's
  natives on a BufferQueue, and the device queues NV12 and JPEG into it. The result metadata queue is empty: results come with each
  callback.

## Consequences
- Camera2 and CameraX apps find the PC's cameras and can preview to a
  `SurfaceTexture`, `SurfaceView` or `ImageReader`, analyse YUV frames
  and take JPEG pictures. tests/camera2-app and
  crates/andruna-sysd/tests/camera2_app.rs check the ids, the
  characteristics, the preview frames and a picture saved through the
  media store.
- An `ImageReader` is a BufferQueue since ADR 0278, so other producers (a
  `MediaCodec` decoder, `ImageWriter`, a GPU producer) can fill one, and its
  images have a `HardwareBuffer`.
- `JPEG_ORIENTATION` is written as the JPEG's EXIF orientation, as a
  camera does that does not turn the pixels. There is no thumbnail and no
  other EXIF. Recorded in quality debt.
- The compatibility policy's camera line (ADR 0151) and the empty Camera2
  list (ADR 0139) change: Camera2 lists the same cameras as the legacy
  API.

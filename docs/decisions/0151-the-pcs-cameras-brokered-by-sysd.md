# 0151 - The PC's cameras, brokered by sysd

**Status:** proposed, 2026-12-03

## Context
Apps found no camera: the camera service answered an empty list (ADR
0139), `android.hardware.Camera`'s natives were not registered (Open
Camera stopped with `UnsatisfiedLinkError` in `_getNumberOfCameras`) and
no camera feature was declared (ADR 0138). The maintainer decided that a
PC camera is offered both as a front-facing and as a rear-facing camera,
and that its orientation is upright (the compatibility policy). An
AppContainer does not stop a process from opening a camera itself, as it
does not stop audio capture (ADR 0114), so the camera goes through the
same broker as the microphone (ADR 0134).

## Decision
- **sysd captures.** sysd lists the video capture devices with Media
  Foundation, with the frame sizes and rates each reports, and the panel
  its ACPI location names (`_PLD`; none: a camera plugged into the PC).
  Every app process gets two more private channels (control and data, as
  for audio capture); opening a camera asks sysd, which checks `CAMERA`
  (`Supervisor::may_use`, asking the user when that is due), opens the
  device with a source reader that converts to NV12, and sends the frames
  to the app (`andruna-media`'s `camera` and `camera_remote`).
- **Which cameras apps see.** Built-in cameras keep their panel; when
  none faces back, the first is offered as the back camera too, and
  likewise for the front. On a PC without a built-in camera the first
  plugged-in camera is offered as back and front; other plugged-in cameras
  are external. Back cameras come first (id 0), then front. Orientation
  0: Windows delivers upright frames.
- **`CAMERA` is a runtime permission** (group `CAMERA`, with "Only this
  time"), in andruna-pkg's `RUNTIME` table and sysd's permission dialog;
  an app below API 23 is asked once at its first use, as for the
  microphone.
- **Features** from sysd's `features` line: `android.hardware.camera.any`
  with any camera, `android.hardware.camera` and
  `android.hardware.camera.front` for the back and front cameras,
  `android.hardware.camera.external` for an external one. Not `flash`;
  `autofocus` since ADR 0253.
- **The legacy API** (`android.hardware.Camera`) is implemented by
  Andruna's natives in libandroid_runtime (`aosp/guest/jni/camera_legacy.cpp`)
  on host functions (`andruna_camera.h`): the sizes and rates Media
  Foundation reports, fixed focus (ADR 0253: autofocus where the camera
  has it), no flash, zoom, exposure compensation
  or face detection; preview drawn into the preview Surface or
  SurfaceTexture (rotated by `setDisplayOrientation`, mirrored for a front
  camera), preview callbacks in NV21 or YV12, JPEG pictures encoded by
  Windows Imaging Component. Focal length and view angles are typical
  webcam values, since Windows does not report the optics.
- **Media profiles.** `CamcorderProfile` lists no profile (no camera
  records video yet; since ADR 0259 it does); `CameraProfile` has AOSP's default JPEG quality
  levels (70, 80, 90) for each legacy camera.
- **Camera2 is not offered yet.** `CameraManager` still lists no camera:
  `CameraMetadataNative`, a camera device and YUV and JPEG `ImageReader`
  buffers need more than this change (quality debt).

## Consequences
- Apps using the legacy API (Open Camera chooses it when Camera2 lists no
  camera) get the PC's camera after the user allows it; without a camera
  or without the permission, `Camera.open` fails as on Android ("Fail to
  connect to camera service").
- Windows' camera privacy setting applies to sysd ("Let desktop apps
  access your camera"); a camera it refuses fails to open.
- Measured on a laptop's integrated camera (Realtek UVC driver, 1280x720
  and 640x480): in daylight Media Foundation delivered 30 frames a second
  after a start of about 6 s, as DirectShow did. In a dim room Media
  Foundation delivered 5 to 9 frames in 15 s, whatever the source reader
  was set to (advanced or plain video processing, NV12 or YUY2, auto
  exposure priority off) and also when read directly without Andruna's
  threads, while DirectShow delivered 10 frames a second at the same
  time; shutting the source down then took 20 to 40 s. Andruna uses Media
  Foundation (the API Windows' own camera stack is built on), so such a
  camera is slow in Andruna too: preview callbacks never wait for the
  preview window (drawn on its own thread with the newest frame), a
  picture uses the first frame that comes, and sysd closes a device on a
  thread of its own so neither the app nor its next open waits for it.
- Frames cost a copy in sysd and a pipe hop (1.4 MB per 720p frame); the
  app draws into its preview window with the CPU.
- Amended 2026-12-06: when the user turns on "Allow choosing an image from
  the PC instead of taking a photo", sysd adds the camera "Andruna image"
  and asks at the first start of a camera whether to use it or an image
  file the user chooses ([ADR 0175](0175-an-image-chosen-in-place-of-a-camera.md)).

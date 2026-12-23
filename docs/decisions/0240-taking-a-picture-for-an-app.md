# 0240 - Taking a picture for an app that asks the camera app

**Status:** accepted, 2026-12-23 (the maintainer approved a camera window
of Andruna's own, from which the app gets only the picture, on
2026-12-22).

## Context

Most apps that want one picture do not open the camera themselves: they
start `MediaStore.ACTION_IMAGE_CAPTURE`, and the phone's camera app takes
it. Web pages with an upload field do the same through their app, beside a
file picker. Andruna has no camera app, so the start failed, or the app hid
its camera button. Since Android 11 only the system's camera app may answer
this intent, so an installed camera app does not help either.

## Decision

- **The system server is the camera app.** It resolves
  `ACTION_IMAGE_CAPTURE` and `ACTION_IMAGE_CAPTURE_SECURE` to an activity of
  the platform's package, when there is a camera or the user allows an image
  in its place (ADR 0175). Without either nothing resolves, as on a device
  without a camera. An installed camera app is not offered.
- **A window of the manager** (dialog type 12) shows what the camera sees,
  then the picture, with "Take again" and "Use this picture". The camera is
  on only while the window looks through it. With the setting of ADR 0175 on
  it also has "Choose an image".
- **sysd in between.** It makes a folder for each question, which the window
  writes the JPEG into. sysd takes only a JPEG that lies directly in that
  folder, opens it, deletes it and passes the open file on (broker call
  `TakePicture`). The app never learns a path, the camera or that an image
  was chosen. One window per app at a time; it closes when the app ends.
- **Where the picture goes.** With `EXTRA_OUTPUT` the system server writes
  it to that address, and only when the app itself could have given write
  access to it, checked before the window opens and again before the write;
  otherwise the start throws a `SecurityException`, as on Android. Without
  it the result has a small picture of at most 50 x 1024 pixels, as the
  camera app of Android gives.
- **The camera permission** is not needed. As on Android, an app that
  declares it and was refused gets a `SecurityException`.
- **A chooser with the camera beside a file picker** asks which of the two;
  before, it went straight to the file dialog.

## Consequences

- Windows' own switch for desktop apps' camera access covers this window
  too; when it is off the window says so and opens Windows' settings.
- Pictures carry no location and no other data about the user beyond what
  Windows' JPEG encoder writes.
- `ACTION_VIDEO_CAPTURE` and an `EXTRA_OUTPUT` that is a `file://` address
  (apps for Android 6 and older) are not done. Recorded in quality debt.

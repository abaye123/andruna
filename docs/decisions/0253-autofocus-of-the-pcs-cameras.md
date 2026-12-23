# 0253 - Autofocus of the PC's cameras

**Status:** accepted by the maintainer, 2026-12-22. Amends ADR 0151, 0156
and 0138.

## Context
Apps saw every PC camera as one with a fixed lens (ADR 0151, 0156). A
webcam with a focus motor then only did what its driver does by itself:
an app that focuses before it reads a code or photographs a document
could not ask for it, and `autoFocus` answered at once, before the picture
was sharp.

## Decision
A camera whose driver has an automatic focus (`IAMCameraControl`,
`CameraControl_Focus`, both automatic and manual) focuses for apps too.

- **A scan.** Windows has no "focus once". sysd turns the automatic focus
  on, waits until the lens has stood still, and holds it there. A lens that
  does not come to rest in 3 s is "not focused". A driver that does not
  tell the position gets a fixed time instead.
- **Who tells.** The app's request has a number, and each frame says how
  the last request stands. The app gets its answer with the frame it is
  true for.
- **After the app.** When the capture ends, the lens gets the setting it
  had before, so another program finds the camera as it left it.
- **The legacy API**: focus modes `auto`, `continuous-picture` and
  `continuous-video`. `autoFocus` calls back once, with the scan's result;
  `cancelAutoFocus` frees the lens. A picture of another size than the
  preview's opens the camera anew, so it focuses again first.
- **Camera2**: AF modes AUTO, CONTINUOUS_PICTURE and CONTINUOUS_VIDEO,
  triggers, and the states of a scan. While nothing is asked a continuous
  mode reports PASSIVE_FOCUSED, because Windows does not say when a free
  lens moves. The minimum focus distance is a typical 10 cm, uncalibrated.
- **The feature** `android.hardware.camera.autofocus` is declared when a
  camera focuses. Knowing that takes opening the device (about a third of a
  second, without its light), so sysd measures each camera once, in the
  background, and keeps the answer in `system\camera-autofocus.txt`. It
  is declared from the next start of the system server on.
- **Unchanged**: a camera without a focus motor and the image in place of a
  camera (ADR 0175) have fixed focus, where `autoFocus` succeeds as Android
  documents. No focus areas, no manual distance, no flash or zoom.

## Consequences
- An app's focus button, and scanners that focus in intervals, work on
  webcams with a motor.
- A lens that rests is not proof of a sharp picture: a driver that gives up
  and stops is reported as focused.
- Tested with a synthetic camera with a slow lens. No real camera with a
  focus motor was available.

# 0217 - Touchpad scroll and pinch through DirectManipulation

**Status:** accepted, 2026-12-13, by the maintainer, for a test on his
precision touchpad in the next installer (CI has none). Implements the touchpad part of
[ADR 0031](0031-freeform-window-configuration.md) (D-11).

## Context
ADR 0031 says that touchpad pinches reach apps as two-finger events with
`CLASSIFICATION_PINCH`, as on Android. The translation existed
(`PinchConverter`), but nothing called it: a Win32 window without
DirectManipulation gets a precision touchpad's two-finger scroll as wheel
messages and its pinch as Ctrl+wheel, with a Ctrl key press. Apps got
`ACTION_SCROLL` with `META_CTRL_ON` and a `KEYCODE_CTRL_LEFT`. Apps that
zoom on any scroll (Mapbox maps zoom on the wheel) seemed to pinch;
apps that zoom on two fingers (`ScaleGestureDetector`: image, document and
many map views) did not zoom, and the Ctrl press could trigger shortcuts.

## Decision
Every task window has a DirectManipulation viewport (`sys::dmanip`). On
`DM_POINTERHITTEST` a precision touchpad's contact goes to it; the
compositor pulls the viewport's content transform while the gesture runs
and `input::pointer::TouchpadGestures` turns it into Android events:

- **Scroll**: `ACTION_SCROLL` from the mouse device at the pointer, in
  fractions of a detent, with 64 dp per detent (Android's scroll factor),
  so the content follows the fingers; Windows' own inertia continues it.
  This is the event apps already got from the wheel messages.
- **Pinch**: once the scale changed by 2% since the start, the gesture is a
  pinch until the fingers lift: the two synthetic fingers of
  `PinchConverter` around the pointer, with `CLASSIFICATION_PINCH` and
  `AXIS_GESTURE_PINCH_SCALE_FACTOR`, no Ctrl.

Touch screens, pens and mice are unchanged (their contacts are not handed
to the viewport). When the viewport cannot be set up, or with
`ANDRUNA_TOUCHPAD_GESTURES=0`, the wheel messages stay as before.

## Consequences
- `ScaleGestureDetector` apps zoom with a touchpad pinch; apps that zoom on
  scroll (Mapbox) are expected to zoom on the pinch's two fingers instead,
  as on an Android tablet with a touchpad (to be checked on a touchpad).
- A touchpad scroll is no longer Windows' wheel emulation: its speed is the
  fingers' (64 dp per detent), not Windows' wheel scaling.
- Updates are pulled by a window timer while a gesture runs (Windows'
  timer resolution, about 64 Hz), not on the display's frames
  (quality debt).

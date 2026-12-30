# 0108 - More windows per task: a surface of their own in the task window

**Status:** proposed, 2026-12-02

## Context
An activity's window draws into its task window's main surface
([ADR 0085](0085-window-surfaces-without-surfaceflinger.md)). Apps also
show other windows in the same task: dialogs (`TYPE_APPLICATION`),
popups, menus and spinners (`TYPE_APPLICATION_PANEL` and the other
sub-window types, attached to a parent window), each with its own
ViewRootImpl, HWUI renderer and `relayout`. Until now only the first
window shown got a surface; the others laid out and drew nothing. On
Android, WindowManagerService computes each window's frame and
SurfaceFlinger stacks their layers in the task.

The compositor already composes several surfaces per task window, each at
a z order and position, and hands each to the app process on the window
channel by id (ADR 0047, ADR 0055).

## Decision
- **One surface per further window, in the same task window.** The window
  service computes a further window's frame with the framework's
  `WindowLayout.computeFrames` (the code WindowManagerService and
  ViewRootImpl's local layout use), inside the task window's bounds and
  insets; a sub-window is laid out against its parent window's frame
  (`attrs.token`). It asks sysd for a surface
  (`@andruna surface <token> <package> <z> <opaque|translucent> <rect>`),
  sysd adds it to the task window with `Compositor::add_app_surface` and
  answers its id; `relayout` returns a `SurfaceControl` with that id, as
  for the main surface, and Andruna's view natives give the window that
  surface's `ANativeWindow`.
- **Z order** is the order windows are first shown, above the main
  surface (0): a popup shown from a dialog is above the dialog.
- **Surface insets.** The surface is the frame grown by the window's
  `surfaceInsets` (a dialog's shadow), and ViewRootImpl draws the content
  at their offset, as SurfaceFlinger positions such a layer.
- **Translucency.** A window whose pixel format has alpha
  (`PixelFormat.formatHasAlpha`) gets a translucent surface: the
  compositor tells the app's producer in the surface's `Attach` message
  (`translucent`), and the swap chain presents premultiplied alpha.
  Other surfaces, the main one included, ignore alpha, as SurfaceFlinger
  does for opaque layers.
- A new frame moves and resizes the surface (`surface-layout`); hiding or
  removing the window removes it (`surface-remove`). sysd accepts these
  only for surfaces it added to that package's task window.

- **Input of their own.** Only the activity's window
  (`TYPE_BASE_APPLICATION`) gets the task window's main InputChannel. Any
  other window asks sysd for a channel of its own at `addToDisplay`
  (`@andruna child-input`) and places it at `relayout` with its frame and
  flags (`child-input-bind`). The compositor (`child_input.rs`) sends a
  pointer gesture to the topmost window whose frame contains it at
  `DOWN`, or to a touch-modal window (no `FLAG_NOT_TOUCH_MODAL`, a dialog)
  wherever it starts, keeps it there until `UP`, sends `ACTION_OUTSIDE` to
  windows with `FLAG_WATCH_OUTSIDE_TOUCH` (popups), and sends keys and the
  window focus to the topmost focusable window. Coordinates are in each
  window's frame; raw coordinates stay the display's.

## Consequences
- Dialogs, popups and menus are drawn over the activity, at their
  frames, with their shadows and rounded corners, and take their input as
  on Android: a dialog keeps the activity from getting touches and keys,
  and a popup closes on a touch outside it.
- Window animations and `TYPE_APPLICATION_OVERLAY`/system windows are
  not composed.
- The window channel's `Attach` message gains a field; both sides ship
  together.

## Amendment (2026-12-06): dim layer and relayout on resize
- **Dim.** A window with `FLAG_DIM_BEHIND` asks sysd for a dim at its
  `relayout` (`@andruna surface-dim <package> <surface> <dimAmount x
  1000>`). The compositor puts one black layer at that opacity over the
  whole app area, just below the topmost surface that dims, as
  WindowManagerService keeps one dim layer per task. A dialog whose
  theme draws its panel on a transparent window relies on it (white text
  over a dimmed activity).
- **Resize.** When the task window's frame changes, the window service
  lays out the task's other windows again with their last attributes
  and requested size, moves their surfaces and input there, and sends
  each `IWindow.resized` with its new frame and configuration.

## Amendment (2026-12-30): activities in the order of their task
The main surface is below all others, and the first window that asked got
it when it was free. An activity that opened over one whose window had gone
(a start screen) stayed on a surface of its own, so a translucent activity
opened above it got the free main surface: it had the focus and the touches,
below the picture the user saw. Now:
- An activity's window takes the main surface only when no activity that
  goes on is below it, and none that finishes is still shown on another
  surface: one below could show a dialog later, over it. The price is one
  more surface of the window's size for an activity that comes back from the
  taskbar after its start screen is gone, as it had before.
- An activity's window that is shown while one above it is on a surface of
  its own goes below that one. New windows are 1024 apart in z order for it.
- Dialogs and popups count with their activity (their window token): one of
  an activity below keeps the main surface from the activities above it, one
  shown in `onCreate`, before its activity's window, stays above that window,
  and one of an activity below stays below the activities above.
- The main surface may have no window. A resize and the touch keyboard's
  insets are reported to the task window's other windows all the same.
- Only the app's own `relayout` creates a surface. A layout the server starts
  (a resize) skips a window that has none: creating one waits for sysd's
  answer and asks for the order of the activities, and the resize comes on
  the thread that brings that answer. A window that got its surface looks
  whether the frame or the keyboard changed meanwhile, and is laid out again.
- An app draws once for a new size, which could be before its surface had
  it: a still dialog, or an activity on a surface of its own, then kept the
  old size. sysd answers `surface-layout` with `surface-laid-out`, and the
  window service has the window draw again. The two still come to the app
  on different ways, so it is rare now, not impossible (quality-debt.md).
- A dialog or popup takes touches and keys only while its activity is the
  topmost one of the task window. It can stay open, and its surface shown,
  under another activity.

A window does not change its surface while it is shown (quality-debt.md).

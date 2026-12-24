# 0279 - An app is told its window's size everywhere

**Status:** accepted (2026-12-24)

## Context
ADR 0088 gives an activity its task window's configuration, with the
monitor as `maxBounds`, and gives the process the monitor's configuration.
An app that asks its application context, or asks for the "real" display
size, therefore lays itself out for the monitor. React Native does both
(`Dimensions.get('screen')`): the welcome page of a reported app placed its
texts and buttons far below a 412 dp wide window, out of reach (reports #57
and #111).

Android differs in the first point: `WindowProcessController` makes a
process follow the configuration of the activity last added to it. In the
second it does what ADR 0088 does for a resizable app in a freeform window,
and gives an app it keeps in a compatibility size the bounds of its own
window as `maxBounds` (`ActivityRecord.providesMaxBounds`), because apps
written for phones take the display and their window for the same thing.

They mix up places too: a library lays a view over an activity and hands
each touch on to the view whose `getLocationOnScreen` rectangle holds
`event.getX()`. On a phone that is right, in a window at 1131, 172 of the
monitor no tap reached anything (report #145).

## Decision
- A process gets its task window's configuration merged over the monitor's,
  at bind, at each launch, and when its window changes
  (`LocaleManagerService.processConfiguration`). Each carries a higher
  sequence number than the one before, or the process would drop it.
- When its window changes, the process gets its configuration together with
  the activity it follows, before it, so that the two do not disagree; while
  that activity is stopped, at once.
- Of several windows (ADR 0270) it is the one of the activity launched last
  that is still there, whichever window changes; when that activity is
  destroyed, the one before it. A process without an activity has the
  primary monitor's. Only `ActivityTaskManagerService.follow` decides this;
  the window service passes on what the process was given.
- `maxBounds` is the task window's bounds for every app. Almost every app
  here was written for a phone; the case Android limits to its
  compatibility mode is the usual one on a PC.
- The window is the app's screen, so it starts at 0, 0: `bounds`,
  `appBounds` and `maxBounds`, the frames of the window service,
  `getLocationOnScreen` and `getRawX` agree. `config::compute` in the
  compositor decides it; its input does not even hold the window's place. A
  dialog or popup is at its place in the task window, in its frame and its
  raw coordinates alike.
- What Windows needs in real pixels (UI Automation, the touch keyboard, the
  list of saved passwords, WebView windows, the origin of pointer messages)
  comes from the Windows window, never from what the app was told.
- Moving a window tells the app nothing. A monitor with another density
  still gives a new configuration.
- `Display.getDisplayInfo` stays the monitor's (refresh rate, modes,
  density). This amends ADR 0088 in these points only.

Android has the same remedy for apps in its compatibility modes,
`OVERRIDE_SANDBOX_VIEW_BOUNDS_APIS`: `ViewRootImpl` subtracts the window's
corner from `getLocationOnScreen`, `getBoundsOnScreen` and
`getWindowVisibleDisplayFrame`. It leaves raw coordinates as they are, so
code that compares `getRawX` with `getLocationOnScreen`, which is right on a
phone and in Android's freeform windows, breaks under it. Here nothing is
subtracted afterwards: the app's window has one origin, and raw coordinates
have it too.

## Consequences
- `getRealMetrics`, `getMaximumWindowMetrics` and the application's
  resources give the window's size, and it changes when the user resizes.
- An app cannot learn the monitor's size from its configuration. One that
  places its own windows by it (a launcher, a floating bubble) stays inside
  its window's size.
- An app cannot learn where its window is on the monitor, nor compare places
  in two windows of its own: each starts at 0, 0.
- An app that compares window and maximum bounds concludes it is full
  screen, not in multi-window; `isInMultiWindowMode` does not change.

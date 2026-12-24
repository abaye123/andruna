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

## Decision
- A process gets its task window's configuration merged over the monitor's,
  at bind, at each launch, and when its window changes
  (`LocaleManagerService.processConfiguration`). Each carries a higher
  sequence number than the one before, or the process would drop it.
- Of several windows (ADR 0270) it is the one of the activity launched last
  that is still there, whichever window changes; when that activity is
  destroyed, the one before it. A process without an activity has the
  primary monitor's. Only `ActivityTaskManagerService.follow` decides this;
  the window service passes on what the process was given.
- `maxBounds` is the task window's bounds for every app. Almost every app
  here was written for a phone; the case Android limits to its
  compatibility mode is the usual one on a PC.
- `Display.getDisplayInfo` stays the monitor's (refresh rate, modes,
  density). This amends ADR 0088 in the two points above only.

## Consequences
- `getRealMetrics`, `getMaximumWindowMetrics` and the application's
  resources give the window's size, and it changes when the user resizes.
- An app cannot learn the monitor's size from its configuration. One that
  places its own windows by it (a launcher, a floating bubble) stays inside
  its window's size.
- An app that compares window and maximum bounds concludes it is full
  screen, not in multi-window; `isInMultiWindowMode` does not change.

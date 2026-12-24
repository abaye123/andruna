# 0088 - The display an app sees and configuration changes of its window

**Status:** accepted by the maintainer, 2026-12-01 (proposed 2026-11-29)

## Context
The system server's `display` service described the PC's primary monitor
to every app, with the effective DPI passed as `densityDpi` (96 at 100%,
not the 160 ADR 0031 asks for), and activities were launched with the
whole display's configuration. A task window (ADR 0055) lives on one
monitor, has its own size, and the compositor computes its Android
configuration (`config::compute`, ADR 0031). Resizing it, or moving it to
another monitor, must reach the activity as on Android: a configuration
change that relaunches the activity or calls `onConfigurationChanged`,
per `android:configChanges`, `resizeableActivity` and the app's size
buckets. The compositor also needs the activity's manifest attributes
(resizeability, minimum size, orientation), which only the framework's
package parser knows.

## Decision
- **Display 0 is the monitor of the caller's task window.**
  `getDisplayInfo(0)` answers per calling uid: the monitor its package's
  task window is on (size in pixels, `densityDpi = dpi * 160 / 96`,
  refresh rate, one mode with id 1, no HDR, sRGB); without a task window,
  the primary monitor. When the window moves to another monitor, that
  app's display callbacks get `EVENT_DISPLAY_BASIC_CHANGED` (and
  `EVENT_DISPLAY_REFRESH_RATE_CHANGED` when the rate differs), filtered by
  their event mask. Other apps' display 0 does not change.
- **Control lines** (ADR 0051's channel): sysd sends
  `task-display <package> <w> <h> <dpi> <Hz>` and
  `task-config <package> <changes> <configuration...>` (the compositor's
  configuration fields and the window bounds) when a task window gets a
  monitor or a configuration; the system server replies
  `@andruna activity <package> <attributes>` before a launch and
  `@andruna configured <package> <component> <decision> <changes>` after
  delivering a change.
- **Launch.** The system server sends the activity's attributes, sysd
  applies them to the task window (`Compositor::set_activity`: fixed
  content size for a non-resizable activity, minimum size) and answers
  with the window's monitor and configuration; the activity is launched
  with its monitor's global configuration and the window's configuration
  as override configuration (`windowingMode` freeform, bounds, app and
  max bounds; the process gets the window's configuration too and the max
  bounds are the window's, ADR 0279, proposed). Without an answer in 2 s it
  launches with the display's.
- **Changes** follow WindowManager's rules (`ConfigChanges`): the
  differences that count are `Configuration.diff` minus size changes
  within the app's reported size buckets and minus window configuration
  changes; none: the new override configuration is sent
  (`ActivityConfigurationChangeItem`); all handled by
  `android:configChanges` (or `CONFIG_RESOURCES_UNUSED`): the same, and
  the app calls `onConfigurationChanged`; otherwise
  `ActivityRelaunchItem` with the merged configuration, then resume (or
  pause). A monitor change first sends the process its new global
  configuration (`ConfigurationChangeItem`).
- **Not resizable** stays the compositor's size compatibility mode
  (ADR 0031): such a window keeps its dp size, so a resize changes only
  its bounds and never relaunches it.
- sysd measures the primary monitor's DPI with a per-monitor DPI aware
  thread (it got 96 everywhere before).

## Consequences
- Apps see the monitor their window is on, with the density ADR 0031
  defines; moving between a 150% and a 200% monitor is a density change,
  handled or relaunched as on Android.
- The launch waits for one round trip through sysd and the compositor
  (a few milliseconds).
- Multiple activities per task, multi-window and starting activities from
  apps keep using the one task window per package until the window
  service creates windows per activity.

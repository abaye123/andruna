# 0109 - Default window size and remembered placement

**Status:** proposed, 2026-12-02 (maintainer decision of 2026-12-02;
amends ADR 0031's initial window size; its fit to the work area is
amended by ADR 0264, the portrait phone's height by ADR 0284)

## Context
ADR 0031 opened every resizable app at 3/4 of the monitor's work area: a
wide, tablet-like window. Most Android apps are designed for a phone in
portrait, and users expect an app to come back at the size and place they
left it, as Windows apps do. The size a window opens at decides the
`Configuration` the app starts with (orientation, screen size,
`smallestScreenWidthDp`), so it is application-visible.

## Decision
- **Presets.** A new window opens at one of: phone portrait (412 x 915 dp
  content, the default), phone landscape (915 x 412), tablet portrait
  (800 x 1280), tablet landscape (1280 x 800), or large (3/4 of the work
  area, ADR 0031's old default). The caption (32 dp) is added to the
  content. A preset that does not fit is scaled down uniformly to 95% of
  the monitor's work area. The window is centered in the work area.
- **Requested orientation.** An activity that requests portrait or
  landscape gets the preset's size class in that orientation (a
  landscape-only game opens as a landscape phone with the phone portrait
  default). A non-resizable activity gets the preset's size in its
  orientation as its fixed content (ADR 0031), its aspect ratio brought
  within the app's limits by shortening one side, fitted to the work area.
  While the window still has its preset size, the activity's attributes
  (known after the window opened) resize it accordingly.
- **Remembered placement.** When the user moves or resizes an app's
  window (a drag, Snap, keyboard, or any change the compositor did not
  make itself), sysd saves its position (screen pixels) and client size
  (Windows effective pixels) for the package. The next window of the app
  opens there: on the monitor at that position, the size at that
  monitor's scale, shrunk and moved into its work area. Maximized and
  minimized states are not saved; the last normal placement is kept.
- **Settings.** The manager's Settings page has the global default preset
  and "Remember last size per app" (on by default). The app page (M-2)
  has a per-app choice ("Use default" or a preset) and "Reset saved size";
  choosing a preset there also forgets the saved size.
- **Storage.** `%LOCALAPPDATA%\Andruna\system\window-settings.txt`
  (`default=`, `remember=`, `app.<package>=` lines), written by the
  manager and read by sysd at each window it opens, and
  `system\window-sizes\<package>.txt`, written by sysd and deleted by the
  manager to reset. Files rather than a pipe request: sysd reads them when
  it needs them, the manager can change them while sysd is stopped, and
  the wire protocol does not change.
- The `Configuration` follows the window as before (ADR 0031): orientation
  from the aspect ratio, `smallestScreenWidthDp` and `screenLayout` from
  the size in dp. A phone portrait window is a portrait, `normal`, sw412dp
  device.

## Consequences
- Apps start in the phone layout they were designed for; tablet layouts
  are one choice away, per app or for all.
- A window that opens before the activity's attributes are known may
  resize once when they arrive (only while it has its preset size).
- A saved placement on a monitor that is gone opens on the nearest one.
- Changing the presets or the default changes what applications see and
  needs a new ADR.

# 0145 - The window's bottom bar and location indicator

**Status:** proposed, 2026-12-03; amended 2026-12-11 (apps served by microG)

## Context
A task window had one way back: the small back button at the left of the
caption (ADR 0031), far from where a phone user looks for it. Users of
Android apps expect Back at the bottom of the screen. Separately, an app
that reads the location gave no sign of it, and the manual location of
ADR 0136 could be chosen only from the app's page in the manager or, when
Windows had no precise position, from the permission dialog.

## Decision
- **Bottom bar.** Every task window has a slim bar at the bottom of its
  client area, 32 DIP high, drawn by the compositor in the caption's
  colors (light and dark theme, the app's caption color when it sets one)
  with a hairline above it. It holds Back only (no Home or Recents: the
  window's own caption and Windows' taskbar do that). The caption keeps its
  back button.
- **Outside the app.** The bar is not an inset over the app: the Android
  window is the client area above the bar (`WindowMetrics::bottom_bar_px`),
  so the app's bounds, screen size and smallest width shrink by the bar and
  a resize is a configuration change as before. App pixels under the bar
  are clipped. A window size preset (ADR 0109) is the app's size and the
  window grows by the bar; a remembered size is the window's client area,
  bar included, as the user left it.
- **Right to left.** For Hebrew (sysd's language, as its other text) the
  bar mirrors: Back at the right edge with the right-pointing glyph, the
  indicator at the left.
- **Buttons.** Segoe Fluent Icons glyphs sized by the window's DPI, hover
  and pressed states like the caption's, a tooltip after 500 ms (a layered
  window like the toast bubble, never activated, kept on the monitor's work
  area), and a UI Automation button for each (name, tooltip as help text,
  automation id, the Invoke pattern), served from the window's
  `WM_GETOBJECT`. The caption's back button gets the same. The buttons are
  not in the keyboard's tab order: Alt+Left and Esc are Back from the
  keyboard, and the tooltip says so.
- **Location indicator.** While the app uses the location, the bar shows a
  location glyph in Windows' accent color at its trailing edge (in the
  caption when a window has no bar). sysd's location broker reports each
  answered request to the window manager: a position request turns the
  indicator on for its interval (the request's maximum age, at most 60 s)
  plus 10 s; a registered listener's status checks (every 5 s) keep it on;
  a request for the last known position shows it for 10 s. When requests
  stop, it goes. An app that polls (amendment of 2026-12-12): each position
  handed out, the last known one and microG's included, also holds the
  indicator for the gap since the previous one (up to 60 s), so an app that
  asks every 10 or 30 s shows it the whole time, and it goes about one gap
  plus 10 s after the polling stops. The first poll alone still shows it
  for 10 s; with a gap longer than that, it may go out once until the
  second poll. Status checks only keep an indicator that is on, and the
  app's end turns it off at once, so neither keeps it on for an app that
  stopped. The window manager's two indicators (the compositor's chrome
  and sysd's indicator over an app-owned window) share this rule.
- **An app microG gets the location for** (amendment of 2026-12-11). Most
  map apps ask microG, and the request that reaches sysd is microG's. The
  indicator belongs on the window of the app that uses the location. As on
  Android, microG notes and starts the location app ops for that app, so
  the app ops service tells sysd: once when an op is noted or started, and
  every 5 s while one is in progress (`LocationMode::Served` on the broker
  channel). Each shows the indicator for 10 s. There is no message for the
  end: the indicator goes within 10 s when the op finishes, or when the
  app, microG or the system server ends. Only an op of a process that holds
  `UPDATE_APP_OPS_STATS` (the genuine microG, ADR 0196) for another uid
  counts, so an app can neither raise the indicator on another app's window
  nor end its own.
- **Location ops follow the permission.** The service answers
  `MODE_IGNORED` for a location op of an app without the location
  permission; before, it answered `MODE_ALLOWED`.
- **Manual choice from the indicator.** Clicking it (or invoking it
  through UI Automation) starts the manager with
  `--choose-location <package> --label <label>`, which shows only ADR
  0136's location picker for that app (or all apps) and sets the manual
  location through sysd. The picker is the one already used by the app
  page and the permission dialog. The permission dialog keeps offering the
  choice when Windows has no precise position. The picker comes up in
  front of the app, with the keyboard (amendment of 2026-12-12): the click
  is the user's, in the app's window or in sysd's indicator, so sysd passes
  the right to the foreground on to the manager it starts (and to a
  manager that runs already), as for a permission dialog (ADR 0172); an
  app-owned window's app passes it to sysd first. The picker keeps itself
  above other windows, as the permission dialog does.

## Consequences
- Every app's window is 32 DIP shorter for the same client size; layouts
  and screenshots of tests count the bar.
- There is no setting to hide the bar: the manager has no window chrome
  setting, and adding one would add a key its settings writer must keep.
- A chosen location reaches a `getCurrentLocation` at once. Registered
  listeners get it at once too, since ADR 0153 (before that, at their
  next interval).
- A place chosen for one app does not reach it when microG serves it:
  microG asks sysd in its own name. Since ADR 0209 stage 1 this holds only
  for updates by `PendingIntent`; the rest of what an app asks microG for
  is answered by Andruna as the app's own request. A place for all apps reaches microG's
  last location when microG starts (or was just allowed the location), not
  while it runs, and never its `gps` requests on a PC with a GNSS device.
- The picker and the app page say so (amendment of 2026-12-11). sysd
  remembers for each app whether it asked itself and whether microG asked
  for it (`system\location-uses.tsv`, until the app's data is cleared), and
  `GetLocationSettings` reports it. For an app microG serves the picker
  chooses neither "this app" nor "all apps" for the user. Before the first
  use nothing is known, and the text is a general one. Since ADR 0209
  stage 1 the requests Andruna answers count as the app's own, the texts
  name only the updates microG delivers itself, and the microG uses
  remembered before were forgotten once (the file got a version line).
- Recorded in [quality debt](../plan/quality-debt.md): no keyboard focus
  on chrome buttons, no setting.

## Amendment of 2026-12-23: the title bar mirrors too

For a right-to-left language the title bar is laid out as a right-to-left
Windows lays it out: minimize, maximize and close at the left, close at
the edge; Back (with the right-pointing glyph) at the right, the title
from there leftwards, and without a bottom bar the location indicator
beside Windows' buttons.

The buttons are still DWM's: `DWMWA_NONCLIENT_RTL_LAYOUT` moves them, so
hover, Snap Layouts and accessibility stay Windows' own. The window does
not get `WS_EX_LAYOUTRTL`, which would mirror the client coordinates that
input and the app's surfaces use. `PrintWindow` gives such a window
flipped as a whole; `capture::window` flips the picture back.

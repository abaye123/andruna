# 0172 - The app's window owned by the app process

**Status:** proposed, 2026-12-04 (the maintainer chose it after spike S9)

## Context
The task window is created by sysd's compositor (ADR 0055), at medium
integrity, and the app's WebView2 host is adopted into it across processes
(ADR 0116). Spike S9 (`docs/plan/spike-results/S9-app-owned-window.md`)
(results on the spike branches, pull requests #5 to #8) measured the
alternative of the app process owning its window:

- **Part A, input.** A WebView host in the app's AppContainer, adopted
  into a window of a higher-integrity process, loses every real mouse
  press: only `pointerup`/`mouseup` reach the page, with or without
  `EnableMouseInPointer`. When the top-level window is created by the
  contained process itself (plain or DirectComposition-styled like the
  task window) a real mouse click delivers `pointerdown`, `mousedown`,
  `pointerup`, `mouseup` and `click`. Touch works in every layout.
- **Part B, cost.** One process hop less on input: 60 to 115 us at the
  median, 120 to 200 us at p95, out of about 8 ms to the composition that
  shows the frame. The app process pays about 0.1 MiB private for its
  window and composition, about 1.9 MiB with a Direct2D and DirectWrite
  caption. sysd saves tens of KiB per window, and its whole compositor
  (about 21 MiB private) only when no window is left in it.
- **Part D, Windows features.** In a regular AppContainer: DWM
  attributes and Mica, the taskbar button with AUMID and icon, UI
  Automation, tooltips, toasts, maximize and the caption buttons work;
  TSF and the Hebrew layout initialize. `AllowSetForegroundWindow` from a
  background process is denied, so activation needs the right from the
  process that holds the foreground. In an LPAC DWM draws no caption
  buttons. The container reads and writes the clipboard directly.
- **Part C, design.** The compositor already runs outside sysd (the
  launcher's starting window, ADR 0165). About a dozen small messages on
  the window channel replace sysd's ownership; the security delta is the
  chrome becoming the app's to draw, most importantly the location
  indicator.

## Decision
- **The app process creates and owns its task window** and runs the
  compositor for it in process: window, DirectComposition tree, chrome,
  hit testing, resize and Snap, letterbox, Windows input and its
  translation, IME composition, UI Automation, child surfaces, dialogs,
  and WebView hosts as plain children of that window.
- **sysd is the broker** of what the container cannot reach: settings and
  saved placements, toasts, the clipboard broker, the crash dialog, the
  driver's pipe, screenshots, the location broker, the system server's
  `window` lines, the input services (andruna_inputd) and the key
  character map. The contract is the window channel protocol in
  `andruna-ipc` (`window.rs`): `Spec`, `SetTitle`, `SetCaptionColor`,
  `Settings`, `LocationUsed`, `Focus`, `Drive`, `InputIdle`,
  `CaptureMinimized`, `Close`, `ImeCommitted` to the app; `Created`,
  `Configuration`, `Placement`, `CloseRequested`, `LocationIndicator`,
  `FirstFrame`, `Shown`, `ImeEvent`, `ImeCommit`, `KeyboardLayout`,
  `Destroyed` and the request answers from it. Everything from the app is
  untrusted: decoded strictly, checked field by field and against the
  window's message order; a violation ends the channel.
- **IME text and layouts stay checked by sysd.** sysd forwards IME text
  only while the sender's window is the focused task window, and
  andruna_inputd delivers only to an editor of the sender's uid. sysd
  accepts a keyboard layout only from Windows' list and builds the key
  character map itself.
- **Activation.** sysd (or the launcher) calls `AllowSetForegroundWindow`
  for the app's process while it holds the foreground right; the app takes
  the foreground on `Focus` and when it replaces a starting window.
- **Hardening** (task T10): a per-package job nested in the supervisor's
  job with the UI limits the security probe (T1) shows to be safe, at
  least `JOB_OBJECT_UILIMIT_HANDLES` if the IME and WebView2 work under
  it; the window procedure ignores posted input messages; the location
  indicator is drawn by sysd in a window of its own above the app's
  window; a sysd watcher of the app's top-level windows.
- **Apps stay in a regular AppContainer** for windows: LPAC loses the
  caption buttons.
- **Setting.** `window_owner = "app" | "sysd"` in sysd's settings, default
  `"sysd"` until the tests and the app sweep pass on the new path (task
  T11); both paths stay working until then. The default changes to
  `"app"` by an amendment of this ADR; the sysd path is removed later.

## Consequences
- The WebView click works with the mouse (the reason for the change); a
  stuck or hostile app thread no longer shares an input queue with sysd's
  compositor thread or with other apps' windows.
- The title bar, its title, icon and AUMID become the app's to draw and
  choose. A compromised app could already show any window of its own;
  only the location indicator is kept out of its hands.
- Until the per-package job lands, two apps' windows are not separated
  from each other by Windows (both are low integrity); the clipboard
  broker is optional for a focused app unless the job limits it.
- sysd's splash before the app's process exists (ADR 0055) is replaced
  by the launcher's starting window (ADR 0165) or an early window in
  `andruna-app`; launches from inside Andruna lose it until then.
- Memory: about +0.1 to +1.9 MiB per app process; sysd's compositor
  remains while any window (toasts, captures, the sysd path) needs it.
- Amends ADRs 0055, 0086, 0116, 0164 and 0165, and spec 04's threat
  model. Plan and tasks: `docs/plan/app-owned-window.md`.

## Amendment (2026-12-07): further windows' surfaces on the window channel
- With `window_owner = "app"` sysd refused the window service's surfaces
  for an app's further windows (dialogs, popups, menus; ADR 0108), so
  none of them was drawn and a dialog did not dim what is behind it. The
  window channel now carries them: `AddSurface` (answered by
  `SurfaceAdded` with the surface id in the app's compositor),
  `LayoutSurface`, `DimSurface` and `RemoveSurface`. The app's compositor
  adds the surface above the main one and offers it on the window's
  channel in the app's process, where the further window's drawing takes
  it by the id the window service names; the dim layer, the occluders and
  the app's area that keep WebView windows below a dialog are the same
  compositor code as in sysd's window.
- sysd sends a request only for the task window of the package the system
  server names, checks it first (z above the main surface, a frame in
  range of at least one pixel, a dim of at most 1000 per mille, never the
  main surface), and the app checks it again. The app's answer is
  validated and passed through the window's `Session`: an answer to a
  request sysd made, an id the window does not have yet, not the main
  surface. A window has at most `MAX_SURFACES` (64) further surfaces and
  waiting requests; layout, dim and removal go only to surfaces the app
  added on that window. A late answer's surface is removed again.

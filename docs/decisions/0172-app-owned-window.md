# 0172 - The app's window owned by the app process

**Status:** accepted, 2026-12-07 (proposed 2026-12-04; the maintainer chose
it after spike S9); `"app"` is the default since the amendment of
2026-12-07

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
  the foreground on `Focus` and when it replaces a starting window. When
  an app opens another app's screen (ADR 0187), the process in front first
  gives sysd that right (`PassForeground`).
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

## Amendment (2026-12-07): the app owns its window by default
- `window_owner` defaults to `"app"` (task T11). `"sysd"` stays
  selectable in `system\window-settings.txt` or with
  `ANDRUNA_WINDOW_OWNER=sysd` as the fallback, and CI runs the WebView
  activity test on both paths. The sysd path is removed by a later
  amendment.
- What passed on the app path: the sysd and andruna-app unit tests, the
  window, input, IME, hardening, background and headless tests, and
  `webview_activity` (a click on a WebView page in an activity reaches
  the page as `pointerdown`, `mousedown`, `click`; a dialog above a
  WebView dims it). The app sweep's window stage started, drew and kept
  all 49 apps of the sweep list for 5 seconds. Tests that drive sysd's
  own compositor (`window_service`, `window_size`, `input_services`)
  choose the sysd path.
- Measured on the main PC (sweep with 45 s survival, private working
  set of the app process at 12 and 42 s, Notally, 2048 and Editor): the
  app process holds about 20 MiB more on the app path (94 to 100 MiB
  against 72 to 77 MiB; private commit about +20 to +25 MiB), not the
  +0.1 to +1.9 MiB part B measured, because the app's compositor creates
  its own Direct3D 11 device, Direct2D and DirectWrite next to the
  device the app's renderer uses, as sysd's compositor does (part B: 13.5
  MiB for the compositor thread and 7 to 10 MiB for the first window).
  sysd stayed at 55 to 58 MiB on both paths, since it keeps its
  compositor for its own windows. Time to `onResume` was within the
  run-to-run spread of this PC for Notally and 2048 (0.5 to 0.9 s sysd,
  0.8 to 3.6 s app; the first app of each run varied from 2 to 25 s on
  both paths). Recorded as quality debt: one Direct3D device per app
  process.
- Not verified here: a real mouse click (the desktop's input is not
  used by agents; the ignored test does it), IME commits and paste on
  the app path (they need the window in the real foreground).

## Amendment (2026-12-07): one Direct3D device per app process
- andruna-gles creates the process's Direct3D 11 device
  (`andruna_gles::device`), with BGRA support and multithread
  protection, and makes ANGLE's default display on it
  (`EGL_ANGLE_device_creation_d3d11`, then `EGL_PLATFORM_DEVICE_EXT`).
  The app's own window compositor draws with the same device
  (`Compositor::start_on`); Direct2D, DirectComposition and DirectWrite
  stay per compositor thread. The other way round (the compositor on
  ANGLE's own device) does not work: ANGLE creates its device without
  BGRA support, and Direct2D refuses it (`E_INVALIDARG`).
- The compositor holds the device's lock (`ID3D11Multithread::Enter`)
  across each Direct2D drawing, each composition surface it creates and
  each commit. Per-call protection alone is not enough: without the
  lock, ANGLE's draws read back wrong pixels within a few frames
  (`andruna-app/tests/one_device.rs`, 3 of 3 runs); with it, 3000
  frames read back right while the title bar was redrawn 3131 times.
- `ANDRUNA_GLES_SHARED_DEVICE=0` gives ANGLE and the compositor a
  device each, as before. Whether the device is hardware or WARP
  follows `ANDRUNA_GLES_DEVICE`; without a hardware device both fall
  back to WARP.
- Device loss: neither user recovers today, shared or not. HWUI aborts
  on `EGL_CONTEXT_LOST`, which ends the app process and its window, and
  the compositor has no recovery path. A GPU reset removes every device
  of the adapter, so sharing changes nothing there. A compositor given
  a removed device makes its own.
- Measured (probe in one process, ANGLE drawing into a pbuffer and a
  Direct2D title bar on a composition surface, private working set):
  37.6 MiB with a device each, 27.2 MiB shared, so about 10 MiB less per
  app process. Of the rest, Direct2D's first drawing costs about 5 to
  6 MiB on either device.
- Measured on the main PC with the same sweep as the amendment above
  (Notally, 2048, Editor, 45 s survival, private working set of the app
  process at 12 and 42 s): 79 to 85 MiB on the app path (private commit
  248 to 264 MiB), against 70 to 76 MiB on the sysd path (242 to 256
  MiB). The app path's extra cost went from about 20 MiB to about 6 to
  9 MiB. sysd stayed at 55 to 60 MiB on both paths. All three apps drew
  and survived on both paths.

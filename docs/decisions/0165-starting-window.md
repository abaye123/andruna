# 0165 - The starting window

**Status:** proposed, 2026-12-04

Amended by [ADR 0172](0172-app-owned-window.md) (2026-12-04): with `window_owner = "app"` the
window that replaces the starting window is the app's own; sysd
passes the starting window in the window's `Spec` and the app reports
`Shown`. The foreground goes to the app's process through
`AllowSetForegroundWindow` from the launcher and sysd, since a
contained process cannot take it alone (spike S9 part D).

Amended 2026-12-11: an app the user opens shows above the manager's main
window even when Windows refuses it the foreground (the user clicked in the
manager while the app started). sysd puts the splash, the app's window when
it replaces it, and a window brought forward above the window the manager
marked `Andruna.MainWindow`. Only the order changes: the keyboard stays
where Windows left it until the user clicks the app. The manager's dialogs
and the windows of other programs stay where they are.

## Context
A click on an app in the Start menu runs `andruna-launch`, which asks
sysd to start the package; sysd's task window with the app's splash
appeared only once sysd, the system server and the compositor were up.
Measured on the installed product (Start menu click to first visible
window): about 3.4 s with sysd not running (8.8 s on a slow first run,
where the CA store and input services were written), 70 ms with sysd
running. Nothing showed in between, so users clicked again.

Android shows a starting window from the activity's theme
(`windowSplashScreenBackground`, else `windowBackground`;
`windowSplashScreenAnimatedIcon`; `windowSplashScreenIconBackgroundColor`)
before the app process draws.

## Decision
- **The launcher shows the starting window at once** when sysd is not
  running, before it starts sysd: a task window of its own compositor, made from the
  same `WindowSpec` as sysd's (title, icon, AppUserModelID, size preset
  or remembered placement of ADR 0109, bottom bar and chrome text in the
  UI language, Mica frame, dark mode), so it has the same frame, place,
  size and taskbar button. With sysd running, its own task window shows
  sooner (about 70 ms, against 150-220 ms for the launcher's compositor
  to start) and shows the same cached splash, so the launcher does not
  make one.
- **Its look is resolved at install**, not at launch: the store resolves
  the launcher activity's theme (else the application's, else the
  platform default for the target SDK) against the app's and
  `framework-res.apk`'s resources, in light and night configurations,
  and writes `app\<package>\starting-window.txt` (colors and labels) and
  `splash-icon.ico` when the theme names an app drawable as splash icon.
  sysd writes the file at start for packages installed before. Without a
  theme color the background is white in light mode and #202020 in dark
  mode.
- **Hand-over without a second window.** A window cannot move between
  processes with its DirectComposition content, so the launcher passes
  its HWND to sysd (`StartWithWindow`; sysd accepts only a window of the
  asking process). sysd's task window opens hidden at the starting
  window's rectangle with the same splash, and shows directly above it
  (active if it was) when the app presents its first frame, or after
  20 s. After DWM composed it (`DwmFlush`) sysd reports it shown; the
  launcher, waiting in `WaitTaskWindow`, then closes its window. The
  swap is pixel-identical, so no fade or jump is seen.
- **Ending.** A failed start closes the starting window and shows the
  existing error dialog. Closing the starting window cancels the launch:
  sysd's hidden window notices within 100 ms and closes as a user close
  does. A package already running is only brought forward (no starting
  window). `--no-starting-window` and a sysd without the request fall
  back to sysd's own splash.
- The app is told nothing: this is a Windows-side placeholder.

## Consequences
- First pixel after a click is the launcher's own start plus a window
  (about 0.2 s) whatever sysd is doing.
- `andruna-launch` links the compositor and the package crate and grows
  accordingly; it reads ADR 0109's settings files with sysd's code.
- Two windows of the app exist for the time between the task window's
  show and the starting window's close (one composition); a taskbar
  button may blink once.
- Animated splash icons show their first frame only; branding images are
  not shown.

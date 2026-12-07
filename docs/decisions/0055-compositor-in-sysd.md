# 0055 - The compositor in sysd: one task window per app

**Status:** accepted, 2026-11-29
maintainer delegated the decision and reviews it)

Amended by [ADR 0172](0172-app-owned-window.md) (2026-12-04): with the sysd setting
`window_owner = "app"` the app process creates its task window and
runs the compositor for it in process; sysd keeps the window's spec,
settings, placements and the system server's `window` lines and
brokers them over the window channel. sysd's splash before the
process exists is replaced by the launcher's starting window. The
default is `"app"` since 2026-12-07 (ADR 0172's amendment of that date);
`"sysd"` stays selectable as the fallback.

## Context
The architecture puts andruna-compositor inside sysd. Until now the
compositor was a library driven by tests and a test host, while sysd
started app hosts without windows (focus answered `NoWindow`). Launching an
app must open its Windows window: with the app's name and icon, grouped on
the taskbar under the app (ADR 0034 gives shortcuts the AppUserModelID
`Andruna.App.<package>`), with a splash until the app draws, and closing
together with the app. The app process runs in its AppContainer (ADR 0035)
and receives its window channel the way it receives the sysd pipes
(ADR 0036, ADR 0047). The activity manager and window service that will
create windows per activity do not exist yet.

## Decision
- **One compositor thread per sysd**, started with the first task window
  and kept until sysd exits (`wm::WindowManager`). If it cannot start (no
  graphics device), apps run without a window and the failure is logged.
- **One task window per started package that has a window**: every
  package from the package database, and hand-installed records with
  `window=yes` (default for native `exec` programs, not for `main`
  programs). The window is opened before the process is created, so the
  splash (the package icon from `icon.ico`) shows during the start. Its
  title is the label for the UI language, its caption and taskbar icon the
  same `.ico`, and its AppUserModelID `Andruna.App.<package>` is set before
  it is shown.
- **Bootstrap.** The app's end of the window channel goes into the launch
  handle list after the two host pipes; the values the child got are sent
  in `Attach.window` (host protocol version 2, ADR 0037). When the host
  reports `Running`, sysd adds the main surface over the content and hands
  it to the process with the process handle it holds (`offer_surface`).
- **Lifecycle.** The user closing the window stops the app (the
  supervisor's `stop`, not a crash) and closes the window. The app ending
  for any reason closes its window; a crash also publishes `AppCrashed` as
  before. `FocusWindow` and `StartPackage` on a running app bring its task
  window forward (sysd has the foreground right the launcher gives it).
- **Configuration changes** of the window resize the main surface; the
  compositor sends the configuration to the app on the channel itself.
- **API for the window service:** `open_task` (package, activity, title,
  icon), `attach_app` (surface for a process), `focus_package`,
  `close_package`, `first_frame`, and the compositor itself for further
  surfaces.

## Consequences
- sysd depends on andruna-compositor; the compositor gained
  `WindowSpec.app_user_model_id`, `WindowSpec.icon`, `focus` and
  `add_app_surface` (create and hand over without a local copy).
- A framework package gets a window that closes again when the host
  refuses the framework entry (a short flash), until the framework runs.
- One window per package: activities with their own tasks, multiple
  windows and the window service's relayout replace the "main surface"
  rule when the activity manager exists.
- The splash icon is the `.ico`'s image; adaptive icons and
  `windowSplashScreenBackground` from the theme come with the framework.

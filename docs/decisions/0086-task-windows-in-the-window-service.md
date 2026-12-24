# 0086 - Task windows in the window service: frames, insets and the InputChannel

**Status:** proposed, 2026-11-29

Amended by [ADR 0163](0163-app-window-below-the-title-bar.md): the frame
is the client area below the title bar, the `window` line has no
`caption` field and the window service reports no inset sources.

Amended by [ADR 0172](0172-app-owned-window.md) (2026-12-04): with `window_owner = "app"` the
InputChannels (main and child) are created in the app process; sysd
duplicates the consumer ends from the app's process for
`@andruna input-channel` and `child-input`, and writes the `window`
lines from the app's `Configuration` reports instead of its own
compositor's events. The control lines do not change.

## Context
The system server's window service (`IWindowSession`) answered every window
as headless: the display's frame, no surface, an input channel pair it kept
itself. ADR 0031 decides what an app's window is on Windows (the client
area of its task window, the caption as a `captionBar` inset, density from
the monitor DPI); sysd's compositor computes it (`config::compute`) and
creates each window's `InputChannel` (`WindowManager::input_channel`,
ADR 0053). The system server is a guest process that only talks to sysd
over its control channel (ADR 0051) and receives handles as
`/dev/andruna-handle/<value>` (ADR 0089).

## Decision
- **sysd announces task windows** of framework apps on the control
  channel: `window <package> <pid> <surface> <left> <top> <width> <height>
  <density> <caption>` after the app's process got its main surface, and
  again after every configuration change of the window;
  `window-closed <package> <pid>` when it is gone. The frame is the
  window's bounds in display pixels, `density` the configuration's
  `densityDpi`, `caption` the caption bar's height in pixels.
- **The window service** (`WindowSession`) finds the caller's package by
  its Binder uid. For a package with a task window:
  - `addToDisplay` returns `ADD_OKAY | ADD_FLAG_APP_VISIBLE` (the task
    window is shown), the frames, and the window's InputChannel: it asks
    sysd (`@andruna input-channel <token> <package>`), sysd duplicates the
    app's end of the window's pipe into the system server and answers
    `input-channel <token> <handle>`, and the service wraps it
    (`InputChannels.fromHandle`); if that fails, the old local pair;
  - of the activities in a task window, the topmost one that does not
    finish has the focus and gets the keys, once it has resumed and its
    window was laid out (`InputFocus`, `@andruna input-focus <run>
    <token>`). While there is none (`-`) the compositor keeps what the user
    types for the next one; when the oldest of it has waited 5 seconds, all
    of it is dropped. A window that loses the focus to another one of the
    app is told that the keys down in it are up, canceled; the rest of such
    a key goes to nobody;
  - text goes to the editor that has the input connection, which the app
    starts only after it hears of the focus. So text typed since the focus
    moved, also to or from a dialog, waits until andruna_inputd reports an
    editor of the app (`EditorReady`): for a second from when the window has
    handled its focus event, which a busy one does late, and for 5 seconds
    in all. After that, so also for a window without an editor, it is
    dropped; keys typed behind it wait as long, to stay in order. A
    composition begun before the focus moved is
    finished in the editor that shows it. The report names only the app: a
    connection that the old window starts after it lost the focus counts as
    the new one's (quality-debt.md);
  - this holds for the activities of a task window. A dialog of a covered
    activity keeps the keys, and keys pressed before the task window has its
    first InputChannel are lost (quality-debt.md);
  - `relayout` returns the frame (frame and parent frame = the bounds,
    display frame = the display), an `InsetsState` with the caption bar
    source over the top `caption` pixels, the configuration the activity
    was launched with, and, when visible, the surface (ADR 0085), with
    `RELAYOUT_RES_FIRST_TIME | RELAYOUT_RES_SURFACE_CHANGED` the first time
    and `RELAYOUT_RES_SURFACE_CHANGED` when the surface id changed;
  - `finishDrawing` reports `@andruna drawn <package>` once per window,
    which sysd logs (`window_drawn`) and tests wait for.
  Without a task window everything stays as before (headless).
- The merged configuration is the activity's launch configuration (the
  display's) until the activity configuration follows the task window
  (the display track); window frames already follow it.

## Consequences
- An activity lays out to its task window's size, its content below the
  caption unless it draws edge to edge (ADR 0031), and receives input on
  the compositor's channel.
- Resizes reach the window service as new `window` lines; reporting them to
  the app (`IWindow.resized`) and the configuration change are open.
- The control channel gains a request and answer pair; a request without
  sysd's answer within 5 s falls back to the local pair and the late
  handle is closed.

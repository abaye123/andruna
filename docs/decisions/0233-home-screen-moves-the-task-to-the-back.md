# 0233 - The home screen moves the caller's task to the back

**Status:** accepted, 2026-12-22

## Context
Apps go to the home screen themselves with `ACTION_MAIN` in
`CATEGORY_HOME`, most often on Back at their main screen, so that Back
leaves them running instead of finishing them. Andruna has no launcher
activity, so `startActivity` threw `ActivityNotFoundException`. Every
device has a home screen, so apps do not catch the exception, and they end:
EarFun ended on Back at its main screen (issue #60).

On a device the launcher's task comes to the front: the caller's task is
covered, its activities stop, and the caller gets no result. The PC's home
is Windows' desktop, and the caller's task leaving the screen is what
`moveTaskToBack` already does: sysd minimizes its window, and the window's
state stops its activities (ADR 0187).

## Decision
- `startActivity` of `ACTION_MAIN` in `CATEGORY_HOME`, with no other
  category than `CATEGORY_DEFAULT`, as the system's home screen is asked
  for (no component, no selector, no data or type, and no package or one
  that is not installed), moves the task of the app whose start it is to
  the back, as `moveTaskToBack(true)` does. A caller that asked for a result
  gets `RESULT_CANCELED` at once, as for a start into another task.
- As any start, it needs the user to see the app (ADR 0187): from the
  background it is not started, without an exception.
- `resolveActivity` and `queryIntentActivities` still find no activity for
  it, as there is none.
- An installed app that handles the intent, named by component or package,
  is started as any other activity.

## Consequences
- Apps that go home on Back go on running behind their minimized window,
  as on a device; a click on the taskbar or the Start menu shows them
  again.
- An app that checks `resolveActivity` first does not go home, and Back
  does what the app does without a home screen.
- Other windows are not touched: Windows' desktop is not shown over them.

## Alternatives
- Minimizing every window to show the desktop: one app's Back would change
  the user's other programs.
- Reporting a home activity to `resolveActivity`: apps that read the
  default launcher's package would get one that does not exist.
- `ActivityNotFoundException` (before): honest, but the app ends.

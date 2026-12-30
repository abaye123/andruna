# 0291 - Closing an app's last window ends the app, when turned on

**Status:** accepted, 2026-12-30: the maintainer approved the setting;
details proposed. Builds on
[ADR 0187](0187-one-activity-service-and-process-model.md) (stage 8) and
[ADR 0262](0262-several-processes-per-app.md).

## Context
An app whose window was closed with X is kept for up to ten minutes, so that
it opens faster. A user asked that X end it, as X does for a Windows program.
Android has the same case: a task swiped away in Recents. It marks the app's
processes, and each ends once it only waits in the background
(`setWaitingToKill("remove task")`).

## Decision
- **A setting, off by default**: "Closing a window with X ends the app", for
  all apps: the line `close_ends_app=yes|no` of `window-settings.txt`. sysd
  reads it at each close and says it to the system server
  (`close-request <run> keep|end`), so a change applies from the next window
  closed, also of an app that runs already. Apps closed before stay kept.
- **What counts** is the user's close of a window (X, Alt+F4, the taskbar's
  Close) that leaves the package without an activity in another window, a
  minimized one included. `finish()`, Back, minimizing and a crash do not
  count, also not when the user closed another window of the app before.
- **What ends**: the package's processes of that moment are marked. A marked
  process has no time as a cached one: it ends as soon as nobody needs it
  (`kill-process <run> closed`; `getHistoricalProcessExitReasons` says
  REASON_USER_REQUESTED, "remove task"). An activity that starts removes the
  marks.
- **The lifecycle comes first**: the process counts as cached only after
  onPause, onStop, onSaveInstanceState where Android calls it, and onDestroy
  of its activities. The wait is the one X has today: after 3 s without an
  answer sysd ends the process.
- **An app at work goes on**: one with a foreground service (music,
  navigation, a download), one that is heard, runs a started service, a
  receiver or a job, or that another app uses. The manager shows it with its
  Stop button, and it ends when the work does. The setting's text says so.
- **It is no force stop**: alarms, jobs and messages stay and start the app
  later. That process is not marked and is kept as any other.
- **A start while the app ends** opens it: sysd takes the process for the
  start or lets it end and starts a new one, never both. A `kill-process`
  because nobody needs a process (`idle`, `closed`) does nothing to one that
  a start took.

## Consequences
- With it on, each start after X is a cold start, and work an app leaves to a
  plain thread after onDestroy is lost, as on Android after a swipe.
- A started background service of an app for API 26 or later is stopped after
  a minute in the background, so such an app ends up to a minute later. One
  for an older API runs until it stops its service or the user stops it.
- An app that only works while it is kept (a connection without a service)
  gets no messages after X. That is what the user chose.

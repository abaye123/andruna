# 0270 - Several windows per app

**Status:** accepted, 2026-12-25 (stage 9 of
[activity-process-model.md](../plan/activity-process-model.md); amends ADRs
0088, 0109, 0172, 0187 and 0262)

## Context
Since ADR 0187 the system server keeps Android's tasks: a document
(`FLAG_ACTIVITY_NEW_DOCUMENT`, `documentLaunchMode`), `MULTIPLE_TASK`, another
`taskAffinity` with `NEW_TASK`, `singleTask` and `singleInstance` make a second
task. A process has one window (ADR 0262), which shows its front task, so two
documents of an app cannot be seen side by side. On an Android device with
desktop windowing each task has a window.

## Decision
- **Identity.** A window belongs to one run of a process and has a number in
  it. 1 is the window sysd gives with a start; further ones count up from 2 and
  a number is not used again in the run. The lines of the control channel write
  the process id of such a window as `<pid>/<n>`, and `<pid>` alone for window
  1. A task has no word in the lines: the system server alone knows which
  tasks a window shows. The constant `<task>` word is gone (control version 4).
- **Surfaces.** The ids the window service and the guest see are
  `(n - 1) << 20 | id`, with the id the window's own compositor gave. They stay
  below 2^31, which `SurfaceControl`'s layer id needs, for 2047 windows in a
  run; window 1 has the ids it always had. A WebView finds its window by them.
- **Which window an activity gets.** The one its task has in the activity's
  process; else a window of the process that has nothing to show any more; else
  a new one. A task whose first activity is translucent shares the window of
  the activity that started it: nothing would be behind it in its own, and
  apps use such tasks for steps the user does not see. With one window per
  app, at a limit, or when the new window does not come, the task is shown in
  a window the process has, as before this decision. So is a task that starts
  in the background, whose window would come up over what the user does.
- **Opening.** The system server says `open-window <run>`. sysd opens the
  window, gives it to the process (host protocol, `ToHost::Window` with the
  number), and answers with `window` and `window-opened`, or with
  `window-refused`. The activity is not launched before, so it starts with its
  window's configuration; after 15 s without an answer it is shown in another
  window. The app process runs one compositor for each window. sysd counts
  the window from the moment it reads the line, in the order of the lines, so
  a `task-empty` after it finds the window even while it opens. A thread has
  one Choreographer for all its windows; it runs at the fastest rate of the
  displays they are on.
- **Limits.** 8 windows per process, and 32 further ones (beside each
  process's first) in all apps together. Android has no limit of
  its own; each window costs a swap chain and a compositor thread.
- **Title, icon, place.** The title is `<label> - <app>` with the label of the
  task's `TaskDescription`, the icon is the description's, else the app's. The
  windows share the app's identity in the taskbar and are one group there. An
  app's windows have places: the second window open at a time opens where the
  second one was last, and the first time a little below and beside the window
  in use. What a document's window looked like is not kept by document.
- **Focus.** `focus` names a window, so `moveToFront`, `singleTask`,
  `onNewIntent`, notifications, shortcuts, links and the jump list bring the
  task's own window forward. Opening the app itself goes to the window that was
  used last. Every visible window's top activity is resumed, and the focused
  one's is top resumed. An app is in use while any of its windows is not
  minimized.
- **Closing.** Closing a window finishes what it shows; the others stay.
  `task-empty` closes one window, and the process is without a window (ADR
  0187, stage 6) only after its last one. An app that does not answer a close
  is ended only when that was its last window; otherwise the window alone goes
  after the same 3 s, and `window-closed` tells the system server. One
  that has not shown anything yet goes at once, and its task ends with it.
  The process is not ended for it while another window still closes, whose
  activities may be saving. A start waits for those that close.
- **Ending.** Stopping, updating or uninstalling an app closes all its
  windows. When a process of a task ends, its windows go; activities the task
  has in another process stay in theirs.
- **`FLAG_SECURE`** counts for the process as before (ADR 0261): one secure
  window keeps pictures of all its windows out of a report, from the moment
  one of them asks for it.
- **The user's choice.** The app's page in the manager has a switch, "Open
  documents in separate windows". It is on by default. Android shows
  every task of its own in a window in desktop windowing, only apps that ask
  for tasks get a second window, and one window that silently replaces the
  document in it by another is what a Windows user does not expect. Turned
  off, no further window opens from then on, and windows that are open stay.
  Turned on, it counts from the app's next start.
- Only with `window_owner=app` (ADR 0172).

## Consequences
- An app that uses a second task for a screen of its flow (a call, a sign-in)
  shows it beside its main window. Who does not want that has the switch.
- Protocols: control 4, host 10, window 3, broker 3.
- Not done: a list of the app's recent documents after their windows closed
  (Android's recents), restoring several windows after a restart, dragging
  between two windows of one app with the app's own drag, starting an
  activity at bounds the app chose (`ActivityOptions.setLaunchBounds`), and
  picture in picture, which Andruna does not have.

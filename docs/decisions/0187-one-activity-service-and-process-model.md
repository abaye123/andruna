# 0187 - One activity, service and process model for all packages

**Status:** Proposed, 2026-12-10. The design and its stages are in
[docs/plan/activity-process-model.md](../plan/activity-process-model.md).

## Context
Starts, services and background processes were added one need at a time
(ADRs 0104, 0122, 0142, 0160). What the code has now:
- There are no tasks. Each activity record points at the one that started
  it. Launch modes, `onNewIntent`, `onStop` for a covered activity and
  saved state do not exist. The default handling of Back reaches a method
  the system server does not implement, so Back does nothing.
- Closing a window ends the process at once, without the system server
  pausing or stopping its activities, and ends a playing foreground
  service with it. Product requirement P-24 asks for Android's lifecycle.
- A process without a window cannot get one, so opening an app whose
  service runs ends that service.
- A process started in the background lives on a 30 s timer, any other as
  long as its window. Nothing ranks processes or reacts to memory
  pressure, and most exit reasons are unknown.

## Decision
- **The system server decides, sysd executes.** The system server owns
  tasks, activity states, services, process ranking and the choice of
  which process ends. sysd owns processes, windows, focus, the memory
  signal and the cause of each exit. Their control channel carries facts
  to the system server (`start-activity`, `window-state`, `close-request`,
  `process-exit`, `window-opened`, `memory`) and orders to sysd
  (`task-to-back`, `task-empty`, `focus`, `kill-process`, `process-state`).
- **Real tasks.** A task is an ordered list of activities with an affinity
  and a base intent. Every start (apps, pending intents, notifications,
  the Start menu) takes one path that applies launch modes and flags. One
  lock and one reconciler send each activity's lifecycle transactions, one
  at a time, waiting for the app's report.
- **An activity draws in a window of its own process.** An activity of
  another package that joins the caller's task belongs to that task for
  results and Back, but shows in its own app's window. Until a process can
  have several task windows, a package has one window, which shows its
  front task.
- **Window state drives the lifecycle:** a visible window's top activity
  is resumed, the focused window's is top resumed, a minimized window's is
  stopped, and closing the window removes the task.
- **The process outlives the window.** It runs on while a foreground
  service, a bound client or a receiver needs it. Otherwise it is cached,
  and ended by a limit, an age or Windows' low memory signal, least
  recently used first. A cached process does not keep sysd running
  (ADR 0132). A process with a window is never ended for memory.
- **A running process can be given a window**, on the app-owned path
  (ADR 0172) only. With `window_owner=sysd` such a process is replaced, as
  today, until that path is removed.
- **Exit records** carry sysd's reason and are kept on disk.

## Consequences
- Ten stages, each mergeable alone. The first makes Back, finishing and
  "am I the root activity" work, without a window protocol change.
- Closing a window no longer always ends the app: music with a foreground
  service plays on. The manager has to show such apps and offer to stop
  them.
- Minimized apps are stopped, as on Android; what plays only while its
  activity is started stops then.
- Isolated services, `android:process` and several windows per package
  have their keys in the model but are built last.
- Amends ADRs 0088, 0104, 0122, 0132, 0142 and 0160 as the stages land.

## Alternatives rejected
- **Porting Android's own activity and process managers.** They expect a
  window manager that owns every surface, cgroups and the low memory
  killer; most of the work would be cutting those out.
- **The task model in sysd.** It would parse intents and manifests a
  second time, in the process with the highest privileges.
- **Extending the current records in place.** The missing parts interact
  (one `CLEAR_TOP` start finishes, stops and delivers an intent), and the
  order of transactions is already a source of races.
- **One process per window, ended with it.** Simple, but it breaks
  playback, sync and P-24.
- **Drawing another package's activity in the caller's window.** The
  window belongs to the caller's AppContainer (ADR 0172); sharing it
  across packages would undo that isolation.

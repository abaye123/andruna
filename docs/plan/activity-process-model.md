# Plan: one activity, service and process model

Status: proposed, 2026-12-10. Decision record:
[ADR 0187](../decisions/0187-one-activity-service-and-process-model.md).
Line numbers are those of `main` at c965efcd. They move: search for the
name when a line does not match. Statements marked *(inferred)* follow
from the code but were not seen running.

Short names used below:

| Name | File |
| --- | --- |
| ATM | `java/services/src/org/andruna/server/ActivityTaskManagerService.java` |
| ACC | `java/services/src/org/andruna/server/ActivityClientController.java` |
| AMS | `java/services/src/org/andruna/server/ActivityManagerService.java` |
| AppServices, BackgroundProcesses, Broadcasts, Control, Packages, TaskWindows, UriHandoff | the class of that name in the same directory |
| sup | `crates/andruna-sysd/src/supervisor.rs` |
| fw | `crates/andruna-sysd/src/framework.rs` |
| wm | `crates/andruna-sysd/src/wm/mod.rs` |

## 1. Current state

This section describes the code before the stages. Stage 1 is built: what
it changed and where the plan was wrong is in
[its own section](#stage-1-back-finish-and-the-root-activity).

### Activities and tasks

- There is no task. `ATM.mActivities` is a map from token to record
  (ATM:143). A record knows the activity it was started from
  (`source`, ATM:99) and the activities `startActivities` left for later
  (`below`, ATM:113). The last activity of the caller that is resumed, or
  any other one, stands in for "the top" (ATM:439-457).
- **Back does nothing by default.** Android's `Activity.onBackPressed`
  asks the system (`IActivityClientController.onBackPressed`), which calls
  back to finish the activity or moves the task to the back. ACC does not
  implement the method (its list: ACC:26-32), so the call is counted and
  dropped and nobody finishes the activity. sysd logs of real runs count
  `activity_task.client.onBackPressed` as missing. Back works only where
  the app handles it itself (a callback that finishes, a fragment stack, a
  WebView's history).
- **Every activity is told it is the root.** `getTaskForActivity` is not
  implemented; the unsupported path answers 0, and `isTaskRoot()` is
  `result >= 0`.
- `moveTaskToBack` answers false, and `finishAffinity` and
  `finishAndRemoveTask` lose their meaning: `finishActivityAffinity` is
  not implemented and `finishActivity` ignores `finishTask` (ACC:121-138).
- **Finishing follows `source`, not the stack** (ATM:464-486). If A starts
  B, and B starts C and finishes at once (a splash or a login screen), A
  is resumed below C. When C finishes, its `source` B is gone, so nothing
  is resumed. In the case of a root B that starts C and finishes, going
  back from C leaves an empty window.
- **Finishing the last activity leaves the window open.** No reply line
  tells sysd that a package has no activity left (the replies are listed
  in fw:58-90).
- No activity is ever told to stop: there is no `StopActivityItem` in
  java/services. The state `activityStopped` brings is discarded
  (ACC:104-107) and every launch passes a null state (ATM:706-715).
- Launch modes, `FLAG_ACTIVITY_*` and `onNewIntent` are not read
  anywhere; the one exception is `CLEAR_TASK` in `startActivities`
  (ATM:393). A second start of a `singleTask` activity makes a second
  instance.
- A start resolves in the caller's package only (ATM:244-245).
  `UriHandoff.choose` lets another app's exported activity win for a few
  URI intents (UriHandoff:277-299); it goes out through
  `AMS.startPendingActivity` (SystemServer:153). Any other intent for
  another package, explicit ones included, is `START_INTENT_NOT_RESOLVED`
  (ATM:254-260).
- **A start into a running app does not bring it forward.**
  `startPendingActivity` launches in the running process (AMS:327-334) and
  has no line to ask sysd for the focus.
- **A notification click loses its intent.** The notification carries only
  the class name of the content intent's activity
  (NotificationManagerService:189, 209-224). sysd starts that class when
  the app does not run, and only focuses the window when it does
  (sup:1811-1820; the comment at sup:1625-1627 says the activity manager
  does not exist yet).
- The calling activity is not paused when a URI goes to Windows' handler
  (ATM:326-346).
- **ATM never hears that a process died.** `AMS.processDied` (AMS:640-654)
  tells the background tracker, the broadcasts and one listener, which is
  the sensor service (SystemServer:176). The activity records of the dead
  process stay in `mActivities`, and its providers stay in `mPublished`
  (written at AMS:1181, never removed).
- The requested orientation is recorded and not applied (ACC:183-192). The
  compositor can already letterbox for it: the attributes sent before a
  launch carry the manifest's orientation (ATM:613-624) and reach
  `set_activity` (wm:653-675).

**Where relaunches race.** Lifecycle transactions are sent from any binder
thread and from the control reader. `launch` waits up to 2 s for the
window's configuration on the caller's thread (ATM:693-695). With an
app-owned window sysd answers with the layout it had before the
attributes (wm:661-665), so a second configuration follows right after the
launch (ATM:732-743). `deliverLaunched` picks resume or pause after a
relaunch from the last state the app reported (ATM:835-843), which may be
older than a transaction under way, and `activityRelaunched` is not
implemented.

Branch `fix/reported-crashes` (8edcf677) fixes the crash this led to. Its
`ActivityLife` replaces the state string, makes finishing final, and sends
items for one activity only between its launch and its destruction. The
plan builds on that class. What it leaves open is which activity should be
in which state: the order between activities, the late second
configuration, and the resume or pause after a relaunch.

### Services

- AppServices has Android's records for started and bound services, one
  instance per component, pending ones brought up when the process
  attaches (AppServices:179-210). Own and other packages' exported
  services can be started and bound (AMS:936-987, 1023-1058). The debt
  entry "Started services and activity stacks" is out of date on this
  point.
- When a service's process dies, its instances and connections go without
  a word to the clients and nothing is restarted (AppServices:212-238).
  What `onStartCommand` returned is ignored (AMS:1127-1129).
- A foreground service is an ordinary one whose notification is posted
  (AMS:1093-1114). Bind flags other than `BIND_AUTO_CREATE` are stored and
  not used.
- A process that sysd refuses to start is noticed when the 30 s wait ends
  (AMS:348-379, 976-987). `dropPending` does not tell the clients
  (AppServices:585-607).

### Processes

- One process per package: `mProcs` (AMS:86), sysd's `hosts` (sup:84).
  `android:process` is not honored: providers of other processes are left
  out (Packages:624-640), and services of other processes run in the main
  one *(inferred: AppServices looks up the process by package only,
  AppServices:427)*.
- `start-process` starts a process without a window, for a broadcast, a
  service or a job (sup:1668-1680). BackgroundProcesses stops it after 30 s
  without work (BackgroundProcesses:22, 125-143). Only such processes are
  tracked.
- **Opening the app ends that process and starts a new one**
  (sup:1795-1809), because the window channel is inherited at process
  creation.
- **Closing a window ends the process.** The close handler calls
  `Supervisor::stop` (sup:853-859), which sends `ToHost::Stop`
  (`crates/andruna-sysd/src/apps/mod.rs`:257-263), and the app calls
  `exit_process(0)` (`crates/andruna-app/src/host.rs`:574-577). No
  activity is paused or stopped by the system server first, so what an app
  saves in `onPause` or `onStop` is not saved. Foreground services end too.
- The process state is computed when asked (AMS:710-719) from activities
  and "has a service", and used for `getMyMemoryState`, sensors and the
  handoff's foreground check. Nothing is trimmed or ended for memory;
  `lowMemory` compares with a sixteenth of the RAM (AMS:804-819). sysd
  refuses a 33rd process (`MAX_HOSTS`, sup:46).
- sysd knows why a process ended: `ExitReport` has the exit code, the
  crash kind, `stopped` and `killed` (apps/mod.rs:138-157). It is logged
  (sup:2229-2239) and only wakes sysd's own waiters
  (`app_ended`, fw:1519). The system server sees a binder death and
  records `REASON_UNKNOWN`, or `REASON_CRASH` after a Java crash
  (AMS:663-702), in memory.
- `setComponentEnabledSetting` without `DONT_KILL_APP` neither stops the
  package nor sends `ACTION_PACKAGE_CHANGED`
  (PackageManagerService:158-167).
- Broadcasts are delivered on one thread for all packages, which waits for
  a process to start (Broadcasts:164, 472).

### Windows

- One task window per package: `TaskWindows.mWindows` and the surface
  owners (TaskWindows:64, 193), `WindowManager::window_of(package)`
  (wm:1181), and one compositor connection per process that can be set
  once (`COMPOSITOR` and `OWN_WINDOW`,
  `crates/andruna-app/src/lib.rs`:801, 826-862).
- With `window_owner=app`, the default (ADR 0172), the app process opens
  its window from two pipes it inherited (host.rs:188-224). Nothing in the
  pipes needs inheritance: sysd already duplicates handles into running
  processes (sup:728, 1077).
- A process started without a window runs its Choreographer from a timer
  (`crates/andruna-app/src/display.rs`:41-76).
- sysd has event hooks on the app's windows for its watcher
  (`crates/andruna-sysd/src/hardening/win.rs`:470-490) and reads the
  foreground window (`sys.rs`:264). Neither the system server nor the app
  learns from sysd that a task window was minimized or lost the focus.

## 2. Target model

### Tasks and back stacks

- **Task**: id (from 1), affinity, base intent and component, the package
  that owns it, the list of activity records bottom to top, the last
  active time. A record that is not created yet (`startActivities`) is an
  ordinary record in state `INITIALIZING` with its intent; `below` goes.
- **Record states**: `INITIALIZING`, `STARTED_LAUNCH`, `RESUMED`,
  `PAUSING`, `PAUSED`, `STOPPING`, `STOPPED`, `FINISHING`, `DESTROYED`. An
  enum replaces the strings of `ActivityLife`. Each record has a *wanted* state (from its
  place in the task and the window's state) and a *reported* one (from the
  app).
- **Reconciler.** All events (binder calls, control lines, timers, process
  deaths) change the model under one lock. `reconcile()` then compares
  wanted and reported states and sends at most one lifecycle transaction
  per activity; the next one goes out when the app reports, or after
  Android's time limits (pause 500 ms, stop 11 s, destroy 10 s). The
  current activity is paused before the next one is resumed. A
  configuration change, a relaunch and a new intent are entries of the
  record's queue and are sent in a settled state; a relaunch is settled by
  `activityRelaunched`. No code outside the reconciler sends a
  `ClientTransaction`; Pickers, PermissionRequests and ConfirmCredential
  hand it a result to deliver.
- **No waiting under the lock.** A launch that needs the window's
  configuration is a state, not a blocked thread: the `task-config` line
  continues it. `startActivity` returns when the record exists.
- **Order on screen.** The wanted state of a task's top activity follows
  the window (below). Activities under an opaque one are stopped; the one
  under a translucent one stays paused and visible.
- **Finishing** removes the record from its task wherever it is. If it was
  on top, the next one is resumed, with the result if it asked for one. If
  it was the last, the task is removed (`task-empty`).
- **Back at the root** follows `shouldMoveTaskToBack` of Android 17: the
  activity a task was started with, alone in it, with the launcher's
  intent, moves the task to the back (the window is minimized). Any other
  root activity finishes, also the first screen after a splash activity
  that finished: it is not the one the task was started with.
- **Process death** removes the records of that process. Records of other
  processes in the same task stay, and a caller waiting for a result gets
  `RESULT_CANCELED`.

### Launch modes, flags and starts

One entry, `ActivityStarts.start(request)`, for `startActivity`,
`startActivities`, pending intents, notification clicks and user starts
from sysd. The request has the caller (uid, record or none), the intent
with its resolved activity, the result target, and the origin (`app`,
`pending_intent`, `user`). Steps, as `ActivityStarter` takes them:

1. Resolve: explicit, the package, or every package (exported, not
   disabled, permission held). Several matches of an implicit intent go to
   the chooser (stage 4). No Android match goes to UriHandoff.
2. Check: exported and permission for another uid; the caller visible, or
   a pending intent the user or a visible app sent, or the user. Otherwise
   `START_ABORTED`, as `handOff` does today (ATM:294-302).
3. Pick the task: the caller's, unless `NEW_TASK`, `singleTask`,
   `singleInstance` or a caller without an activity asks for the task of
   the affinity (found or new). `CLEAR_TASK` empties it. `MULTIPLE_TASK`
   and document modes make a new task.
4. Reuse: `singleTop` (or the flag) on top, `singleTask` and `CLEAR_TOP`
   anywhere in the task, `REORDER_TO_FRONT`. The activity gets
   `NewIntentItem` (`START_DELIVERED_TO_TOP`, `START_TASK_TO_FRONT`).
   `CLEAR_TOP` without `singleTop` in standard mode finishes the old
   instance and starts a new one.
5. `NO_HISTORY`, `FORWARD_RESULT`, `EXCLUDE_FROM_RECENTS` and the launch
   options' display fields: the first two are honored, the others are
   accepted and kept.
6. Show: the task becomes its window's front task and sysd is asked to
   `focus` it. A user start without an activity only brings the task
   forward, or starts the launcher activity when there is none.

A result asked together with a new task is canceled at once, as today.

### Starts across packages

The target's process is the running one or one sysd starts with a window.
The activity shows in its own package's window, whatever task it is in. If
it joined the caller's task (no `NEW_TASK`, usually for a result), the
caller's top activity is paused while its window stays visible; the result
and the focus go back to the caller's window when it finishes. If it is a
task of its own, both windows are visible and both tops are resumed, and
only the focused one is top resumed. This is Android's freeform behavior.

Content URIs an intent grants (`FLAG_GRANT_READ_URI_PERMISSION`) need the
provider's process. `getContentProvider` answers only for providers whose
process runs (AMS:1153-1167). Stage 7 starts it, and stage 4 keeps the
grants for the intents it sends on.

### Window state

| Window | Top activity of its front task |
| --- | --- |
| Visible and focused | resumed, top resumed |
| Visible, not focused | resumed, not top resumed (`TopResumedActivityChangeItem`) |
| Minimized | paused, then stopped |
| Closed by the user | paused, stopped and destroyed; then the window goes |
| Windows' handler was opened from it | paused until the window is focused again |

The last row closes the part of "Handoff details" about the calling
activity. The source is paused when sysd says the handler opened. It is
resumed when its window gets the focus back, or after 3 s if the window
never lost it (the handler opened in the background or failed late).

sysd takes the state from Windows (`EVENT_SYSTEM_FOREGROUND`,
`EVENT_SYSTEM_MINIMIZESTART` and `MINIMIZEEND` on the checked window
handle), not from the app, which is not trusted. A window that is only
covered by others stays resumed: Windows does not tell reliably, and
Android's desktop windowing keeps visible tasks resumed too.

### Closing

The user closes the window; sysd sends `close-request`. The system server
removes the window's tasks (pause, stop, destroy, until sysd's limit) and
answers `task-empty`. sysd closes the window. The window hides at once, so
a slow app does not look stuck. Without an answer in 3 s sysd closes the
window and stops the process as today; it always closes when the system
server does not run. The process then lives on by its state (below).

### Services

AppServices keeps its records and gains:

- `serviceDoneExecuting` with the start result: `START_STICKY` and
  `REDELIVER_INTENT` services, and those with `BIND_AUTO_CREATE` clients,
  are restarted after their process dies (1 s first, doubled on each
  repeated death, dropped after the process crashes twice in a minute).
- Clients hear `connected(..., dead)` when a service they wait for is
  dropped or its process died.
- Foreground state per service: `startForegroundService` must be followed
  by `startForeground` in 30 s; the type is kept and returned.
- Started services of an app that has been in the background for 60 s are
  stopped, and `startService` from the background is refused, for target
  SDK 26 and higher, with Android's exceptions and exemptions (a visible
  app, a foreground service, a high priority pending intent, the receiver
  of one).
- Each service names the process it runs in (`processName`), one per
  package until stage 10.

### Process states and the cache

One `ProcessRecord` per process replaces `Broadcasts.Proc`,
`AppServices.Process`, `mBound`, `mStarting` and the entries of
BackgroundProcesses. Its key is (uid, process name). It holds the thread,
the pid, the window state, its activities, services, connections, running
receivers and jobs, published providers, the time it was last used, and
its computed state. Every service that keeps per-process data registers
one death callback here.

The state is recomputed after each change, in this order (Android's names):

| State | When | Ended for |
| --- | --- | --- |
| `TOP` | top activity of the focused window | never |
| `BOUND_TOP`, `IMPORTANT_FOREGROUND` | visible window; bound by a process that has one (not with `BIND_WAIVE_PRIORITY`) | never |
| `FOREGROUND_SERVICE` | a service is in the foreground | never |
| `RECEIVER`, `SERVICE` | a receiver or job runs; a started service within its grace; bound by such a process | memory, critical only |
| `LAST_ACTIVITY` | it has a minimized window | never; trimmed only |
| `CACHED_ACTIVITY`, `CACHED_EMPTY` | nothing above | limit, age, memory |

The "never" for windows differs from Android, which ends stopped apps and
restores them from saved state. An app-owned window disappears with its
process, and a window that vanishes from the taskbar is worse than the
memory it holds. Such an app gets `onTrimMemory` instead.

- **Cache limits** (constants in one place): at most 4 cached processes,
  none older than 10 minutes. Ended least recently used first with
  `kill-process`. Today's 30 s rule goes.
- **Memory.** sysd waits on Windows' low and high memory resource
  notifications and sends `memory low` or `memory normal`. On low, the
  system server sends `scheduleTrimMemory` to the processes without a
  focused window, then ends one cached process per second until `normal`.
  If it is still low after the cached ones, it ends processes of the
  `SERVICE` state. `getMemoryInfo.lowMemory` follows the same signal.
- **sysd's idle timeout** (ADR 0132) counts processes up to `RECEIVER` and
  `SERVICE`, not cached ones. With only cached processes left, sysd exits
  after its 45 s and takes them with it, so the promise in the user docs
  holds.
- **Scheduling.** sysd sets Windows' efficiency mode for cached processes.
  Nothing is frozen: a suspended process would block binder callers.

### A window for a running process

App-owned path:

1. A start (the Start menu's, or a `start` line of the system server for
   another app or a pending intent) finds the process running without a
   window.
2. sysd calls `open_task` as for a start, with the splash, duplicates the
   app's ends of the two pipes into the process, and sends a new host
   message, `ToHost::Window { read, write }`.
3. The app opens the window from them on a thread of its own. The window
   reports `Created` and its configuration; sysd sends the usual `window`
   and `task-config` lines, then `window-opened <package> <pid>
   <activity|->`, and the system server launches the activity in the
   process.

For this the process's window channel is replaceable (a connection that has
ended makes room for the next), the WebView parent is asked for when a
WebView is created, and the process serves its own display event
connections, whose clock is the compositor's while there is a window and a
timer's while there is none. Closing the window with `ToApp::Close` leaves
the process running and releases its surfaces.

With `window_owner=sysd`, sysd ends the process and starts another with the
window, as before this stage. A process that does not open the window
within 10 s is treated the same way.

### Exit records

`process-exit` gives the pid, the start sequence, the exit code and the
cause. The binder death and the line may arrive in either order: the
record is written when both are there, when an app asks for its records
after the line came, or 2 s after the first. A line that comes later than
that completes the record. Mapping:

| Cause | Record |
| --- | --- |
| The app's own `exit` | `REASON_EXIT_SELF`, its status |
| Java crash, native fault or abort | `REASON_CRASH`, `REASON_CRASH_NATIVE`, with sysd's summary |
| A signal that is no crash, sent by the app to itself | `REASON_SIGNALED`, the signal |
| Ended from outside (Task Manager) | `REASON_SIGNALED`, 9 |
| Stopped (`Supervisor::stop`), data cleared | `REASON_USER_REQUESTED`, force stop |
| The host refused the app or did not get to run it | `REASON_INITIALIZATION_FAILURE` |
| Background process idle for 30 s (until stage 8) | `REASON_OTHER`, trim empty |
| Background process replaced by one with a window (`window_owner=sysd`, or the window did not open) | `REASON_OTHER` with a description |
| Window closed and the process ended with it | `REASON_USER_REQUESTED`, remove task |
| Cache limit or age | `REASON_OTHER`, too many cached |
| Memory | `REASON_LOW_MEMORY` |
| Component disabled without `DONT_KILL_APP` | `REASON_PACKAGE_STATE_CHANGE` |
| Updated (cannot occur: the store refuses to update a running app) | `REASON_PACKAGE_UPDATED` |
| A service it depended on, sysd's own shutdown | `REASON_OTHER` with a description |

A reason the system server gave in `kill-process` wins over sysd's
"stopped". The last 16 records per package are kept in
`data/system/exits.bin`, written the way ShortcutStore writes its file,
and dropped on uninstall. Clearing an app's data keeps them. When sysd
ends it kills the apps first, then closes the control channel and waits
for the system server to write the file (a second each at most).

Corrections made when stage 5 was built: the manager has no command that
stops an app (the pipe protocol has none), so "stopped" comes only from
sysd's own callers. The order for a change without `DONT_KILL_APP` is
Android's: the process ends first, then the broadcast goes out.

## 3. Boundary and protocol

The system server decides, sysd executes and reports. Both ends of the
control channel ship together, so a line is added without a transition
period. The table is as planned: since version 3 of the protocol a line about
a process carries `<package> <process> <pid>` instead of the package
([ADR 0262](../decisions/0262-several-processes-per-app.md)). Since its stage
3, services, receivers, providers and jobs run in the process their manifest
names; `process-limits` and `process-memory` tell the system server what to
keep. New lines are documented in fw's module comment and in Control.
The words are those of the stages' designs. As built, a line names a run of
a process (`<package> <process> <pid>`, ADR 0262) and `<pid>/<n>` a further
window of it; there is no `<task>` (stage 9, ADR 0270).

| Line | Direction | Meaning | Stage |
| --- | --- | --- | --- |
| `task-to-back <package> <task>` | to sysd | Minimize the task window | 1 |
| `task-empty <package> <task> <pid>` | to sysd | No activity left: close the window, keep the process. Once per process | 1 |
| `window-state <package> <task> <focused\|visible\|minimized>` | to the system server | From Windows, on change | 2 |
| `close-request <run> <keep\|end>` | to the system server | The user closed the window | 2 |
| `start-activity <package> <activity\|-> <origin> <asked>` | to the system server | A user start of a package that runs, after the stop number `asked` | 3 |
| `notification-click <package> <id> <tag>` | to the system server | Send its content intent | 3 |
| `focus <package> <task>` | to sysd | Bring the window forward | 3 |
| `process-exit <package> <pid> <seq> <code> <cause> <text>` | to the system server | Every app process end | 5 |
| `kill-process <package> <pid> <reason>` | to sysd | End a process; replaces `stop-process` | 5 |
| `start-failed <package> <reason>` | to the system server | A `start-process` or `start` was refused | 7 |
| `window-opened <package> <pid> <activity\|->` | to the system server | A running process got a window: launch the activity there | 6 |
| `process-state <package> <pid> <state>` | to sysd | For the idle timeout, efficiency mode and the manager | 8 |
| `memory <low\|normal>` | to the system server | Windows' notification | 8 |
| `task-windows <package> <one\|several>` | to the system server | The user's choice, before the package's start and its first window | 9 |
| `open-window <run>` | to sysd | A task needs the window `<pid>/<n>`; `window-opened` or `window-refused` answers | 9 |
| `window-refused <run> <reason>` | to the system server | It does not come: the task shares a window | 9 |
| `task-title <run> <label hex\|-> <icon base64\|->` | to sysd | What the task's `TaskDescription` says | 9 |

Other protocols: the host protocol gets `ToHost::Window` (stage 6). The
window protocol does not change before stage 9, where a window needs an id
of its own. The app protocol (launcher and manager) gets the clicked
notification's id and tag (stage 3) and the running state of a package
(stage 8).

What stays as it is: a cold start. sysd starts the process and sends
`launch` at once, without asking the system server first, so no start pays
a round trip.

**The fallback.** Each stage is built and tested on `window_owner=app`.
With `window_owner=sysd`: stages 1 to 5 and 7 work on both paths, because
sysd performs their orders on the window handle it has in either case.
Stage 6 is app-owned only and falls back to replacing the process. Stage 8
works on both, but on the sysd path a closed app that is opened again
starts a new process. Stage 9 is app-owned only. CI's run on the sysd path
keeps covering start, draw, close.

## 4. Stages

Sizes: S is up to about 500 changed lines with tests, M up to 1500, L
more. Code that only decides (tasks, starts, ranking, exit records) is
plain Java without Android types, so `python java/services/build.py
--test` runs it on the host, as BackgroundProcesses does.

| Stage | What | Size | Needs | In parallel with |
| --- | --- | --- | --- | --- |
| **1 (first)** | Back, finish and the root activity | M | fix/reported-crashes merged | 5, 6, 7 |
| 2 | Window state, stop, close in order, handoff pause | M | 1 | 5, 6, 7 |
| 3 | One start path: launch modes, flags, other packages, notification intents | L | 1 (2 first when one agent does both) | 5, 6, 7 |
| 4 | Chooser and shared content between apps | M | 3 | 5 to 8 |
| 5 | Exit records and stopping a package | M | none | 1, 2, 3, 6, 7 |
| 6 | A window for a running process | L | none | 1, 2, 3, 5, 7 |
| 7 | Service restarts, per-process broadcast queues, provider processes | M | none | 1, 2, 3, 5, 6 |
| 8 | Process states, cache, memory pressure, background start rules | L | 2, 5, 6, 7 | 4 |
| 9 | Several task windows per package | L | 3, 6, 8 | 10 |
| 10 | `android:process` and isolated services | L | 8 | 9 |

The requested orientation (stage 2b, S) needs stage 1 and can run beside
anything but stage 2.

Stages 1, 2 and 3 edit the same classes (ATM, ACC): one after the other.
Stage 5 owns the exit part of AMS, stage 7 the service and broadcast
parts; both touch `processDied`, so whoever merges second rebases there.
Stages 5 and 6 both edit the supervisor, in `ended` and in `start_with`.

### Stage 1: Back, finish and the root activity

**Implement this first.** Today the back button in the title bar, the
bottom bar's back button, Alt+Left and the mouse's back button do nothing
in an activity that relies on Android's default, and an app that finishes
leaves an empty window. This is the smallest change that users see in
every app.

- Files: new `Tasks.java` (plain Java: tasks, order, finish, what resumes
  next, back at the root) and `TasksTest.java`; ATM (records belong to a
  task, `finished` uses it, `startActivities` fills the task, death of a
  process); ACC (`onBackPressed`, `getTaskForActivity`,
  `moveActivityTaskToBack`, `finishActivity` with `finishTask`,
  `finishActivityAffinity`, `isTopOfTask`, `activityRelaunched`); AMS
  (`processDied` tells ATM and removes the dead process's providers); fw
  (two replies); sup (their handlers); wm (minimize through the checked
  window handle).
- `task-empty`: sysd closes the window and lists the process as a
  background one; the system server gives it to BackgroundProcesses. So a
  process with a running service stays, an idle one ends after 30 s, and
  opening the app again replaces it, all with today's code. No new
  lifetime rule.
- Transactions are still sent as today, through `ActivityLife.send`. Pausing
  and stopping by wanted state come in stage 2.
- Exit criteria: Back from a second activity returns to the first with its
  result; a splash that starts the next activity and finishes leaves a
  working stack; Back at a launcher root minimizes the window and a
  restore shows the same instance; finishing the last activity closes the
  window in 1 s; `isTaskRoot()` is right for the root and for the second
  activity; `onBackPressed` and `getTaskForActivity` no longer appear in
  the missing counters of an app sweep.
- Tests: `TasksTest` on the host; a new test app `tests/tasks-app` (a
  splash, a list, a detail activity, logging its callbacks) and
  `crates/andruna-sysd/tests/tasks.rs`, on both window owners, driving
  Back with key steps as `webview_activity.rs` does (line 603);
  `framework::tests` for the replies; the process death case in
  `background.rs`.
- Debts: the back stack part of "Starting activities". The entry stays
  open.
- Before merging: the app sweep's window stage, since every app's stack
  changes.

**Built.** The defects were seen first in a real window, with an app that
leaves Back to Android: Back in a second activity and in the first one did
nothing (`onBackPressed` and `getTaskForActivity` counted as missing), and
10 s after the last activity was destroyed its window was still open.
Findings and corrections:

- **The window closes without ending the process on both paths**, so the
  fallback of section 7 is not used: the window is gone within 10 ms of
  `task-empty`, a running service goes on counting, the idle process ends
  after 30 s, and opening the app again replaces it. Not tested here: what
  WebViews and display event connections of a process keep after their
  window closed (stage 6).
- **After a splash screen, Back closes the app** (see "Back at the root").
  Section 2 read as if every root of a launcher task were minimized.
- **Question 1 of section 6 is still open.** Built as recommended: the
  window is minimized. The choice is the constant
  `Tasks.BACK_AT_ROOT_MOVES_TO_BACK`; `false` makes Back finish the
  activity, which closes the window.
- **The window waits for `onDestroy`**, at most 800 ms
  (`DESTROY_WAIT_MS`): an app that calls `finish()` and then
  `startActivity` keeps its window. An activity that starts another after
  that gets a new process, as a pending intent does.
- sysd marks the process as windowless when it reads `task-empty`, before
  the window closes, so a start that comes in between replaces the process
  instead of focusing a window that is about to go.
- A result waits in the record of the activity that asked for it until
  that one resumes, as on Android. Before, only a result for the activity
  directly below arrived.
- Activities of `startActivities` that are not created yet are ordinary
  records in the task (`below` is gone); finishing one sends nothing to
  the app. An activity started over while its launch is prepared is
  launched paused.
- Also changed: ActivityLife (a launch overtaken by a finish),
  BackgroundProcesses (documentation), `crates/andruna-sysd/src/sys.rs`
  (the minimize call). The process death case is in `tasks.rs`, not in
  `background.rs`.

### Stage 2: Window state, stop, and closing in order

- Files: `ActivityLife.java` grows the wanted state, the queue and the time
  limits, and a new `Lifecycle.java` is the reconciler over a task (both
  plain Java), with their tests; ATM, ACC, Control, UriHandoff's
  caller in ATM, Pickers, PermissionRequests, ConfirmCredential (hand
  results to the reconciler); sup `wire_close`; wm (window events; hide on
  close); fw.
- `StopActivityItem` for covered and minimized activities, the saved state
  kept in the record and given back on a relaunch after a destroy, top
  resumed changes, pause around Windows' handler.
- The process still ends after a close, now after `onDestroy` (or 2 s).
  Whether it lives on is stage 8.
- Exit criteria: closing a window runs `onPause`, `onStop` and
  `onDestroy` before the process ends, and a value saved in `onPause` is
  there at the next start; minimizing runs `onStop`, restoring
  `onRestart` and `onResume`; a browser trip gives `onPause` and
  `onResume`; a hung app's window still closes within 3 s.
- Tests: `LifecycleTest` with a simulated app that reports late, twice or
  never; `tests/tasks-app` cases in `tasks.rs`; `ActivityLifeTest`
  still passes; a test that resizes while a start is
  under way.
- Debts closed: the pause part of "Handoff details".

**Built.** Findings and corrections:

- **`Lifecycle.reconcile` is the only place that sends lifecycle
  transactions.** Each event changes the model and calls it; it returns
  when to look again, and nothing waits under the lock: a launch that
  waits for the window's answer is a state (`prepare`). Its test also runs
  3000 random sequences of events, with an app that reports late or twice.
- **A change of configuration during a launch is not lost.** Every change
  of the window's configuration and of the languages counts up a number
  per package, and each activity remembers the number it has. An activity
  that is launching, relaunching or stopped gets the change when it is
  settled and visible, in one step however many changes there were.
- **Pause needs the item's long form.** `PauseActivityItem(token)` has
  `dontReport` set, so the next activity would wait for the time limit.
- **An activity is destroyed without a report when it does not finish**
  (`ActivityThread.handleDestroyActivity`): the record is free for a new
  instance at once. `Activity.releaseInstance` is the one caller today, and
  the way the saved state is tested; stages 6 and 8 add others.
- **Covered activities** are those below an opaque one. The system server
  reads the theme from the app's own resources (`Translucency`), and
  `setTranslucent` changes it.
- **sysd reads the window's state from the windows** and uses the events
  only as a sign to look (`wm/window_state.rs`), again for 250 ms after
  each, as Windows sends some before the change is done. A dialog that the
  window owns (a file picker, Windows Hello) leaves it focused.
- **The pause around Windows' handler** lasts until the window lost the
  focus and has it again, or 3 s when it did not lose it. Such a pause is
  not a stop, also when the browser covers the window.
- **Closing**: sysd hides the window, sends `close-request`, and ends the
  process when `task-empty` came, at the latest after 3 s. A window that
  never showed the app (its launch is cancelled on the splash) and a stop
  from the manager end the process at once, as before. A start while the
  app closes waits for the end and then opens it anew.
- A permission question and a file dialog still do not pause the activity
  while they show: on Android they are activities, here Windows dialogs
  over the window. Their results go through the reconciler.

### Stage 2b: Requested orientation

- Files: ACC.setRequestedOrientation, ATM (`windowAttributes` from the top
  activity's requested orientation, sent again on a request and when
  another activity comes to the top), one test.
- sysd and the compositor already apply it: a window of the other
  orientation is letterboxed (ADR 0110), for apps that can be resized as
  well. The window itself is not turned or resized.
- The new configuration arrives as any other `task-config` and relaunches
  or not by the activity's `configChanges`. An activity asking again and
  again is limited to one change per 500 ms.
- Exit criteria: an activity that asks for landscape in a portrait window
  is letterboxed in landscape and gets a landscape configuration; asking
  for `unspecified` gives the whole window back.
- Tests: `tests/window-activity` and `window_activity.rs`, both owners.
- Debts closed: "Requested orientation not applied".

**Built.** Findings and corrections:

- **The window's attributes come from one activity**: the topmost one that
  does not finish and is opaque or asks for a fixed orientation
  (`Lifecycle.shaping`). A translucent activity without a wish, or one
  that asks for `behind`, leaves the window as the one below has it, with
  its size limits as well.
- An activity that comes back asks for its window before it resumes when
  another one changed it, so it resumes once, with the right
  configuration.
- **A window the app owns now answers.** sysd used to answer with the
  layout from before the request, so an activity whose manifest asks for
  an orientation was created with the wrong configuration and relaunched
  at once. The compositor now always follows `SetActivity` with a
  configuration, and that is the answer.
- **A window still at its preset's size did turn** with an activity that
  asked for the other orientation. It does so only until the app's first
  frame now: a landscape game still opens landscape.
- `locked`, `sensor` and the like count as no request: the user decides
  the window's shape.

### Stage 3: One start path

- Files: new `ActivityStarts.java` (plain Java decision table over a
  small intent view) and `ActivityStartsTest.java`; ATM (`startActivity`,
  `startActivities`, `startPending` use it), AMS.startPendingActivity,
  UriHandoff (only the Windows half stays), NotificationManagerService,
  Control, Packages (resolve across packages); sup `start_with` (a running
  package gets `start-activity`), fw; `crates/andruna-ipc/src/proto.rs`,
  `crates/andruna-launch`, `ui/src/Andruna.Manager.Core/Sysd` and the
  notification bridge (id and tag of the click).
- Where several apps match and no chooser exists yet, the first match that
  the caller's own package does not have is started for the URI intents
  that do so today; others are still not resolved. Stage 4 replaced this.
- Exit criteria: a table test covers each launch mode with `NEW_TASK`,
  `CLEAR_TOP`, `SINGLE_TOP`, `CLEAR_TASK` and `REORDER_TO_FRONT`; a click
  on a notification of a running app delivers the intent with its extras
  through `onNewIntent` and brings the window forward; the same click
  starts a stopped app with the same intent; an explicit start of another
  app's exported activity with a result returns it; a start from the
  background is refused.
- Tests: `ActivityStartsTest`; `tasks.rs` with a second package
  (`tests/tasks-app/other`); `notification.rs`; `SysdWire` tests of the
  manager.
- Debts closed: "Started services and activity stacks" (its service part
  is already out of date), "Starting activities" except the chooser, and
  from "Handoff details" the pending intent of a URI.

**Built.** Findings and corrections:

- **Every start goes through `ActivityTaskManagerService.start`**: the
  calls of apps, pending intents, and what the user starts. It resolves
  and checks, `ActivityStarts` picks the task, and the window comes
  forward. All activities of `startActivities` are started by it, or none.
- **A task can hold activities of several packages**, each shown in its
  own package's window. One that another app's activity covers in the task
  is paused even when its window can be seen beside the other one. When
  the foreign activity finishes while its window has the focus, the
  caller's window comes forward with the result. A process that dies or a
  window that closes answers with `RESULT_CANCELED`, across processes too.
- **An activity waits for its process in the task.** The record exists
  from the start on; `attachApplication` gives it its process. A start
  between sysd's `start` and the attach is no longer lost, and one whose
  process does not come within 60 s is cancelled.
- **sysd still starts a package without a process at once** (no round
  trip). For one that runs it focuses the window and sends
  `start-activity`; the system server does nothing when the user only
  opens the app again. When the last activity finished meanwhile, that
  window closes, and the system server asks for a new one with `start`.
- **A click on a notification carries its id and tag** from the toast
  through `andruna-launch --notification` and `ClickNotification` to the
  notification service, which sends the content intent as the user and
  honors `FLAG_AUTO_CANCEL`. A notification nobody knows any more opens
  the app.
- **From the background** an app starts nothing unless it was seen in the
  last 10 s or the pending intent it sent belongs to a visible app. It may
  add a screen to its own window, which stays where it is.
- **Addresses an intent or a result grants** (ADR 0196) are checked
  against the app whose start or result it is (for a pending intent its
  creator) before anything starts, given when the activity gets the
  intent, also through `onNewIntent`, and end with the activity.
- Several foreign matches of an implicit intent went to the chooser with
  stage 4; a single exported one starts.
- `ActivityManager.getAppTasks`, `getRunningTasks`, `getRecentTasks`,
  `moveTaskToFront` and `AppTask` answer from the same tasks, the
  caller's own ones only.

### Stage 4: Chooser and shared content

- Files: `UriGrantsManagerService.java`, new `Chooser.java`, `crates/andruna-sysd/src/dialogs.rs`,
  `proto.rs` (a dialog kind), the manager's dialog pages.
- `ACTION_CHOOSER` and ambiguous implicit intents show a sysd dialog
  hosted by the manager (ADR 0070) with the matching apps, and Windows'
  handler when UriHandoff has one. "Always" is kept per action and scheme
  or type, and can be cleared on the app's page. Grants of content URIs
  follow the intent and end with the receiving task.
- Exit criteria: sharing text and an image from one app to another works;
  closing the dialog gives the caller `RESULT_CANCELED`.
- Tests: a share between the two packages of `tests/tasks-app`; the
  dialog through `--test-dialogs`; the manager's unit tests.
- Debts closed: the rest of "Starting activities".

**Built.** Findings and corrections:

- **One place decides what handles an intent** (`Chooser.targets`), for
  `startActivity`, `resolveActivity` and the chooser alike. One activity
  starts; several ask. The app's own activities are no longer preferred over
  other apps' but for web links and settings pages, which other apps do not
  get (ADR 0160): Android asks there too.
- **`resolveActivity` answers for every implicit intent**, not only for
  URIs. Apps that look before they share were told that nothing takes it.
  With several it reports Android's `ResolverActivity`.
- **There is no chooser activity.** The caller's activity is held paused
  while sysd's dialog is open, and the chosen one is started as the caller,
  with its result and its grants. What is shared through `ACTION_CHOOSER`
  has the flags Android's chooser adds (a new document).
- **A chooser around a picker** (`ACTION_GET_CONTENT` and the like) opens
  Windows' file dialog at once: nothing else picks here.
- **"Always"** is kept by sysd in `system\open-by-default\<package>.txt`
  with the activities that were offered, so a new app that handles the same
  is asked about. The app's page clears it, and so does its uninstall. It is
  not offered for Windows' own handler.
- A chooser with nothing to offer shows a dialog that says so, and the
  caller gets `RESULT_CANCELED`.

### Stage 5: Exit records and stopping a package

- Files: new `ExitRecords.java` and its test (from AMS:656-702); AMS
  (`processDied`, `getHistoricalProcessExitReasons`), PackageManagerService,
  ComponentStates, Broadcasts (`ACTION_PACKAGE_CHANGED`); sup `ended` and
  `stop` (a reason); fw.
- Component changes: without `DONT_KILL_APP` the process ends
  (`kill-process`) and the broadcast goes out at once; with it the
  broadcast is gathered for 1 s, or 10 s in the system server's first
  minute, as on Android. A change of components reaches only receivers
  registered at run time, and one of components that are not exported
  only the package's own; a change of the whole package also reaches
  manifest receivers. Also `setComponentEnabledSettings` and the
  package-level `setApplicationEnabledSetting`. An app that disables its own component
  is ended as on Android.
- Exit criteria: every row of the exit table that can occur at this stage
  has a test; records survive a restart of sysd; a component disabled
  without the flag ends the process and the receiver of
  `ACTION_PACKAGE_CHANGED` sees it.
- Tests: `ExitRecordsTest` (both arrival orders, the limit, the file);
  `PackageChangesTest`; `ComponentStatesTest`; the cause table in
  `exits.rs`; the framework path in `exit_records.rs` with
  `tests/exit-app` (its own file: `tasks.rs` comes with stage 1).
- Debts closed: "Process exit records", "Component state changes without
  `DONT_KILL_APP`".

### Stage 6: A window for a running process

- Files: `crates/andruna-ipc/src/host.rs` (`ToHost::Window`, version 5),
  `crates/andruna-app/src/{host,lib,display,window_host}.rs`,
  `crates/andruna-webview` (parent per WebView), sup `start_with`, wm
  `open_app_task`, fw; AMS (a start of a package with a windowless
  process asks `open-window`); TaskWindows (the surface owner after a
  window closed).
- Exit criteria: opening an app whose service runs keeps its pid and the
  service; close and open ten times in one process, each time with a
  first frame, input, IME and a WebView that takes clicks; no handle or
  surface left per round; the time to the first frame in a running process
  is measured and in the pull request.
- Tests: `crates/andruna-app/tests/window_owner.rs` (open, close, open
  again without a guest),
  `background.rs` (the target's service keeps counting while its window
  opens), `webview_activity.rs` in a process that started without a
  window; on `window_owner=sysd` the replacement still works.
- Debts closed: the window part of "Background processes".

**Built.** Findings and corrections:

- **sysd gives the window without being asked.** Every start of a package
  whose process has no window comes to sysd's `start_with` already, with
  its activity: `open-window` and its answer would have been a round trip
  in which nothing is decided. The fallback stays in sysd for the same
  reason. The one new line is `window-opened`.
- **The activity is launched only when the window is open**, so the window
  service always finds the surface, as after a cold start. A process that
  got a window before it attached launches the activity right after its
  application is bound.
- **Choreographer keeps one connection per thread for life**, so a
  connection cannot come from the window: it would stay with the first
  one. A process with a window of its own serves the connections itself and
  changes their clock (ADR 0087, amendment).
- **A WebView may outlive its window** (one an app keeps to show again):
  Windows destroys a window's children with it, so the views leave the
  window before it closes and wait hidden for the next one.
- **The user's close button still ends the process**, and a service with
  it. Which processes stay after it, and how the user sees and stops them,
  is stage 8. Until then a window closes without its process only when the
  last activity finishes.
- **What a window left behind.** Nobody had closed a window without its
  process before. Each one left handles open: the composition device
  (DirectComposition frees objects only with a later commit), the window
  channel and its surface (they referred to each other), and the swap
  chain's latency object. All are freed now; the process held 661 handles
  after its fourth window and 665 after its tenth, with no more GDI or USER
  objects.
- **libgui's AChoreographer aborts on a mode change it did not register
  for**, which the change of clocks sent it. A connection now carries its
  registration.
- Measured on the development PC (debug build), from the start to the first
  frame: 125 to 580 ms in the running process, median about 240 ms, against
  2.1 to 2.7 s in a new one.
- A composed text reaches an app-owned window only while Windows has it in
  the foreground (ADR 0172). On a PC in use the test's window is not, and
  the test then accepts sysd's report of the held back text.
- The test without a guest (`window_owner.rs`) was not extended: the ten
  rounds run in a real app with its service, field and page
  (`app_processes.rs`).

### Stage 7: Services, broadcast queues, provider processes

- Files: AppServices, Broadcasts, AMS (service and provider methods),
  ServiceRules and their tests; sup and fw (`start-failed`).
- One queue per receiving process, with order kept within a process and
  ordered broadcasts still one receiver at a time; a process being started
  holds back only its own queue. Manifest receivers are indexed once per
  package version instead of parsing every APK at the first broadcast.
  Delivery groups: `FLAG_RECEIVER_REPLACE_PENDING` and the "most recent"
  policy; the other options stay accepted and unused.
- Exit criteria: a broadcast to a package that does not start does not
  delay one to a running package; a sticky service comes back after its
  process is killed and its client reconnects; a refused start is reported
  within 1 s; another package's provider answers when its process did not
  run.
- Tests: `BroadcastQueuesTest`, `ServiceRestartTest` on the host;
  `background.rs`.
- Debts closed: the broadcast queue part of "Background processes"; from
  "App services without process priorities" the dropped clients, the
  restarts and the refused starts.

**Built.** Findings and corrections:

- **Two processes start at a time for broadcasts** (`BroadcastQueues`,
  `MAX_STARTS`), as a start costs a processor and memory on every PC: a
  broadcast to twenty apps that do not run does not start twenty at once.
  A process that runs never waits for one that starts.
- **The order within a process is the order of sending.** A replaced
  broadcast (`FLAG_RECEIVER_REPLACE_PENDING`) keeps the place of the one it
  replaces; one that a receiver already works on is not replaced. The
  merged delivery policy and the foreground queue stay unused.
- **The receiver index is a file** (`data/system/receivers.txt`): per
  package the stamp of its installed files and the actions its receivers
  name. It only says who may have a receiver; who gets the broadcast is
  still decided from the package.
- **A service comes back 1 s after its process ended**, then after twice as
  long each time, until it ran for 60 s. A package whose process crashed
  twice within a minute is not started again for its services. Which end
  it was comes from `process-exit`: after a crash, an exit of its own or an
  end from outside a sticky service comes back, and one with a
  `BIND_AUTO_CREATE` client too; after the user closed the window only the
  clients of other packages bring it back; after a stop nothing does, and
  its clients hear `onBindingDied`.
- **A refused start is heard by everything that waits for the process**: the
  service's clients, the broadcast's next receiver and a job. The line is
  sent for `start-process` and for a `start` of the system server's own.
- **Foreground services keep their rules for stage 8**: the 30 s in which
  `startForeground` has to come and the type it declares do not change what
  happens to the process before that stage.
- **Provider processes are in ADR 0196**, with the grants of single
  addresses they need.

### Stage 8: Process states, cache and memory

- Files: new `ProcessRecord.java`, `ProcessRanking.java` and tests; AMS,
  AppServices, Broadcasts, JobSchedulerService and ATM use the record;
  BackgroundProcesses goes; sup (idle count by state, efficiency mode,
  memory notification), `activity.rs`, `media.rs` (media controls for a
  process without a window need a hidden window of sysd's), the manager
  (apps running without a window, with a stop button), `docs/user`.
- A refactoring commit that only introduces the record comes first and can
  be merged alone.
- Exit criteria: music with a foreground service plays on after the window
  is closed, shows in the manager and in Windows' media controls, and ends
  with its service; an app closed and opened again within the cache age
  keeps its process; the fifth cached process ends the oldest; a simulated
  low memory signal trims, then ends cached processes only; sysd exits
  45 s after the last process that is not cached; a background
  `startService` of an app targeting API 26 throws.
- Tests: `ProcessRankingTest` (table); `idle_stop.rs`, `background.rs`,
  `media_controls.rs`; the memory signal through a test root setting, as
  `ANDRUNA_TEST_IDLE_TIMEOUT_MS`. Memory of 0, 2 and 4 cached processes
  and the warm start time are measured before the limits are fixed.
- Debts closed: "Background processes", "App services without process
  priorities" except isolated services, and "Memory threshold".

**Built.** Findings and corrections:

- **Three classes instead of one record used by everybody.** `ProcessRecord`
  holds what belongs to a process; `ProcessRanking` is the table of states,
  the cache and the low memory steps without a clock or a thread
  (`ProcessRankingTest`); `ProcessStates` runs it after each change and tells
  the processes, the services and sysd.
- **The state is asked anew where it decides something.** Before a process
  ends and before a background start is refused, the facts are read again: a
  broadcast may have reached it since it was ranked.
- **Closing a window keeps the process**, whatever the system server ranks
  it: it is cached unless something runs in it. The exit record of a closed
  app therefore comes later, with the reason for which the cache ended it.
  An app that does not answer the close is still ended: the system server
  used to report its window as empty after 2 s all the same, which kept a
  hung process for the next start. Now it says nothing, and sysd ends the
  process after its 3 s.
- **Low memory.** Windows' own signal comes only with some 64 MB left, far
  too late. sysd looks at the free memory every few seconds too: low below a
  sixteenth of the PC's memory, normal again above a twelfth
  (`memory.rs`). `getMemoryInfo` names the same threshold. Tests give the
  signal through `Supervisor::set_low_memory`, not through a setting.
- **`TRIM_MEMORY_UI_HIDDEN` is told once and is no level that holds**: the
  lower `RUNNING_LOW` is news after it.
- **A caller that is not idle may start a service of an app that is**: the
  sender of a chain of intents had just closed its window, which no device
  would refuse within a minute. See the debt "Background start rules, the
  rest".
- **The manager** says "Running in the background" for an app that works
  without a window, in the library and on the app's page, with a Stop button
  there (`ListRunningApps`, `StopApp`). Cached ones are not shown: they do
  nothing and end by themselves.
- **Measured** on the development PC (debug build, small test apps): a kept
  app opens again in 0.19 s, a new process takes 1.0 to 2.4 s to the first
  frame. A kept process holds about 195 MiB of private commit: 395 MiB for
  two, 790 MiB for four. Four and ten minutes stay as planned, as low
  memory ends them earlier. With `window_owner=sysd` a kept process is
  replaced, and the app opens in 1.0 s.

### Stage 9: Several task windows per package

- `MULTIPLE_TASK`, `documentLaunchMode`, other affinities and
  `singleInstance` get windows of their own in the same process. The
  window protocol, the broker, TaskWindows, the placement files and the
  app's compositor connection take a window id. App-owned only. Until
  then such tasks share the package's window.
- Closes "App-owned windows: one window per app" for task windows.
- Built: [ADR 0270](../decisions/0270-several-windows-per-app.md).
  `AppWindows.java` chooses the window, `task_windows.rs` and
  `wm/task_windows_of.rs` have sysd's side, andruna-app's `task_windows.rs`
  the connections. The guest test is `several_windows`.

### Stage 10: Processes of one package

- `android:process` gets a process of its own in the package's container;
  `isolatedProcess` and `bindIsolatedService` instances get one in a
  container without the package's data and a uid of the isolated range.
  sysd's `hosts` is keyed by process name.
- Its ADR is [0262](../decisions/0262-several-processes-per-app.md), which has
  stages of its own. Isolated services are its stage 5.

## 5. Debt entries

Each stage edits the entries it closes in
[quality-debt.md](quality-debt.md) in the same change.

| Entry | Resolved by | Deferred |
| --- | --- | --- |
| Started services and activity stacks (later "Activity stacks started at once"; closed) | 1, 3 | Other tasks of a package shared its window until 9 |
| Starting activities | 1, 3, 4 | |
| Background processes (closed; the rest is "Broadcast options") | 6, 7, 8 | Broadcast options beyond the two named in 7 |
| App services without process priorities (closed; "Isolated services" and "Background start rules, the rest") | 7, 8 | Isolated instances, to 10 |
| Process exit records (closed) | 5 | |
| Component state changes without `DONT_KILL_APP` (closed) | 5 | Ending a running component disabled with the flag; enabling an app that disabled itself |
| Requested orientation not applied (closed) | 2b | |
| Handoff details: pausing the caller, pending intents of a URI (closed) | 2, 3 | Domain verification and the denylist are not part of this plan |

## 6. Questions for the maintainer

1. **Back at an app's first screen: minimize or close the window?**
   Android moves the app to the back and keeps it. Recommended: minimize.
   Nothing is lost, and the close button is one click away. Awaiting the
   maintainer; stage 1 is built as recommended, and
   `Tasks.BACK_AT_ROOT_MOVES_TO_BACK` changes it in one line.
2. **May an app run on after its window is closed?** P-24 says the process
   may live on; it does not say what the user sees. Recommended: yes, only
   with a foreground service (music, navigation, a download), shown in the
   manager with a stop button. Everything else is cached and ends on its
   own. Needed for stage 8.
3. **How much memory may closed apps hold?** An app process held about 80
   to 100 MiB in ADR 0172's measurements. Recommended: at most 4 closed
   apps for at most 10 minutes, less when Windows is short of memory, to
   be confirmed with stage 8's numbers. The other choice is none: closed
   apps end at once and start cold.

Settled here, and open to correction in review: minimized apps are
stopped (policy rule 4, the lifecycle works as on Android); an activity of
another app opens in that app's window; apps with a window are never ended
for memory; the sysd window path does not get stages 6 and 9.

## 7. Risks

- **Apps that worked by accident.** Today nothing is stopped and every
  activity is the root. Stages 1 to 3 change both; the app sweep runs
  before each merge, and the missing counters are compared.
- **Closing a window without ending its process** has not been done on the
  app-owned path. Stage 1 does it for apps that finish on their own, stage
  6 tests it in depth. If stage 1 finds it broken, `task-empty` ends the
  process when no service runs, and the rest of stage 1 stands. (Stage 1
  found it working on both window paths.)
- **Deadlocks with sysd.** The reconciler never waits for a control line
  under its lock, and sysd never calls the system server from its output
  thread (sup:584-634 already starts threads for this).
- **Two sources for focus.** The input services have their own idea of the
  focused window. `window-state` is used for the lifecycle only; input
  stays as it is.

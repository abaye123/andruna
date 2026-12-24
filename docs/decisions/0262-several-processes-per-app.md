# 0262 - Several processes per app

**Status:** proposed, until the maintainer's review. Supporting
`android:process` is the maintainer's wish, and the points that were open are
decided (2026-12-24, below). Built so far: the keys (stage 2) and the
processes of services, receivers, providers and jobs (stage 3), of
activities (stage 4) and of isolated services (stage 5), and named sockets
between the processes of an app (stages 6 and 7,
[ADR 0272](0272-named-local-sockets-of-an-app.md)).

## Context
An Android app can give a component a process of its own
(`android:process=":push"`), for a service that outlives the screens, a web
view that may crash alone or an isolated service without permissions. Andruna
starts one process per package ([ADR 0037](0037-app-host-channel-and-lifecycle.md)):
services and receivers of other processes run in the main one, and a provider
of another process is never published. The package name was therefore also the
name of the process everywhere, in sysd and in the system server.

## Decision: the model
- **A key.** `ProcessKey` is the package and the resolved name of the process
  in the manifest; the main one is `ApplicationInfo.processName`. that
  of an isolated service names the service and its instance too. A **run** is a key with
  its process id, and in sysd the start sequence: what is said late of a run
  that ended is not taken for the next one, also when Windows gave the id
  again.
- **Every use says which process it means**: the main one, every one of the
  package, or one run. There is no "the process of a package".
- **Everything of a package goes to all its processes**: stop, update,
  uninstall, clearing its data, a permission taken back, the network chosen
  for it, a changed enabled state. The microphone is in use while any process
  uses it, and a permission for "only this time" ends with the last one.
- **What a process asked for ends with that process**: its dialogs, password
  offers, bindings, provider clients and address grants.
- **The control protocol is version 3** (since then 5, see "A stop is
  final"): lines about a process carry
  `<package> <process> <pid>`. sysd checks that the name is one of the
  package's, and drops what is about a run that is over. The broker channel is
  version 2: a call names the process that made it. Another version is
  refused, as before.

## Stages
1. SQLite's locks between two processes.
2. **The keys, without a change of behavior (built).** sysd refuses to start
   any other process, and the activity manager refuses one that attaches.
3. **Services, receivers, providers and jobs in their own process (built)**;
   clients and results of ordered broadcasts by process;
   `Process.killProcess` of a sibling, `/proc` and shared futexes.
4. **Activities in another process; the web view's data directory suffix
   (built).**
5. Isolated services: an id of 99000 to 99999, an AppContainer of their own,
   no permissions, nothing allowed by default **(built)**.
6. Stream sockets between processes, by name (built,
   [ADR 0272](0272-named-local-sockets-of-an-app.md)).
7. Descriptors over sockets, sequenced packets and datagrams (built for
   sockets with a name; a stream or datagram pair is not passed by Binder).

## Stage 3, as built
- **Starts.** The system server asks for a process by its key
  (`start-process`), sysd starts one at a time and answers a second request
  with the process that runs. A process is known from the moment its start
  begins: a stop, an update or an uninstall that comes then ends it, and what
  was asked for before the stop starts nothing after it.
- **Ends.** Each process ends for itself: its services come back as Android
  brings them back, and two crashes in a minute count by process. A process
  beside the main one that crashes leaves its record, under its own name, and
  no dialog. The end of the main process does not end the others.
- **Providers** are made once, in their own process; another process of the
  app gets them through Binder. With `android:multiprocess` each process of
  the app makes its own.
- **Limits, in one place** (`crates/andruna-sysd/src/process_limits.rs`,
  told to the system server at its start):

  | Limit | Value | Beyond it |
  |---|---|---|
  | App processes in all | 32 | The start is refused |
  | Cached processes in all | 4 | The one unused for longest ends |
  | Cached processes of one app | 2 | The same, of that app |
  | Private memory of the cached processes beside main ones | 512 MB | The same, of those |

  As before, a cached process ends after ten minutes, or when Windows is
  short of memory. Whether an app is idle is asked of all its processes.
- **Siblings.** The processes of an app find each other through a table in
  their AppContainer's own namespace (`andruna_lx::sibling`). A signal is
  queued in the process it is for, so its handlers and masks hold;
  `/proc/<pid>` of a sibling has `cmdline`, `comm`, `stat` and `status`. A
  futex wait on shared memory looks at the word every 10 ms, because a wake
  does not cross processes.
- **Web view.** The first process that uses it holds a lock on
  `app_webview/webview_data.lock`; another gets Android's exception (only a
  log line when the app targets an API below 28).

## Stage 4, as built
- **A window per process.** Each process with activities has one window and
  draws only that one. A task can go through several: its activities are one
  stack in the system server, each process shows its part, and only the
  activity on top of the task is resumed. A new window opens where the
  package's visible one is and in its size; from there the user moves it.
- **The window closes** with the last activity of its process in it, when
  its process ends, or by the user, who then finishes that window's
  activities only; when the task began in that window, the whole task.
- **Opening the app** brings forward the window of the activity on top.
- **Which window is meant** is always said by the process: focus, drags,
  secure content, the title bar's color, the size and the state. What the
  user sets for an app (its size, "always on top") stays by package.
- **`window_owner=sysd`**: sysd says `process-windows main`, and all
  activities run in the main process, as before.
- **Web view.** `WebView.setDataDirectorySuffix` gives the process a
  directory, a lock and a browser profile of its own
  (`webview2_<suffix>`). The Google sign-in keeps its one profile, which
  sysd deletes.

## Stage 5, as built
- **A process for each instance**, named as on Android: the process the
  manifest gives the service, its class and the name `bindIsolatedService`
  gives (`a.b:box:a.b.Service:one`). It ends as soon as no service is in it.
- **A run is a stranger** (`crates/andruna-sysd/src/apps/isolated.rs`). sysd
  gives it an id of 99000 to 99999, used again as late as possible, a new
  container with a random name, and a folder `isolated\<name>`. Both are
  deleted after its end, or at sysd's next start. It has a job of its own:
  everything in it ends with the process, before its id and container are
  given up. Windows starts no process in a container without a profile, and
  making one takes 30 to 45 ms.
- **What it can reach**: the runtime, and the app's code by a capability only
  such processes have. Its container has no network capability; sysd gives it
  no microphone, camera, files of other apps, user folders or connections,
  and it does not find the app's other processes.
- **What the system server answers it**: no permission is granted to its id.
  It finds the services Android lets it find (`activity`, `display`,
  `webviewupdate`; the package and permission managers come with its start).
  What Android refuses with "Isolated process not allowed to call" is refused
  the same way. The type of another app's address, which the system asks for
  in the caller's place, it is not told.
- **Its process is not shared**: when the manifest gives another component the
  same process name, the service is not started.
- **To its app** it is another user id, so it is not among the app's running
  processes; for the limits and for being idle it counts as the app's.

## A stop is final

A stop of an app (by the user, or for its data, an uninstall, an update or a
permission taken back) ends its processes, and as on Android nothing from
before it brings one back.

- sysd numbers the stops of all packages and tells the system server each one
  (`package-stopped <package> <number> <cause>`) before a process ends.
- The system server takes the last number when work comes up (an app's start
  of a service or an activity, a bind, a broadcast, a provider, a job that is
  due), before it looks at anything, and gives it to sysd with
  `start-process` and `start`. sysd refuses one from before the last stop of
  the package. A line's place among the others would not tell: it can be
  written before a stop and read after it, or written after it for older work.
- On `package-stopped` the system server counts the app's processes as ended
  at once. Their services, the services and activities that wait for a
  process and the broadcasts from before the stop go. What the ending
  processes still call for comes to nothing.
- What comes up after the stop starts, also when the old process has not ended
  yet: it waits for that. The number is of the work, not of the process, so a
  sticky service that comes back after a crash, or a stop of another app,
  makes no difference.
- Kept as they are: the app's scheduled jobs and alarms. They start it again
  when they are due, where Android's force stop cancels them.

## A process that ends before it started an activity

An app that restarts itself ends its processes while its first activity is on
its way to one of them. As on Android, an activity that a process was given
and never reported as resumed is started again in a new process.

- The system server waits for sysd's word on the end (`process-exit`, 10 s at
  most, then it gives up). Only a process that ended itself, or that another
  process of its app ended, counts: not a crash, a stop, a closed window or an
  end from the Task Manager.
- Only what was in front comes back: nothing behind an activity that is gone
  with the process, and nothing that another process's activity covers.
- Three processes of one name in a row may end so, each within a minute of the
  last, then the start is given up. An activity that comes up starts the count
  anew.
- What its first launch took along (results, new intents, address grants)
  goes to the new process too.
- The user is told that an app closed at once only when 1 s later it shows no
  window, is not being started with one, and no later run with one ended. So
  several ends within a second are told once.
- An app whose process ended while the user saw it may start an activity for
  10 s more, as after an activity finished: its restart may come from an alarm
  (5 s at the earliest). Not after a stop, and not when it was minimized.
- The app's window closes with the old process and opens again where it was.
- Started services come back as before (`ServiceRestart`). A broadcast on its
  way to a process that ends is lost, as on Android, and a client gets
  `DeadObjectException` from a provider whose process ends.

## What a process leaves behind
When a process of an app has ended, sysd ends what is left in its job
(`crates/andruna-sysd/src/hardening/job.rs`), then says that it ended:
- **Every program ends**, whatever file it runs, except the processes of the
  installed WebView2 runtime. Those are known by their full path below the
  folder that the registry names (`hardening/browser.rs`), never by their
  name alone.
- **When that takes more than 5 seconds**, a process cannot be opened, or the
  job has more processes than sysd lists (1,024), the whole job ends,
  WebView2's processes too.
- **WebView2's processes** get 5 seconds to end by themselves, after the app
  counts as ended, so nothing waits for them. Then they are ended.
- **A browser that another process uses.** Processes of an app that share a
  data directory (Android lets apps that target API 27 or lower) share the
  browser that the first of them started, in the first one's job. Windows
  does not tell who uses it, so the 5 seconds run only while no process of
  the app runs, isolated ones aside. A browser that hangs can so stay as long
  as another process of its app runs, or a new run of it.
- **Data that is deleted** ("Clear data", an uninstall): what still runs in
  the app's container is ended first, also a browser that would have more
  time, since it holds files of the data. An uninstall that keeps the data
  gives it the 5 seconds to save. What another program holds then is tried
  again for 3 seconds and reported as not cleared; after an uninstall it is
  deleted at the next start of sysd, and before the package is installed
  again (`data\.removed-<package>`, which lists the files: when others came
  or one was written since, nothing is deleted). An uninstall that cannot
  write that file is refused and changes nothing. "Clear cache" leaves everything running.
- **When sysd itself ends**, everything ends at once, browsers too.
- **The pipes of its output** can be held by a process outside the job: sysd
  reads them for one more second, then stops.

## Decided by the maintainer on 2026-12-24
| Question | Decision |
|---|---|
| An activity of another process: a window of its own, or the app's main one | Its own, opened where the main one is. One window drawn by two processes needs a hand-over that no part has today |
| How many cached processes | A limit per app besides the one for all, and a cap on memory; 32 processes in all stay the limit |
| The container of an isolated process | A new one for each run, so nothing is left for the next |
| A web view in a second process without `setDataDirectorySuffix` | It fails, as on Android |
| `window_owner=sysd`, the fallback of [ADR 0172](0172-app-owned-window.md) | Not supported: it gets no activities in other processes |

## Consequences
- Nothing an app or a user sees changed with stage 2.
- With stage 3 an app whose manifest names processes uses more memory: each
  is a whole runtime. microG can have three beside its main one:
  `:persistent` with the push connection, `com.google.android.gms.unstable`,
  and `:ui` with its screens, the sign-in among them.
- An app that opens an activity of another process shows two windows, one
  over the other, and two buttons in the taskbar's group.
- What stage 2 left simpler is in
  [quality-debt.md](../plan/quality-debt.md).

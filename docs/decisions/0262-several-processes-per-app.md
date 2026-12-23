# 0262 - Several processes per app

**Status:** proposed. Supporting `android:process` is the maintainer's wish;
the design and the open points below wait for his word. Built so far: only
the keys (stage 2). Every package still runs in one process, its main one.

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
  in the manifest; the main one is `ApplicationInfo.processName`. sysd's key
  has room for the instance of an isolated process. A **run** is a key with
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
- **The control protocol is version 3**: lines about a process carry
  `<package> <process> <pid>`. sysd checks that the name is one of the
  package's, and drops what is about a run that is over. The broker channel is
  version 2: a call names the process that made it. Another version is
  refused, as before.

## Stages
1. SQLite's locks between two processes.
2. **The keys, without a change of behavior (built).** sysd refuses to start
   any other process, and the activity manager refuses one that attaches.
3. Services, receivers, providers and jobs in their own process; clients and
   results of ordered broadcasts by process; `Process.killProcess` of a
   sibling, `/proc` and shared futexes.
4. Activities in another process; the web view's data directory suffix.
5. Isolated services: an id of 99000 to 99999, an AppContainer of their own,
   no permissions, nothing allowed by default.
6. Stream sockets between processes.
7. Descriptors over sockets, sequenced packets and datagrams.

## Open, for the maintainer
| Question | Proposed |
|---|---|
| An activity of another process: a window of its own, or the app's main one | Its own, opened where the main one is. One window drawn by two processes needs a hand-over that no part has today |
| How many cached processes | A limit per app besides the one for all, and a cap on memory; 32 processes in all stay the limit |
| The container of an isolated process | A new one for each run, so nothing is left for the next |
| A web view in a second process without `setDataDirectorySuffix` | It fails, as on Android |
| `window_owner=sysd`, the fallback of [ADR 0172](0172-app-owned-window.md) | It gets no activities in other processes |

## Consequences
- Nothing an app or a user sees changed with stage 2. The tests build two
  processes of one package by hand; no guest ran with two.
- An app that needs its second process still does not get it.
- Not known yet: whether an isolated container can read the runtime it needs,
  what a container per run costs at start, and whether several processes can
  share one web view data directory.
- What stage 2 left simpler is in
  [quality-debt.md](../plan/quality-debt.md).

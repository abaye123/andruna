# 0142 - Process state and exit reasons from what the system server sees

**Status:** proposed, 2026-12-03

## Context
Apps ask the activity manager about their own process:
`ActivityManager.getMyMemoryState` (is the app in the foreground) and
`getHistoricalProcessExitReasons` (why the last process ended, often read
at start to report crashes or ANRs). Android answers from its
OomAdjuster, which ranks every process, and from AppExitInfoTracker,
which keeps the last exits of each package across reboots with the
reason the kernel, lmkd or the activity manager gave.

Andruna's system server has no OomAdjuster and no low memory killer. It
knows the state of each activity (the lifecycle reports of
ActivityClientController), the services it started or bound in a
process, when an app reported a crash, and when an app process's binder
died. It does not learn the process's exit code, nor whether sysd ended
the process because the user closed its window. Until now both methods
took the unsupported path: the app got an empty `RunningAppProcessInfo`
(importance 0) and a null list.

## Decision
- **`getMyMemoryState`** fills the caller's pid and uid and a process
  state ranked as OomAdjuster ranks it from what the system server has:
  a resumed activity is `PROCESS_STATE_TOP`, a paused one
  `PROCESS_STATE_IMPORTANT_FOREGROUND`, a process running a started or
  bound service `PROCESS_STATE_SERVICE`, stopped activities
  `PROCESS_STATE_CACHED_ACTIVITY`, nothing `PROCESS_STATE_CACHED_EMPTY`.
  The importance is Android's mapping of that state for the app's target
  SDK. The trim level is 0 (Andruna sends no `onTrimMemory`).
- **`getHistoricalProcessExitReasons`** answers the exits the system
  server saw since it started, newest first, at most 16 per package (as
  Android keeps): `REASON_CRASH` when the process reported a crash before
  it ended, otherwise `REASON_UNKNOWN`. Another package's exits need
  `DUMP`, as on Android. A process that has not ended yet in this session
  has no record: a fresh start answers an empty list.

## Consequences
- Apps that check whether they are in the foreground see the truth for
  their activities; apps that look for their last crash find it while
  sysd keeps the system server running.
- Exit reasons are less specific than Android's (`REASON_UNKNOWN` where
  Android would say user request, signal or low memory) and are lost when
  the system server restarts. Listed in docs/plan/quality-debt.md with
  the proper fix: sysd reports exit codes and stops it caused, and the
  records are kept on disk.

## Amendment, 2026-12-10 (ADR 0187, stage 5)
- sysd reports the end of every framework app process to the system
  server (`process-exit <package> <pid> <seq> <code> <cause> <text>`)
  before it counts the process as ended. `seq` names the process, because
  Windows reuses pids.
- The record is written when the binder death and the line are both
  there, when someone asks for it after the line, or 2 s after the death.
  A line that comes later completes the record. The reason is Android's
  for the cause: own exit, signal, Java or native crash, user request
  (window closed, stopped, data cleared), initialization failure, package
  state change, other. A reason the system server gave with
  `kill-process` wins over sysd's "stopped on request". An app that
  reported a crash is a crash, whatever ended it then.
- The last 16 records of each package are kept in
  `data/system/exits.bin`, written after each end and when sysd ends, and
  dropped when the package is uninstalled. Clearing an app's data keeps
  them, as on Android.
- When sysd ends, it kills the apps first and gives the system server up
  to a second to write their records. If sysd itself is killed or the
  power fails, the processes running then have no record, as after a
  device's power loss.
- No record says `REASON_ANR`, `REASON_LOW_MEMORY` or
  `REASON_DEPENDENCY_DIED`: nothing in Andruna ends a process for these
  yet. `getProcessStateSummary` and `getTraceInputStream` stay empty.

# 0234 - Alarms while Andruna is stopped

**Status:** accepted, 2026-12-22 (the maintainer chose a Windows task over a
service that stays, and that the PC wakes only when the user asks for it)

## Context
Andruna stops 45 s after the last app (ADR 0132), and the alarms lived in
the system server (ADR 0105): a reminder set for the evening never came
unless an app was still open. On a phone the device sleeps meanwhile, and a
`_WAKEUP` alarm wakes it.

## Decision
A stopped Andruna is a sleeping device, not a rebooted one.
- **Kept.** The system server keeps the PendingIntent alarms in its data
  (`alarms.bin`), with their time on the wall clock and what the pending
  intent sends and as whom (its creator, whoever set the alarm), and restores both at its start, for packages that still have
  the same uid. Listener alarms end with their process, as on Android. An
  alarm of a cancelled pending intent, a reset or a removed package goes.
- **Which start Andruna.** Only `_WAKEUP` alarms: exact ones, alarm clocks
  and those allowed while idle at their time; inexact ones an hour after
  Andruna last ran, or at their time if that is later. The others are
  delivered when Andruna runs again.
- **How.** The system server tells sysd the next two times (`@andruna
  alarms`), which sysd keeps too. sysd starts the system server when an
  alarm is due and none runs, and has one Windows task per user ("Andruna
  alarms <SID>") that starts sysd at the next time. The task is set again
  when the time changes, at most every 5 s, and when sysd ends. It runs with
  the user's own rights, while they are signed in, without a time limit and
  at normal priority: what sysd starts inherits both. A task that Windows
  missed runs as soon as it can.
- **The PC is woken only when the user asks for it**: a switch in the
  manager's settings, off by default (`system\alarm-settings.txt`,
  `wake=yes`). A second task ("Andruna wake <SID>") with `WakeToRun` then
  starts sysd for the next alarm that must be on time; the inexact ones
  never wake it. It is a task of its own because `WakeToRun` holds for a
  whole task, and an inexact alarm may be due first. Windows' power plan can
  still forbid wake timers.
- The uninstaller removes the tasks that point into its folder. A
  development or test root (`--root`, `--instance`) has none.

## Alternatives
- A service that stays running: about 175 MiB all the time, for an alarm now
  and then.
- A small process that only waits for the time: one more process to start at
  sign-in and to update, for what the task scheduler does.
- Every alarm at its time: many apps set inexact alarms every few minutes,
  so Andruna would hardly stop.
- Dropping alarms when the PC restarts, as Android does: apps set them again
  on `BOOT_COMPLETED`, which nobody sends while Andruna is stopped.

## Consequences
- After an alarm Andruna runs for a while without a window: the system
  server, the app's process and 45 s.
- An app that sets one exact alarm after another keeps starting it; there is
  no quota (docs/plan/quality-debt.md).
- An alarm counts as delivered when it is sent, as on Android: if the PC goes
  off before the app's process has it, it is lost; between sending and
  saving, it comes twice.
- One that is due as sysd ends gets a task a minute later; one the system
  server could not be started for, an hour later. "Never" (over ten years
  away) starts nothing.
- An alarm whose intent holds a Binder or a file descriptor is not kept.
- Jobs (JobScheduler) do not start Andruna; persisted ones run when it does.
- Tests: `AlarmStoreTest` and `AlarmQueueTest` (host), `alarms.rs` (when to
  start; a task that Windows takes and gives back), `idle_stop.rs` (an alarm
  that outlives sysd reaches the app's receiver in a new process). That
  Windows starts sysd at the time is checked by hand on an installed build.

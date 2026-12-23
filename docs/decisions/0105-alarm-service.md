# 0105 - The alarm service

**Status:** proposed, 2026-12-01

## Context
AlarmManager is how apps schedule work (reminders, refreshes, timers).
Without an `alarm` service, `getSystemService(ALARM_SERVICE)` fails at the
first lookup (FOSDEM Companion in the app sweep). Android's
AlarmManagerService also enforces the exact alarm permission rules, which
apps check with `canScheduleExactAlarms`.

## Decision
- The system server registers `alarm` (IAlarmManager) with set (all four
  types; exact, windowed, inexact and repeating; alarm clocks; PendingIntent
  and listener alarms), remove, removeAll (own package), getNextAlarmClock,
  canScheduleExactAlarms, hasScheduleExactAlarm and getNextWakeFromIdleTime.
- Alarms are kept in the system server and delivered by one timer thread:
  a PendingIntent alarm is sent as its creator (ADR 0104) with
  EXTRA_ALARM_COUNT, a listener alarm calls `IAlarmListener.doAlarm`.
  Android's app limits apply: at least 5 s in the future, repeat interval
  at least 60 s. An alarm is delivered at the start of its window.
- Exact alarms with a PendingIntent need permission by Android's rules
  (target above API 30; USE_EXACT_ALARM from API 33; SCHEDULE_EXACT_ALARM
  requested, and from API 34 granted); listener alarms do not. Andruna's
  install-time grant is the grant; there is no separate setting yet.
- **No wakeups.** A `_WAKEUP` alarm does not wake a sleeping PC; alarms
  that came due while it slept are delivered when it resumes (a repeating
  one once, with the missed count). Alarms do not survive the system
  server (they do since ADR 0234, which also starts Andruna for them).

## Consequences
- Apps that schedule alarms work while Andruna runs; the limits are
  recorded in docs/plan/quality-debt.md.
- Tests: `java/services` host test `AlarmQueueTest` (schedule, repeats,
  alarm clocks, exact alarm rules) and `crates/andruna-sysd/tests/alarm.rs`
  (a 2 s PendingIntent alarm and a listener alarm delivered after the 5 s
  minimum, an exact alarm refused without the permission).

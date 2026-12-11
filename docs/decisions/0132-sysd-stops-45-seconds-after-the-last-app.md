# 0132 - sysd stops 45 seconds after the last app

**Status:** accepted (maintainer decision), 2026-12-02

## Context
sysd exits when it has been idle for its timeout (30 s until now): no
client connected and no host process running
([architecture](../spec/02-architecture.md#processes)). Since the framework
runs, the first framework app also starts the system server, which is a
host process of sysd. It counted as activity like an app, and sysd does not
stop it when the last app ends, so once an app had been opened sysd, the
system server, servicemanager and andruna_inputd ran until sign-out (about
175 MiB of private memory, docs/plan/phase4/memory.md "Apps with a
window"). The preview checklist asked whether that should change (open
question 3).

Keeping the system server is what makes the next app start fast (about 2 s
to onResume instead of about 5 to 7 s with the system server's start).

## Decision
- **The idle timeout is 45 s** (`DEFAULT_IDLE_TIMEOUT`): sysd and the
  system server stay that long after the last app process ended (and the
  last client disconnected), so an app opened again soon starts fast; then
  they stop on their own.
- **The system server does not count as activity.** Its host process is
  started and supervised as before, but `Activity` counts only app
  processes and active client connections (the launcher for its request,
  the manager while it is open; event notifiers stay passive). The timer
  starts when the last of them ends and is cancelled by any app start or
  client request.
- **At expiry** sysd closes its pipe, stops the app processes and the
  system server (`Supervisor::shutdown`), then andruna_inputd and
  servicemanager, and exits. All of them are also in kill-on-close jobs, so
  none outlives an abrupt end of sysd.
- **Started on demand** as before: the launcher and the manager start sysd
  when it does not run; the first app start after a stop starts the system
  server again.
- **Test-only override:** with a development or test root (`--root`),
  `ANDRUNA_TEST_IDLE_TIMEOUT_MS` sets the timeout, so launcher tests (whose
  sysd is started without `--idle-timeout-ms`) can use a short one.

## Consequences
- Nothing of Andruna runs 45 s after the last app and the Andruna app were
  closed.
- Alarms, jobs and notifications live in the system server and are kept
  only while it runs: an alarm set by an app does not go off while
  Andruna is stopped, as it already did not after sign-out (ADR 0105, "No
  wakeups"). The user docs say so. Persisting alarms and starting sysd for
  them (a scheduled wake, P-25) is later work, recorded in the quality
  debt.
- The first app after a stop pays the system server's start again.
- Tests: `crates/andruna-sysd/tests/idle_stop.rs` (the executable with the
  framework: sysd waits the timeout after the app ended, stops the system
  server, servicemanager and andruna_inputd, and a new sysd starts the app
  again), `crates/andruna-launch/tests/launch.rs`
  `starts_sysd_again_after_it_stopped_when_idle` (the launcher path).

## Amendment, 2026-12-11 (ADR 0187, stage 8)
A process outlives its window now. One that nobody needs (the system
server calls it cached) does not count as activity either: with only such
processes left sysd stops after its 45 s and takes them along. An app that
works without a window, as a player with a foreground service, keeps sysd
running.

# 0104 - Broadcasts and pending intents that can be sent

**Status:** proposed, 2026-12-01

## Context
The activity manager kept pending intents (ADR 0097) but sending one did
nothing, and there were no broadcasts at all: registerReceiver and
sendBroadcast took Android's unsupported path. Alarms (ADR 0105), many
libraries (WorkManager, androidx lifecycle helpers) and apps of the app
sweep (FOSDEM) rely on both.

## Decision
- **Runtime receivers.** `registerReceiver(WithFeature)` records the
  receiver's filters for its attached process; `unregisterReceiver` and the
  process's death remove them. No sticky intent is returned.
- **Sending.** `broadcastIntent(WithFeature)` delivers, on one broadcast
  thread in the order sent, to runtime receivers whose filter matches
  (`IntentFilter.match`), honoring the intent's package, the receiver's
  required permission, the sender's required permissions and
  RECEIVER_NOT_EXPORTED (same uid or the system only), through
  `IApplicationThread.scheduleRegisteredReceiver`.
- **Manifest receivers** of a running process get a broadcast that names
  their package or component (`scheduleReceiver`), with their `exported`
  and `permission` attributes. A broadcast does not start a process.
- **Ordered broadcasts** go to one receiver at a time; each finishes with
  `finishReceiver` (result code, data, extras, abort) before the next, at
  most 10 s (Android's foreground timeout, without the ANR); the sender's
  result receiver gets the final result.
- **Pending intents** (`sendIntentSender`, `IIntentSender.send`, the alarm
  service) fill the sent intent into the stored one (not for
  FLAG_IMMUTABLE), cancel a FLAG_ONE_SHOT one and are sent as their
  creator: a broadcast through the above; an activity is launched in its
  package's running process with that intent (`getIntent()`), or, when the
  process is not running, sysd is asked to start it on its usual start
  path (`@andruna start <package> <activity>`) and the activity gets the
  intent when the process attaches. Service pending intents are counted
  as missing.

## Consequences
- Apps get Android's broadcast semantics for the common cases; what is
  left out (processes started by broadcasts, sticky and protected
  broadcasts, broadcast queues and options, services) is listed in
  docs/plan/quality-debt.md.
- Tests: `crates/andruna-sysd/tests/alarm.rs` (an ordered broadcast with a
  result, a manifest receiver, a PendingIntent broadcast from an alarm, in
  the real guest), `framework::tests::start_replies`.

## Amendment, 2026-12-05 (pending the maintainer's review)
- **Processes started by broadcasts.** A broadcast to a manifest receiver
  whose process does not run makes the system server ask sysd for the
  process (`@andruna start-process <package> broadcast`). sysd starts it
  on the framework start path without a task window
  (`launch <seq> <package> <uid> - background`); the process is bound
  with no activity and gets the broadcast. The system server stops it
  (`@andruna kill-process <package> <pid> idle`, until ADR 0187's stage 5
  `stop-process`) 30 s after its last receiver
  ended, unless it runs a service. Starting the app (or a pending intent
  activity) while such a process runs replaces it with one that has the
  window.
- **Implicit broadcasts** reach the manifest receivers of every app whose
  process runs; of one that does not, only Android's exceptions
  (`BOOT_COMPLETED`, `LOCALE_CHANGED` and the rest), broadcasts with
  `FLAG_RECEIVER_INCLUDE_BACKGROUND`, and apps targeting API 25 or lower.
- **Sticky broadcasts** from the system or from apps holding
  `BROADCAST_STICKY` are kept, one per `Intent.filterEquals`;
  registerReceiver returns the first one its filter matches and delivers
  each match to the new receiver; `unbroadcastIntent` removes one.
- **Protected broadcasts**: an app sending an action of the framework
  manifest's `protected-broadcast` list gets a SecurityException.
- **Services** (second part, same date): startService, bindService and
  stopService reach another package's service when it is exported and
  the caller holds its permission (a SecurityException otherwise, as
  ActiveServices answers); a service whose process does not run waits,
  pending, while sysd starts it (`start-process <package> service`).
  Pending intents of services (`getService`, `getForegroundService`)
  start their service as the pending intent's creator.
- Tests: `BroadcastRulesTest`, `BackgroundProcessesTest`
  (`python java/services/build.py --test`),
  `framework::tests::background_process_replies`; `ServiceRulesTest`;
  `crates/andruna-sysd/tests/background.rs` (in the real guest: an
  ordered broadcast starts another app's process without a window, its
  exported service is started and bound there, its private one refused,
  and the idle process is stopped).

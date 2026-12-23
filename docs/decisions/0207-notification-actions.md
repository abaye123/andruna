# 0207 - Notification actions and inline reply

**Status:** proposed, 2026-12-11

## Context
Windows showed an app's notification without its buttons, because a press had
no way back: a click carried the content intent only
([ADR 0187](0187-one-activity-service-and-process-model.md), stage 3,
[ADR 0200](0200-notification-icons-state-and-toasts.md)).

## Decision

### Which actions are shown
- The first three with a title and an intent, as Android's template has them,
  then the contextual ones (suggestions) in the places left of the five
  buttons Windows allows.
- An action with a `RemoteInput` that takes free text has a text box beside its
  button. Where an action has several, the text goes to the last of them, as in
  Android's System UI. One that takes only choices or data is a plain button
  and is sent without a result, as there.
- The titles and labels are in the `notify` line (`action=`, one word each) and
  in the event, after the fields of ADR 0200. All choices are made in the
  system server; the manager shows what the event lists.

### The app's text in a toast
A toast's XML may have 5120 characters. The manager removes characters XML
does not have. The toast builder escapes the rest, except in a button's title,
which the manager escapes: a quote there would let an app write the button's
arguments. The parts share a
budget counted after escaping: a button that would leave less than 800
characters for the title and text is left out, and the text is cut with an
ellipsis. A press's arguments are fixed names with a validated package name,
numbers and hex, never text of the app.

### A press
- It names the action by its index and a key made of its title and label. If
  the app put another action at that index since, the old button does not send
  the new one; the app is opened. An unknown notification (from before a
  restart of the system server) opens the app too, as a click does.
- The way is that of a click: the manager runs andruna-launch, which asks sysd
  (`PressNotificationAction`), which tells the system server
  (`notification-action`). The typed text goes to the launcher's standard
  input, not its command line, which other programs can read, and is not
  logged.
- The action's PendingIntent is sent as the user's through the one start path
  of ADR 0187, with the text by `RemoteInput.addResultsToIntent`. Permissions,
  `FLAG_IMMUTABLE` and `FLAG_ONE_SHOT` apply as for any other send, and an
  ended process is started for its receiver or service.
- For an app that targets Android 12 or later, a receiver or service that a
  notification starts may not start an activity unless the app was just
  visible (Android's block of notification trampolines). This now holds for a
  click on the notification as well.
- `setAuthenticationRequired` actions are not sent while the Windows session is
  locked. A reply without text is not sent.
- The notification stays until the app changes it, as on Android. Windows takes
  one away when a button is pressed, so the manager shows it again, without a
  popup, before it sends the press.

## Consequences
- After Andruna was closed, a press opens the app and a typed reply is lost:
  the PendingIntents lived in the system server. Changed on 2026-12-23, see
  the amendment.
- An app that uses a trampoline although it targets Android 12 does not open
  from its notification, as on a device.
- Tests: the golden line and event are shared by the Java, Rust and C# tests;
  `crates/andruna-sysd/tests/notification_actions.rs` presses the buttons of a
  real app, also after its process ended. How Windows draws the buttons, and a
  press on a real toast, are not covered by an automatic test.

## Amendment of 2026-12-23: notifications from before a restart

Windows keeps an app's notifications when Andruna stops, which happens
whenever no app needs it. What a click and each shown button send is
therefore kept with the notification in the system server's data, as
[ADR 0234](0234-alarms-while-andruna-is-stopped.md) keeps an alarm's pending
intent. At the next start the pending intents are made again for packages
still installed with their uid, so the app finds, updates and cancels them as
its own. A click or press without a running system server starts it first.

- A typed reply reaches the app as before. A press that needs an unlocked
  session, and `FLAG_AUTO_CANCEL`, are honoured.
- An intent over 64 KiB, or one with a Binder or a file descriptor in it, is
  not kept, nor are those of the oldest notifications beyond 256 KiB for a
  package: the app is opened.
- A one-shot intent is taken off the disk before it is sent, so it is sent at
  most once; one the app cancels or changes is kept as it is then.
- Ongoing notifications are still taken away at the start.
- A file of the earlier version is read; its notifications open the app.

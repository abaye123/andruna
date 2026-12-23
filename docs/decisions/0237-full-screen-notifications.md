# 0237 - Notifications that open their window at once

**Status:** accepted, 2026-12-22 (the maintainer chose that only apps for
alarms and calls may by default, with a switch per app). Extends
[ADR 0096](0096-notification-service.md),
[ADR 0200](0200-notification-icons-state-and-toasts.md) and
[ADR 0203](0203-permissions-the-user-allows-and-takes-back.md).

## Context
An alarm clock and an incoming call show a screen of their own: the app
posts a notification with a full-screen intent, and Android opens it.
Andruna showed only the notification and told every app it may not do more,
so an alarm was a toast that goes away after a few seconds. Android 14
gives the access by default only to apps for alarms and calls (its store
decides which those are) and the user has a switch for it.

## Decision
- **Who may.** `USE_FULL_SCREEN_INTENT` is one more special app access.
  It is on for an app for alarms or calls until the user turns it off, and
  off for every other app until the user turns it on: on the manager's page
  of the app, or in the dialog the app's settings page
  (`ACTION_MANAGE_APP_USE_FULL_SCREEN_INTENT`) opens. An app targeting an
  API level below 29 need not request the permission, as on Android.
- **Which apps those are** is read from the manifest at install: an activity
  for `SET_ALARM` or `SHOW_ALARMS`, or the permission `MANAGE_OWN_CALLS`.
  Packages installed before are read once at the next start.
- **When it opens.** For a new notification of high importance, not for an
  update of one shown already, and not while the app's window has the focus.
  The notification is shown too.
- **What an app without the access is told.** The truth, as on Android:
  `canUseFullScreenIntent` is false, its notification goes on without the
  intent and carries `FLAG_FSI_REQUESTED_BUT_DENIED`, and the app op is
  `MODE_ERRORED`.

## Alternatives
- Opening for every app that requests the permission: advertising used it
  on phones, which is why Android restricted it.
- Counting `USE_EXACT_ALARM` as a sign of a clock: calendars hold it too.

## Consequences
- An alarm app that answers neither intent needs the user's switch.
- Android opens the activity only while the device is locked or its screen
  is off, and shows a banner otherwise. A PC in use has no such banner that
  stays, so Andruna opens the window then too.
- Windows decides whether the window comes to the front or its taskbar
  button flashes, as for every program that opens a window by itself.
- Tests: `full_screen.rs` with tests/notification-app; the defaults in
  crates/andruna-pkg/src/permissions.rs.

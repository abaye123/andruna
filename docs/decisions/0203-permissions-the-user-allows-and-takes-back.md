# 0203 - Permissions the user allows and takes back

**Status:** proposed, 2026-12-11. Extends
[ADR 0134](0134-runtime-permissions-and-brokered-capture.md) and
[ADR 0146](0146-shared-storage-in-the-app-data.md).

## Context
Since [ADR 0196](0196-signature-permissions-and-uri-grants.md) an app that
requests `SYSTEM_ALERT_WINDOW` or `WRITE_SETTINGS` no longer holds it, as on
a phone before the user allows it. On a phone the app then opens a page of
Settings; here that page did not exist, and an app that insists on it stayed
where it worked before, or ended with `ActivityNotFoundException`. All files
access had its question, but no way back; nor had any runtime permission,
and one denied twice could never be allowed again.

## Decision
- **Special app accesses** are all files access, drawing over other apps
  (`SYSTEM_ALERT_WINDOW`) and changing system settings (`WRITE_SETTINGS`).
  None is granted at install, for new and installed apps; an app that
  targets an API level below 23 holds the last two from install, as their
  `pre23` flag says. The app's settings page for one
  (`ACTION_MANAGE_OVERLAY_PERMISSION`, `ACTION_MANAGE_WRITE_SETTINGS`, the
  two all files ones) resolves, and opens sysd's dialog when the app
  requests the permission and the user has not allowed it. The answer is the
  app op's mode; "Don't allow" is asked again the next time.
- **What they give.** The dialog says it: overlay windows stay inside the
  app's own window, and system settings are Android's, not Windows'.
- **Settings.System has values.** One table for all apps, as on Android,
  kept across runs. An app writes the public settings with the access;
  without it, for private or its own names, or with an invalid value, it
  gets Android's exception. Writes to `Secure` and `Global` throw
  `SecurityException`, as for every ordinary app; until now both were
  dropped while the app was told they succeeded.
- **The manager's page of an app** has a switch for every runtime
  permission group and special access the app requests (messages 0x00B0 and
  0x00B1, not accepted from app processes). A change takes effect in the
  running app. Taking back a runtime permission or all files access ends its
  process with `REASON_PERMISSION_CHANGE`, as Android does, since files and
  streams may be open. A permission taken back counts as denied once, so the
  app may ask again; turning it on is also the way back from "don't ask
  again".

## Alternatives
- Granting both at install, as before ADR 0196: the app believes the user
  agreed to something nobody asked about.
- Opening a page of Windows Settings: Windows has none for either.
- Writing brightness, volume or timeouts through to Windows: an app would
  change the PC for every program.

## Consequences
- `canRequestPackageInstalls` stays false: apps cannot install packages
  (docs/plan/quality-debt.md), so there is nothing to allow. Every other
  `appop` permission of the platform stays "not allowed".
- Andruna follows no stored setting yet (docs/plan/quality-debt.md).
- Test on the production path: `special_access.rs`, with
  tests/special-access-app.

## Amendment of 2026-12-23

Settings > Special access in the management app lists every special app
access with all the apps that ask for it, and the same switch as on each
app's page. An access appears there only when Andruna has what it opens. An
app whose settings cannot be read is named, not left out.

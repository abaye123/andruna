# 0215 - Requests for a role or device administration are declined

**Status:** accepted, 2026-12-13, by the maintainer

## Context
Andruna has no role holders and no role is available
([ADR 0139](0139-system-services-apps-ask-for-by-name.md)), and it has no
device policy: no app can become a device administrator. Yet an app that
asks for a role (`RoleManager.createRequestRoleIntent`, action
`android.app.role.action.REQUEST_ROLE`) or to become a device administrator
(`DevicePolicyManager.ACTION_ADD_DEVICE_ADMIN`) got
`ActivityNotFoundException`, since no activity handles those actions. Every
device has these screens (the permission controller's and Settings'), so
apps do not catch the exception, and they end.

On a device the permission controller's screen finishes at once with
`RESULT_CANCELED` when the role is not available, and Settings' screen does
the same when the device does not offer device administration. The user
sees nothing.

## Decision
- `startActivity` of either action, as the system's screen is asked for
  (no component, and no package or one that is not installed), starts
  nothing and shows nothing. A caller that asked for a result gets
  `RESULT_CANCELED` with no data, as from a screen that declines.
- `resolveActivity` and `queryIntentActivities` still find no activity for
  them, as there is none.
- An installed app that handles the action, named by component or package,
  is started as any other activity.

## Consequences
- Apps that ask for the browser, dialer, SMS or assistant role, or for
  device administration, go on: they see the request declined, which they
  handle as the user's "no".
- An app that checks `resolveActivity` first does not ask at all, as on a
  device without those screens.
- When Andruna offers a role or device policy, the request gets a screen.

## Alternatives
- A notice over the app's window, as for the settings pages of
  [ADR 0202](0202-settings-pages-andruna-answers-itself.md): the user cannot
  act on it, and the device's own screen shows nothing either.
- `ActivityNotFoundException` (before): honest, but the app ends.

## Amendment, 2026-12-23: becoming the VPN

`VpnService.prepare` hands the app an intent for the system's own dialog,
by its component. No app can be the PC's VPN, so starting it is declined in
the same way: `RESULT_CANCELED`, as when the user says no.

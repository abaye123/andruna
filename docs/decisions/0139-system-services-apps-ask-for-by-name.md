# 0139 - System services apps ask for by name

**Status:** proposed, 2026-12-02

## Context
The compatibility scan of 63 apps (`cargo xtask compat-scan`) found
system services apps ask for with `getSystemService` that the system
server did not register. A production-path test (`tests/services-app`,
`crates/andruna-sysd/tests/system_services.rs`) that asks for each of them
showed what that meant on the current main:
- **Null managers:** `uimode`, `locale`, `batterymanager`, `role`,
  `media_metrics` (an app that does not check for null ends).
- **Exceptions:** `media_router` (MediaRouter's start read a null Wi-Fi
  display status) and `camera` (`CameraManager.getCameraIdList` threw:
  CameraManagerGlobal was not built, its AIDL was not among the framework
  sources).
- **Wrong answers:** `phone` reported a GSM phone with an unknown SIM.
- **Already fine:** `accessibility`, `layout_inflater`, `print`, `sensor`,
  `vibrator`, `vibrator_manager`, `keyguard`, `captioning`, `download`
  (query), `storage`, `usagestats`; several of them answered from the
  client side because their binder service was absent.

## Decision
The system server registers each service with the honest answer of a PC,
as a device without the hardware where the PC lacks it:
- `uimode`: a normal device (not car, desk, TV, watch); night mode follows
  Windows' app theme (the night bits of the task configuration sysd
  sends); apps cannot change the system's night mode.
- `locale`: the system locales are Windows' languages; an app's own
  locales (Android 13's per-app language) are kept by package in the
  system server's data, and the app runs with them as on Android: its
  process and activities get its own locales followed by the system's
  (with the layout direction of the first), a change is a configuration
  change of its running activities, announced to the app with
  `ACTION_LOCALE_CHANGED` (amended 2026-12-03).
- `accessibility`: no accessibility service installed or enabled; clients
  register; events go nowhere. Superseded by
  [ADR 0269](0269-screen-readers-read-apps.md): Windows' screen readers.
- `print`: no print services, no print jobs.
- `vibrator_manager`: no vibrator (`hasVibrator()` false), vibrations
  accepted and dropped.
- `batteryproperties`, `batterystats` and the sticky
  `ACTION_BATTERY_CHANGED`: the PC's battery from sysd's power line (ADR
  0123): level, AC, charging or full; a PC without a battery reports no
  battery present, on AC, level 100, status unknown.
- `media_router`: no remote routes; MediaRouter keeps its default route
  (the PC); the display manager reports Wi-Fi displays unavailable.
- `usagestats`: no usage recorded, every query empty; app standby off.
- `phone`: no telephony; `ro.vendor.api_level` 202604 (a device that
  declares each telephony sub-feature, so TelephonyManager reads the
  features, of which none is declared): phone type NONE, SIM absent, call
  state idle, mobile data off.
- `role`: no role available or held, no holders (the maintainer's option
  A); RoleManager and its AIDL are compiled into framework.jar.
- `download`: the `downloads` provider records a request and fails it at
  once (`STATUS_FAILED`, `ERROR_UNKNOWN`), telling the app with
  `ACTION_DOWNLOAD_COMPLETE`, as a download that fails. Superseded by
  [ADR 0220](0220-download-manager-through-sysd.md): sysd downloads.
- `camera`: the camera AIDL is compiled in, so CameraManager answers an
  empty camera list (no camera service runs), as on a device without
  cameras.
- Client-side managers over existing services (`layout_inflater`,
  `captioning`, `sensor`, `storage`, `keyguard`, `vibrator`,
  `batterymanager`, `download`) are counted as served by the scan.

## Consequences
- Managers apps ask for are non-null and answer; apps that branch on
  "no vibrator", "no telephony", "no cameras" or "no battery" take those
  branches.
- Not done, recorded in docs/plan/quality-debt.md: `media_metrics` (its
  AIDL is not in the pinned framework sources; the manager stays null,
  which media libraries check), real downloads (done by ADR 0220), printing through Windows,
  Windows' assistive technology, sensors from Windows, the battery
  broadcast on change (the sticky intent is current when read).
- Verified on the production path by
  `crates/andruna-sysd/tests/system_services.rs`.

## Amendment, 2026-12-03: the system locales are Windows' preferred languages

The decision said the system locales are Windows' languages, but nothing
set them: the runtime's start-up read no `persist.sys.locale`, fell back
to `en-US`, and the system server's default locale list (which the
display's configuration, and so every app's, carries) was `[en-US]`. An
app with Hebrew resources opened in English on a PC whose languages are
Hebrew then English.

- sysd reads Windows' preferred UI languages
  (`GetUserPreferredUILanguages`, Settings > Time & language > Language,
  in order) and turns them into Android tags: canonical case, the legacy
  `iw`/`in`/`ji` as `he`/`id`/`yi`, and a language without a region takes
  the region of the user's locale (`GetUserDefaultLocaleName`) when it is
  the same language: `he, en-US` with the format Hebrew (Israel) is
  `he-IL, en-US`. No language is `en-US`.
- Every framework process gets `ro.andruna.locales` (the list) and
  `persist.sys.locale` (its first locale, which `AndroidRuntime` passes to
  the VM: `Locale.getDefault()` and ICU's default from the start). The
  system server sets its default locale list from `ro.andruna.locales`;
  the display's global configuration carries it, with the layout
  direction of its first locale (right to left for Hebrew); a task
  window's configuration no longer overrides the layout direction. Apps
  get the list in `bindApplication`, as on a phone:
  `Configuration.getLocales()`, `LocaleList.getDefault()`, resource
  selection (Android maps `he` to the `iw` of compiled resources) and the
  layout direction match a phone with the same languages.
- Andruna's own UI (sysd, the launcher, the manager's "System" choice)
  speaks the first language of the same list that it has strings for
  (Hebrew or English), English otherwise; app labels in the Start menu
  and the launcher's lists are in the first language of the list, as the
  app shows them. The Windows display language no longer decides.
- Not done, recorded in docs/plan/quality-debt.md: a change of the
  Windows languages reaches apps when the system server and the app start
  again, not at once.

## Amendment, 2026-12-10: running apps follow a language change

sysd watches the registry keys behind Windows' language settings
(`Control Panel\International` and `Control Panel\Desktop` of the user),
reads the list again and, when it differs, sends it to the system server as
a `locales <tag,...>` control line. The system server makes it its default
locale list, gives every app process the new global configuration with a
newer sequence number, brings the activities to it (created again unless
they handle the change) and sends ACTION_LOCALE_CHANGED, as Android does.
An app with its own locales keeps them first. The registry watch serves in
place of `WM_SETTINGCHANGE`, so that it does not depend on sysd's hidden
window. Test: `crates/andruna-sysd/tests/live_locales.rs`, from the changed
list on; the PC's languages were not changed to test the watch itself.

## Amendment, 2026-12-11: textservices and legacy_permission

The app sweep found two more services apps ask for:
- `textservices` (5 of 49 apps, from text fields): a device without a spell
  checker. Spell checking is off, no checker is listed, and a session is
  null, as Android documents. Using Windows' spell checker is later work.
- `legacy_permission` (one app; PermissionManager asks for it when it is
  made): whether an app may read device identifiers (never, as for any app
  that is not the system's) or the phone number (by its permissions, as on
  Android). An app may ask about itself only.

## Amendment, 2026-12-23: the regional format

What Android's settings call regional preferences comes from Windows'
regional format too:
- The 12 or 24 hour clock is the short time's (`LOCALE_SSHORTTIME`). sysd
  sends it as a `clock <12|24|->` control line; it is the value of
  `Settings.System.TIME_12_24` while no app wrote one, part of the core
  settings an app starts with, and a change reaches running apps as when
  the user switches it in Android's settings (`updateTimePrefs`,
  ACTION_TIME_CHANGED).
- The first day of the week and the digits are Unicode extensions of the
  locale tags (`he-IL-u-fw-mon-nu-latn`), as Android 14 writes them, and
  only when the user changed them from what the format ships with: a tag
  with extensions reaches apps' servers, and few phones send one. A
  regional format of another region than the language's (English with
  Germany's format) therefore keeps the language's first day.
- Date patterns and units stay the locale's: Android has no setting for
  the first, and few apps read the second.

Test: `crates/andruna-sysd/tests/live_locales.rs`; Windows' own settings
were read, and not changed, to test it.

## Amendment, 2026-12-23: services of things the device has nothing of

Comparing Android's own list of managers (`SystemServiceRegistry`) with the
services registered here found eight more that every phone has. Their
managers were null, and an app that uses one ends. They are registered now
and answer as a phone with nothing to report
(`java/services` `EmptyServices`):
- `crossprofileapps`: no other profile.
- `sensor_privacy`: no switch that turns the camera or the microphone off
  for all apps. Windows' privacy settings refuse the device itself.
- `usb`: nothing plugged in; the USB features are not declared.
- `vpn_management`: no app is the VPN. The question that
  `VpnService.prepare` hands an app is declined without a screen, as in
  [ADR 0215](0215-role-and-device-admin-requests-declined.md).
- `game`: a game runs in the standard mode.
- `grammatical_inflection`: no form of address set by the user.
- `dropbox`: takes no records and has none.
- `file_integrity`: no fs-verity.

Left null: `media_metrics`, which media libraries check;
`domain_verification`, which belongs with an app's web links
([ADR 0199](0199-links-from-windows-open-the-app.md)); `performance_hint`,
whose manager is native; and the services of managers that the SDK does not
offer to apps.

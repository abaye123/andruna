# 0186 - Settings intents open Windows Settings

**Status:** accepted, 2026-12-10. Amended by ADR 0202 ("No page, no
activity").

## Context
Apps send the user to a system settings page with the actions of
`android.provider.Settings` (`android.settings.BLUETOOTH_SETTINGS`,
`WIFI_SETTINGS`, `LOCATION_SOURCE_SETTINGS`...). Every Android device has
these pages, so many apps do not handle their absence: in Andruna
`startActivity` threw `ActivityNotFoundException` and the app ended (issue
#60). The PC's Bluetooth, Wi-Fi or sound settings are in Windows Settings,
whose pages have documented `ms-settings:` URIs.

## Decision
- A settings intent that the calling app does not handle itself opens the
  page of Windows Settings with the same settings. The table is
  `settings_page` in `crates/andruna-sysd/src/uri.rs`; it uses only pages
  Microsoft documents. Other installed apps do not get these intents.
- The intent takes the path of ADR 0160: the system server passes
  `android.settings:<name>` (made from the action only) to sysd, with the
  same rules: an app in the foreground, at most 5 opens in 10 s, a
  requested result is `RESULT_CANCELED`. `resolveActivity` and
  `queryIntentActivities` report the Windows handler exactly when the
  action has a page.
- `ms-settings:` in an app's own URI stays denied, and so does
  `android.settings:`. Apps choose among the listed pages only.
- **No page, no activity.** Actions about access that Andruna does not
  give, or gives in another way (display over other apps, usage access,
  notification listeners, exact alarms, unknown sources, battery
  optimization), keep failing with `ActivityNotFoundException`: opening an
  unrelated page would mislead the user. All files access keeps its own
  dialog (ADR 0146).
- `APPLICATION_DETAILS_SETTINGS` opens Windows' list of installed apps,
  which includes Andruna's apps, and the notification actions open Windows'
  notification page, which lists them too. Neither opens at the app.

## Consequences
- The user changes the real setting of the PC, for every program, as the
  page says.
- Extras and data (the package, a channel) are not passed on.
- Windows without a page's hardware (no Wi-Fi adapter, no battery) shows
  the home page of Settings instead.
- An app that asks for a permission again through its details page finds no
  permission switches there (docs/plan/quality-debt.md).

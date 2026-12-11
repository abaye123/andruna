# 0202 - Settings pages Andruna answers itself

**Status:** proposed, 2026-12-11. Amends ADR 0186 ("No page, no activity").

## Context
ADR 0186 opens Windows Settings for Android's settings intents and lets the
others fail with `ActivityNotFoundException`, as Android's documentation
allows. Every real device has these pages, so apps do not catch it, and the
app ends. In issue 80 an app opened `ADD_ACCOUNT_SETTINGS` in its first
screen and ended; Andruna has a Google sign-in, so the page exists in all
but name.

## Decision
- **`ADD_ACCOUNT_SETTINGS`** opens Andruna's Google sign-in (ADR 0180) when
  the intent names no account types or `com.google` among them. As behind
  Android's page the activity is paused until the sign-in ended; its result
  is `RESULT_OK` when an account was added, else `RESULT_CANCELED`. With an
  account signed in already (Andruna keeps one) the user is told to sign
  out first. For other account types only, or without microG, the intent
  resolves to nothing, as on a device without the page.
- **Access Andruna does not give**: battery optimization, usage access,
  notification listeners and Do Not Disturb access, exact alarms, installing
  apps. The intent resolves, the user reads in one sentence over the app's
  window that Andruna does not have this access (or, for the battery, that
  nothing is limited), and the app gets `RESULT_CANCELED`, what it gets when
  the user leaves the page without a change. The app's own check still
  answers that it does not have the access.
- Any other unknown action still fails with `ActivityNotFoundException`.
- These intents are limited as in ADR 0186 (the foreground app, 5 in 10 s),
  counted apart from those that open programs of Windows.

The tables are `settings_page` and `settings_notice` in
`crates/andruna-sysd/src/uri.rs`. All files access keeps its dialog (ADR
0146).

## Consequences
- An app that insists on such an access does not end; it stays at that step,
  and the user knows why.
- Apps that look for the page with `resolveActivity` find it. They may show
  a step they would have left out.
- An access that Andruna learns to give moves from the text to a dialog.

## Alternatives
- Open a page of Windows Settings that looks related: it has no switch for
  the app, and misleads.
- `ActivityNotFoundException` for all of them (ADR 0186): honest towards the
  app, but the user sees a crash without a reason.

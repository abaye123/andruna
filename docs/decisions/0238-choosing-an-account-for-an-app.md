# 0238 - The user chooses the account an app gets

**Status:** accepted, 2026-12-23 (the maintainer chose the capability on
2026-12-22).

## Context

An app that offers "Continue with Google" or keeps its data in the user's
Google account asks Android which account to use:
`AccountManager.newChooseAccountIntent`, or the same call of Google Play
services' client library. Both open the framework's
`ChooseTypeAndAccountActivity` (microG's activity for the second only
starts the first). Andruna had no such page, so the start failed and the
app stayed without an account. An app never saw an account in the account
manager either: since Android 8 it sees one only after the user chose it,
and nothing could choose.

## Decision

- **One place.** The system server recognizes the framework's page and
  Google Play services' `CHOOSE_ACCOUNT` action (only while microG is
  there), by its activity's name too, and does not start microG for it. The page is reported to
  `resolveActivity` as the framework's.
- **sysd asks.** The account request `Choose` carries the accounts and
  types the app allows. sysd offers the Google accounts that fit in a
  dialog of the manager (type 11), which names the app. The question comes
  also with a single account: the answer is what lets the app see it. The
  app named is the one that gets the answer, also when another app's
  activity or pending intent asked for it.
- **Without an account** there is nothing to choose: Google's sign-in opens
  (ADR 0202), and the account added is the answer. An app that asks while a
  sign-in for something else runs is asked about when that ended. When the app wants
  another account than the one signed in, a text says that one account is
  kept at a time.
- **Visibility.** The app chosen for sees the account (`getAccounts` and
  the like) from then on; other apps see none. sysd keeps this in the
  encrypted account file with the account, so signing out ends it, and an
  uninstall ends it for the app, together with the tokens kept for it.
- **What the app gets** is the account's name and type, as on Android. A
  token still goes through microG and its own consent.
- **No Google services** (the user's choice, ADR 0182): no account is
  offered, and apps see none.

## Consequences

- An app learns the user's address only after the user picked it.
- The account's name is in no log.
- There is no page yet that lists which apps see the account, and no way
  to take it back but signing out or uninstalling. Recorded in quality
  debt.
- `descriptionOverrideText`, `selectedAccount` and the options of
  `newChooseAccountIntent` are not used: one account is offered.

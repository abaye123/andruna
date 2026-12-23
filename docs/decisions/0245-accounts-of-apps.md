# 0245 - Accounts that apps define

**Status:** proposed, 2026-12-23 (the maintainer chose the capability on
2026-12-22).

## Context

An app with an authenticator service (`android.accounts.AccountAuthenticator`)
keeps accounts of a type of its own in Android's account manager and shares
them with its sister apps. Andruna's account manager knew one type, Google's
(ADR 0181, 0238): an app that added an account of its own was refused, and a
sister app found nobody to sign in with. Accounts hold passwords and tokens,
so what matters most is who gets at them.

## Decision

- **sysd decides and keeps, the system server runs the sessions.** Whose a
  type is, who manages an account, who sees it and whether a token may be
  given are decided in sysd, from the caller it identified and the package
  database. The accounts are in a file of their own,
  `system\app-accounts.dat`, encrypted as the Google account's
  `accounts.dat`, which stays as it is and is read as before.
- **Whose a type is.** The first installed package that declares a type owns
  it. Another package that declares it gets nothing by it. `com.google` is
  microG's only.
- **Who manages an account:** its type's owner and packages signed with the
  same certificate, by Android's rule for shared signatures, a rotated
  certificate included. Nobody else, whatever the package declares or holds.
- **An account belongs to the install** that owned its type when it was
  added. Uninstalling that app removes its accounts, tokens and syncs, and
  whatever a failed write left is removed at the next start; another app of
  the same name or type never gets them.
- **Who sees an account** follows Android 8: the managers above, an app the
  authenticator showed it to (`setAccountVisibility`,
  `addAccountExplicitly` with visibility) and an app the user chose it for.
  An account that an app does not see does not exist for it. `GET_ACCOUNTS`
  and `READ_CONTACTS` show nothing to an app that targets less than API 26.
- **Sessions** (`addAccount`, `getAuthToken`, `confirmCredentials`,
  `updateCredentials`, `hasFeatures`, the removal's permission) bind the
  authenticator and end with an error when it does not answer the bind in
  90 seconds, answers nothing in 15 minutes, or its process dies. An intent it returns is
  started only when its target is of the authenticator's signature and
  carries no grants of addresses.
- **A token for an app that is not a sister** needs the user's word: a
  question in the permission window, which names both apps and the account.
  "Allow" holds for that app, account and token type. A cached token comes
  first, as on Android.
- **The Google account is unchanged**: one account, microG's tokens, and
  only the user decides which apps see it. The visibility setters have no
  effect on it.
- **The manager** has a page, Settings > Accounts, reached as Special access
  is: every account with its app's name and icon, the other apps that see it
  with "Remove access", and "Remove" after a confirmation. It is one page
  for both kinds because the user looks for "my accounts" and not for the
  mechanism. Removing there does not ask the authenticator; it is the user's
  decision.
- **Limits:** 100 accounts for one app, 1 MiB kept for one account.

## Consequences

- An authenticator may show an account again to an app the user took it
  from; Android has the same.
- Taking access back stops new tokens. A token the app already has is valid
  until its service ends it.
- With an app's account there and no Google account,
  `newChooseAccountIntent` for every type offers the accounts there are and
  no way to add one.
- A new password ends the account's cached tokens.
- Visibility set for a package that is not installed is not kept.
- What is not done (exported sessions, session credentials) is in quality
  debt.

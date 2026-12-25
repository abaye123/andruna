# 0282 - "Sign in with Google" through Credential Manager

**Status:** accepted, 2026-12-25. Extends ADR 0177, which answered every
request without a passkey with "no credential".

## Context
Apps ask Credential Manager for a Google ID token. On Android the system
server asks the credential provider services, among them that of Google Play
services. Ours asked none, so such an app was told `NoCredentialException`
although microG was there. microG 0.3.19 has the service
(`GoogleIdService`, action
`android.service.credentials.system.CredentialProviderService`, protected by
`BIND_CREDENTIAL_PROVIDER_SERVICE`, capability
`TYPE_GOOGLE_ID_TOKEN_CREDENTIAL`). It answers with one entry per Google
account, or, without an account, with one entry that opens its sign-in. The
"Sign in with Google" button is the same type with another subtype in its
data. Every entry is a pending intent to microG's own screen, where the user
confirms.

## Invariants
1. The app a provider is told about (`CallingAppInfo`: package and signing
   certificates) comes from the Binder caller and our package records. The
   package name an app passes only has to be one of its uid's. A request
   with an origin is refused, as before.
2. Only a service that demands `BIND_CREDENTIAL_PROVIDER_SERVICE`, has the
   system action, and whose package holds
   `PROVIDE_DEFAULT_ENABLED_CREDENTIAL_SERVICE` is asked, and only for types
   it names in its metadata. Without Google services (ADR 0182) microG is not
   among the packages and is not found.
3. Passkeys never go to a provider; Windows answers them (ADR 0177).
4. Nothing is given without the user's act: a provider's screen, on which
   the provider asks, or first a choice in our chooser.
5. The provider's result goes to the callback of the request it was made for,
   once, and to nobody else. An entry counts only when its pending intent is
   an activity of the provider's own uid. No token, account name or request
   data is logged.
6. A request ends: by its answer, an error, the app's cancel or the app's
   death. The last two give no callback and close the provider's screen.

## Decision
- **Who may provide.** `PROVIDE_DEFAULT_ENABLED_CREDENTIAL_SERVICE` is granted
  to the genuine microG only (package name and pinned signer), beside
  `UPDATE_APP_OPS_STATS`. No other app gets it.
- **Asking.** The service is bound for the system and asked
  (`onBeginGetCredential`) with the caller's `CallingAppInfo`. Android waits
  3 s for providers that already run; here the provider's process may have to
  start, so it gets 60 s to be bound and 15 s to answer. A provider that
  fails, dies or is late has no entries, as on Android.
- **One app at a time.** microG keeps the asking app in a pending intent that
  its next answer updates (`FLAG_UPDATE_CURRENT`). Two apps at once could get
  each other's token. A provider therefore gets the next question only after
  it answered the last one and the system server copied the intents of the
  answer; a late answer or its death ends the wait too, a timeout does not.
  The service stays bound until then, also when the app canceled, and a
  process that owes an answer for 40 s is ended.
- **Choosing.** One entry and no passkey: the provider's screen opens at once.
  Android shows a sheet of its own first; the provider's screen asks the same.
  Several entries, or an entry beside a passkey: the chooser of ADR 0187 with
  each entry's title, and "Passkey" for Windows. No entry: Windows' passkey
  dialog if there is a passkey option, else `NoCredentialException`.
- **The result.** The entry's intent is started on the app's activity with
  the framework's `GetCredentialRequest` filled in, and its result goes to the
  system server. The provider's response or exception is passed on; canceled
  is `TYPE_USER_CANCELED`, a result without either `TYPE_NO_CREDENTIAL`.
- An app the user does not see, or with more than 8 requests waiting, gets
  `TYPE_INTERRUPTED`.
- **prepareGetCredential** still lists nothing beforehand. When a provider
  could serve the request it fails with an error instead of claiming that
  there is no credential, so the app makes the plain request.

## Consequences
- "Sign in with Google" opens microG's screen: with an account the user
  confirms it, without one microG's sign-in page opens first.
- What Google gets then is microG's request for the token, for the app the
  user signs in to.
- Not supported: providers the user enables (password managers), creating
  other credentials than passkeys, a provider's actions, locked entries and
  remote entries, and telling providers of `clearCredentialState`
  (docs/plan/quality-debt.md).

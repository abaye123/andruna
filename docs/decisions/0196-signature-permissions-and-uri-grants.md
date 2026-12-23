# 0196 - Signature permissions and grants of content addresses

**Status:** proposed, 2026-12-11

## Context
Two checks between apps always gave the wrong answer. An install granted
every requested permission that Andruna has no dialog for, also a
`signature` permission of another app or of the platform, which Android
gives only to packages with the declarer's certificate. And nobody recorded
which content address (`content://...`) one app granted another: a provider
that is not exported let every app in, an exported one refused also the
callers its owner had granted an address.

## Decision
**Permissions.** A package's record keeps the permissions it declares, with
level and `knownCerts`. Who holds what is computed from the records, not
stored, so install order, updates and removal need no repair:
- A `signature` permission goes to packages that share a certificate with
  the declarer, by Android's rotation rules, or that `knownSigner` lists.
  `privileged`, `role`, `appop` and the other flags give nothing: Andruna
  has no such packages. `internal` is nobody's.
- The platform owns its names. Their levels are a table made from the
  pinned framework, which a test compares with the staged one. Platform
  signature permissions are nobody's, also not Andruna's own packages'.
- Two exceptions. `SCHEDULE_EXACT_ALARM` is still granted at install: its
  user setting does not exist yet (ADR 0105). `UPDATE_APP_OPS_STATS` goes to
  the genuine microG (its package name, signed by its certificate alone, as
  in ADR 0179), as to a privileged app on Android: it starts app ops for the
  apps it serves.
- A `dangerous` permission that a package declares is asked for as the
  platform's runtime permissions are (ADR 0134), each on its own, and is on
  the app's page (amendment of 2026-12-22; until then it was granted at
  install). An app below API 23 holds it from install.
- An undeclared permission is nobody's until its declarer is installed;
  sysd then announces the packages it changed.
- A package that declares another signer's permission is refused
  (`INSTALL_FAILED_DUPLICATE_PERMISSION`). With records from before this
  rule, system packages and then the first installed own a name.
- Records without the new data get it from the installed APK when the store
  opens. What the user decided is kept.

**Addresses.** The system server keeps a table of grants by receiving uid,
address and mode, with Android's lifetimes:
- Intents that start an activity or a service, and activity results, grant
  their data and clip addresses until that activity or that start ends;
  `grantUriPermission` until it is revoked; the clipboard until the next
  clip. All end with either package or its data, and those of an activity
  or a start with its process. Persistable ones that were taken are kept in
  a file of the system server.
- An activity gets its addresses with its launch or the result, and keeps
  them while it is stopped or its instance is released. They are checked
  when they are sent, and what is revoked in between is not given.
- The granter must have the access itself and the provider must allow
  grants (`grantUriPermissions`, its patterns), else Android's
  SecurityException.
- `checkUriPermission` answers from the table alone. The documents, media
  and downloads providers also answer for what they keep themselves; an
  address of theirs that an app passes on is reached through that app's
  own access.
- A caller that can reach nothing of a provider does not get it. Only
  providers the package declares can be published.
- A provider of an app that does not run has its process started, without a
  window, and is waited for (20 s, as Android).

## Alternatives
- Grants stored at install: every change of a declarer would need them
  rewritten, and an interrupted one would leave a wrong grant.
- A list of permissions to refuse, as for microG's until now: it protects
  only what somebody thought of.
- Grants of addresses kept by sysd: they follow activities and services,
  which only the system server knows.

## Consequences
- Apps that check `SYSTEM_ALERT_WINDOW`, `WRITE_SETTINGS` or another
  platform permission above their reach now hear that they do not hold it,
  as on a phone before the user allows it.
  [ADR 0203](0203-permissions-the-user-allows-and-takes-back.md) has the
  question for the first two.
- Two apps that declare the same permission with different certificates
  cannot both be installed, as on Android.
- A process whose provider another process with work uses is not idle
  (`ProviderConnections`), so an app does not lose a provider it reads
  from: each use ranks it as a binding to a service does (ADR 0187,
  `ProcessRanking`). Once nobody uses it, it is a cached process and ends
  as those do.
- `uri_grants.rs` and `signature_permissions.rs` test both on the
  production path. What is left is in the quality debt.

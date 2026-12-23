# 0181 - Google account and master token kept by sysd

**Status:** proposed, 2026-12-06; sign-out and the default tier amended by ADR 0182; accounts of other types in ADR 0245

## Context
Phase 7 brings microG (ADR 0004) and Google sign-in
([07-google-services.md](../spec/07-google-services.md)). The sign-in ends
with a master token: whoever holds it can act as the user's Google
account. On Android the account manager keeps it in a database only the
system and the authenticator read. Andruna's system server runs as an
ordinary process in the guest, and an app could read files of the guest
tree it can reach; a token in a guest file would also be in plain text on
the Windows disk.

## Decision
1. **sysd keeps the accounts.** Every account manager operation goes from
   the system server to sysd on the broker channel (`Call::Account`, an
   `andruna_ipc::account` request; `Reply::Account`). The system server
   keeps no account data.
2. **Encrypted for the Windows user.** The accounts, their passwords
   (for Google: the master token), user data and the scoped tokens issued
   for apps are one file, `system\accounts.dat`, encrypted with DPAPI for
   the current Windows user with entropy that binds it to this use. A file
   that cannot be decrypted is moved aside and the user signs in again.
   Nothing of it is logged, printed or shown by `Debug`.
3. **sysd decides who may do what**, from the caller it identified (the
   uid sysd gave the package, checked against the package; the package's
   signing certificates from sysd's package store), never from a name the
   caller claims. Only microG, by package name and its signing certificate,
   is the Google account's authenticator: it adds, reads and changes the
   account and its password. An app reads and keeps only the tokens issued
   for its own package; it can invalidate only those.
   A token whose end passed (microG keeps it as the account's user data
   `EXP.<token type>`, in seconds) is dropped when a token is read or kept,
   and no app gets it.
4. **One Google account.** Only accounts of type `com.google` are kept.
5. **Tier.** `system\google-tier.txt` keeps the tier: adding the Google
   account turns tier 1 on; sign-out removes the account and every token,
   stops microG, deletes microG's check-in state and turns tier 1 off;
   failed or cancelled sign-in leaves tier 0. What tier 1 means for the
   microG package is decided with its installation (issue 20's ADRs), told
   through `GoogleServices::set_microg_listener`.
6. **Management app.** Control requests 0x0080-0x0084 (`GetGoogleAccount`,
   `BeginGoogleSignIn`, `CancelGoogleSignIn`, `GoogleSignOut`,
   `WaitGoogleAccount`) answer `GoogleAccount`: tier, sign-in state, last
   outcome, e-mail and picture; never a token. App processes are refused.

## Consequences
- A stolen profile folder does not give the token away on another PC or
  to another Windows user. Malware running as the same Windows user can
  still call DPAPI; that is the same boundary as the user's browser.
- The system server needs an account manager service that forwards to
  sysd (a framework change, built by the farm).
- The authenticator check needs microG's signing certificate digest
  (`gms::MICROG_SIGNERS`), set when the microG package is added; until
  then no package can add the Google account.

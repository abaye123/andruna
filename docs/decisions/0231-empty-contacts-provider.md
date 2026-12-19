# 0231 - An empty contacts provider

**Status:** proposed, 2026-12-19.

## Context
Andruna had no provider for `com.android.contacts` (or the legacy
`contacts` authority). `ContentResolver.query` of any contacts address
returned null, and `acquireContentProviderClient` failed; apps that look up
a caller's name, offer their own contact picker (`data/contactables`,
`data/contactables/filter/<text>`) or match phone numbers and e-mail
addresses (`phone_lookup`, `data/phones`, `data/emails`) crashed on the
null cursor or on the exception they then raised. On a phone the provider
always exists, also with no contacts and no accounts.

## Decision
- **The system server serves the provider itself**
  (`ContactsProvider`, java/services), for both authorities, as it serves
  the media store and the downloads provider. It keeps no contacts: the
  PC's address book is not given to apps (that would need its own consent
  and design), and there is no contacts app to add any.
- **Queries** of the provider's addresses (the patterns of Android's
  contacts provider, `ContactsTables`) return no rows, with the columns of
  the address's table as ContactsContract's column interfaces name them,
  or the columns asked for. `provider_status` has its one row,
  `STATUS_EMPTY` (no accounts, no contacts), with
  `database_creation_timestamp` null. `getType` answers the
  ContactsContract MIME types; a photo or vCard is not found
  (`FileNotFoundException`).
- **Permissions as Android:** a read needs `READ_CONTACTS`, a write
  `WRITE_CONTACTS` (or a grant of the address); otherwise
  `SecurityException`. They are checked when the provider is called, not
  when it is acquired (Android refuses already at acquire); the app sees
  the same exception from the same `ContentResolver` call.
- **Writes fail honestly.** An insert returns null, which is how a
  provider tells that it inserted nothing (apps check for it;
  `UnsupportedOperationException` would crash them instead); an update or
  delete changes no row. `applyBatch` applies each operation as
  `ContentProviderOperation.apply` does, so an insert in a batch fails it
  with `OperationApplicationException`, as on a device where the insert
  failed.
- `call`: `queryDefaultAccount` answers no default account and
  `querySimAccounts` an empty list (both need `READ_CONTACTS`); other
  methods answer null, as Android's provider does for a method it does not
  know, and are counted as missing.
- An address that is not the provider's is refused with
  `IllegalArgumentException`, as Android's provider refuses it.

## Consequences
- App-visible: the contacts authorities resolve; contact lookups find
  nothing instead of crashing; writes report failure.
- Column sets follow ContactsContract's documented column interfaces, not
  the provider's private projection maps, and a requested column the
  provider does not know is returned (empty) instead of refused
  (`docs/plan/quality-debt.md`).
- The contacts permissions are not runtime permissions in Andruna (they
  are not in ADR 0134's list): an app that requests `READ_CONTACTS` or
  `WRITE_CONTACTS` holds it from install, without a question to the user.
  With no contacts there is nothing to protect; an app that does not
  request them is refused as on Android. Offering the PC's contacts would
  first make the contacts group a runtime permission.
- `PackageManager.resolveContentProvider` does not list it, as it lists no
  provider of the system server yet.
- A later decision may offer the PC's contacts to apps the user allows;
  this provider is where it would go.

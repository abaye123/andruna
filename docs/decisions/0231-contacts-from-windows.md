# 0231 - Contacts from Windows, asked for

**Status:** accepted, 2026-12-19, by the maintainer.

## Context
Andruna had no provider for `com.android.contacts` (or the legacy
`contacts` authority): a query returned null, and apps that look up a
caller's name, offer their own contact picker or match phone numbers
crashed. A first version answered as a device without contacts. The
maintainer decided that the provider gives Windows' contacts, and that the
contacts permission is one the user is asked for.

Windows keeps one address book per user
(`Windows.ApplicationModel.Contacts`), filled by the apps that add contacts
to it. Its documentation names a capability for packaged apps and says
nothing about a program without a package, such as sysd. Tried on Windows
11 (26300) from an unpackaged program:
`ContactManager.RequestStoreAsync(AllContactsReadOnly)` opens the store and
reads every contact other apps may read, and
`AppCapability("contacts").CheckAccess` answers as the user's setting says.

## Decision
- **sysd reads Windows' contacts**; apps and the system server never do.
  The provider forwards each query with the calling app over the broker
  channel (`Call::Contacts`, andruna-ipc's `contacts`); sysd checks
  `READ_CONTACTS` again and answers with the contacts, or that the version
  the provider holds is still current. Windows is read again after a change
  it reports, and when the last read is more than 30 seconds old. Nothing
  is written to disk and the log has counts and error codes only.
- **The system server serves both authorities** (`ContactsProvider`): the
  contacts are rows of an SQLite database in memory, so selections,
  projections, sort orders and limits mean what they mean on Android. Each
  contact has one raw contact, read only and without an account, and data
  rows for its name, phones, e-mail addresses, organizations, postal
  addresses and photo. `phone_lookup` compares numbers in E.164 form (the
  country of the system language), else by their last digits. Ids and
  lookup keys are derived from Windows' id, so they stay the same between
  reads and restarts. Observers and open cursors are told of changes.
- **`READ_CONTACTS` and `WRITE_CONTACTS` are runtime permissions** (ADR
  0134), one group, asked with "Allow" and "Don't allow" and switched on the
  app's page (ADR 0203). An app installed before this held them without a
  question: it does not any more, and is asked at its next request; one
  below API 23 holds them as Android does and is asked at its first query
  (refused: it finds no contacts). `GET_ACCOUNTS` stays granted at install:
  it gives no contacts, and Andruna's accounts have their own rules.
- **Windows' privacy setting counts too.** With "Contacts access" off in
  Windows the app finds no contacts; the permission dialog and the app's
  page say why.
- **Reading only.** A write needs `WRITE_CONTACTS` and changes nothing: an
  insert returns null, an update or delete changes no row, and a batch with
  an insert fails with `OperationApplicationException`.
- What Windows has nothing for (groups, the user's profile, the API before
  Android 2.0) is an empty table with its columns; an unknown address
  throws `IllegalArgumentException`.

## Consequences
- App-visible: apps the user allows see the PC's contacts. Others get
  `SecurityException`, where they found an empty address book before.
- How much there is depends on what fills Windows' store. Many PCs have few
  contacts or none, or names without numbers; Andruna adds no source of its
  own.
- That an unpackaged program may read the store is observed, not
  documented. If Windows refuses, the answer is as with its setting off.
- Shortcuts are in `docs/plan/quality-debt.md` (writes, the legacy API,
  groups, column leniency).
- Verified on the production path with made-up contacts by
  `crates/andruna-sysd/tests/contacts_app.rs`.

# 0246 - Background sync of accounts

**Status:** proposed, 2026-12-23 (the maintainer decided on 2026-12-22 that
a sync runs only while Andruna runs).

## Context

An app with an `android.content.SyncAdapter` service leaves it to Android
when its data is synced: `ContentResolver.requestSync`,
`setSyncAutomatically`, `addPeriodicSync`. In Andruna these calls did
nothing, so mail, notes and contacts of such apps came only when the app
itself fetched them.

## Decision

- **Sync runs only while Andruna runs.** Nothing wakes the PC, keeps it
  awake or keeps a process alive for a sync. What was missed is due at the
  next start, once.
- **The system server schedules** (`SyncEngine`, plain Java with host
  tests; `SyncService` binds the adapters). The settings, periodic syncs and
  last results are kept by sysd, encrypted with the accounts.
- **Only for an account the adapter's app sees** (ADR 0245). This is checked
  again just before the adapter is bound. An account, app or access that
  goes takes its syncs with it. When several apps declare an adapter for the
  same type and authority, those that manage the type's accounts come first.
- **Android's rules** decide the rest: an adapter gets a first sync with
  `SYNC_EXTRAS_INITIALIZE`; nothing runs automatically before the app or
  the master switch allows it; `SyncResult` decides about a retry.
- **Limits:** one sync at a time for an adapter, 4 in all; a periodic sync
  at most every 15 minutes; a retry after 30 seconds, doubled each time up
  to an hour; a sync is stopped after 30 minutes; 20 periodic and 20 waiting
  syncs for an account and authority; 128 KiB kept for one app's adapters
  and 900 KiB for all.
- **Network:** a sync waits for a connection. On a metered one it runs
  unless the request says `SYNC_EXTRAS_DISALLOW_METERED`, as on Android.
- **State that cannot be read** is not written over, and the calls fail
  instead of answering with defaults. Accounts that cannot be read are not
  taken for removed ones.
- `cancelSync` and the settings are limited to accounts the caller sees.
  `getCurrentSyncs` and the statuses need `READ_SYNC_STATS`, as on Android.

## Consequences

- An app that relies on sync gets new data while Andruna runs, also when the
  app itself is not open; starting its process for it costs what opening it
  in the background costs.
- Someone who wants data to come while no window is open needs Andruna to
  stay in the background, which is a setting of its own.
- Back-off starts again after a restart. Recorded in quality debt.

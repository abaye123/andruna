# 0129 - The platform package, the cache quota and network callbacks

**Status:** accepted by the maintainer, 2026-12-02 (proposed 2026-12-02)

## Context
The wide sweep's LibreTube and Metro needed three more answers Android
always gives:
- **The platform package.** `getPackageInfo("android")` failed for every
  app, because the legacy PackageParser the system server uses cannot
  parse this framework-res.apk (a permission's protection level it does
  not know). Metro's media service reads the platform's signature to
  recognize system callers, and ended with NameNotFoundException.
- **The cache quota.** `StorageManager.getCacheQuotaBytes` took Android's
  unsupported path and answered 0. LibreTube sizes coil's disk cache with
  it, and coil refuses 0.
- **Network callbacks.** `requestNetwork` and `listenForNetwork` took the
  unsupported path, so the client never recorded the callback. coil's
  `unregisterNetworkCallback` then threw "NetworkCallback was not
  registered".

## Decision
- **The platform package** is described by the system server
  (`PlatformPackage`):
  - uid 1000, a persistent system app of the running SDK;
  - one signing certificate, which `GET_SIGNATURES` and
    `GET_SIGNING_CERTIFICATES` return.

  Every Android device's platform is signed with its maker's own key.
  Andruna's is a self-signed P-256 certificate (`CN=Andruna platform`) of
  which only the public certificate exists; nothing is signed with it.
- **The cache quota** is Android's default: 64 MiB
  (StorageStatsService's `DEFAULT_QUOTA`, which Android answers until it
  has computed quotas from usage statistics; Andruna keeps none). Another
  app's quota needs STORAGE_INTERNAL, as on Android.
- **Network callbacks** are registered as on Android: the request is
  returned and kept until it is released or the app's binder dies. When
  the default network satisfies the request, the app gets `onAvailable`
  with the network's capabilities at once. Network changes are still not
  followed (ADR 0095).

## Consequences
- Apps that compare a caller's signature with the platform's see Andruna's
  platform as its own signer, as on any device.
- Tests: `crates/andruna-sysd/tests/platform_services.rs` (the quota, a
  default network callback registered and unregistered, the platform
  package with one signature); the sweep's interact stage for LibreTube
  and Metro.

Amended by ADR 0188 (2026-12-10): callbacks follow network changes.

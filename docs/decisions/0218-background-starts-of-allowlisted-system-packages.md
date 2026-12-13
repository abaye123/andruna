# 0218 - Background service starts follow Android's exemptions

**Status:** accepted, 2026-12-13, by the maintainer. Amends ADR 0187 (stage 8).

## Context
Since stage 8 of ADR 0187 the system server refuses `startService` of a
service that is not started when the service's app has been in the
background for a minute (BACKGROUND_SETTLE_TIME) and targets API 26 or
later; the app gets `BackgroundServiceStartNotAllowedException`.

A user report shows microG's Google Play services ending with that
exception: an app that used location through it closed its window, stayed
cached and still bound, and let go of microG's location service about five
minutes later. The service's `onDestroy` starts another service of microG
to stop the network location provider, and that start was refused. On
Android it is not: ActivityManagerService (`getAppStartModeLOSP`,
`appServicesRestrictedInBackgroundLOSP`) refuses only when the app's uid is
idle and the app is neither persistent nor on DeviceIdleController's
power-save allowlist. That list is the system config's
`allow-in-power-save` entries plus the apps the user exempted from battery
optimization. A device image that ships Google Play services lists it in
its system config; microG's own self-check asks the user for the exemption
when it is not there. Either way it is exempt, so the same sequence does
not crash on a device.

The minute of grace was already there and matches Android's: a service
whose app left the foreground a few seconds ago may still start its own
services.

## Decision
- The background start rule is Android's (`ServiceRules.backgroundStartRefused`):
  refused only for an app that is idle, targets API 26 or later, is not a
  persistent system app and is not on the system's power-save allowlist.
- Andruna's system config puts its system packages on that allowlist, as a
  device's does for the services it ships: microG's Google Play services
  and Companion (ADR 0178), known by microG's certificate as for its
  signature (ADR 0179). A package of those names signed by another key is
  not on it.
- Other apps are refused as before after their minute in the background.

## Consequences
- microG may start its services from the background, also after a client
  let go long after it left the foreground. It no longer ends there.
- `deviceidle` still answers every app as exempt from battery optimizations
  (ADR 0125), while the start rule exempts only the system packages. The
  two lists differ until the maintainer decides which one is Andruna's;
  recorded in docs/plan/quality-debt.md.
- The started services of an idle app on the allowlist still stop after a
  minute, which Android does not do for such apps; this keeps sysd's idle
  exit (ADR 0132) for microG. Also recorded as a debt.

## Alternatives rejected
- **Every app exempt**, since `deviceidle` says every app is on the list:
  consistent with ADR 0125, but it ends the background start limits for
  all apps and keeps their processes and sysd running for any service they
  never stop. A decision of its own, for the maintainer.
- **A longer grace period**: Android's minute is not why the device does
  not crash; any length fails for a client that lets go later.
- **Catching the exception in microG's process**: microG is shipped
  unmodified (ADR 0178), and the app would lose its start without a word.

# 0209 - Fused location answered by Andruna, per app

**Status:** accepted, 2026-12-11, with the three recommendations below
(Decisions of 2026-12-11). Stage 1 is built (2026-12-12); stages 2 to 4 are
not started, except the part of stage 4 that stage 1 needs.

## Context
Many apps ask Google Play services for the location, so microG
([ADR 0178](0178-microg-fetched-pinned-and-installed.md)) answers them. A
place the user chose for one app
([ADR 0136](0136-location-from-windows-and-chosen-by-hand.md)) does not
reach it then: sysd sees microG asking, not the app.

### Verified
In the code of the pinned microG (0.3.18.252432): the bytecode of the APK we
install, or the published source of the same tag. None of it was measured in
a running app, except where stated.

- **microG merges its clients into one request**: the finest granularity, the
  highest priority and the shortest interval of all of them.
- **That request carries no client.** The clients' `WorkSource`s are merged
  too, but go only to microG's own network location service. The request to
  Android has an interval and a quality.
- Updates come from the `gps` provider only. `network` is used only without
  microG's own network location, which this build has and which is off online
  by default ([ADR 0182](0182-microg-on-by-default.md)). Without a GNSS
  device there is no `gps`, so no updates from Windows' position. The last
  location is read from Android when microG starts, or after its own
  permission screen.
- microG wants `ACCESS_BACKGROUND_LOCATION` for itself before a last location
  or updates, and opens its permission screen without it. Andruna never
  grants that permission.
- The settings check describes microG, not the app: it looks at microG's own
  permissions, says that network location is usable whatever Windows'
  setting is, and answers `SETTINGS_CHANGE_UNAVAILABLE` to a fine,
  high-accuracy request when the PC has no GNSS device.
- Geofencing is not implemented: the call is logged and its callback never
  called. Activity recognition, transitions and sleep are not implemented
  either, but answer success.
- microG checks the calling uid against the package name in the request, so
  another process cannot pass an app's calls on.
- Guest test `microg_app.rs`: an app got a place chosen for all apps through
  a freshly started microG, and did not get one chosen for it alone.

### Checked first in stage 1
- Google's client library inside apps binds and calls as microG's client code
  does, and it accepts a local binder for the service. Checked on
  2026-12-12 with the official release of a third-party open source app
  built with Google's client library (its Play services flavor), run by
  hand without a window on the maintainer's PC: the library bound the
  action below with the package `com.google.android.gms`, gave the connect
  call a local callbacks object, and then called flush (67), callback
  updates (88, 89), the current location (92, it read the cancel token
  from the reply) and removeGeofences (98) on the wrapper. With stage 1 the
  same app's requests reached sysd in its own name.
- Google's library is under the Android SDK License, which allows it only in
  apps for compatible Android and forbids redistribution. So no test app is
  built with it, nothing containing it is in the repository, and CI does not
  run it: the guest tests use microG's client classes, which make the same
  calls. The hand check above is repeated when the pin of microG changes.

## Decision

### Where the request is taken over
In the app's own process, in Andruna's `framework.jar`. The app binds
`com.google.android.location.internal.GoogleLocationManagerService.START`
in `com.google.android.gms`, and microG is bound as today. Before the app's
`ServiceConnection` gets the binder, the framework wraps it, only for this
action and only when the package is the genuine microG of
[ADR 0179](0179-microg-signature-for-microg-only.md). The wrapper looks at
the connect call (`IGmsServiceBroker`) and wraps the
`IGoogleLocationManagerService` that comes back. Location calls go to
Android's `LocationManager` as the app itself; every other transaction goes
to microG unchanged, from the app, so microG's caller check holds.

The system server and sysd then treat the request as any direct one:
permission, approximate location, chosen place and indicator need no new
rule and no new trust.

### Which calls

| Calls of `IGoogleLocationManagerService` | Answered by |
|---|---|
| `getLastLocation*` | Andruna, the `fused` provider; no position is null, as documented |
| `getCurrentLocation*` and its cancel token | Andruna, with the request's age and duration limits |
| `requestLocationUpdates*`, `updateLocationRequest`, `registerLocationUpdates` forms with a listener or a callback, and their removal | Andruna |
| The same with a `PendingIntent` | Andruna from stage 3, microG until then |
| `getLocationAvailability*`, `flushLocations` | Andruna |
| `requestLocationSettingsDialog` | Andruna from stage 2: the app's permissions and Windows' setting; a missing GNSS device is reported as absent, and is no reason to refuse when Windows has a position. With `needBle`, microG |
| `addGeofences*`, `removeGeofences*` | microG: the app gets no answer (question 2) |
| Activity, transition and sleep updates | microG: the app is told success and gets no events (question 2) |
| `setMockMode*`, `setMockLocation*` | microG: told success, no effect |
| Device orientation, accuracy switch, anything unknown | microG, unchanged |

Andruna never reports success for a request it did not register. An error
from `LocationManager` becomes the documented status code, a missing
permission a `SecurityException`. A call the wrapper cannot read (another
parcel version, a field missing) and a removal of a request it does not hold
go to microG as they came, so a request added on one side and removed on the
other still ends.

### As built in stage 1
- `ContextImpl.bindServiceCommon` notes a bind of the action in
  `com.google.android.gms` on its `ServiceDispatcher`, unless the app is
  microG itself; `ServiceDispatcher.doConnected` asks
  `android.app.AndrunaFusedLocation` for the binder to hand on. Only
  microG's component `org.microg.gms.location.manager.GoogleLocationManagerService`
  in a package that presents Google's certificate (which the system server
  does only for the genuine microG) is wrapped. Every failure in the wrapper
  leaves microG's binder as it was.
- Two connect calls of `IGmsServiceBroker` get the wrapped callbacks:
  `getService` (transaction 46), which Google's client library uses, and
  `getGoogleLocationManagerService` (transaction 8), which microG's own
  client classes use (found by the first CI run of `microg_app.rs`, whose
  test app uses them: without it the app was answered by microG). Both take
  the app's `IGmsCallbacks` first; the rest of the call is passed on as it
  came. The wrapper says at warning level whether and why it wrapped, which
  `microg_app.rs` prints and checks.
- One registry per process, keyed by the binder of the app's callback or
  listener: several clients in one process have their own requests, a
  second request for the same binder replaces the first, and each process of
  an app has its own. When the process ends, `LocationManager` drops its
  registrations as for any app; unbind and rebind give a new wrapper of the
  same registry.
- `flushLocations` is answered at once: positions are delivered as they
  come, there is no batch.
- `PendingIntent` forms (types 3, and `updateLocationRequest` with one) and
  every other call go to microG.
- The request's granularity is not passed on: an app that holds the precise
  location and asks for coarse granularity gets the precise position
  (quality debt).

## Decisions of 2026-12-11
1. Build it, for every app, without a setting.
2. Geofencing and activity recognition answer with the documented error, in
   stage 2.
3. Updates by `PendingIntent` of an app not in use follow the rule of direct
   requests, with no background location grant, in stage 3.

### Finding it, and identity
Apps find nothing new. The package, its certificate, its version and the
component that is bound are microG's, and microG is really bound. No app code
is changed, so an app's check of itself is not affected, and no integrity
verdict is made or altered. An app that inspects the class of the binder can
see that it is local; we do not hide that.

### Alternatives
- **A service of ours in the system server or a package of its own, bound in
  place of microG.** It cannot pass the remaining calls on (the caller
  check), so it would have to replace the whole interface. Rejected.
- **A patched microG.** Loses microG's signature, and with it ADR 0179, and
  every update becomes our build. Rejected.
- **Our client classes in place of the app's.** Changes the app's code and
  fails its integrity checks; the classes are renamed in most apps. Rejected.
- **Ask microG to pass its clients on to Android.** Worth proposing there, but
  one merged request has several clients and one answer. Not enough alone.
- **Leave it, with the picker's notice.** No cost, and no correct place per
  app.

### License
The interface (names, transaction numbers, parcel layouts) is written from
microG's published source, `play-services-location` and
`play-services-basement` of the pinned tag, Apache-2.0 (the repository's
license; most of the files read also carry that SPDX header, the others are
listed as such), and recorded in `THIRD_PARTY_NOTICES` file by file.
Behavior comes from Google's public API reference. Google's client library
is not decompiled or copied; it is used only as a black box, inside a
third-party app's official release, in a check by hand.

## Stages
Sizes are estimates of agent work, including tests and a farm run.

1. **Last and current location, listener and callback updates** (5-7 days;
   the first day checks the two assumptions, and a failure stops the work).
2. **The settings check** (2-3 days).
3. **Updates by `PendingIntent`** (3-4 days): the system server has to deliver
   them after the process ended, with the extras the client library reads.
4. **Clean-up** (1 day): the picker's notice and the uses sysd remembered
   apply only to what still goes through microG; policy, docs and quality
   debt are updated. Done with stage 1 as far as stage 1 needs it: what
   Andruna answers is a direct use, the picker's text names only the
   updates microG delivers itself, and the microG uses remembered before
   stage 1 are forgotten once (`location-uses.tsv` got a version line).

**Tests:** host tests of every parcel read and written, against microG's own
classes; `microg_app.rs` with two apps at once, each with its own place, one
with approximate location, one without permission; the indicator on each;
removal and process end; an app built with Google's client library; the app
sweep. As built: `tests/framework/src/FusedLocationParcels.java` runs in the
guest with microG's pinned APK on its class path
(`crates/andruna-app/tests/run.rs`); `microg_app.rs` runs two apps at once
(precise and approximate, each with its own place, continuous updates
without a GNSS device, sysd's use and indicator events of each, none after
their end) and then one without permission. The app built with Google's
library is the hand check above, not CI.

**Risks:** a client library version with other transactions or parcel
versions (unknown ones go to microG, so such an app is no worse off than
today); a request split between both sides, when it is added here and removed
there (the wrapper keeps its own list); an update of microG that changes the
interface (the host test fails with the new pin); microG's own map layer may
get the location another way (not examined).

## Consequences
- Each app gets its own place, accuracy and indicator, and Windows' position
  on a PC without GNSS, where microG gives no updates from it today.
- microG's permission screen no longer appears for these requests.
- Andruna maintains part of an interface that Google can change.
